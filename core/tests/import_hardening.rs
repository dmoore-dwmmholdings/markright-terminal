//! MRK-81: the bundle-import hardening that MRK-79 left open.
//!
//! - (a) The staging folder is moved to the destination with an exclusive
//!   rename, so a folder made at the destination during the import is
//!   never replaced.
//! - (b) Names with bidirectional controls or zero-width characters are
//!   refused with a clear reason.
//! - (c) The manifest's `broken` and `excluded_external` strings are
//!   checked.
//! - (d) Import streams; memory is bounded (see `import_memory.rs`).

mod common;

use std::ffi::OsString;
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};

use common::{TempDir, snapshot};
use markright_core::storage::fs::{DirEntry, EntryInfo};
use markright_core::storage::name::{self, HIDDEN_CHAR_PROBLEM};
use markright_core::storage::{
    BundleError, BundleLimits, Fs, MAX_NOTE_BYTES, RealFs, import_bundle, read_bundle,
    rename_noreplace, sha256_hex, verify_bundle,
};

// ------------------------------------------------------------------ helpers

fn seal(h: &mut [u8; 512]) {
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
}

fn push_entry(out: &mut Vec<u8>, path: &str, data: &[u8]) {
    assert!(path.len() <= 100, "test paths fit the name field");
    let mut h = [0u8; 512];
    h[..path.len()].copy_from_slice(path.as_bytes());
    h[100..107].copy_from_slice(b"0000644");
    h[108..115].copy_from_slice(b"0000000");
    h[116..123].copy_from_slice(b"0000000");
    h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
    h[136..147].copy_from_slice(b"00000000000");
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    seal(&mut h);
    out.extend_from_slice(&h);
    out.extend_from_slice(data);
    out.resize(out.len().div_ceil(512) * 512, 0);
}

/// JSON string with every non-ASCII character escaped, so a test can put
/// any character in the manifest.
fn json(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if c.is_ascii() && !c.is_ascii_control() => o.push(c),
            c => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    o.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    o.push('"');
    o
}

/// A bundle of `files`, with `extra` JSON members added to the manifest.
fn bundle_with(files: &[(&str, &[u8])], roots: &[&str], extra: &str) -> Vec<u8> {
    let list: Vec<String> = files
        .iter()
        .map(|(p, d)| {
            format!(
                "{{\"path\": {}, \"role\": \"{}\", \"size\": {}, \"sha256\": \"{}\"}}",
                json(p),
                p.split('/').next().unwrap(),
                d.len(),
                sha256_hex(d)
            )
        })
        .collect();
    let roots: Vec<String> = roots.iter().map(|r| json(r)).collect();
    let manifest = format!(
        "{{\"format\": \"markright-bundle\", \"version\": 1, \"roots\": [{}], \"files\": [{}]{extra}}}",
        roots.join(", "),
        list.join(", ")
    );
    let mut out = Vec::new();
    push_entry(&mut out, "manifest.json", manifest.as_bytes());
    for (p, d) in files {
        push_entry(&mut out, p, d);
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

const DOC: &[u8] = b"# A\n";

fn valid() -> Vec<u8> {
    bundle_with(
        &[("source/a.md", DOC), ("source/b.md", b"# B\n")],
        &["a.md"],
        "",
    )
}

fn names_in(dir: &Path) -> Vec<OsString> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    v.sort();
    v
}

/// Import into a fresh folder; it must be refused and leave it empty.
fn refused(bytes: &[u8]) -> BundleError {
    let parent = TempDir::new("mrk81");
    let err = import_bundle(
        &RealFs,
        &mut Cursor::new(bytes),
        &parent.path().join("dest"),
        BundleLimits::default(),
    )
    .expect_err("must be refused");
    assert!(
        names_in(parent.path()).is_empty(),
        "a refused import wrote something: {err:?}"
    );
    err
}

// ------------------------------------------------- (a) exclusive rename

#[test]
fn rename_noreplace_never_replaces_anything() {
    let dir = TempDir::new("mrk81-excl");
    let from = dir.path().join("from");
    std::fs::create_dir(&from).unwrap();
    std::fs::write(from.join("f"), b"new").unwrap();

    // An empty folder, a non-empty folder, a file and a dangling link at
    // the destination are all kept, and `from` stays where it was.
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let full = dir.path().join("full");
    std::fs::create_dir(&full).unwrap();
    std::fs::write(full.join("keep"), b"mine").unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"mine").unwrap();
    let mut targets = vec![empty.clone(), full.clone(), file.clone()];
    #[cfg(unix)]
    {
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).unwrap();
        targets.push(link);
    }
    for to in &targets {
        let e = RealFs.rename_noreplace(&from, to).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{to:?}: {e}");
        let e = rename_noreplace(&from, to).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{to:?}: {e}");
    }
    assert!(empty.is_dir() && names_in(&empty).is_empty());
    assert_eq!(std::fs::read(full.join("keep")).unwrap(), b"mine");
    assert_eq!(std::fs::read(&file).unwrap(), b"mine");
    assert!(!dir.path().join("nowhere").exists());
    assert_eq!(std::fs::read(from.join("f")).unwrap(), b"new");

    // A free destination works, for folders and files.
    let to = dir.path().join("moved");
    RealFs.rename_noreplace(&from, &to).unwrap();
    assert!(!from.exists());
    assert_eq!(std::fs::read(to.join("f")).unwrap(), b"new");
    RealFs
        .rename_noreplace(&file, &dir.path().join("file2"))
        .unwrap();
    assert!(!file.exists());
}

