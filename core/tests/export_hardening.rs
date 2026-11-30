//! MRK-79: security review of the MRK-17 export and bundle code.
//!
//! The bundle reader and the HTML exporter are attack surface: a bundle
//! arrives from anywhere, and an export is opened in a browser. These
//! tests attack them with a hostile corpus and with seeded, std-only
//! fuzzing (a fixed xorshift generator, so every run is the same and a
//! failure names its case).
//!
//! Properties:
//! - every hostile archive is refused before anything is written, and a
//!   refused import leaves the destination's parent folder unchanged;
//! - every truncation and every single-byte change of a valid bundle is
//!   refused, or reads back as exactly the original files;
//! - a random archive never panics the reader, and an archive it accepts
//!   only writes safe, distinct paths inside the destination;
//! - a failed write at any step of materialization leaves nothing;
//! - the HTML export has no script, handler, script URL or network load,
//!   and its flattened Markdown stays inert even in an unsafe renderer.

mod common;

use std::collections::BTreeSet;
use std::io::Cursor;
use std::sync::Arc;

use common::{TempDir, snapshot};
use markright_core::storage::{
    BundleError, BundleLimits, Collection, ExportOptions, ExternalGrants, Fault, FaultFs,
    FrozenResults, InjectedError, Op, RealFs, VerifiedBundle, import_bundle, read_bundle,
    sha256_hex,
};
use unicode_normalization::UnicodeNormalization;

// ------------------------------------------------------------------ helpers

/// Deterministic xorshift64* generator (std only, reproducible).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// A ustar header with the `prefix` and `name` fields set exactly as
/// given (no validation), so tests can put hostile text in either one.
fn header_split(prefix: &[u8], name: &[u8], size: u64, kind: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name);
    h[100..107].copy_from_slice(b"0000644");
    h[108..115].copy_from_slice(b"0000000");
    h[116..123].copy_from_slice(b"0000000");
    h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    h[136..147].copy_from_slice(b"00000000000");
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[345..345 + prefix.len()].copy_from_slice(prefix);
    seal(&mut h);
    h
}

fn seal(h: &mut [u8]) {
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h[..512].iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
}

/// Split a path the way a ustar writer does, or `None` if it cannot fit.
fn split(path: &str) -> Option<(&str, &str)> {
    if path.len() <= 100 {
        return Some(("", path));
    }
    (1..path.len().min(156))
        .rev()
        .filter(|&i| path.as_bytes()[i] == b'/')
        .find(|&i| path.len() - i - 1 <= 100)
        .map(|i| (&path[..i], &path[i + 1..]))
}

fn push_entry(out: &mut Vec<u8>, path: &str, data: &[u8], kind: u8) -> bool {
    let Some((prefix, name)) = split(path) else {
        return false;
    };
    out.extend_from_slice(&header_split(
        prefix.as_bytes(),
        name.as_bytes(),
        data.len() as u64,
        kind,
    ));
    out.extend_from_slice(data);
    out.resize(out.len().div_ceil(512) * 512, 0);
    true
}

