//! MRK-17 / Disegno MRK-R5: portable static export and bundles.
//!
//! AC1: Markdown and HTML exports read offline. Includes are flattened, raw
//! HTML and unsafe links are inert, images are embedded (never fetched),
//! and computed output is frozen and labeled current, stale or missing.
//! AC2: bundle import checks paths, entry types, the manifest, sizes and
//! SHA-256 before it writes anything; hostile archives leave nothing.
//! AC3: the bundle keeps the original source bytes, export never changes
//! the collection, and external files stay out unless asked for.

mod common;

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use common::{TempDir, snapshot, user_files};
use markright_core::storage::{
    BundleError, BundleLimits, BundleOptions, BundleRole, Collection, ComputedContent,
    ComputedState, ExportOptions, ExternalGrants, FrozenResult, FrozenResults, RealFs,
    import_bundle, read_bundle, script_fingerprints, sha256_hex,
};
use markright_core::{Document, DocumentKind};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR fake image bytes";

fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
}

const CHAPTER: &str = "<!-- markright: 0.1 -->\n# Chapter\n\n![Figure](img/fig.png)\n\n\
![Remote](https://example.com/remote.png)\n\n\
<script>alert('block')</script>\n\n\
Inline <img src=x onerror=alert(1)> and [bad](javascript:alert(1)).\n\n\
```markright-data id=\"rates\"\n{\"a\": 1}\n```\n\n\
```markright-js id=\"sum\" inputs=\"rates\"\nreturn 1 + 1;\n```\n\n\
```markright-js id=\"old\"\nreturn 'changed';\n```\n\n\
```markright-js id=\"never\"\nreturn 3;\n```\n";

const BOOK: &str = "<!-- markright: 0.1 -->\n# Book\n\n::include{src=\"parts/ch1.mrk\"}\n\n\
::include{src=\"parts/nope.mrk\"}\n\nThe end.\n";

fn sample(dir: &Path) {
    write(dir, "book.mrk", BOOK.as_bytes());
    write(dir, "parts/ch1.mrk", CHAPTER.as_bytes());
    write(dir, "parts/img/fig.png", PNG);
    write(dir, "unrelated.md", b"# Not referenced\n");
}

/// Frozen results: `sum` current, `old` stale (frozen from other source),
/// `never` missing.
fn frozen() -> FrozenResults {
    let doc = Document::parse(CHAPTER, DocumentKind::Markright).unwrap();
    let fps = script_fingerprints(&doc);
    let sum = fps.iter().find(|f| f.id == "sum").unwrap();
    let mut f = FrozenResults::new();
    f.insert(
        "parts/ch1.mrk",
        "sum",
        FrozenResult {
            source_hash: sum.source_hash.clone(),
            inputs: sum.inputs.clone(),
            runtime: "test-runtime 1".into(),
            computed_at: "2026-11-30T10:00:00Z".into(),
            content: ComputedContent::Text("2 <b>not bold</b>".into()),
        },
    );
    f.insert(
        "parts/ch1.mrk",
        "old",
        FrozenResult {
            source_hash: sha256_hex(b"an older script"),
            inputs: vec![],
            runtime: "test-runtime 1".into(),
            computed_at: "2026-11-01T10:00:00Z".into(),
            content: ComputedContent::Table {
                columns: vec!["k".into(), "v|x".into()],
                rows: vec![vec!["<i>".into(), "*2*".into()]],
            },
        },
    );
    f
}

fn open(dir: &Path) -> Collection {
    Collection::open(Arc::new(RealFs), dir).unwrap()
}

