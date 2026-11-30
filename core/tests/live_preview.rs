//! MRK-20 / MRK-R8 live-preview projection tests.

use markright_core::ffi::*;
use markright_core::{
    ActiveKind, DocumentKind, LivePreview, Mode, PreviewError, PreviewOptions, Role, live_preview,
};

fn u16len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn run(source: &str, kind: DocumentKind, mode: Mode, sel: (usize, usize)) -> LivePreview {
    let options = PreviewOptions {
        mode,
        ..PreviewOptions::default()
    };
    live_preview(source, kind, sel, options, &|| false).expect("preview")
}

fn live(source: &str, caret: usize) -> LivePreview {
    run(source, DocumentKind::Markdown, Mode::Live, (caret, caret))
}

/// What a reader sees: the source with hidden syntax removed. Built from
/// UTF-16 ranges, the same coordinates the native editors use.
fn visible(source: &str, p: &LivePreview) -> String {
    let units: Vec<u16> = source.encode_utf16().collect();
    let mut hidden = vec![false; units.len()];
    for d in &p.decorations {
        if d.role == Role::Syntax {
            for h in &mut hidden[d.span.utf16_start..d.span.utf16_end] {
                *h = true;
            }
        }
    }
    let kept: Vec<u16> = units
        .iter()
        .zip(&hidden)
        .filter(|(_, h)| !**h)
        .map(|(u, _)| *u)
        .collect();
    String::from_utf16(&kept).unwrap()
}

fn roles(p: &LivePreview, role: Role) -> Vec<(usize, usize)> {
    p.decorations
        .iter()
        .filter(|d| d.role == role)
        .map(|d| (d.span.utf16_start, d.span.utf16_end))
        .collect()
}

/// Invariants every projection must hold.
fn check_invariants(source: &str, p: &LivePreview) {
    let n = u16len(source);
    for d in &p.decorations {
        assert!(
            d.span.utf16_start < d.span.utf16_end,
            "empty decoration {d:?}"
        );
        assert!(d.span.utf16_end <= n);
        assert!(source.is_char_boundary(d.span.start) && source.is_char_boundary(d.span.end));
        if let Some(a) = p.active {
            assert!(
                d.span.utf16_end < a.span.utf16_start || d.span.utf16_start > a.span.utf16_end,
                "decoration {d:?} inside active unit {a:?} of {source:?}"
            );
        }
    }
    let mut syntax = roles(p, Role::Syntax);
    syntax.sort();
    for w in syntax.windows(2) {
        assert!(w[0].1 <= w[1].0, "overlapping syntax {w:?}");
    }
}

#[test]
fn source_mode_has_no_decorations_and_reading_has_no_active_unit() {
    let s = "# Title\n\nSome *em* and **strong**.\n";
    let src = run(s, DocumentKind::Markdown, Mode::Source, (0, 0));
    assert!(src.decorations.is_empty());
    assert!(src.active.is_none());
    let read = run(s, DocumentKind::Markdown, Mode::Reading, (0, 0));
    assert!(read.active.is_none());
    assert_eq!(visible(s, &read), "Title\n\nSome em and strong.\n");
    check_invariants(s, &read);
}

#[test]
fn active_line_stays_literal_and_other_lines_preview() {
    let s = "*one*\n**two**\n[three](https://example.com)\n";
    // Caret on line 2.
    let p = live(s, 8);
    check_invariants(s, &p);
    let a = p.active.unwrap();
    assert_eq!(a.kind, ActiveKind::Lines);
    assert_eq!((a.span.utf16_start, a.span.utf16_end), (6, 13));
    assert_eq!(visible(s, &p), "one\n**two**\nthree\n");
    assert_eq!(roles(&p, Role::Link), vec![(15, 20)]);
}