fn json(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn manifest(files: &[(&str, &[u8])], roots: &[&str]) -> Vec<u8> {
    let list: Vec<String> = files
        .iter()
        .map(|(p, d)| {
            let role = match p.split('/').next().unwrap_or("") {
                r @ ("source" | "export" | "external") => r,
                _ => "source",
            };
            format!(
                "{{\"path\": {}, \"role\": \"{role}\", \"size\": {}, \"sha256\": \"{}\"}}",
                json(p),
                d.len(),
                sha256_hex(d)
            )
        })
        .collect();
    let roots: Vec<String> = roots.iter().map(|r| json(r)).collect();
    format!(
        "{{\"format\": \"markright-bundle\", \"version\": 1, \"roots\": [{}], \"files\": [{}]}}",
        roots.join(", "),
        list.join(", ")
    )
    .into_bytes()
}

/// A bundle whose manifest lists `files` and stores them (all regular).
fn bundle(files: &[(&str, &[u8])], roots: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    assert!(push_entry(
        &mut out,
        "manifest.json",
        &manifest(files, roots),
        b'0'
    ));
    for (p, d) in files {
        assert!(push_entry(&mut out, p, d, b'0'), "{p}");
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

/// A small valid bundle: two sources in a folder tree and two exports.
fn valid() -> Vec<u8> {
    bundle(
        &[
            ("source/a.md", b"# A\n\n![f](img/f.png)\n"),
            ("source/img/f.png", b"\x89PNG\r\n\x1a\nfake"),
            ("export/a.md", b"# A\n"),
            ("export/a.html", b"<!DOCTYPE html>\n"),
        ],
        &["a.md"],
    )
}

fn read(bytes: &[u8]) -> Result<VerifiedBundle, BundleError> {
    read_bundle(&mut Cursor::new(bytes), BundleLimits::default())
}

/// Import into a fresh folder; it must be refused and leave that folder
/// exactly as it was (empty: no destination, no staging folder).
fn refused(bytes: &[u8]) -> BundleError {
    let parent = TempDir::new("mrk79");
    let dest = parent.path().join("dest");
    let err = import_bundle(
        &RealFs,
        &mut Cursor::new(bytes),
        &dest,
        BundleLimits::default(),
    )
    .expect_err("hostile bundle must be refused");
    assert_eq!(
        std::fs::read_dir(parent.path()).unwrap().count(),
        0,
        "a refused import wrote something: {err:?}"
    );
    err
}

fn files_of(b: &VerifiedBundle) -> Vec<(String, Vec<u8>)> {
    b.manifest
        .files
        .iter()
        .map(|e| (e.path.clone(), b.file(&e.path).unwrap().to_vec()))
        .collect()
}

fn fold(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase().nfc().collect()
}

/// What an accepted bundle may write: relative paths of plain, visible
/// names (only the `.markright` metadata folder is hidden), no two the same
/// on a case-insensitive or normalizing volume, no file that is a folder.
fn assert_safe_destinations(b: &VerifiedBundle) {
    let mut files = BTreeSet::new();
    let mut folders = BTreeSet::new();
    for e in &b.manifest.files {
        let dest = VerifiedBundle::destination_of(&e.path).expect("accepted path has a role");
        assert!(!dest.starts_with('/'), "{dest}");
        let parts: Vec<&str> = dest.split('/').collect();
        for (i, p) in parts.iter().enumerate() {
            assert!(!p.is_empty() && *p != "." && *p != "..", "{dest}");
            assert!(
                !p.contains('\\') && !p.contains(':') && !p.contains('\0'),
                "{dest}"
            );
            assert!(
                !p.starts_with('.') || (i == 0 && *p == ".markright"),
                "hidden component in {dest}"
            );
        }
        let key: Vec<String> = parts.iter().map(|p| fold(p)).collect();
        for i in 1..key.len() {
            folders.insert(key[..i].join("/"));
        }
        assert!(files.insert(key.join("/")), "duplicate destination {dest}");
    }
    assert!(files.is_disjoint(&folders), "a file is also a folder");
}

// ------------------------------------------------------- hostile corpus

#[test]
fn hostile_paths_in_either_header_field_are_refused() {
    let d: &[u8] = b"x";
    // (prefix field, name field) as stored; the manifest lists the joined
    // path, so only the path rules can refuse it.
    let cases: &[(&str, &str)] = &[
        ("source/..", "x.md"),
        ("source", "../x.md"),
        ("", "source/a/../../x.md"),
        ("/etc", "passwd"),
        ("", "/source/a.md"),
        ("source/dir", ""),
        ("", "source/a.md/"),
        ("", "./source/a.md"),
        ("", "source/.markright/export/a.md"),
        ("", "source/.git/config"),
        ("", "source/a.md."),
        ("", "source/a.md "),
        ("", "source/aux.png"),
        ("", "source/Lpt1.md"),
        ("", "source/a:b.md"),
        ("", "source/a\\b.md"),
        ("", "source/tab\there.md"),
        ("", "source/cafe\u{301}.md"), // NFD
        ("", "export/a.png"),
        ("", "external/dir/a.png"),
        ("", "Source/a.md"),
        ("", "manifest.json/../source/a.md"),
    ];
    for (prefix, name) in cases {
        let path = if prefix.is_empty() {
            (*name).to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let mut out = Vec::new();
        push_entry(
            &mut out,
            "manifest.json",
            &manifest(&[(&path, d)], &[]),
            b'0',
        );
        out.extend_from_slice(&header_split(prefix.as_bytes(), name.as_bytes(), 1, b'0'));
        out.extend_from_slice(d);
        out.resize(out.len().div_ceil(512) * 512, 0);
        out.extend_from_slice(&[0u8; 1024]);
        let err = refused(&out);
        assert!(
            matches!(
                err,
                BundleError::InvalidPath { .. }
                    | BundleError::Manifest(_)
                    | BundleError::DuplicatePath(_)
            ),
            "{path:?}: {err:?}"
        );
    }
    // Too deep (33 levels).
    let deep = format!("source/{}a.md", "d/".repeat(32));
    assert!(matches!(
        refused(&bundle(&[(&deep, d)], &[])),
        BundleError::InvalidPath { .. }
    ));
}

#[test]
fn malformed_names_and_headers_are_refused() {
    let d: &[u8] = b"x";
    let listed = manifest(&[("source/a.md", d)], &[]);
    let mut base = Vec::new();
    push_entry(&mut base, "manifest.json", &listed, b'0');
    let at = base.len();
    push_entry(&mut base, "source/a.md", d, b'0');
    base.extend_from_slice(&[0u8; 1024]);
    assert!(read(&base).is_ok());

    // Each edit is to the second header, which is then resealed so only
    // the edited field can be the reason.
    type Edit = Box<dyn Fn(&mut [u8])>;
    let edits: Vec<(&str, Edit)> = vec![
        ("NUL inside the name", Box::new(|h| h[8] = 0)),
        ("bytes after the name's NUL", Box::new(|h| h[20] = b'z')),
        ("non-UTF-8 name", Box::new(|h| h[7] = 0xff)),
        ("non-UTF-8 prefix", Box::new(|h| h[345] = 0xc3)),
        ("base-256 size", Box::new(|h| h[124] = 0x80)),
        ("size not octal", Box::new(|h| h[134] = b'9')),
        ("size with a sign", Box::new(|h| h[124] = b'-')),
        ("empty size", Box::new(|h| h[124..136].fill(0))),
        (
            "GNU magic",
            Box::new(|h| h[257..265].copy_from_slice(b"ustar  \0")),
        ),
        ("no magic", Box::new(|h| h[257..265].fill(0))),
        (
            "v7 version",
            Box::new(|h| h[263..265].copy_from_slice(b"\0\0")),
        ),
        ("link target on a file", Box::new(|h| h[157] = b'x')),
        ("checksum not octal", Box::new(|h| h[150] = b'8')),
    ];
    for (what, edit) in &edits {
        let mut bad = base.clone();
        let h = &mut bad[at..at + 512];
        edit(h);
        if *what != "checksum not octal" {
            seal(h);
        }
        let err = refused(&bad);
        assert!(
            matches!(
                err,
                BundleError::Corrupt(_)
                    | BundleError::InvalidPath { .. }
                    | BundleError::SizeMismatch { .. }
                    | BundleError::Unlisted(_)
            ),
            "{what}: {err:?}"
        );
    }
    // A wrong checksum without resealing, and a signed-sum checksum.
    let mut bad = base.clone();
    bad[at + 30] ^= 0x20;
    assert!(matches!(refused(&bad), BundleError::Corrupt(_)));
    // Data in the block padding, and junk after the end marker.
    let mut bad = base.clone();
    bad[at + 512 + 1] = b'!';
    assert!(matches!(refused(&bad), BundleError::Corrupt(_)));
    let mut bad = base.clone();
    bad.extend_from_slice(&[0u8; 511]);
    bad.push(1);
    assert!(matches!(refused(&bad), BundleError::Corrupt(_)));
    // A lone zero block in the middle of the archive.
    let mut bad = base[..at].to_vec();
    bad.extend_from_slice(&[0u8; 512]);
    bad.extend_from_slice(&base[at..]);
    assert!(matches!(refused(&bad), BundleError::Corrupt(_)));
    // Every non-regular type flag, PAX and GNU long-name headers included.
    for kind in *b"1234567xgLKSVMND" {
        let mut bad = base.clone();
        bad[at + 156] = kind;
        seal(&mut bad[at..at + 512]);
        assert!(
            matches!(refused(&bad), BundleError::UnsupportedEntry { .. }),
            "type {}",
            kind as char
        );
    }
}

#[test]
fn every_truncation_of_a_valid_bundle_is_refused() {
    let good = valid();
    assert!(read(&good).is_ok());
    for cut in 0..good.len() {
        assert!(read(&good[..cut]).is_err(), "cut at {cut} was accepted");
    }
    // Spot-check on disk at block edges that nothing is written.
    for cut in (0..good.len()).step_by(512) {
        refused(&good[..cut]);
    }
}

#[test]
fn every_single_byte_change_is_refused_or_harmless() {
    let good = valid();
    let original = files_of(&read(&good).unwrap());
    for i in 0..good.len() {
        for v in [good[i] ^ 0x01, good[i] ^ 0x80, 0x00, b' ', b'/', b'.'] {
            if v == good[i] {
                continue;
            }
            let mut bad = good.clone();
            bad[i] = v;
            if let Ok(b) = read(&bad) {
                // Only bytes with no meaning may change (the checksum's
                // NUL/space terminator): the content must be identical.
                assert_eq!(files_of(&b), original, "byte {i} = {v:#x} changed content");
            }
        }
    }
}

#[test]
fn random_bytes_never_panic_and_are_refused() {
    let mut rng = Rng(0x5eed_0079);
    for _ in 0..2000 {
        let n = rng.below(4096);
        let bytes = rng.bytes(n);
        assert!(read(&bytes).is_err());
    }
}

#[test]
fn random_archives_never_write_unsafe_paths() {
    const ROLES: &[&str] = &[
        "source/",
        "source/",
        "source/",
        "export/",
        "external/",
        "",
        "/",
        "../",
        "Source/",
        "source/./",
        "manifest.json/",
    ];
    const PARTS: &[&str] = &[
        "a",
        "A",
        "b.md",
        "B.MD",
        "a.md",
        "..",
        ".",
        "",
        ".markright",
        "CON",
        "nul.txt",
        "caf\u{e9}.md",
        "cafe\u{301}.md",
        "CAF\u{c9}.md",
        "x\\y",
        "a:b",
        "c.html",
        "d.png",
        " ",
        "z.",
        "\u{212a}.md",
        "k.md",
        "\u{0}",
        "dir",
    ];
    let mut rng = Rng(0x00c0_ffee_0079);
    let mut accepted = 0;
    for case in 0..3000 {
        let mut files: Vec<(String, Vec<u8>, u8)> = Vec::new();
        for _ in 0..rng.below(6) {
            let mut path = (*rng.pick(ROLES)).to_owned();
            let depth = 1 + rng.below(3);
            let parts: Vec<&str> = (0..depth).map(|_| *rng.pick(PARTS)).collect();
            path.push_str(&parts.join("/"));
            let len = rng.below(700);
            let data = rng.bytes(len);
            let kind = if rng.below(10) == 0 {
                *rng.pick(b"125\0")
            } else {
                b'0'
            };
            files.push((path, data, kind));
        }
        // Mostly an honest manifest, sometimes a lying one.
        let mut listed: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(p, d, _)| (p.as_str(), d.as_slice()))
            .collect();
        let lie = rng.below(8);
        let tampered;
        if lie == 0 && !listed.is_empty() {
            listed.pop();
        } else if lie == 1 && !listed.is_empty() {
            tampered = vec![1u8; listed[0].1.len()];
            listed[0].1 = &tampered;
        }
        let roots: Vec<&str> = files
            .iter()
            .filter_map(|(p, _, _)| p.strip_prefix("source/"))
            .filter(|r| r.ends_with(".md") && rng.below(2) == 0)
            .collect();
        let mut out = Vec::new();
        push_entry(&mut out, "manifest.json", &manifest(&listed, &roots), b'0');
        let mut ok = true;
        for (p, d, k) in &files {
            ok &= push_entry(&mut out, p, d, *k);
        }
        if !ok {
            continue;
        }
        out.extend_from_slice(&[0u8; 1024]);
        let Ok(b) = read(&out) else { continue };
        accepted += 1;
        assert_safe_destinations(&b);
        // Materialize it: every file lands inside dest, nothing else.
        let parent = TempDir::new("mrk79-fuzz");
        let dest = parent.path().join("dest");
        b.materialize(&RealFs, &dest)
            .unwrap_or_else(|e| panic!("case {case}: {e:?}"));
        let names: Vec<_> = std::fs::read_dir(parent.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("dest")], "case {case}");
        let mut want: Vec<(String, Vec<u8>)> = b
            .manifest
            .files
            .iter()
            .map(|e| {
                (
                    VerifiedBundle::destination_of(&e.path).unwrap(),
                    b.file(&e.path).unwrap().to_vec(),
                )
            })
            .collect();
        want.sort();
        assert_eq!(snapshot(&dest), want, "case {case}");
    }
    assert!(
        accepted > 50,
        "the generator should produce valid bundles too ({accepted})"
    );
}

#[test]
fn entry_count_size_and_listing_bombs_are_refused() {
    // 10,001 empty entries that are not listed: the streaming import
    // (MRK-81) refuses the first one as unlisted, before its data is read.
    let mut out = Vec::new();
    push_entry(&mut out, "manifest.json", &manifest(&[], &[]), b'0');
    for i in 0..10_001 {
        push_entry(&mut out, &format!("source/f{i}.md"), b"", b'0');
    }
    out.extend_from_slice(&[0u8; 1024]);
    assert!(matches!(refused(&out), BundleError::Unlisted(_)));
    // The manifest plus `max_entries` listed entries is one entry over the
    // archive limit: refused at the count limit, and the staged files are
    // removed.
    let small = BundleLimits {
        max_entries: 50,
        ..BundleLimits::default()
    };
    let names: Vec<String> = (0..50).map(|i| format!("source/f{i}.md")).collect();
    let listed: Vec<(&str, &[u8])> = names.iter().map(|p| (p.as_str(), &b""[..])).collect();
    let parent = TempDir::new("mrk81-count");
    let err = import_bundle(
        &RealFs,
        &mut Cursor::new(bundle(&listed, &[])),
        &parent.path().join("dest"),
        small,
    )
    .unwrap_err();
    assert!(matches!(err, BundleError::TooLarge(_)), "{err:?}");
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);

    // Many files each under the per-file limit, over the total.
    let limits = BundleLimits {
        max_entries: 100,
        max_file_bytes: 1000,
        max_total_bytes: 2500,
    };
    let chunk = vec![b'x'; 900];
    let files: Vec<(String, Vec<u8>)> = (0..4)
        .map(|i| (format!("source/f{i}.md"), chunk.clone()))
        .collect();
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, d)| (p.as_str(), d.as_slice()))
        .collect();
    let err = read_bundle(&mut Cursor::new(bundle(&refs, &[])), limits).unwrap_err();
    assert!(matches!(err, BundleError::TooLarge(_)), "{err:?}");

    // A manifest that lists more files than the entry limit.
    let names: Vec<String> = (0..10_001).map(|i| format!("source/f{i}.md")).collect();
    let listed: Vec<(&str, &[u8])> = names.iter().map(|p| (p.as_str(), &b""[..])).collect();
    let mut out = Vec::new();
    push_entry(&mut out, "manifest.json", &manifest(&listed, &[]), b'0');
    out.extend_from_slice(&[0u8; 1024]);
    assert!(matches!(refused(&out), BundleError::TooLarge(_)));

    // A header that claims 200 MiB, then ends: refused (and the reader
    // does not reserve the claimed size first).
    // The entry is listed with that size, so the streaming import starts
    // to write it and must remove it.
    let listing = format!(
        "{{\"format\": \"markright-bundle\", \"version\": 1, \"roots\": [], \"files\": \
         [{{\"path\": \"source/big.md\", \"role\": \"source\", \"size\": {}, \
         \"sha256\": \"{}\"}}]}}",
        200u64 << 20,
        "0".repeat(64)
    );
    let mut out = Vec::new();
    push_entry(&mut out, "manifest.json", listing.as_bytes(), b'0');
    out.extend_from_slice(&header_split(b"", b"source/big.md", 200 << 20, b'0'));
    out.extend_from_slice(&[b'x'; 4096]);
    assert!(matches!(refused(&out), BundleError::Corrupt(_)));
    let mut out = Vec::new();
    push_entry(&mut out, "manifest.json", &manifest(&[], &[]), b'0');
    out.extend_from_slice(&header_split(b"", b"source/big.md", 200 << 20, b'0'));
    assert!(matches!(refused(&out), BundleError::Unlisted(_)));
}

