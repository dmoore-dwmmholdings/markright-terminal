//! MRK-70 (MRK-R8): table grids, image targets and include display.
//!
//! The core marks what a host shows; it never reads a file or a URL.

use markright_core::ffi::*;
use markright_core::{DocumentKind, LivePreview, Mode, PreviewOptions, Role, live_preview};

fn u16len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn run(source: &str, kind: DocumentKind, mode: Mode, caret: usize) -> LivePreview {
    let options = PreviewOptions {
        mode,
        ..PreviewOptions::default()
    };
    live_preview(source, kind, (caret, caret), options, &|| false).expect("preview")
}

fn reading(source: &str, kind: DocumentKind) -> LivePreview {
    run(source, kind, Mode::Reading, 0)
}

/// Source text of every decoration with `role`.
fn texts<'a>(s: &'a str, p: &LivePreview, role: Role) -> Vec<&'a str> {
    p.decorations
        .iter()
        .filter(|d| d.role == role)
        .map(|d| &s[d.span.start..d.span.end])
        .collect()
}

/// Pads as (text before the pad, pad), byte-ordered.
fn pads<'a>(s: &'a str, p: &LivePreview) -> Vec<(&'a str, u16)> {
    p.decorations
        .iter()
        .filter_map(|d| match d.role {
            Role::TablePad(n) => {
                let line = s[..d.span.start].rfind('\n').map_or(0, |i| i + 1);
                Some((&s[line..d.span.end], n))
            }
            _ => None,
        })
        .collect()
}

/// What a monospaced reader sees on each table line: hidden syntax removed
/// and each pad shown as spaces. Pipes must line up.
fn laid_out(s: &str, p: &LivePreview, lines: std::ops::Range<usize>) -> Vec<String> {
    let mut hidden = vec![false; s.len()];
    let mut pad = vec![0u16; s.len()];
    for d in &p.decorations {
        match d.role {
            Role::Syntax => hidden[d.span.start..d.span.end].fill(true),
            Role::TablePad(n) => pad[d.span.end - 1] = n,
            _ => {}
        }
    }
    let mut out = String::new();
    for (i, c) in s.char_indices() {
        if !hidden[i] {
            out.push(c);
        }
        let last = i + c.len_utf8() - 1;
        out.extend(std::iter::repeat_n(' ', pad[last] as usize));
    }
    out.lines()
        .skip(lines.start)
        .take(lines.end - lines.start)
        .map(str::to_owned)
        .collect()
}

/// Columns of the unescaped pipes in a laid-out line.
fn pipe_columns(line: &str) -> Vec<usize> {
    let chars: Vec<char> = line.chars().collect();
    (0..chars.len())
        .filter(|&i| chars[i] == '|' && (i == 0 || chars[i - 1] != '\\'))
        .collect()
}

#[test]
fn gfm_table_pads_cells_so_pipes_line_up() {
    let s = "| Name | Qty |\n| :-- | --: |\n| **Apple** | 3 |\n| Kiwi fruit | 12 |\n";
    let p = reading(s, DocumentKind::Markdown);
    assert_eq!(texts(s, &p, Role::TableHeader), ["| Name | Qty |"]);
    assert_eq!(texts(s, &p, Role::TableDelimiter), ["| :-- | --: |"]);
    assert_eq!(texts(s, &p, Role::TablePipe).len(), 12);
    // Widths are visible chars (hidden `**` does not count): the columns are
    // 12 and 5 wide, and a full-width cell gets no pad.
    assert_eq!(
        pads(s, &p),
        [
            ("| Name ", 6),
            ("| :-- ", 7),
            ("| **Apple** ", 5),
            ("| **Apple** | 3 ", 2),
            ("| Kiwi fruit | 12 ", 1),
        ]
    );
    let lines = laid_out(s, &p, 0..4);
    let want = pipe_columns(&lines[3]);
    for l in &lines {
        assert_eq!(pipe_columns(l), want, "{lines:#?}");
    }
    // Cell content keeps its inline roles.
    assert_eq!(texts(s, &p, Role::Strong), ["**Apple**"]);
}