#[test]
fn ac1_html_export_is_self_contained_and_inert() {
    let dir = TempDir::new("exp-html");
    sample(dir.path());
    let c = open(dir.path());
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let e = c
        .export_static(
            &index,
            &grants,
            "book.mrk",
            BOOK,
            &frozen(),
            ExportOptions::default(),
        )
        .unwrap();
    let h = &e.html;
    assert!(h.starts_with("<!DOCTYPE html>"), "{h}");
    assert!(h.contains("Content-Security-Policy\" content=\"default-src 'none'; img-src data:"));
    // No script, no handler, no unsafe URL, no network load.
    assert!(!h.to_ascii_lowercase().contains("<script"), "{h}");
    assert!(!h.contains("<img src=x"), "{h}");
    assert!(!h.contains("javascript:"), "{h}");
    assert!(!h.contains("src=\"http"), "{h}");
    assert!(!h.contains("example.com/remote.png\""), "{h}");
    // Includes resolved, image embedded, remote image visible as missing.
    assert!(h.contains("data-mr-origin=\"parts/ch1.mrk\""), "{h}");
    assert!(
        h.contains("<h1 id=\"parts-ch1-mrk--chapter\">Chapter</h1>"),
        "{h}"
    );
    assert!(
        !h.contains("markright: 0.1 --"),
        "header comments are dropped: {h}"
    );
    assert!(
        h.contains("<pre><code class=\"language-markright-js\" data-meta=\"id=&quot;old&quot;\">"),
        "{h}"
    );
    assert!(h.contains("src=\"data:image/png;base64,"), "{h}");
    assert!(
        h.contains("mr-missing-asset\" data-mr-code=\"remote-image\""),
        "{h}"
    );
    assert!(
        h.contains("mr-include-error"),
        "missing include stays visible: {h}"
    );
    assert_eq!(e.embedded, vec!["parts/img/fig.png".to_owned()]);
    assert!(e.notes.iter().any(|n| n.code == "remote-image"));
    // Computed output: frozen, labeled, escaped.
    let states: Vec<_> = e
        .computed
        .iter()
        .map(|o| (o.script.as_str(), o.state))
        .collect();
    assert_eq!(
        states,
        vec![
            ("sum", ComputedState::Current),
            ("old", ComputedState::Stale),
            ("never", ComputedState::Missing)
        ]
    );
    assert!(
        h.contains("data-mr-state=\"current\" data-mr-script=\"sum\""),
        "{h}"
    );
    assert!(h.contains("2 &lt;b&gt;not bold&lt;/b&gt;"), "{h}");
    assert!(h.contains("data-mr-state=\"stale\""), "{h}");
    assert!(h.contains("<td>&lt;i&gt;</td>"), "{h}");
    assert!(h.contains("data-mr-state=\"missing\""), "{h}");
    assert!(h.contains("Scripts do not run in this export"), "{h}");
    // Script source stays visible as code.
    assert!(h.contains("return 1 + 1;"), "{h}");
}

#[test]
fn ac1_markdown_export_is_flat_and_inert() {
    let dir = TempDir::new("exp-md");
    sample(dir.path());
    let c = open(dir.path());
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let e = c
        .export_static(
            &index,
            &grants,
            "book.mrk",
            BOOK,
            &frozen(),
            ExportOptions::default(),
        )
        .unwrap();
    let m = &e.markdown;
    assert!(!m.contains("::include"), "{m}");
    assert!(
        m.contains("<!-- markright-include origin=\"parts/ch1.mrk\""),
        "{m}"
    );
    assert!(m.contains("<!-- /markright-include -->"), "{m}");
    assert!(m.contains("# Chapter"), "{m}");
    // Image paths are rebased to the root's folder.
    assert!(m.contains("(parts/img/fig.png)"), "{m}");
    assert!(m.contains("**Not included**"), "{m}");
    // Raw HTML is code or text, never live HTML.
    assert!(
        m.contains("```html\n<script>alert('block')</script>\n```"),
        "{m}"
    );
    assert!(m.contains("\\<img"), "{m}");
    assert!(!m.contains("](javascript"), "{m}");
    assert!(e.notes.iter().any(|n| n.code == "unsafe-url-removed"));
    // Frozen output with labels.
    assert!(m.contains("Computed output (frozen)"), "{m}");
    assert!(m.contains("> ```text\n> 2 <b>not bold</b>\n> ```"), "{m}");
    assert!(m.contains("Computed output (stale)"), "{m}");
    assert!(m.contains("| \\<i\\> | \\*2\\* |"), "{m}");
    assert!(m.contains("Computed output (missing)"), "{m}");
    // Every line outside fences parses back to no raw HTML but comments.
    let reparsed = comrak_free_check(m);
    assert!(reparsed, "{m}");
}

