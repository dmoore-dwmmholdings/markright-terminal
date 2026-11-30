//! MRK-69: one parse per request and incremental restyle.
//!
//! The host model below behaves like `NSTextStorage`: attributes move with
//! the characters on an edit, and new characters get unknown attributes.
//! After each update the host restyles only the reported ranges. The test
//! checks that the result always equals a full restyle.

use markright_core::ffi::*;
use markright_core::{
    Decoration, DocumentKind, EditHint, Mode, PreviewOptions, PreviewSession, Role, live_preview,
};

/// Attributes of one UTF-16 unit: the roles that cover it, in projection
/// order. `None` is "not styled yet" (a new character).
type Cell = Option<Vec<Role>>;

fn styled(len16: usize, decorations: &[Decoration], cells: &mut [Cell], range: (usize, usize)) {
    for cell in &mut cells[range.0..range.1] {
        *cell = Some(vec![]);
    }
    for d in decorations {
        let (a, b) = (
            d.span.utf16_start.max(range.0),
            d.span.utf16_end.min(range.1),
        );
        for cell in cells.iter_mut().take(b.min(len16)).skip(a) {
            cell.as_mut().expect("reset above").push(d.role);
        }
    }
}

struct Host {
    text: String,
    cells: Vec<Cell>,
    session: PreviewSession,
    kind: DocumentKind,
    mode: Mode,
    /// The hull of edited ranges since the last update, as text storage
    /// reports them. `None` when the host does not track edits.
    pending: Option<(usize, usize)>,
    track: bool,
    restyled: usize,
}

fn u16len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn byte_at(s: &str, u: usize) -> usize {
    markright_core::live_preview::byte_of_utf16(s, u).expect("boundary")
}

impl Host {
    fn new(text: &str, track: bool) -> Host {
        let mut h = Host {
            text: text.to_owned(),
            cells: vec![None; u16len(text)],
            session: PreviewSession::new(),
            kind: DocumentKind::Markright,
            mode: Mode::Live,
            pending: None,
            track,
            restyled: 0,
        };
        h.update(0);
        h
    }

    /// Replace `del` UTF-16 units at `at` with `insert`.
    fn edit(&mut self, at: usize, del: usize, insert: &str) {
        let (s, e) = (byte_at(&self.text, at), byte_at(&self.text, at + del));
        self.text.replace_range(s..e, insert);
        let n = u16len(insert);
        self.cells
            .splice(at..at + del, std::iter::repeat_n(None, n));
        // Text storage reports the edited range in new coordinates; move an
        // earlier pending range by this edit, then take the hull.
        let delta = n as isize - del as isize;
        let shift = |x: usize| {
            if x <= at {
                x
            } else if x >= at + del {
                (x as isize + delta) as usize
            } else {
                at + n
            }
        };
        self.pending = Some(match self.pending {
            None => (at, at + n),
            Some((a, b)) => (shift(a).min(at), shift(b).max(at + n)),
        });
    }

    fn update(&mut self, caret: usize) -> markright_core::Restyle {
        let options = PreviewOptions {
            mode: self.mode,
            ..PreviewOptions::default()
        };
        let hint = if self.track {
            self.pending.map(|(start, end)| EditHint { start, end })
        } else {
            None
        };
        self.pending = None;
        let (preview, restyle) = self
            .session
            .update(
                &self.text,
                self.kind,
                (caret, caret),
                options,
                hint,
                &|| false,
            )
            .expect("update");
        let len16 = u16len(&self.text);
        for &r in &restyle.ranges {
            styled(len16, &restyle.changed, &mut self.cells, r);
            self.restyled += r.1 - r.0;
        }
        let mut want = vec![None; len16];
        styled(len16, &preview.decorations, &mut want, (0, len16));
        assert_eq!(
            self.cells, want,
            "incremental restyle differs from a full one for {:?}",
            self.text
        );
        // The stateless entry point agrees with the session.
        let alone = live_preview(&self.text, self.kind, (caret, caret), options, &|| false)
            .expect("preview");
        assert_eq!(alone, preview);
        restyle
    }
}