/// A file system that creates a folder at the destination just before
/// the final rename: the window a check-then-rename leaves open.
#[derive(Debug)]
struct Racer {
    dest: std::path::PathBuf,
    raced: AtomicBool,
}

impl Fs for Racer {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        RealFs.read(path, limit)
    }
    fn write_new(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        RealFs.write_new(path, data)
    }
    fn write_new_from(&self, path: &Path, src: &mut dyn Read) -> io::Result<u64> {
        RealFs.write_new_from(path, src)
    }
    fn copy_new(&self, from: &Path, to: &Path, limit: u64) -> io::Result<u64> {
        RealFs.copy_new(from, to, limit)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        RealFs.rename(from, to)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        if to == self.dest && !self.raced.swap(true, Ordering::SeqCst) {
            std::fs::create_dir(to).unwrap();
        }
        RealFs.rename_noreplace(from, to)
    }
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        RealFs.hard_link(from, to)
    }
    fn remove_file(&self, path: &Path) -> io::Result<()> {
        RealFs.remove_file(path)
    }
    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        RealFs.remove_dir(path)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        RealFs.create_dir(path)
    }
    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        RealFs.sync_dir(path)
    }
    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        RealFs.read_dir(path)
    }
    fn entry(&self, path: &Path) -> io::Result<EntryInfo> {
        RealFs.entry(path)
    }
    fn copy_permissions(&self, from: &Path, to: &Path) -> io::Result<()> {
        RealFs.copy_permissions(from, to)
    }
}

#[test]
fn a_folder_made_at_the_destination_during_import_is_never_replaced() {
    let parent = TempDir::new("mrk81-race");
    let dest = parent.path().join("dest");
    let fs = Racer {
        dest: dest.clone(),
        raced: AtomicBool::new(false),
    };
    let err = import_bundle(
        &fs,
        &mut Cursor::new(valid()),
        &dest,
        BundleLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(err, BundleError::DestinationExists(_)), "{err:?}");
    // The racer's empty folder is still there and still empty, and the
    // staging folder is gone.
    assert_eq!(names_in(parent.path()), vec![OsString::from("dest")]);
    assert!(names_in(&dest).is_empty());

    // The same through the in-memory path.
    std::fs::remove_dir(&dest).unwrap();
    let fs = Racer {
        dest: dest.clone(),
        raced: AtomicBool::new(false),
    };
    let b = read_bundle(&mut Cursor::new(valid()), BundleLimits::default()).unwrap();
    let err = b.materialize(&fs, &dest).unwrap_err();
    assert!(matches!(err, BundleError::DestinationExists(_)), "{err:?}");
    assert_eq!(names_in(parent.path()), vec![OsString::from("dest")]);
    assert!(names_in(&dest).is_empty());
}