/// Outside fenced code, every `<` is escaped or starts a markright comment.
fn comrak_free_check(md: &str) -> bool {
    let mut fence: Option<String> = None;
    for line in md.lines() {
        let t = line.trim_start_matches("> ").trim_start();
        if let Some(f) = &fence {
            if t.starts_with(f.as_str()) && t.trim_end_matches('`').is_empty() {
                fence = None;
            }
            continue;
        }
        if t.starts_with("```") {
            fence = Some(t.chars().take_while(|c| *c == '`').collect());
            continue;
        }
        let mut prev = ' ';
        for (i, ch) in t.char_indices() {
            if ch == '<' && prev != '\\' && !t[i..].starts_with("<!-- ") {
                return false;
            }
            prev = ch;
        }
    }
    true
}

#[test]
fn ac1_export_is_stable_and_tracks_changes() {
    let dir = TempDir::new("exp-stable");
    sample(dir.path());
    let c = open(dir.path());
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let f = frozen();
    let a = c
        .export_static(
            &index,
            &grants,
            "book.mrk",
            BOOK,
            &f,
            ExportOptions::default(),
        )
        .unwrap();
    let b = c
        .export_static(
            &index,
            &grants,
            "book.mrk",
            BOOK,
            &f,
            ExportOptions::default(),
        )
        .unwrap();
    assert_eq!(a.html, b.html);
    assert_eq!(a.markdown, b.markdown);
    assert!(a.is_current(&index, BOOK));
    // Changing an input makes the current result stale.
    write(
        dir.path(),
        "parts/ch1.mrk",
        CHAPTER.replace("{\"a\": 1}", "{\"a\": 2}").as_bytes(),
    );
    let index = c.reference_index(&grants).unwrap();
    assert!(!a.is_current(&index, BOOK));
    let e = c
        .export_static(
            &index,
            &grants,
            "book.mrk",
            BOOK,
            &f,
            ExportOptions::default(),
        )
        .unwrap();
    assert_eq!(e.computed[0].state, ComputedState::Stale);
}

#[test]
fn ac3_bundle_round_trip_keeps_source_bytes() {
    let dir = TempDir::new("bundle-src");
    sample(dir.path());
    let before = snapshot(dir.path());
    let c = open(dir.path());
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let mut out = Vec::new();
    let manifest = c
        .export_bundle(
            &index,
            &grants,
            &["book.mrk"],
            &frozen(),
            ExportOptions::default(),
            BundleLimits::default(),
            &mut out,
        )
        .unwrap();
    // Export does not change the collection.
    assert_eq!(snapshot(dir.path()), before);
    let paths: Vec<_> = manifest.files.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "source/book.mrk",
            "source/parts/ch1.mrk",
            "source/parts/img/fig.png",
            "export/book.md",
            "export/book.html"
        ]
    );
    assert!(manifest.broken.iter().any(|(_, t)| t == "parts/nope.mrk"));

    let bundle = read_bundle(&mut Cursor::new(&out), BundleLimits::default()).unwrap();
    assert_eq!(bundle.manifest, manifest);
    for e in &manifest.files {
        let data = bundle.file(&e.path).unwrap();
        assert_eq!(data.len() as u64, e.size);
        assert_eq!(sha256_hex(data), e.sha256);
    }
    let dest_parent = TempDir::new("bundle-dest");
    let dest = dest_parent.path().join("imported");
    import_bundle(
        &RealFs,
        &mut Cursor::new(&out),
        &dest,
        BundleLimits::default(),
    )
    .unwrap();
    // The imported collection is the original files, as plain files.
    let original: Vec<_> = user_files(dir.path())
        .into_iter()
        .filter(|(p, _)| p != "unrelated.md")
        .collect();
    assert_eq!(user_files(&dest), original);
    assert!(dest.join(".markright/export/book.html").is_file());
    assert!(dest.join(".markright/export/book.md").is_file());
    // No staging folder is left next to it.
    let left: Vec<_> = std::fs::read_dir(dest_parent.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(left, vec![std::ffi::OsString::from("imported")]);
    // The imported copy opens as a collection and composes the same.
    let c2 = open(&dest);
    let index2 = c2.reference_index(&grants).unwrap();
    let e2 = c2
        .export_static(
            &index2,
            &grants,
            "book.mrk",
            BOOK,
            &frozen(),
            ExportOptions::default(),
        )
        .unwrap();
    assert_eq!(e2.html.as_bytes(), bundle.file("export/book.html").unwrap());
    // Import into an existing folder is refused.
    let again = import_bundle(
        &RealFs,
        &mut Cursor::new(&out),
        &dest,
        BundleLimits::default(),
    );
    assert!(matches!(again, Err(BundleError::DestinationExists(_))));
}

