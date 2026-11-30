//! MRK-77: live previews resolve images and includes with the core's
//! reference rules (MRK-R2) and composer (MRK-R3), through the C ABI.
//!
//! AC1: no second set of rules: refusals come from `check` and `compose`.
//! AC2: include errors (missing, cycle, limits) are local diagnostics.
//! AC3: a source edit to an included file refreshes dependent previews.

mod common;

use std::path::Path;

use common::TempDir;
use markright_core::Severity;
use markright_core::ffi::*;
use markright_core::storage::{PreviewRefusal, PreviewScope};

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

/// A collection with images, includes, a hidden folder and links.
fn fixture() -> TempDir {
    let dir = TempDir::new("preview-media");
    let r = dir.path();
    write(r, "notes/img/p.png", b"\x89PNG small");
    write(r, "top.png", b"\x89PNG top");
    write(r, ".hidden/h.png", b"hidden");
    write(r, "real/r.png", b"real");
    write(r, "notes/a.txt", b"text");
    write(r, "notes/big.png", &[0u8; 64]);
    write(
        r,
        "parts/p.mrk",
        b"Before.\n\n:::snippet{id=\"s\"}\nSnippet *line*.\n:::\n",
    );
    let long: String = (1..=30).map(|i| format!("Line {i}.\n")).collect();
    write(r, "parts/long.md", long.as_bytes());
    std::fs::create_dir_all(r.join("d.png")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(r.join("real/r.png"), r.join("notes/link.png")).unwrap();
        std::os::unix::fs::symlink(r.join("real"), r.join("notes/linkdir")).unwrap();
    }
    dir
}

#[test]
fn images_use_the_reference_rules() {
    let dir = fixture();
    let scope = PreviewScope::open(dir.path()).unwrap();
    let doc = "notes/doc.mrk"; // need not exist yet
    let ok = scope.image(doc, "img/p.png", 32);
    assert_eq!(ok.refusal, PreviewRefusal::None);
    assert_eq!(ok.data, b"\x89PNG small");
    assert_eq!(ok.file.as_deref(), Some("notes/img/p.png"));
    assert_eq!(
        scope.image(doc, "../top.png", 32).refusal,
        PreviewRefusal::None
    );
    assert_eq!(
        scope.image(doc, "img%2Fp.png", 32).refusal,
        PreviewRefusal::None
    );

    let cases: &[(&str, PreviewRefusal)] = &[
        ("https://example.com/a.png", PreviewRefusal::Url),
        ("/etc/a.png", PreviewRefusal::External),
        ("~/a.png", PreviewRefusal::External),
        ("../../a.png", PreviewRefusal::Invalid),
        ("../.hidden/h.png", PreviewRefusal::Invalid),
        ("img/none.png", PreviewRefusal::Missing),
        ("a.txt", PreviewRefusal::Unsupported),
        ("big.png", PreviewRefusal::TooLarge),
        ("../d.png", PreviewRefusal::NotAFile),
        ("#top", PreviewRefusal::MissingFragment),
    ];
    for (target, want) in cases {
        let got = scope.image(doc, target, 32);
        assert_eq!(got.refusal, *want, "{target}: {}", got.message);
        assert!(got.data.is_empty());
        assert!(!got.message.is_empty(), "{target}");
    }
    #[cfg(unix)]
    {
        assert_eq!(
            scope.image(doc, "link.png", 32).refusal,
            PreviewRefusal::Symlink
        );
        assert_eq!(
            scope.image(doc, "linkdir/r.png", 32).refusal,
            PreviewRefusal::Symlink
        );
    }
}

#[test]
fn a_folder_swapped_for_a_link_after_indexing_is_refused() {
    let dir = fixture();
    let scope = PreviewScope::open(dir.path()).unwrap();
    std::fs::rename(dir.path().join("notes/img"), dir.path().join("moved")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("moved"), dir.path().join("notes/img")).unwrap();
        let got = scope.image("notes/doc.mrk", "img/p.png", 32);
        assert_eq!(got.refusal, PreviewRefusal::Symlink);
    }
}

#[test]
fn includes_show_excerpts_and_snippets() {
    let dir = fixture();
    let mut scope = PreviewScope::open(dir.path()).unwrap();
    let text = "# Doc\n\n::include{src=\"../parts/p.mrk#snippet=s\"}\n\n\
                ::include{src=\"../parts/long.md\"}\n";
    let c = scope.compose("notes/doc.mrk", text, 12);
    assert_eq!(c.includes.len(), 2, "{c:?}");
    assert!(c.diagnostics.is_empty(), "{c:?}");
    let first = &c.includes[0];
    assert_eq!(first.refusal, PreviewRefusal::None);
    assert_eq!(first.path, "parts/p.mrk");
    assert_eq!(first.excerpt, "Snippet *line*.");
    let start = text.find("::include").unwrap();
    assert_eq!(first.utf16_range.0, start);
    let second = &c.includes[1];
    assert!(
        second.excerpt.ends_with("Line 12.\n…"),
        "{}",
        second.excerpt
    );
    assert_eq!(second.excerpt.lines().count(), 13);
}