fn fixture(sections: usize) -> String {
    let mut s = String::from("# Fixture\n\n");
    for i in 0..sections {
        s.push_str(&format!(
            "## Part {i} café\n\nText *em* **strong** `code` [link](x.md) ![alt](y.png) 😀.\n\
             Line two __more__ <b>tag</b>.\n\n| a | b |\n| - | - |\n| {i} | 2 |\n\n\
             ```js\nlet x = '**no**';\n```\n\n::include{{src=\"p{i}.mrk\"}}\n\nSetext\n---\n\n"
        ));
    }
    s
}

#[test]
fn typing_in_the_middle_restyles_a_small_range() {
    for track in [true, false] {
        let text = fixture(20);
        let mut h = Host::new(&text, track);
        let start = u16len(&text[..text.find("## Part 10").unwrap()]);
        h.restyled = 0;
        let typed = "Hello *world* and **more** `x` ";
        for (i, c) in typed.chars().enumerate() {
            h.edit(start + i, 0, &c.to_string());
            let r = h.update(start + i + 1);
            assert!(!r.full);
        }
        let per_key = h.restyled / typed.len();
        assert!(
            per_key < u16len(&h.text) / 20,
            "restyled {per_key} units per key of {}",
            u16len(&h.text)
        );
        for _ in 0..10 {
            let at = start + 5;
            h.edit(at - 1, 1, "");
            h.update(at - 1);
        }
    }
}

#[test]
fn ambiguous_insertions_and_deletions_are_restyled() {
    for track in [true, false] {
        // Typing `a` at 2 in `**aa**` reads like typing it at 4.
        let mut h = Host::new("**aa** x\n\n`bb` *cc*", track);
        h.edit(2, 0, "a");
        h.update(3);
        h.edit(13, 0, "b");
        h.update(14);
        h.edit(2, 1, "");
        h.update(2);
        // Duplicate a line, as a paste would.
        let line = "- *item*\n";
        let mut h = Host::new(&format!("{line}{line}"), track);
        h.edit(0, 0, line);
        h.update(0);
    }
}

#[test]
fn caret_moves_restyle_only_the_old_and_new_active_units() {
    let text = fixture(30);
    let mut h = Host::new(&text, true);
    let len = u16len(&text);
    let near_end = u16len(&text[..text.find("## Part 29").unwrap()]) + 5;
    let r = h.update(near_end);
    assert!(r.ranges.len() >= 2, "two separate ranges: {:?}", r.ranges);
    let total: usize = r.ranges.iter().map(|r| r.1 - r.0).sum();
    assert!(total < len / 10, "restyled {total} of {len}");
    h.update(0);
}

#[test]
fn a_replaced_string_is_restyled_through_the_hint() {
    let text = fixture(3);
    let mut h = Host::new(&text, true);
    // The host replaces the whole string with nearly the same text. Every
    // character gets new attributes, though only one differs.
    let len = u16len(&h.text);
    let new = h.text.replacen("Part 1", "Part X", 1);
    h.edit(0, len, &new);
    let r = h.update(0);
    assert_eq!(r.ranges, vec![(0, u16len(&new))]);
}

#[test]
fn mode_kind_reset_and_errors_force_a_full_restyle() {
    let mut h = Host::new(&fixture(2), true);
    h.mode = Mode::Reading;
    assert!(h.update(0).full);
    assert!(!h.update(0).full);
    h.kind = DocumentKind::Markdown;
    assert!(h.update(0).full);
    h.session.reset();
    assert!(h.update(0).full);
    let options = PreviewOptions::default();
    let bad = h
        .session
        .update(&h.text, h.kind, (5, 2), options, None, &|| false);
    assert!(bad.is_err());
    h.mode = Mode::Live;
    assert!(h.update(0).full);
    // Same text, same caret: nothing to restyle.
    let r = h.update(0);
    assert!(r.ranges.is_empty() && r.changed.is_empty() && !r.full);
}

/// Deterministic random edits: inserts, deletes, replacements and caret
/// moves, with and without edit tracking.
#[test]
fn random_edits_match_a_full_restyle() {
    random_edits(
        &fixture(2),
        "ab *_`[]()!#|-~:<>\n\né😀",
        &[(1, true), (2, false), (3, true), (4, false)],
    );
}