#[test]
fn ac3_external_files_stay_out_unless_asked_for() {
    let dir = TempDir::new("bundle-ext");
    let outside = TempDir::new("bundle-ext-outside");
    let ext = outside.path().join("logo.png");
    std::fs::write(&ext, PNG).unwrap();
    let doc = format!(
        "<!-- markright: 0.1 -->\n# Doc\n\n![Logo]({})\n",
        ext.to_string_lossy()
    );
    write(dir.path(), "doc.mrk", doc.as_bytes());
    let c = open(dir.path());
    let mut grants = ExternalGrants::new();
    grants.grant_user_selected(ext.clone()).unwrap();
    let index = c.reference_index(&grants).unwrap();

    let mut out = Vec::new();
    let m = c
        .export_bundle(
            &index,
            &grants,
            &["doc.mrk"],
            &FrozenResults::new(),
            ExportOptions::default(),
            BundleLimits::default(),
            &mut out,
        )
        .unwrap();
    assert!(m.files.iter().all(|e| e.role != BundleRole::External));
    assert_eq!(m.excluded_external.len(), 1);
    let html = String::from_utf8(
        read_bundle(&mut Cursor::new(&out), BundleLimits::default())
            .unwrap()
            .file("export/doc.html")
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("data-mr-code=\"external-image\""), "{html}");
    assert!(!html.contains("data:image/png"), "{html}");
    let outside_name = outside.path().to_string_lossy().into_owned();
    assert!(!html.contains(&format!("src=\"{outside_name}")), "{html}");

    let options = ExportOptions {
        bundle: BundleOptions {
            include_external: true,
        },
        ..ExportOptions::default()
    };
    let mut out = Vec::new();
    let m = c
        .export_bundle(
            &index,
            &grants,
            &["doc.mrk"],
            &FrozenResults::new(),
            options,
            BundleLimits::default(),
            &mut out,
        )
        .unwrap();
    let ext_entries: Vec<_> = m
        .files
        .iter()
        .filter(|e| e.role == BundleRole::External)
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(ext_entries, vec!["external/1-logo.png"]);
    let b = read_bundle(&mut Cursor::new(&out), BundleLimits::default()).unwrap();
    let html = std::str::from_utf8(b.file("export/doc.html").unwrap()).unwrap();
    assert!(html.contains("src=\"data:image/png;base64,"), "{html}");
}

// ------------------------------------------------------------ hostile tars

fn header(path: &str, size: usize, kind: u8, link: &str) -> [u8; 512] {
    let mut h = [0u8; 512];
    let (prefix, name) = if path.len() > 100 {
        let i = path[..path.len().min(156)].rfind('/').unwrap();
        (&path[..i], &path[i + 1..])
    } else {
        ("", path)
    };
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..107].copy_from_slice(b"0000644");
    h[108..115].copy_from_slice(b"0000000");
    h[116..123].copy_from_slice(b"0000000");
    h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    h[136..147].copy_from_slice(b"00000000000");
    h[156] = kind;
    h[157..157 + link.len()].copy_from_slice(link.as_bytes());
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    h
}

fn entry(out: &mut Vec<u8>, path: &str, data: &[u8], kind: u8, link: &str) {
    out.extend_from_slice(&header(path, data.len(), kind, link));
    out.extend_from_slice(data);
    out.resize(out.len().div_ceil(512) * 512, 0);
}