#[test]
fn include_errors_are_local_diagnostics() {
    let dir = TempDir::new("preview-include-errors");
    let r = dir.path();
    write(r, "a.mrk", b"A.\n\n::include{src=\"b.mrk\"}\n");
    write(r, "b.mrk", b"B.\n\n::include{src=\"a.mrk\"}\n");
    write(r, "c.mrk", b"C.\n\n::include{src=\"gone.mrk\"}\n");
    let mut scope = PreviewScope::open(r).unwrap();

    // Missing, directly in the previewed text.
    let text = "é Top.\n\n::include{src=\"gone.mrk\"}\n\nAfter.\n";
    let c = scope.compose("top.mrk", text, 12);
    assert_eq!(c.includes.len(), 1);
    let item = &c.includes[0];
    assert_eq!(item.refusal, PreviewRefusal::Missing);
    assert_eq!(item.severity, Some(Severity::Error));
    assert!(!item.message.is_empty());
    let byte = text.find("::include").unwrap();
    assert_eq!(item.utf16_range.0, byte - 1, "UTF-16 offsets, not bytes");
    assert_eq!(c.diagnostics.len(), 1);
    assert_eq!(c.diagnostics[0].code, "include-missing");
    assert!(!c.diagnostics[0].nested);

    // Cycle: a includes b includes a.
    let a = std::fs::read_to_string(r.join("a.mrk")).unwrap();
    let c = scope.compose("a.mrk", &a, 12);
    assert_eq!(c.includes.len(), 1);
    assert_eq!(c.includes[0].severity, Some(Severity::Error));
    assert!(c.includes[0].message.starts_with("In b.mrk:"), "{c:?}");
    let d = &c.diagnostics[0];
    assert_eq!(d.code, "include-cycle");
    assert!(d.nested);
    assert_eq!(d.utf16_range, c.includes[0].utf16_range);

    // A problem two levels down is shown at the top-level include.
    let text = "::include{src=\"c.mrk\"}\n";
    let c = scope.compose("x.mrk", text, 12);
    assert_eq!(c.includes[0].refusal, PreviewRefusal::None);
    assert_eq!(c.includes[0].severity, Some(Severity::Error));
    assert_eq!(c.diagnostics[0].code, "include-missing");
    assert_eq!(c.diagnostics[0].path, "c.mrk");

    // Depth limit.
    let deep = TempDir::new("preview-include-deep");
    for i in 0..10 {
        let body = format!("L{i}.\n\n::include{{src=\"d{}.mrk\"}}\n", i + 1);
        write(deep.path(), &format!("d{i}.mrk"), body.as_bytes());
    }
    write(deep.path(), "d10.mrk", b"End.\n");
    let mut scope = PreviewScope::open(deep.path()).unwrap();
    let text = std::fs::read_to_string(deep.path().join("d0.mrk")).unwrap();
    let c = scope.compose("d0.mrk", &text, 12);
    assert!(
        c.diagnostics
            .iter()
            .any(|d| d.code == "include-too-deep" && d.nested),
        "{c:?}"
    );
    assert_eq!(c.includes[0].severity, Some(Severity::Error));
}

#[test]
fn edits_to_an_included_file_refresh_dependents() {
    let dir = TempDir::new("preview-include-refresh");
    let r = dir.path();
    write(r, "doc.mrk", b"::include{src=\"part.mrk\"}\n");
    write(r, "part.mrk", b"First.\n");
    write(r, "other.mrk", b"Alone.\n");
    let mut scope = PreviewScope::open(r).unwrap();
    let text = std::fs::read_to_string(r.join("doc.mrk")).unwrap();
    assert_eq!(
        scope.compose("doc.mrk", &text, 12).includes[0].excerpt,
        "First."
    );

    write(r, "part.mrk", b"Second.\n");
    assert!(scope.affects("doc.mrk", "part.mrk"));
    assert!(scope.affects("part.mrk", "part.mrk"));
    assert!(!scope.affects("other.mrk", "part.mrk"));
    scope.refresh(Some("part.mrk")).unwrap();
    assert_eq!(
        scope.compose("doc.mrk", &text, 12).includes[0].excerpt,
        "Second."
    );

    // A missing include appears once the file is created.
    let text = "::include{src=\"later.mrk\"}\n";
    assert_eq!(
        scope.compose("new.mrk", text, 12).includes[0].refusal,
        PreviewRefusal::Missing
    );
    write(r, "later.mrk", b"Now here.\n");
    scope.refresh(Some("later.mrk")).unwrap();
    let c = scope.compose("new.mrk", text, 12);
    assert_eq!(c.includes[0].refusal, PreviewRefusal::None);
    assert_eq!(c.includes[0].excerpt, "Now here.");
}