#[test]
fn a_real_concurrent_racer_never_loses_its_folder() {
    // Another thread creates `dest` and puts a file in it while the import
    // runs. Whichever wins, the result is one complete folder: the
    // import's (and the racer's create failed), or the racer's with its
    // file (and the import was refused). Never a mix, never a replaced
    // folder.
    let bytes = Arc::new(valid());
    for round in 0..200 {
        let parent = TempDir::new("mrk81-thread");
        let dest = parent.path().join("dest");
        let barrier = Arc::new(Barrier::new(2));
        let racer = {
            let (dest, barrier) = (dest.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                // Spin briefly so the two threads overlap at varying points.
                for _ in 0..(round % 50) * 20 {
                    std::hint::spin_loop();
                }
                match std::fs::create_dir(&dest) {
                    Ok(()) => {
                        std::fs::write(dest.join("racer.txt"), b"racer").unwrap();
                        true
                    }
                    Err(_) => false,
                }
            })
        };
        barrier.wait();
        let imported = import_bundle(
            &RealFs,
            &mut Cursor::new(bytes.as_slice()),
            &dest,
            BundleLimits::default(),
        );
        let racer_won = racer.join().unwrap();
        assert_eq!(names_in(parent.path()), vec![OsString::from("dest")]);
        match imported {
            Ok(_) => {
                assert!(!racer_won, "round {round}: both won");
                assert_eq!(
                    snapshot(&dest),
                    vec![
                        ("a.md".into(), DOC.to_vec()),
                        ("b.md".into(), b"# B\n".to_vec())
                    ]
                );
            }
            Err(BundleError::DestinationExists(_)) => {
                assert!(racer_won, "round {round}: refused with no racer");
                assert_eq!(
                    snapshot(&dest),
                    vec![("racer.txt".into(), b"racer".to_vec())]
                );
            }
            Err(e) => panic!("round {round}: {e:?}"),
        }
    }
}

// ------------------------------------------------- (b) name characters

const HIDDEN: [char; 16] = [
    '\u{200B}', // zero width space
    '\u{200E}', // LRM
    '\u{200F}', // RLM
    '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', // embeddings, overrides
    '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', // isolates
    '\u{2060}', // word joiner
    '\u{FEFF}', // BOM
    '\u{061C}', // Arabic letter mark
    '\u{00AD}', // soft hyphen
];

#[test]
fn bidi_and_zero_width_characters_are_refused_in_names() {
    for c in HIDDEN {
        for name in [
            format!("{c}a.md"),
            format!("a{c}b.md"),
            format!("a.md{c}"),
            format!("\u{05D0}{c}\u{05D1}.md"),
        ] {
            assert_eq!(
                name::name_problem(&name),
                Some(HIDDEN_CHAR_PROBLEM),
                "{name:?}"
            );
        }
    }
    // The classic spoof: "evil\u{202E}dm.exe" shows as "evilexe.md".
    assert_eq!(
        name::name_problem("evil\u{202E}dm.exe"),
        Some(HIDDEN_CHAR_PROBLEM)
    );
    // Joiners between ASCII letters, at an end, or doubled are refused.
    for bad in [
        "pay\u{200C}pal.md",
        "a\u{200D}b.md",
        "\u{200D}\u{0627}.md",
        "\u{0627}\u{200C}",
        "\u{0627}\u{200C}\u{200C}\u{0628}.md",
        "a\u{E0041}.md",
        "\u{E0001}.md",
    ] {
        assert_eq!(
            name::name_problem(bad),
            Some(HIDDEN_CHAR_PROBLEM),
            "{bad:?}"
        );
    }
    // Real text that needs them stays allowed: emoji ZWJ sequences, Persian
    // ZWNJ, emoji variation selectors and subdivision flags.
    for ok in [
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} family.md",
        "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}.md",
        "\u{2764}\u{FE0F} notes.md",
        "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F} trip.md",
        "Caf\u{e9}.md",
        "\u{05E9}\u{05DC}\u{05D5}\u{05DD}.md",
    ] {
        assert_eq!(name::name_problem(ok), None, "{ok:?}");
    }
    assert!(HIDDEN_CHAR_PROBLEM.contains("invisible or text-direction"));
}

#[test]
fn a_bundle_path_with_a_hidden_character_is_refused_clearly() {
    for c in HIDDEN {
        let path = format!("source/a{c}b.md");
        let err = refused(&bundle_with(&[(path.as_str(), DOC)], &[], ""));
        match &err {
            BundleError::InvalidPath { path: p, reason } => {
                assert_eq!(p, &path);
                assert_eq!(reason, HIDDEN_CHAR_PROBLEM);
            }
            other => panic!("{c:?}: {other:?}"),
        }
        assert!(err.to_string().contains("invisible or text-direction"));
        // A folder name too.
        let path = format!("source/d{c}/a.md");
        assert!(matches!(
            refused(&bundle_with(&[(path.as_str(), DOC)], &[], "")),
            BundleError::InvalidPath { .. }
        ));
    }
}