/// A Markright document with tables (GFM, typed, wide, escaped pipes),
/// several images per block, an image in a cell and includes (MRK-70).
fn media_fixture() -> String {
    let mut s = String::from("markright 0.1\n\n# Media\n\n");
    for i in 0..2 {
        s.push_str(&format!(
            "![a](a{i}.png) and ![b](<b {i}.png> \"t\") ![c][r]\n\n\
             | Name | Quantity | Note |\n| :-- | --: | - |\n| **Apple** | {i} | x \\| y |\n\
             | Kiwi fruit, very wide | 12 | ![i](cell.png) |\n\n\
             ```markright-table id=\"t{i}\" columns=\"name:string,qty:integer\"\n\
             | name | qty |\n| --- | --: |\n| apple | 3 |\n| fig | 120 |\n```\n\n\
             :::snippet{{id=\"s{i}\"}}\nSnippet *text*.\n:::\n\n\
             ::include{{src=\"parts/p{i}.mrk#snippet=s{i}\" headingOffset=\"1\"}}\n\n\
             > a | b\n> - | -\n> `c|d` | e\n\n"
        ));
    }
    s.push_str("[r]: r.png\n");
    s
}

#[test]
fn random_media_edits_match_a_full_restyle() {
    let text = media_fixture();
    // The fixture is valid where it starts: both typed tables are grids.
    let p = live_preview(
        &text,
        DocumentKind::Markright,
        (0, 0),
        PreviewOptions {
            mode: Mode::Reading,
            ..PreviewOptions::default()
        },
        &|| false,
    )
    .unwrap();
    for role in [
        Role::TableHeader,
        Role::ImageTarget,
        Role::IncludeTarget,
        Role::MediaBlock(2),
    ] {
        assert!(p.decorations.iter().any(|d| d.role == role), "{role:?}");
    }
    random_edits(
        &text,
        "ab |\\\"-:!()[]<>`*\n é",
        &[(5, true), (6, false), (7, true), (8, false)],
    );
}

fn random_edits(start: &str, alphabet: &str, seeds: &[(u64, bool)]) {
    let alphabet: Vec<char> = alphabet.chars().collect();
    for &(seed, track) in seeds {
        let mut x = seed;
        let mut next = |n: usize| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((x >> 33) as usize) % n.max(1)
        };
        let mut h = Host::new(start, track);
        for _ in 0..300 {
            let len = u16len(&h.text);
            let units: Vec<u16> = h.text.encode_utf16().collect();
            let boundary = |u: usize| u == units.len() || !(0xDC00..0xE000).contains(&units[u]);
            let mut at = next(len + 1);
            while !boundary(at) {
                at -= 1;
            }
            let op = next(if track { 4 } else { 3 });
            let caret = match op {
                0 | 1 => {
                    let mut s = String::new();
                    for _ in 0..1 + next(3) {
                        s.push(alphabet[next(alphabet.len())]);
                    }
                    h.edit(at, 0, &s);
                    at + u16len(&s)
                }
                2 => {
                    let mut end = (at + 1 + next(4)).min(len);
                    while !boundary(end) {
                        end += 1;
                    }
                    h.edit(at, end - at, "");
                    at
                }
                _ => {
                    let mut end = (at + next(6)).min(len);
                    while !boundary(end) {
                        end += 1;
                    }
                    h.edit(at, end - at, "**z**");
                    at + 5
                }
            };
            h.update(caret);
            if next(4) == 0 {
                let mut c = next(u16len(&h.text) + 1);
                let units: Vec<u16> = h.text.encode_utf16().collect();
                while c < units.len() && (0xDC00..0xE000).contains(&units[c]) {
                    c -= 1;
                }
                h.update(c);
            }
        }
    }
}