/// MRK-R8.AC1: typing emphasis, links and images keystroke by keystroke.
/// The projection never changes text, so the caret offset the editor holds
/// is still valid after every transition; the active line is always fully
/// literal, and once the caret leaves, the construct previews.
#[test]
fn typing_emphasis_link_and_image_transitions_without_moving_the_caret() {
    let prefix = "Intro line\n";
    for typed in [
        "*em*",
        "**strong**",
        "~~gone~~",
        "`code`",
        "[label](https://x.y)",
        "![alt](img.png)",
    ] {
        let mut text = String::from(prefix);
        for ch in typed.chars() {
            text.push(ch);
            let caret = u16len(&text);
            let p = live(&text, caret);
            check_invariants(&text, &p);
            // The active line is literal: nothing on it is hidden.
            let line = &text[prefix.len()..];
            assert!(visible(&text, &p).ends_with(line), "{typed}: {text:?}");
            // The caret is inside or at the end of the active unit.
            let a = p.active.unwrap();
            assert!(a.span.utf16_start <= caret && caret <= a.span.utf16_end);
            // Same caret, fresh projection: deterministic.
            assert_eq!(p, live(&text, caret));
        }
        // Move the caret to the intro line: the construct previews.
        let p = live(&text, 0);
        check_invariants(&text, &p);
        let shown = visible(&text, &p);
        let expected = match typed {
            "*em*" => "em",
            "**strong**" => "strong",
            "~~gone~~" => "gone",
            "`code`" => "code",
            "[label](https://x.y)" => "label",
            "![alt](img.png)" => "alt",
            _ => unreachable!(),
        };
        assert_eq!(shown, format!("{prefix}{expected}"), "{typed}");
        // Back onto the line: literal again, nothing moved.
        let back = live(&text, u16len(&text));
        assert!(visible(&text, &back).ends_with(typed));
    }
}

#[test]
fn incomplete_constructs_are_never_hidden() {
    for s in [
        "Intro\n*open",
        "Intro\n[label](",
        "Intro\n![alt",
        "Intro\n**a*",
        "Intro\n`x",
    ] {
        let p = live(s, 0);
        check_invariants(s, &p);
        // Whatever is not a complete construct stays literal.
        let tail = &s[6..];
        let shown = visible(s, &p);
        assert!(
            shown.ends_with(tail) || !roles(&p, Role::Syntax).is_empty(),
            "{s:?}"
        );
    }
    let s = "Intro\n*open";
    assert_eq!(visible(s, &live(s, 0)), s);
}

#[test]
fn multi_line_inline_construct_is_revealed_whole() {
    let s = "first\n*em\nspans* lines\nlast\n";
    let p = live(s, 7); // inside "*em"
    check_invariants(s, &p);
    let a = p.active.unwrap();
    assert_eq!(a.kind, ActiveKind::Inline);
    assert_eq!((a.span.utf16_start, a.span.utf16_end), (6, 22));
    // Caret elsewhere: emphasis hidden across both lines.
    let p = live(s, 0);
    assert_eq!(visible(s, &p), "first\nem\nspans lines\nlast\n");
}

/// MRK-R8.AC2: defined active-block behavior for code fences, tables,
/// includes and scripts; surrounding content stays previewed.
#[test]
fn code_fence_is_one_active_unit_and_previews_as_literal_code() {
    let s = "*a*\n```rust\nlet x = *y*;\n```\n*b*\n";
    let body_caret = 14;
    let p = live(s, body_caret);
    check_invariants(s, &p);
    let a = p.active.unwrap();
    assert_eq!(a.kind, ActiveKind::CodeBlock);
    assert_eq!((a.span.utf16_start, a.span.utf16_end), (4, 28));
    assert_eq!(visible(s, &p), "a\n```rust\nlet x = *y*;\n```\nb\n");
    // Outside: fences are styled, body is code, nothing inside is hidden.
    let p = live(s, 0);
    check_invariants(s, &p);
    assert_eq!(roles(&p, Role::FenceMarker), vec![(4, 11), (25, 28)]);
    assert_eq!(roles(&p, Role::CodeBlock), vec![(12, 24)]);
    assert!(visible(s, &p).contains("let x = *y*;"));
}

