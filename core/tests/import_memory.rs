//! MRK-81 (d): bundle import streams, so its memory does not grow with
//! the bundle. A counting allocator records the peak heap while a 64 MiB
//! bundle, generated on the fly (never held in memory), is verified and
//! imported.
//!
//! This is its own test binary, with one test, so no other test thread
//! allocates while the peak is measured.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::TempDir;
use markright_core::storage::{
    BundleLimits, RealFs, Sha256, import_bundle, read_bundle, verify_bundle,
};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::SeqCst) + layout.size();
            PEAK.fetch_max(now, Ordering::SeqCst);
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::SeqCst);
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Peak heap above the level at the start, while `f` runs.
fn peak_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = CURRENT.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let out = f();
    (out, PEAK.load(Ordering::SeqCst).saturating_sub(base))
}

const FILES: usize = 16;
const FILE_SIZE: usize = 4 << 20; // 16 x 4 MiB = 64 MiB of data
const LIMIT: usize = 4 << 20; // peak heap allowed: 4 MiB

/// The content of file `i` at offset `at`: a pattern, so each file differs.
fn byte(i: usize, at: usize) -> u8 {
    (at.wrapping_mul(31).wrapping_add(i * 7) % 251) as u8
}

fn header(path: &str, size: usize) -> Vec<u8> {
    let mut h = vec![0u8; 512];
    h[..path.len()].copy_from_slice(path.as_bytes());
    h[100..107].copy_from_slice(b"0000644");
    h[108..115].copy_from_slice(b"0000000");
    h[116..123].copy_from_slice(b"0000000");
    h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    h[136..147].copy_from_slice(b"00000000000");
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

enum Part {
    Bytes(Vec<u8>),
    File(usize),
}

/// A tar stream of the manifest and FILES generated files. Only headers
/// are held; file data is produced as it is read.
struct Generator {
    parts: Vec<Part>,
    part: usize,
    at: usize,
}

impl Generator {
    fn new() -> Self {
        let mut list = Vec::new();
        for i in 0..FILES {
            let mut h = Sha256::new();
            let mut chunk = vec![0u8; 64 << 10];
            let mut at = 0;
            while at < FILE_SIZE {
                for (k, b) in chunk.iter_mut().enumerate() {
                    *b = byte(i, at + k);
                }
                h.update(&chunk);
                at += chunk.len();
            }
            list.push(format!(
                "{{\"path\": \"source/f{i}.md\", \"role\": \"source\", \"size\": {FILE_SIZE}, \"sha256\": \"{}\"}}",
                h.finish_hex()
            ));
        }
        let manifest = format!(
            "{{\"format\": \"markright-bundle\", \"version\": 1, \"roots\": [\"f0.md\"], \"files\": [{}]}}",
            list.join(", ")
        );
        let mut first = header("manifest.json", manifest.len());
        first.extend_from_slice(manifest.as_bytes());
        first.resize(first.len().div_ceil(512) * 512, 0);
        let mut parts = vec![Part::Bytes(first)];
        for i in 0..FILES {
            parts.push(Part::Bytes(header(&format!("source/f{i}.md"), FILE_SIZE)));
            parts.push(Part::File(i)); // FILE_SIZE is a multiple of 512
        }
        parts.push(Part::Bytes(vec![0u8; 1024]));
        Generator {
            parts,
            part: 0,
            at: 0,
        }
    }
}

impl Read for Generator {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let Some(part) = self.parts.get(self.part) else {
                return Ok(0);
            };
            let n = match part {
                Part::Bytes(b) => {
                    let n = buf.len().min(b.len() - self.at);
                    buf[..n].copy_from_slice(&b[self.at..self.at + n]);
                    n
                }
                Part::File(i) => {
                    let n = buf.len().min(FILE_SIZE - self.at);
                    for (k, b) in buf[..n].iter_mut().enumerate() {
                        *b = byte(*i, self.at + k);
                    }
                    n
                }
            };
            if n == 0 {
                self.part += 1;
                self.at = 0;
                continue;
            }
            self.at += n;
            return Ok(n);
        }
    }
}

#[test]
fn import_memory_does_not_grow_with_the_bundle() {
    let limits = BundleLimits::default();

    // The control: the in-memory reader holds the whole bundle, and the
    // counter sees it.
    let mut g = Generator::new();
    let (b, peak) = peak_during(|| read_bundle(&mut g, limits).map(drop));
    b.expect("the generated bundle reads");
    assert!(
        peak > FILES * FILE_SIZE,
        "the counter missed the in-memory read: {peak}"
    );

    let mut g = Generator::new();
    let (m, peak) = peak_during(|| verify_bundle(&mut g, limits));
    let m = m.expect("the generated bundle verifies");
    assert_eq!(m.files.len(), FILES);
    assert!(
        peak < LIMIT,
        "verify peaked at {peak} bytes for a 64 MiB bundle"
    );

    let parent = TempDir::new("mrk81-memory");
    let dest = parent.path().join("dest");
    let mut g = Generator::new();
    let (r, peak) = peak_during(|| import_bundle(&RealFs, &mut g, &dest, limits));
    r.expect("the generated bundle imports");
    assert!(
        peak < LIMIT,
        "import peaked at {peak} bytes for a 64 MiB bundle"
    );
    for i in [0, FILES - 1] {
        let len = std::fs::metadata(dest.join(format!("f{i}.md")))
            .unwrap()
            .len();
        assert_eq!(len, FILE_SIZE as u64);
    }
}