fn part(f: impl Fn(*mut *const u8, *mut usize) -> bool) -> Option<Vec<u8>> {
    let mut p = std::ptr::null();
    let mut n = 0;
    f(&mut p, &mut n).then(|| unsafe { std::slice::from_raw_parts(p, n) }.to_vec())
}

#[test]
fn the_c_abi_round_trips() {
    let dir = fixture();
    let root = dir.path().to_str().unwrap();
    let mut scope = std::ptr::null_mut();
    unsafe {
        assert_eq!(
            mrk_scope_open(root.as_ptr(), root.len(), &mut scope),
            MRK_STATUS_OK
        );
        assert!(!scope.is_null());
        let doc = "notes/doc.mrk";

        let mut media = std::ptr::null_mut();
        let t = "img/p.png";
        let st = mrk_scope_image(
            scope,
            doc.as_ptr(),
            doc.len(),
            t.as_ptr(),
            t.len(),
            1024,
            &mut media,
        );
        assert_eq!(st, MRK_STATUS_OK);
        assert_eq!(mrk_media_refusal(media), MRK_MEDIA_NONE);
        let data = part(|p, n| mrk_media_part(media, MRK_MEDIA_PART_DATA, p, n)).unwrap();
        assert_eq!(data, b"\x89PNG small");
        assert_eq!(
            part(|p, n| mrk_media_part(media, MRK_MEDIA_PART_FILE, p, n)).unwrap(),
            b"notes/img/p.png"
        );
        assert!(part(|p, n| mrk_media_part(media, 99, p, n)).is_none());
        mrk_media_free(media);

        let t = "https://example.com/a.png";
        let st = mrk_scope_image(
            scope,
            doc.as_ptr(),
            doc.len(),
            t.as_ptr(),
            t.len(),
            1024,
            &mut media,
        );
        assert_eq!(st, MRK_STATUS_OK);
        assert_eq!(mrk_media_refusal(media), MRK_MEDIA_URL);
        assert!(part(|p, n| mrk_media_part(media, MRK_MEDIA_PART_FILE, p, n)).is_none());
        mrk_media_free(media);

        let text = "::include{src=\"gone.mrk\"}\n\n::include{src=\"../parts/p.mrk#snippet=s\"}\n";
        let mut c = std::ptr::null_mut();
        let st = mrk_scope_compose(
            scope,
            doc.as_ptr(),
            doc.len(),
            text.as_ptr(),
            text.len(),
            12,
            &mut c,
        );
        assert_eq!(st, MRK_STATUS_OK);
        assert_eq!(mrk_composition_include_count(c), 2);
        let first = mrk_composition_include(c, 0);
        assert_eq!(
            (first.start, first.refusal, first.severity),
            (0, MRK_MEDIA_MISSING, MRK_SEVERITY_ERROR)
        );
        let second = mrk_composition_include(c, 1);
        assert_eq!(
            (second.refusal, second.severity),
            (MRK_MEDIA_NONE, MRK_SEVERITY_NONE)
        );
        assert_eq!(
            part(|p, n| mrk_composition_include_part(c, 1, MRK_INCLUDE_PART_EXCERPT, p, n))
                .unwrap(),
            b"Snippet *line*."
        );
        assert_eq!(mrk_composition_include(c, 9), MrkIncludeItem::default());
        assert_eq!(mrk_composition_diagnostic_count(c), 1);
        assert_eq!(
            mrk_composition_diagnostic(c, 0).severity,
            MRK_SEVERITY_ERROR
        );
        assert_eq!(
            part(|p, n| mrk_composition_diagnostic_part(c, 0, MRK_DIAGNOSTIC_PART_CODE, p, n))
                .unwrap(),
            b"include-missing"
        );
        mrk_composition_free(c);

        let changed = "parts/p.mrk";
        assert!(mrk_scope_affects(
            scope,
            changed.as_ptr(),
            changed.len(),
            changed.as_ptr(),
            changed.len()
        ));
        assert_eq!(
            mrk_scope_refresh(scope, changed.as_ptr(), changed.len()),
            MRK_STATUS_OK
        );
        assert_eq!(mrk_scope_refresh(scope, std::ptr::null(), 0), MRK_STATUS_OK);
        mrk_scope_free(scope);

        // Bad arguments are refused, never dereferenced.
        let missing = "/nonexistent/markright-preview";
        let mut s2 = std::ptr::null_mut();
        assert_eq!(
            mrk_scope_open(missing.as_ptr(), missing.len(), &mut s2),
            MRK_STATUS_UNAVAILABLE
        );
        assert!(s2.is_null());
        assert_eq!(
            mrk_scope_open(b"\xff".as_ptr(), 1, &mut s2),
            MRK_STATUS_INVALID_ARGUMENT
        );
        assert_eq!(
            mrk_scope_refresh(std::ptr::null_mut(), std::ptr::null(), 0),
            MRK_STATUS_INVALID_ARGUMENT
        );
        assert_eq!(mrk_media_refusal(std::ptr::null()), MRK_MEDIA_INVALID);
        assert_eq!(mrk_composition_include_count(std::ptr::null()), 0);
        mrk_scope_free(std::ptr::null_mut());
        mrk_media_free(std::ptr::null_mut());
        mrk_composition_free(std::ptr::null_mut());
    }
}