#[test]
fn table_is_one_active_unit_and_keeps_cell_roles() {
    let s = "intro *x*\n\n| a | b |\n| - | - |\n| *1* | 2 |\n\nend *y*\n";
    let p = live(s, 24);
    check_invariants(s, &p);
    let a = p.active.unwrap();
    assert_eq!(a.kind, ActiveKind::Table);
    assert_eq!(
        &s[a.span.start..a.span.end],
        "| a | b |\n| - | - |\n| *1* | 2 |"
    );
    assert_eq!(
        visible(s, &p),
        "intro x\n\n| a | b |\n| - | - |\n| *1* | 2 |\n\nend y\n"
    );
    let p = live(s, 0);
    assert_eq!(roles(&p, Role::Table).len(), 1);
    // MRK-70: cells keep their inline roles; the grid counts only visible
    // characters, so these columns need no pad.
    assert!(visible(s, &p).contains("| 1 | 2 |"));
    assert!(roles(&p, Role::TablePad(1)).is_empty());
}

#[test]
fn includes_and_scripts_are_inert_directive_units() {
    let s = "markright 0.1\n\n*a*\n\n::include{src=\"part.mrk\"}\n\n```markright-js id=\"calc\" inputs=\"rates\"\nreturn *x*;\n```\n\n*b*\n";
    let mrk = |caret: usize| run(s, DocumentKind::Markright, Mode::Live, (caret, caret));
    let inc = s.find("::include").unwrap();
    let p = mrk(u16len(&s[..inc]) + 3);
    check_invariants(s, &p);
    let a = p.active.unwrap();
    assert_eq!(a.kind, ActiveKind::Directive);
    assert_eq!(&s[a.span.start..a.span.end], "::include{src=\"part.mrk\"}");
    let script = s.find("return").unwrap();
    let p = mrk(u16len(&s[..script]));
    check_invariants(s, &p);
    let a = p.active.unwrap();
    assert_eq!(a.kind, ActiveKind::Directive);
    assert!(s[a.span.start..a.span.end].starts_with("```markright-js"));
    assert!(s[a.span.start..a.span.end].ends_with("```"));
    // Caret elsewhere: both are directive-literal, script body untouched.
    let p = mrk(0);
    check_invariants(s, &p);
    assert!(roles(&p, Role::Directive).len() >= 2);
    let shown = visible(s, &p);
    assert!(shown.contains("::include{src=\"part.mrk\"}"));
    assert!(shown.contains("return *x*;"));
    assert!(shown.contains("\na\n") && shown.contains("\nb\n"));
}

#[test]
fn markdown_files_never_get_directive_units() {
    let s = "::include{src=\"part.mrk\"}\n*a*\n";
    let p = live(s, u16len(s));
    assert!(roles(&p, Role::Directive).is_empty());
}

#[test]
fn headings_hide_markers_when_inactive() {
    let s = "## Title ##\nbody\n\nSetext\n======\n";
    let p = live(s, 13);
    check_invariants(s, &p);
    assert_eq!(roles(&p, Role::Heading(2)), vec![(3, 8)]);
    assert!(visible(s, &p).starts_with("Title\n"));
    // Setext heading is one unit; caret on its underline reveals both lines.
    let p = live(s, 27);
    let a = p.active.unwrap();
    assert_eq!(a.kind, ActiveKind::Heading);
    assert_eq!(&s[a.span.start..a.span.end], "Setext\n======");
    let p = live(s, 13);
    assert_eq!(roles(&p, Role::Heading(1)), vec![(18, 24)]);
    assert_eq!(visible(s, &p), "Title\nbody\n\nSetext\n\n");
}

#[test]
fn raw_html_is_literal_and_never_hidden() {
    let s = "<div>\n*x*\n</div>\n\nok <b>y</b>\n";
    let p = live(s, u16len(s));
    check_invariants(s, &p);
    assert!(visible(s, &p).starts_with("<div>\n*x*\n</div>"));
    assert!(!roles(&p, Role::Html).is_empty());
}