#[test]
fn table_without_outer_pipes_and_escaped_pipes() {
    let s = "> a | b\n> --- | ---\n> x \\| y | `c|d` | z\n";
    let p = reading(s, DocumentKind::Markdown);
    // The escaped pipe is content; the pipe in a code span splits (GFM).
    assert_eq!(texts(s, &p, Role::TablePipe).len(), 1 + 1 + 3);
    let lines = laid_out(s, &p, 0..3);
    assert_eq!(pipe_columns(&lines[0])[0], pipe_columns(&lines[1])[0]);
    assert_eq!(pipe_columns(&lines[0])[0], pipe_columns(&lines[2])[0]);
}

#[test]
fn active_table_has_no_grid_roles() {
    let s = "| a | bb |\n| - | - |\n| ccc | d |\n\nafter\n";
    let p = run(s, DocumentKind::Markdown, Mode::Live, 3);
    assert!(p.decorations.is_empty(), "{:?}", p.decorations);
    let p = run(s, DocumentKind::Markdown, Mode::Live, u16len(s) - 2);
    assert!(!pads(s, &p).is_empty());
}

#[test]
fn valid_typed_table_is_a_grid_and_invalid_one_stays_literal() {
    let good = "markright 0.1\n\n```markright-table id=\"t\" columns=\"name:string,qty:integer\"\n| name | qty |\n| --- | --: |\n| apple | 3 |\n| fig | 120 |\n```\n";
    let p = reading(good, DocumentKind::Markright);
    assert_eq!(
        texts(good, &p, Role::FenceMarker),
        [
            "```markright-table id=\"t\" columns=\"name:string,qty:integer\"",
            "```"
        ]
    );
    assert_eq!(texts(good, &p, Role::TableHeader), ["| name | qty |"]);
    assert_eq!(texts(good, &p, Role::TableDelimiter), ["| --- | --: |"]);
    assert!(texts(good, &p, Role::Directive).is_empty());
    let lines = laid_out(good, &p, 3..7);
    let want = pipe_columns(&lines[0]);
    for l in &lines {
        assert_eq!(pipe_columns(l), want, "{lines:#?}");
    }

    let bad = good.replace("| apple | 3 |", "| apple | three |");
    let p = reading(&bad, DocumentKind::Markright);
    assert_eq!(texts(&bad, &p, Role::Directive).len(), 1);
    assert!(texts(&bad, &p, Role::TablePipe).is_empty());
    // A .md file has no typed tables: an ordinary code block.
    let p = reading(good, DocumentKind::Markdown);
    assert!(texts(good, &p, Role::TablePipe).is_empty());
}

#[test]
fn image_targets_are_verified_and_blocks_counted() {
    let s = "See ![a](one.png) and ![b](<two words.png> \"T\").\n\n![c][ref] ![d](e\\_f.png) ![e](g&amp;h.png)\n\n[ref]: r.png\n\n| ![t](cell.png) |\n| - |\n\n# Title ![h](head.png)\n";
    let p = reading(s, DocumentKind::Markdown);
    assert_eq!(
        texts(s, &p, Role::ImageTarget),
        ["one.png", "two words.png", "cell.png", "head.png"]
    );
    let blocks: Vec<(&str, u8)> = p
        .decorations
        .iter()
        .filter_map(|d| match d.role {
            Role::MediaBlock(n) => Some((&s[d.span.start..d.span.end], n)),
            _ => None,
        })
        .collect();
    // A reference or escaped destination gets no target and no block; an
    // image in a table cell gets a target but no block.
    assert_eq!(
        blocks,
        [
            ("See ![a](one.png) and ![b](<two words.png> \"T\").", 2),
            ("# Title ![h](head.png)", 1),
        ]
    );
}

#[test]
fn image_block_is_shown_only_when_the_whole_block_is_inactive() {
    let s = "![a](x.png)\nline two\n\nnext\n";
    let caret = s.find("two").unwrap();
    let p = run(s, DocumentKind::Markdown, Mode::Live, caret);
    // The caret is in the block's second line: no space is reserved.
    assert!(texts(s, &p, Role::MediaBlock(1)).is_empty());
    let p = run(s, DocumentKind::Markdown, Mode::Live, u16len(s));
    assert_eq!(texts(s, &p, Role::MediaBlock(1)), ["![a](x.png)\nline two"]);
}

#[test]
fn media_block_count_is_capped() {
    let s = "![a](a.png)".repeat(12) + "\n";
    let p = reading(&s, DocumentKind::Markdown);
    assert_eq!(texts(&s, &p, Role::ImageTarget).len(), 12);
    assert_eq!(texts(&s, &p, Role::MediaBlock(8)).len(), 1);
}