// -------------------------------------------------- atomic materialization

fn materialize_with(fault: Fault) -> (Result<(), BundleError>, TempDir) {
    let b = read(&valid()).unwrap();
    let parent = TempDir::new("mrk79-fault");
    let fs = FaultFs::new();
    fs.inject(fault);
    let r = b.materialize(&fs, &parent.path().join("dest"));
    (r, parent)
}

#[test]
fn a_failure_at_any_step_of_materialization_leaves_nothing() {
    // valid() writes 4 files and 3 folders (stage, img, .markright/export
    // = 2) plus syncs; fail each one in turn.
    let ops = [
        (Op::CreateDir, 6),
        (Op::Write, 6),
        (Op::Sync, 6),
        (Op::SyncDir, 6),
        (Op::Rename, 1),
    ];
    for (op, n) in ops {
        for skip in 0..n {
            for error in [InjectedError::DiskFull, InjectedError::Io] {
                let (r, parent) = materialize_with(Fault::new(op, error).after(skip));
                let left: Vec<_> = std::fs::read_dir(parent.path())
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                match r {
                    // The fault did not trigger (fewer calls than `skip`), or
                    // it hit the final folder sync after the rename: dest is
                    // complete.
                    Ok(()) => assert_eq!(left, vec![std::ffi::OsString::from("dest")]),
                    Err(_) if left == vec![std::ffi::OsString::from("dest")] => {
                        assert_eq!(op, Op::SyncDir, "{op:?} after {skip}");
                        assert_eq!(snapshot(&parent.path().join("dest")).len(), 4);
                    }
                    Err(e) => assert!(
                        left.is_empty(),
                        "{op:?} after {skip} ({error:?}) left {left:?}: {e:?}"
                    ),
                }
            }
        }
    }
}