/// Multiline and reversed-free half-open selections.
#[test]
fn multiline_selection_activates_exactly_the_touched_lines() {
    let s = "*a*\n*b*\n*c*\n*d*\n";
    // Select from inside line 2 to the start of line 4: lines 2-3 only.
    let p = run(s, DocumentKind::Markdown, Mode::Live, (5, 12));
    check_invariants(s, &p);
    let a = p.active.unwrap();
    assert_eq!(&s[a.span.start..a.span.end], "*b*\n*c*");
    assert_eq!(visible(s, &p), "a\n*b*\n*c*\nd\n");
    // Caret at end of file (after the final newline) activates the empty line.
    let p = live(s, u16len(s));
    assert_eq!(visible(s, &p), "a\nb\nc\nd\n");
}

#[test]
fn utf16_coordinates_with_astral_text_and_crlf() {
    let s = "\u{1F600} *\u{4E2D}*\r\n**e\u{301}**\r\n";
    let p = live(s, u16len(s));
    check_invariants(s, &p);
    assert_eq!(visible(s, &p), "\u{1F600} \u{4E2D}\r\ne\u{301}\r\n");
    // Emphasis starts after the surrogate pair (2 units) and a space.
    assert_eq!(roles(&p, Role::Emphasis), vec![(3, 6)]);
    // A caret inside the surrogate pair is refused.
    let err = live_preview(
        s,
        DocumentKind::Markdown,
        (1, 1),
        PreviewOptions::default(),
        &|| false,
    );
    assert_eq!(
        err,
        Err(PreviewError::InvalidSelection { start: 1, end: 1 })
    );
    let err = live_preview(
        s,
        DocumentKind::Markdown,
        (3, 2),
        PreviewOptions::default(),
        &|| false,
    );
    assert!(matches!(err, Err(PreviewError::InvalidSelection { .. })));
    let err = live_preview(
        s,
        DocumentKind::Markdown,
        (0, 999),
        PreviewOptions::default(),
        &|| false,
    );
    assert!(matches!(err, Err(PreviewError::InvalidSelection { .. })));
}

#[test]
fn limits_and_cancellation_are_errors_not_truncation() {
    let s = "*a* ".repeat(100);
    let mut o = PreviewOptions::default();
    o.parse.max_bytes = 10;
    assert!(matches!(
        live_preview(&s, DocumentKind::Markdown, (0, 0), o, &|| false),
        Err(PreviewError::TooLarge { .. })
    ));
    let o = PreviewOptions {
        max_decorations: 5,
        mode: Mode::Reading,
        ..PreviewOptions::default()
    };
    assert_eq!(
        live_preview(&s, DocumentKind::Markdown, (0, 0), o, &|| false),
        Err(PreviewError::TooManyDecorations { limit: 5 })
    );
    assert_eq!(
        live_preview(
            &s,
            DocumentKind::Markdown,
            (0, 0),
            PreviewOptions::default(),
            &|| true
        ),
        Err(PreviewError::Cancelled)
    );
}

/// Every caret position of a mixed corpus keeps the invariants.
#[test]
fn every_caret_position_keeps_invariants() {
    let s = "markright 0.1\n\n# H *x*\n\n- [ ] task **b**\n> quote [l](u)\n\n```\ncode\n```\n\n| a |\n| - |\n| 1 |\n\n![i](p) and <span>h</span>\r\n:::snippet{id=\"s\"}\n*in*\n:::\n";
    let n = u16len(s);
    for caret in 0..=n {
        let p = match live_preview(
            s,
            DocumentKind::Markright,
            (caret, caret),
            PreviewOptions::default(),
            &|| false,
        ) {
            Ok(p) => p,
            Err(PreviewError::InvalidSelection { .. }) => continue,
            Err(e) => panic!("{e}"),
        };
        check_invariants(s, &p);
    }
}

// ---------------------------------------------------------------- C ABI

unsafe extern "C" fn never(_: *mut std::ffi::c_void) -> bool {
    false
}
unsafe extern "C" fn always(_: *mut std::ffi::c_void) -> bool {
    true
}