#[test]
fn session_abi_round_trip() {
    assert_eq!(mrk_abi_version(), 3);
    let session = mrk_session_new();
    assert!(!session.is_null());
    let mut text = String::from("Some *emphasis* here.\n\nAnd **strong**.\n");
    let update = |text: &str, caret: u32, edit: (u32, u32), out: &mut *mut MrkPreview| unsafe {
        mrk_session_update(
            session,
            text.as_ptr(),
            text.len(),
            1,
            1,
            caret,
            caret,
            edit.0,
            edit.1,
            None,
            std::ptr::null_mut(),
            out,
        )
    };
    let mut out = std::ptr::null_mut();
    assert_eq!(
        update(&text, 0, (MRK_NO_EDIT, MRK_NO_EDIT), &mut out),
        MRK_STATUS_OK
    );
    unsafe {
        assert!(mrk_preview_is_full(out));
        assert_eq!(mrk_preview_range_count(out), 1);
        let r = *mrk_preview_ranges(out);
        assert_eq!((r.start, r.end), (0, u16len(&text) as u32));
        assert_eq!(mrk_preview_changed_count(out), mrk_preview_count(out));
        mrk_preview_free(out);
    }
    text.insert(30, 'x');
    assert_eq!(update(&text, 31, (30, 31), &mut out), MRK_STATUS_OK);
    unsafe {
        assert!(!mrk_preview_is_full(out));
        let n = mrk_preview_range_count(out);
        assert!(n >= 1);
        let ranges = std::slice::from_raw_parts(mrk_preview_ranges(out), n);
        assert!(
            ranges
                .iter()
                .all(|r| r.start < r.end && r.end <= u16len(&text) as u32)
        );
        assert!(ranges.iter().any(|r| r.start <= 30 && 31 <= r.end));
        assert!(mrk_preview_changed_count(out) <= mrk_preview_count(out));
        mrk_preview_free(out);
    }
    // A half-set hint, a reversed hint and a null session are refused.
    assert_eq!(
        update(&text, 0, (3, MRK_NO_EDIT), &mut out),
        MRK_STATUS_INVALID_ARGUMENT
    );
    assert!(out.is_null());
    assert_eq!(
        update(&text, 0, (4, 3), &mut out),
        MRK_STATUS_INVALID_ARGUMENT
    );
    let st = unsafe {
        mrk_session_update(
            std::ptr::null_mut(),
            text.as_ptr(),
            text.len(),
            1,
            1,
            0,
            0,
            MRK_NO_EDIT,
            MRK_NO_EDIT,
            None,
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_INVALID_ARGUMENT);
    // An error resets the session: the next update is full.
    assert_eq!(
        update(&text, 9999, (MRK_NO_EDIT, MRK_NO_EDIT), &mut out),
        MRK_STATUS_INVALID_SELECTION
    );
    assert_eq!(
        update(&text, 0, (MRK_NO_EDIT, MRK_NO_EDIT), &mut out),
        MRK_STATUS_OK
    );
    unsafe {
        assert!(mrk_preview_is_full(out));
        mrk_preview_free(out);
        mrk_session_reset(session);
        mrk_session_reset(std::ptr::null_mut());
        mrk_session_free(session);
        mrk_session_free(std::ptr::null_mut());
    }
    // A stateless result reports the whole source.
    let mut out = std::ptr::null_mut();
    let st = unsafe {
        mrk_live_preview(
            text.as_ptr(),
            text.len(),
            1,
            1,
            0,
            0,
            None,
            std::ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(st, MRK_STATUS_OK);
    unsafe {
        assert!(mrk_preview_is_full(out));
        assert_eq!(mrk_preview_changed(out), mrk_preview_decorations(out));
        mrk_preview_free(out);
        assert_eq!(mrk_preview_range_count(std::ptr::null()), 0);
        assert!(mrk_preview_ranges(std::ptr::null()).is_null());
        assert!(!mrk_preview_is_full(std::ptr::null()));
    }
}

#[test]
fn c_header_declares_the_session_abi() {
    let header = include_str!("../../bridge/apple/include/markright_core.h");
    for name in [
        "#define MRK_ABI_VERSION 3",
        "#define MRK_NO_EDIT UINT32_MAX",
        "typedef struct MrkRange",
        "mrk_preview_range_count(",
        "mrk_preview_ranges(",
        "mrk_preview_is_full(",
        "mrk_preview_changed_count(",
        "mrk_preview_changed(",
        "mrk_session_new(",
        "mrk_session_reset(",
        "mrk_session_free(",
        "mrk_session_update(",
    ] {
        assert!(header.contains(name), "header is missing `{name}`");
    }
}