fn manifest(files: &[(&str, &[u8])], roots: &[&str]) -> String {
    let list: Vec<String> = files
        .iter()
        .map(|(p, d)| {
            let role = match p.split('/').next().unwrap() {
                r @ ("source" | "export" | "external") => r,
                _ => "source",
            };
            format!(
                "{{\"path\": \"{}\", \"role\": \"{role}\", \"size\": {}, \"sha256\": \"{}\"}}",
                p.replace('\\', "\\\\"),
                d.len(),
                sha256_hex(d)
            )
        })
        .collect();
    let roots: Vec<String> = roots.iter().map(|r| format!("\"{r}\"")).collect();
    format!(
        "{{\"format\": \"markright-bundle\", \"version\": 1, \"roots\": [{}], \"files\": [{}]}}",
        roots.join(", "),
        list.join(", ")
    )
}

/// A bundle with a valid manifest for `listed`, and the archive entries
/// `stored` (path, data, type flag).
fn hostile(listed: &[(&str, &[u8])], stored: &[(&str, &[u8], u8)]) -> Vec<u8> {
    let mut out = Vec::new();
    entry(
        &mut out,
        "manifest.json",
        manifest(listed, &[]).as_bytes(),
        b'0',
        "",
    );
    for (p, d, k) in stored {
        entry(&mut out, p, d, *k, "");
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

fn refused(bytes: &[u8]) -> BundleError {
    let parent = TempDir::new("hostile");
    let dest = parent.path().join("dest");
    let err = import_bundle(
        &RealFs,
        &mut Cursor::new(bytes),
        &dest,
        BundleLimits::default(),
    )
    .expect_err("hostile bundle must be refused");
    // Nothing was written: no destination, no staging folder.
    assert!(snapshot(parent.path()).is_empty());
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    err
}

#[test]
fn ac2_traversal_and_bad_paths_are_refused_before_writing() {
    let d: &[u8] = b"x";
    for path in [
        "source/../escape.md",
        "../escape.md",
        "/etc/passwd",
        "source//a.md",
        "source/./a.md",
        "source/.hidden/a.md",
        "source/a\\..\\b.md",
        "source/CON.md",
        "elsewhere/a.md",
        "external/sub/a.png",
    ] {
        let err = refused(&hostile(&[(path, d)], &[(path, d, b'0')]));
        assert!(
            matches!(err, BundleError::InvalidPath { .. }),
            "{path}: {err:?}"
        );
    }
    // Stored but not listed, even if the path is bad: refused on the path.
    let err = refused(&hostile(&[], &[("source/../x.md", d, b'0')]));
    assert!(matches!(err, BundleError::InvalidPath { .. }), "{err:?}");
}

#[test]
fn ac2_links_and_special_entries_are_refused() {
    let d: &[u8] = b"";
    for kind in *b"123456xgL" {
        let mut out = Vec::new();
        entry(
            &mut out,
            "manifest.json",
            manifest(&[], &[]).as_bytes(),
            b'0',
            "",
        );
        entry(&mut out, "source/link.md", d, kind, "../../etc/passwd");
        out.extend_from_slice(&[0u8; 1024]);
        let err = refused(&out);
        assert!(
            matches!(err, BundleError::UnsupportedEntry { .. }),
            "type {}: {err:?}",
            kind as char
        );
    }
}

#[test]
fn ac2_collisions_listing_sizes_and_hashes_are_checked() {
    let a: &[u8] = b"alpha";
    let b: &[u8] = b"beta";
    // Case-fold and Unicode duplicates, and a file that is also a folder.
    let err = refused(&hostile(
        &[("source/Notes.md", a), ("source/notes.md", b)],
        &[("source/Notes.md", a, b'0'), ("source/notes.md", b, b'0')],
    ));
    assert!(matches!(err, BundleError::DuplicatePath(_)), "{err:?}");
    let err = refused(&hostile(
        &[("source/caf\u{e9}.md", a), ("source/cafe\u{301}.md", b)],
        &[
            ("source/caf\u{e9}.md", a, b'0'),
            ("source/cafe\u{301}.md", b, b'0'),
        ],
    ));
    assert!(
        matches!(
            err,
            BundleError::DuplicatePath(_) | BundleError::InvalidPath { .. }
        ),
        "{err:?}"
    );
    let err = refused(&hostile(
        &[("source/a", a), ("source/a/b.md", b)],
        &[("source/a", a, b'0'), ("source/a/b.md", b, b'0')],
    ));
    assert!(matches!(err, BundleError::DuplicatePath(_)), "{err:?}");
    // The same entry twice.
    let err = refused(&hostile(
        &[("source/a.md", a)],
        &[("source/a.md", a, b'0'), ("source/a.md", a, b'0')],
    ));
    assert!(matches!(err, BundleError::DuplicatePath(_)), "{err:?}");
    // Unlisted and missing entries.
    let err = refused(&hostile(&[], &[("source/a.md", a, b'0')]));
    assert!(matches!(err, BundleError::Unlisted(_)), "{err:?}");
    let err = refused(&hostile(&[("source/a.md", a)], &[]));
    assert!(matches!(err, BundleError::Missing(_)), "{err:?}");
    // Size and hash.
    let err = refused(&hostile(
        &[("source/a.md", a)],
        &[("source/a.md", b"alphabet", b'0')],
    ));
    assert!(matches!(err, BundleError::SizeMismatch { .. }), "{err:?}");
    let err = refused(&hostile(
        &[("source/a.md", a)],
        &[("source/a.md", b"ALPHA", b'0')],
    ));
    assert!(matches!(err, BundleError::HashMismatch(_)), "{err:?}");
}

#[test]
fn ac2_damaged_and_oversized_archives_are_refused() {
    let a: &[u8] = b"alpha";
    // A flipped byte in the data fails the hash; in a header, the checksum.
    let mut good = hostile(&[("source/a.md", a)], &[("source/a.md", a, b'0')]);
    let mut bad = good.clone();
    let data_at = bad.len() - 1024 - 512;
    bad[data_at] ^= 1;
    assert!(matches!(refused(&bad), BundleError::HashMismatch(_)));
    good[10] ^= 1;
    assert!(matches!(refused(&good), BundleError::Corrupt(_)));
    // Truncated archive.
    let full = hostile(&[("source/a.md", a)], &[("source/a.md", a, b'0')]);
    assert!(matches!(refused(&full[..700]), BundleError::Corrupt(_)));
    // Over the per-file limit: refused before the data is read.
    let limits = BundleLimits {
        max_file_bytes: 4,
        ..BundleLimits::default()
    };
    let err = read_bundle(&mut Cursor::new(&full), limits).unwrap_err();
    assert!(matches!(err, BundleError::TooLarge(_)), "{err:?}");
    // A size field far bigger than the archive: refused from the header,
    // before any data is read (the manifest is read first, so it is valid).
    let mut out = Vec::new();
    let m = manifest(&[("source/a.md", a)], &[]);
    entry(&mut out, "manifest.json", m.as_bytes(), b'0', "");
    out.extend_from_slice(&header("source/big.md", 8_000_000_000, b'0', ""));
    let err = read_bundle(&mut Cursor::new(&out), BundleLimits::default()).unwrap_err();
    assert!(matches!(err, BundleError::TooLarge(_)), "{err:?}");
    // Not a manifest first / not a Markright manifest.
    let mut out = Vec::new();
    entry(&mut out, "source/a.md", a, b'0', "");
    out.extend_from_slice(&[0u8; 1024]);
    assert!(matches!(refused(&out), BundleError::Manifest(_)));
    let mut out = Vec::new();
    entry(
        &mut out,
        "manifest.json",
        b"{\"format\": \"zip\"}",
        b'0',
        "",
    );
    out.extend_from_slice(&[0u8; 1024]);
    assert!(matches!(refused(&out), BundleError::Manifest(_)));
}

#[test]
fn ac2_roots_must_be_bundled_documents() {
    let a: &[u8] = b"# A\n";
    let mut out = Vec::new();
    entry(
        &mut out,
        "manifest.json",
        manifest(&[("source/a.md", a)], &["b.md"]).as_bytes(),
        b'0',
        "",
    );
    entry(&mut out, "source/a.md", a, b'0', "");
    out.extend_from_slice(&[0u8; 1024]);
    assert!(matches!(refused(&out), BundleError::Manifest(_)));
}