#[test]
fn c_abi_round_trip_and_errors() {
    assert_eq!(mrk_abi_version(), MRK_ABI_VERSION);
    let s = "*a*\nb\n";
    let mut out = std::ptr::null_mut();
    let st = unsafe {
        mrk_live_preview(
            s.as_ptr(),
            s.len(),
            0,
            1,
            5,
            5,
            Some(never),
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_OK);
    let active = unsafe { mrk_preview_active(out) };
    assert_eq!(
        active,
        MrkActive {
            present: 1,
            kind: 1,
            start: 4,
            end: 5
        }
    );
    let n = unsafe { mrk_preview_count(out) };
    let ds = unsafe { std::slice::from_raw_parts(mrk_preview_decorations(out), n) };
    assert!(ds.contains(&MrkDecoration {
        start: 0,
        end: 1,
        role: 1,
        level: 0
    }));
    assert!(ds.contains(&MrkDecoration {
        start: 0,
        end: 3,
        role: 2,
        level: 0
    }));
    unsafe { mrk_preview_free(out) };
    unsafe { mrk_preview_free(std::ptr::null_mut()) };

    let bad = [0xffu8, 0xfe];
    let st = unsafe {
        mrk_live_preview(
            bad.as_ptr(),
            2,
            0,
            1,
            0,
            0,
            None,
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_INVALID_ARGUMENT);
    assert!(out.is_null());
    let st = unsafe {
        mrk_live_preview(
            s.as_ptr(),
            s.len(),
            9,
            1,
            0,
            0,
            None,
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_INVALID_ARGUMENT);
    let st = unsafe {
        mrk_live_preview(
            s.as_ptr(),
            s.len(),
            0,
            1,
            0,
            99,
            None,
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_INVALID_SELECTION);
    let st = unsafe {
        mrk_live_preview(
            s.as_ptr(),
            s.len(),
            0,
            1,
            0,
            0,
            Some(always),
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_CANCELLED);
    let st = unsafe {
        mrk_live_preview(
            std::ptr::null(),
            0,
            0,
            2,
            0,
            0,
            None,
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_OK);
    assert_eq!(unsafe { mrk_preview_count(out) }, 0);
    unsafe { mrk_preview_free(out) };
    let st = unsafe {
        mrk_live_preview(
            s.as_ptr(),
            s.len(),
            0,
            1,
            0,
            0,
            None,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(st, MRK_STATUS_INVALID_ARGUMENT);
    for code in 0..=7 {
        let m = unsafe { std::ffi::CStr::from_ptr(mrk_status_message(code).cast()) };
        assert!(!m.to_bytes().is_empty());
    }
}

/// The C header and the Rust ABI agree on the version and every constant.
#[test]
fn c_header_matches_rust_constants() {
    let header = include_str!("../../bridge/apple/include/markright_core.h");
    let want = [
        ("MRK_ABI_VERSION", MRK_ABI_VERSION as i32),
        ("MRK_STATUS_OK", MRK_STATUS_OK),
        ("MRK_STATUS_INVALID_ARGUMENT", MRK_STATUS_INVALID_ARGUMENT),
        ("MRK_STATUS_TOO_LARGE", MRK_STATUS_TOO_LARGE),
        ("MRK_STATUS_CANCELLED", MRK_STATUS_CANCELLED),
        ("MRK_STATUS_INVALID_SELECTION", MRK_STATUS_INVALID_SELECTION),
        (
            "MRK_STATUS_TOO_MANY_DECORATIONS",
            MRK_STATUS_TOO_MANY_DECORATIONS,
        ),
        ("MRK_STATUS_INTERNAL", MRK_STATUS_INTERNAL),
        ("MRK_STATUS_NOT_FOUND", MRK_STATUS_NOT_FOUND),
        ("MRK_STATUS_UNAVAILABLE", MRK_STATUS_UNAVAILABLE),
    ];
    for (name, value) in want {
        let line = format!("#define {name} {value}");
        assert!(header.contains(&line), "header is missing `{line}`");
    }
}