#[test]
fn an_existing_destination_is_never_touched() {
    let parent = TempDir::new("mrk79-exists");
    let dest = parent.path().join("dest");
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("keep.md"), b"mine").unwrap();
    let err = import_bundle(
        &RealFs,
        &mut Cursor::new(valid()),
        &dest,
        BundleLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(err, BundleError::DestinationExists(_)), "{err:?}");
    assert_eq!(
        snapshot(parent.path()),
        vec![("dest/keep.md".into(), b"mine".to_vec())]
    );
    // A destination that is a file, or a dangling link, is refused too.
    let file = parent.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    assert!(matches!(
        import_bundle(
            &RealFs,
            &mut Cursor::new(valid()),
            &file,
            BundleLimits::default()
        ),
        Err(BundleError::DestinationExists(_))
    ));
    #[cfg(unix)]
    {
        let link = parent.path().join("link");
        std::os::unix::fs::symlink(parent.path().join("nowhere"), &link).unwrap();
        assert!(matches!(
            import_bundle(
                &RealFs,
                &mut Cursor::new(valid()),
                &link,
                BundleLimits::default()
            ),
            Err(BundleError::DestinationExists(_))
        ));
        assert!(!parent.path().join("nowhere").exists());
    }
}

// ------------------------------------------------------------ HTML export