// --------------------------------------------------- (c) manifest strings

#[test]
fn valid_manifest_strings_are_accepted() {
    let extra = format!(
        ", \"excluded_external\": [{}, {}], \"broken\": [[\"a.md\", {}], [\"b.md\", {}]]",
        json("../outside/logo.png"),
        json("/Users/someone/\u{0645}\u{06CC}\u{200C}\u{062E}.png"),
        json("parts/nope.mrk#Intro"),
        json("missing file.md")
    );
    let b = bundle_with(
        &[("source/a.md", DOC), ("source/b.md", b"# B\n")],
        &["a.md"],
        &extra,
    );
    let m = verify_bundle(&mut Cursor::new(&b), BundleLimits::default()).unwrap();
    assert_eq!(m.excluded_external.len(), 2);
    assert_eq!(m.broken.len(), 2);
    let parent = TempDir::new("mrk81-notes-ok");
    import_bundle(
        &RealFs,
        &mut Cursor::new(&b),
        &parent.path().join("dest"),
        BundleLimits::default(),
    )
    .unwrap();
}

#[test]
fn hostile_manifest_strings_are_refused() {
    let long = "x".repeat(MAX_NOTE_BYTES + 1);
    let mut bad: Vec<String> = vec![
        String::new(),
        long,
        "a\nb".into(),
        "a\rb".into(),
        "a\u{0}b".into(),
        "a\u{1B}[31mred".into(),
        "a\u{85}b".into(),
        "a\u{7F}b".into(),
    ];
    bad.extend(HIDDEN.iter().map(|c| format!("logo{c}.png")));
    bad.push("evil\u{202E}gnp.exe".into());
    for s in &bad {
        let s = json(s);
        let cases = [
            format!(", \"excluded_external\": [{s}]"),
            format!(", \"broken\": [[\"a.md\", {s}]]"),
            format!(", \"broken\": [[{s}, \"x.md\"]]"),
        ];
        for extra in cases {
            let b = bundle_with(&[("source/a.md", DOC)], &["a.md"], &extra);
            let err = refused(&b);
            assert!(matches!(err, BundleError::Manifest(_)), "{extra}: {err:?}");
            assert!(
                read_bundle(&mut Cursor::new(&b), BundleLimits::default()).is_err(),
                "{extra}"
            );
        }
    }
    // A broken source that is not a document in source/.
    for source in ["c.md", "img/a.png", "../a.md", "a"] {
        let extra = format!(", \"broken\": [[{}, \"x.md\"]]", json(source));
        let err = refused(&bundle_with(&[("source/a.md", DOC)], &["a.md"], &extra));
        assert!(matches!(err, BundleError::Manifest(_)), "{source}: {err:?}");
    }
    // Wrong shapes.
    for extra in [
        ", \"excluded_external\": [1]",
        ", \"excluded_external\": \"x\"",
        ", \"broken\": [[\"a.md\"]]",
        ", \"broken\": [\"a.md\"]",
        ", \"broken\": \"x\"",
    ] {
        let err = refused(&bundle_with(&[("source/a.md", DOC)], &["a.md"], extra));
        assert!(matches!(err, BundleError::Manifest(_)), "{extra}: {err:?}");
    }
    // More strings than the entry limit.
    let small = BundleLimits {
        max_entries: 3,
        ..BundleLimits::default()
    };
    let many: Vec<String> = (0..4).map(|i| json(&format!("x{i}.png"))).collect();
    for extra in [
        format!(", \"excluded_external\": [{}]", many.join(", ")),
        format!(
            ", \"broken\": [{}]",
            many.iter()
                .map(|t| format!("[\"a.md\", {t}]"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ] {
        let b = bundle_with(&[("source/a.md", DOC)], &["a.md"], &extra);
        let err = read_bundle(&mut Cursor::new(&b), small).unwrap_err();
        assert!(matches!(err, BundleError::TooLarge(_)), "{err:?}");
    }
}