#[test]
fn include_target_and_block() {
    let s = "markright 0.1\n\n::include{src=\"parts/a.mrk#snippet=intro\" headingOffset=\"1\"}\n\ntext\n";
    let p = reading(s, DocumentKind::Markright);
    assert_eq!(
        texts(s, &p, Role::IncludeTarget),
        ["parts/a.mrk#snippet=intro"]
    );
    assert_eq!(
        texts(s, &p, Role::MediaBlock(1)),
        ["::include{src=\"parts/a.mrk#snippet=intro\" headingOffset=\"1\"}"]
    );
    // Active: literal, no preview.
    let at = u16len(&s[..s.find("::include").unwrap()]) + 2;
    let p = run(s, DocumentKind::Markright, Mode::Live, at);
    assert!(texts(s, &p, Role::IncludeTarget).is_empty());
    assert!(texts(s, &p, Role::MediaBlock(1)).is_empty());
    // Markdown has no includes.
    let p = reading(s, DocumentKind::Markdown);
    assert!(texts(s, &p, Role::IncludeTarget).is_empty());
}

#[test]
fn abi3_role_codes() {
    let s = "| a | bbb |\n| - | - |\n\n![x](y.png)\n";
    let mut out = std::ptr::null_mut();
    let st = unsafe {
        mrk_live_preview(
            s.as_ptr(),
            s.len(),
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
    let n = unsafe { mrk_preview_count(out) };
    let ds = unsafe { std::slice::from_raw_parts(mrk_preview_decorations(out), n) };
    let codes: Vec<(u32, u32)> = ds.iter().map(|d| (d.role, d.level)).collect();
    for code in [15, 16, 17, 19, 21] {
        assert!(
            codes.iter().any(|c| c.0 == code),
            "missing role {code}: {codes:?}"
        );
    }
    assert!(codes.contains(&(18, 2)), "{codes:?}");
    assert!(codes.contains(&(21, 1)));
    unsafe { mrk_preview_free(out) };
    // ABI 3 or any later, additive version.
    assert!(mrk_abi_version() >= 3);
}

#[test]
fn snippet_range_abi() {
    let s = "markright 0.1\n\n:::snippet{id=\"intro\"}\nHello é\n:::\n\n:::snippet{id=\"dup\"}\na\n:::\n:::snippet{id=\"dup\"}\nb\n:::\n";
    let call = |id: &str| {
        let mut r = MrkRange::default();
        let st =
            unsafe { mrk_snippet_range(s.as_ptr(), s.len(), 1, id.as_ptr(), id.len(), &mut r) };
        (st, r)
    };
    let (st, r) = call("intro");
    assert_eq!(st, MRK_STATUS_OK);
    let units: Vec<u16> = s.encode_utf16().collect();
    assert_eq!(
        String::from_utf16(&units[r.start as usize..r.end as usize]).unwrap(),
        "Hello é\n"
    );
    assert_eq!(call("dup").0, MRK_STATUS_NOT_FOUND);
    assert_eq!(call("missing").0, MRK_STATUS_NOT_FOUND);
    let mut r = MrkRange::default();
    let st = unsafe { mrk_snippet_range(s.as_ptr(), s.len(), 1, std::ptr::null(), 0, &mut r) };
    assert_eq!(st, MRK_STATUS_INVALID_ARGUMENT);
    let bad = [0xffu8];
    let st = unsafe { mrk_snippet_range(bad.as_ptr(), 1, 1, b"x".as_ptr(), 1, &mut r) };
    assert_eq!(st, MRK_STATUS_INVALID_ARGUMENT);
}

#[test]
fn c_header_declares_abi3() {
    let header = include_str!("../../bridge/apple/include/markright_core.h");
    for line in [
        "#define MRK_STATUS_NOT_FOUND 7",
        "#define MRK_ROLE_TABLE_PIPE 15",
        "#define MRK_ROLE_TABLE_HEADER 16",
        "#define MRK_ROLE_TABLE_DELIMITER 17",
        "#define MRK_ROLE_TABLE_PAD 18",
        "#define MRK_ROLE_IMAGE_TARGET 19",
        "#define MRK_ROLE_INCLUDE_TARGET 20",
        "#define MRK_ROLE_MEDIA_BLOCK 21",
        "int32_t mrk_snippet_range(",
    ] {
        assert!(header.contains(line), "header is missing `{line}`");
    }
}