const HOSTILE: &str = r#"<!-- markright: 0.1 -->
# <script>alert(1)</script> heading

<script>alert(1)</script>

<iframe src="https://evil.example/"></iframe>

<img src=x onerror=alert(1)>

<svg onload=alert(1)><circle/></svg>

<a href="javascript:alert(1)">raw link</a>

<meta http-equiv="refresh" content="0;url=https://evil.example/">

<link rel=stylesheet href=https://evil.example/x.css>

<style>@import url(https://evil.example/x.css); body{background:url(https://evil.example/b.png)}</style>

<base href="https://evil.example/">

<form action="https://evil.example/"><input name=x><button formaction="javascript:alert(1)">go</button></form>

<object data="https://evil.example/x.swf"></object><embed src="https://evil.example/x.swf">

<math><mtext><table><mglyph><style><img src=x onerror=alert(1)></style></mglyph></table></mtext></math>

[a](javascript:alert(1)) [b](JaVaScRiPt:alert(1)) [c](java&#x09;script:alert(1))
[d](&#106;avascript:alert(1)) [e](vbscript:msgbox(1)) [f](data:text/html;base64,PHNjcmlwdD4=)
[g](file:///etc/passwd) [h](<javascript:alert(1)>) [i](javascript&colon;alert(1))
[j](data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9YWxlcnQoMSk+) [k](%6Aavascript:alert(1))
[l](jav&#x0A;ascript:alert(1)) [m](  javascript:alert(1) )

<javascript:alert(1)> <data:text/html,x> <vbscript:x>

[ref] and ![refimg]

[ref]: javascript:alert(2)
[refimg]: https://evil.example/ref.png

![r](https://evil.example/x.png) ![p](//evil.example/x.png) ![h](http://evil.example/x.png)
![d](data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9YWxlcnQoMSk+) ![js](javascript:alert(1))
![s](pic.svg) ![t](pic.png "x&quot; onerror=&quot;alert(1)") ![u](pic.png "x\" onerror=\"alert(1)")
![f](file:///etc/hosts) ![w](pic.png?x=1) ![v](pic.avif "a\" onload=\"x")

[t](https://ok.example/ "a\" onmouseover=\"alert(1)") [q](https://ok.example/?a=1&b="x"onclick=y)

```js" onclick="alert(1)
code </code><script>alert(1)</script>
```

``` "><script>alert(1)</script>
x
```

| a <script>alert(1)</script> | b |
|:-|-:|
| <img src=x onerror=alert(1)> | `<b>` |

- [ ] task <span onclick=x>s</span>
- [x] done

www.evil.example/path and https://evil.example/auto and mail@evil.example

::include{src="part.mrk"}
"#;

const PART: &str = "# Part <b onmouseover=x>\n\n<script>alert('part')</script>\n\n\
[p](javascript:alert('part'))\n";

/// The SVG is embedded in an `<img>` (where it cannot run script), never
/// inlined.
const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\">\
<script>alert(2)</script><image href=\"https://evil.example/x.png\"/></svg>";

fn decode_attr(v: &str) -> String {
    let mut s = v
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&colon;", ":")
        .replace("&tab;", "\t")
        .replace("&newline;", "\n");
    // Numeric references.
    while let Some(i) = s.find("&#") {
        let Some(j) = s[i..].find(';') else { break };
        let body = &s[i + 2..i + j];
        let n = if let Some(h) = body.strip_prefix(['x', 'X']) {
            u32::from_str_radix(h, 16).ok()
        } else {
            body.parse().ok()
        };
        let c = n.and_then(char::from_u32).unwrap_or('\u{fffd}');
        s.replace_range(i..i + j + 1, &c.to_string());
    }
    s = s.replace("&amp;", "&");
    // Browsers drop ASCII tab and newline anywhere in a URL and trim
    // leading spaces and controls.
    s.chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect::<String>()
        .trim_start_matches(|c: char| c <= ' ')
        .to_ascii_lowercase()
}

const TAGS: &[&str] = &[
    "html",
    "head",
    "meta",
    "title",
    "style",
    "body",
    "main",
    "footer",
    "div",
    "span",
    "p",
    "a",
    "img",
    "em",
    "strong",
    "del",
    "code",
    "pre",
    "ul",
    "ol",
    "li",
    "blockquote",
    "table",
    "thead",
    "tbody",
    "tr",
    "th",
    "td",
    "hr",
    "br",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "input",
    "figure",
    "figcaption",
    "section",
];

const IMAGE_SRC: &[&str] = &[
    "data:image/png;base64,",
    "data:image/jpeg;base64,",
    "data:image/gif;base64,",
    "data:image/webp;base64,",
    "data:image/avif;base64,",
    "data:image/svg+xml;base64,",
];

/// Every active or network-loading construct in `html`, as a list of
/// problems (empty when the document is inert). `allow_head` permits the
/// export's own `<head>` metas and `<style>`.
fn active_content(html: &str, allow_head: bool) -> Vec<String> {
    let mut problems = Vec::new();
    let lower = html.to_ascii_lowercase();
    // Text is escaped (`<` is `&lt;`), so only tags and the contents of
    // `<style>` can be active. The style sheet must not load or compute.
    let mut rest = lower.as_str();
    while let Some(s) = rest.find("<style>") {
        let body = &rest[s + 7..];
        let end = body.find("</style>").unwrap_or(body.len());
        for bad in ["@import", "url(", "expression(", "behavior", "-moz-binding"] {
            if body[..end].contains(bad) {
                problems.push(format!("style sheet contains {bad}"));
            }
        }
        rest = &body[end..];
    }
    let b = html.as_bytes();
    let mut i = 0;
    while let Some(off) = html[i..].find('<') {
        let start = i + off;
        i = start + 1;
        if html[start..].starts_with("<!--") {
            i = html[start..]
                .find("-->")
                .map_or(html.len(), |e| start + e + 3);
            continue;
        }
        if html[start..].starts_with("<!DOCTYPE") || html[start..].starts_with("</") {
            continue;
        }
        let mut j = start + 1;
        while j < b.len() && b[j].is_ascii_alphanumeric() {
            j += 1;
        }
        let tag = lower[start + 1..j].to_owned();
        if tag.is_empty() {
            continue; // text "<" is escaped as &lt;, so this is not a tag
        }
        if !TAGS.contains(&tag.as_str()) {
            problems.push(format!("tag <{tag}>"));
        }
        if (tag == "meta" || tag == "style") && !allow_head {
            problems.push(format!("<{tag}> in the body"));
        }
        // Attributes.
        loop {
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= b.len() || b[j] == b'>' || b[j] == b'/' {
                break;
            }
            let ns = j;
            while j < b.len() && !b" =>/\t\n".contains(&b[j]) {
                j += 1;
            }
            let name = lower[ns..j].to_owned();
            let mut value = String::new();
            if j < b.len() && b[j] == b'=' {
                j += 1;
                let q = b[j];
                if q == b'"' || q == b'\'' {
                    let end = html[j + 1..].find(q as char).unwrap() + j + 1;
                    value = html[j + 1..end].to_owned();
                    j = end + 1;
                } else {
                    let vs = j;
                    while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                        j += 1;
                    }
                    value = html[vs..j].to_owned();
                    problems.push(format!("unquoted attribute {name}={value}"));
                }
            }
            let v = decode_attr(&value);
            if name.starts_with("on") {
                problems.push(format!("handler {name} on <{tag}>"));
            }
            match name.as_str() {
                "href" => {
                    if ["javascript:", "vbscript:", "data:", "file:"]
                        .iter()
                        .any(|s| v.starts_with(s))
                    {
                        problems.push(format!("href {v}"));
                    }
                }
                "src" => {
                    // An empty src (comrak's safe renderer blanks unsafe
                    // URLs) loads nothing.
                    let inert = v.is_empty() || IMAGE_SRC.iter().any(|p| v.starts_with(p));
                    if tag != "img" || !inert {
                        problems.push(format!("src {v} on <{tag}>"));
                    }
                }
                "style" => {
                    if ![
                        "text-align: left",
                        "text-align: right",
                        "text-align: center",
                    ]
                    .contains(&v.as_str())
                    {
                        problems.push(format!("style {v}"));
                    }
                }
                "http-equiv" => {
                    if !allow_head || v != "content-security-policy" {
                        problems.push(format!("http-equiv {v}"));
                    }
                }
                "action" | "formaction" | "xlink:href" | "poster" | "background" | "data"
                | "ping" | "manifest" | "codebase" | "srcdoc" | "srcset" | "imagesrcset" => {
                    problems.push(format!("{name} on <{tag}>"))
                }
                _ => {}
            }
        }
        i = j.max(start + 1);
    }
    problems
}

#[test]
fn html_export_of_a_hostile_document_is_inert() {
    let dir = TempDir::new("mrk79-html");
    let root = dir.path();
    std::fs::write(root.join("hostile.mrk"), HOSTILE).unwrap();
    std::fs::write(root.join("part.mrk"), PART).unwrap();
    std::fs::write(root.join("pic.svg"), SVG).unwrap();
    std::fs::write(root.join("pic.png"), b"\x89PNG\r\n\x1a\nfake").unwrap();
    std::fs::write(root.join("pic.avif"), b"\0\0\0\x1cftypavif").unwrap();
    let c = Collection::open(Arc::new(RealFs), root).unwrap();
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let e = c
        .export_static(
            &index,
            &grants,
            "hostile.mrk",
            HOSTILE,
            &FrozenResults::new(),
            ExportOptions::default(),
        )
        .unwrap();
    let h = &e.html;

    // The policy is the first thing after the charset, before any content.
    let csp = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
               img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">";
    assert!(
        h.starts_with(&format!(
            "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n{csp}\n"
        )),
        "{h}"
    );
    assert_eq!(
        h.matches("<style>").count(),
        1,
        "only the export's own style"
    );
    let problems = active_content(h, true);
    assert!(problems.is_empty(), "{problems:#?}\n\n{h}");
    // No network reference in any attribute: remote images are visible
    // placeholders, never a src.
    assert!(!h.contains("src=\"http") && !h.contains("src=\"//"), "{h}");
    assert!(e.notes.iter().any(|n| n.code == "remote-image"));
    // The SVG is an <img> data URI, never inline markup.
    assert!(h.contains("src=\"data:image/svg+xml;base64,"), "{h}");
    assert!(!h.to_ascii_lowercase().contains("<svg"), "{h}");
    // SVG and AVIF are embedded, not blanked to `src=""` (MRK-79 fix).
    assert!(h.contains("src=\"data:image/avif;base64,"), "{h}");
    // The included part is sanitized the same way.
    assert!(h.contains("data-mr-origin=\"part.mrk\""), "{h}");
}

#[test]
fn markdown_export_stays_inert_in_an_unsafe_renderer() {
    let dir = TempDir::new("mrk79-md");
    let root = dir.path();
    std::fs::write(root.join("hostile.mrk"), HOSTILE).unwrap();
    std::fs::write(root.join("part.mrk"), PART).unwrap();
    std::fs::write(root.join("pic.svg"), SVG).unwrap();
    std::fs::write(root.join("pic.png"), b"\x89PNG\r\n\x1a\nfake").unwrap();
    std::fs::write(root.join("pic.avif"), b"\0\0\0\x1cftypavif").unwrap();
    let c = Collection::open(Arc::new(RealFs), root).unwrap();
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let e = c
        .export_static(
            &index,
            &grants,
            "hostile.mrk",
            HOSTILE,
            &FrozenResults::new(),
            ExportOptions::default(),
        )
        .unwrap();
    // A careless reader: raw HTML passes through and no URL is filtered.
    let mut o = comrak::Options::default();
    o.extension.table = true;
    o.extension.tasklist = true;
    o.extension.strikethrough = true;
    o.extension.autolink = true;
    o.render.r#unsafe = true;
    let rendered = comrak::markdown_to_html(&e.markdown, &o);
    let problems: Vec<String> = active_content(&rendered, false)
        .into_iter()
        // A plain https link or image in Markdown is the reader's own
        // choice to load; the export keeps remote image links by design
        // (see docs/static-export-validation.md, Known limits).
        .filter(|p| !p.starts_with("src https://") && !p.starts_with("src http://"))
        .filter(|p| !p.starts_with("src //") && !p.starts_with("src pic."))
        .collect();
    assert!(problems.is_empty(), "{problems:#?}\n\n{}", e.markdown);
}

#[test]
fn the_scanner_finds_what_it_looks_for() {
    // The inertness checks above are only as good as this scanner.
    for bad in [
        "<script>x</script>",
        "<p onclick=\"x\">",
        "<a href=\"java&#x09;script:x\">",
        "<a href=\"  JAVASCRIPT:x\">",
        "<a href=\"data:text/html,x\">",
        "<img src=\"https://evil.example/x.png\">",
        "<img src=\"//evil.example/x.png\">",
        "<iframe src=\"data:image/png;base64,\">",
        "<img src=\"data:image/png;base64,\" srcset=\"https://e/x 1x\">",
        "<p style=\"background:url(https://e/x)\">",
        "<style>@import url(https://e/x.css)</style>",
        "<meta http-equiv=\"refresh\" content=\"0;url=https://e/\">",
        "<form action=\"https://e/\">",
        "<svg>",
        "<img src=x>",
    ] {
        assert!(!active_content(bad, true).is_empty(), "missed {bad}");
    }
    assert!(active_content("<p>&lt;script&gt; javascript:x</p>", false).is_empty());
}