#[test]
fn c_header_declares_the_scope_abi() {
    let header = include_str!("../../bridge/apple/include/markright_core.h");
    let want = [
        ("MRK_STATUS_UNAVAILABLE", MRK_STATUS_UNAVAILABLE),
        ("MRK_MEDIA_NONE", MRK_MEDIA_NONE),
        ("MRK_MEDIA_URL", MRK_MEDIA_URL),
        ("MRK_MEDIA_EXTERNAL", MRK_MEDIA_EXTERNAL),
        ("MRK_MEDIA_INVALID", MRK_MEDIA_INVALID),
        ("MRK_MEDIA_MISSING", MRK_MEDIA_MISSING),
        ("MRK_MEDIA_SYMLINK", MRK_MEDIA_SYMLINK),
        ("MRK_MEDIA_NOT_A_FILE", MRK_MEDIA_NOT_A_FILE),
        ("MRK_MEDIA_UNSUPPORTED", MRK_MEDIA_UNSUPPORTED),
        ("MRK_MEDIA_TOO_LARGE", MRK_MEDIA_TOO_LARGE),
        ("MRK_MEDIA_UNREADABLE", MRK_MEDIA_UNREADABLE),
        ("MRK_MEDIA_MISSING_FRAGMENT", MRK_MEDIA_MISSING_FRAGMENT),
        ("MRK_MEDIA_AMBIGUOUS", MRK_MEDIA_AMBIGUOUS),
        ("MRK_MEDIA_CYCLE", MRK_MEDIA_CYCLE),
        ("MRK_MEDIA_LIMIT", MRK_MEDIA_LIMIT),
        ("MRK_SEVERITY_NONE", MRK_SEVERITY_NONE as i32),
        ("MRK_SEVERITY_WARNING", MRK_SEVERITY_WARNING as i32),
        ("MRK_SEVERITY_ERROR", MRK_SEVERITY_ERROR as i32),
        ("MRK_MEDIA_PART_DATA", MRK_MEDIA_PART_DATA as i32),
        ("MRK_MEDIA_PART_MESSAGE", MRK_MEDIA_PART_MESSAGE as i32),
        ("MRK_MEDIA_PART_FILE", MRK_MEDIA_PART_FILE as i32),
        ("MRK_INCLUDE_PART_EXCERPT", MRK_INCLUDE_PART_EXCERPT as i32),
        ("MRK_INCLUDE_PART_MESSAGE", MRK_INCLUDE_PART_MESSAGE as i32),
        ("MRK_INCLUDE_PART_PATH", MRK_INCLUDE_PART_PATH as i32),
        (
            "MRK_DIAGNOSTIC_PART_MESSAGE",
            MRK_DIAGNOSTIC_PART_MESSAGE as i32,
        ),
        ("MRK_DIAGNOSTIC_PART_CODE", MRK_DIAGNOSTIC_PART_CODE as i32),
        ("MRK_DIAGNOSTIC_PART_PATH", MRK_DIAGNOSTIC_PART_PATH as i32),
    ];
    for (name, value) in want {
        let line = format!("#define {name} {value}");
        assert!(header.contains(&line), "header is missing `{line}`");
    }
    for f in [
        "mrk_scope_open(",
        "mrk_scope_free(",
        "mrk_scope_refresh(",
        "mrk_scope_affects(",
        "mrk_scope_image(",
        "mrk_media_refusal(",
        "mrk_media_part(",
        "mrk_media_free(",
        "mrk_scope_compose(",
        "mrk_composition_include_count(",
        "mrk_composition_include(",
        "mrk_composition_include_part(",
        "mrk_composition_diagnostic_count(",
        "mrk_composition_diagnostic(",
        "mrk_composition_diagnostic_part(",
        "mrk_composition_free(",
    ] {
        assert!(header.contains(f), "header is missing {f}");
    }
}
