//! Live-preview projection (MRK-20 / MRK-R8).
//!
//! The editor keeps the exact source as its text. This module never changes
//! that text. It returns an *active unit* (the source that stays literal
//! around the caret or selection) and a list of *decorations* for everything
//! else. A native editor applies decorations as display attributes only, so
//! the caret, the selection, undo and IME composition keep working on the
//! unchanged source. That is how "no cursor jumps" holds by construction:
//! a transition between source and preview changes attributes, never text or
//! offsets.
//!
//! Rules (ADR 0002 editor source contract, format 0.1):
//! - Live mode: the active unit is every physical line the selection touches
//!   (half-open; a selection that ends at the start of a line does not touch
//!   that line). It grows to the minimum enclosing syntax unit when a
//!   multi-line construct needs it: fenced and indented code (this includes
//!   `markright-data`, `markright-table` and `markright-js` fences), GFM
//!   tables, HTML blocks, setext headings, snippet opener/closer lines and any
//!   inline construct (emphasis, link, image, code span) that crosses a line.
//!   Nothing inside the active unit is decorated.
//! - Reading mode: no active unit; everything is decorated.
//! - Source mode: no decorations.
//! - A syntax marker is hidden only when its bytes were checked to be the
//!   expected delimiter characters. Anything unexpected stays visible.
//! - Raw HTML, includes and scripts are never interpreted here: they get a
//!   literal role and keep all their source visible.
//! - Tables (MRK-70): a GFM table, and the body of a valid `markright-table`
//!   block, get grid roles: header and delimiter rows, checked pipes, and a
//!   pad after the last character of each cell so the pipes line up. Widths
//!   count visible characters (hidden syntax does not count); wide and
//!   emoji characters count as one column.
//! - Images and includes (MRK-70): the core marks the verified target bytes
//!   and the block a host may follow with a preview. It never reads a file
//!   or a URL; the host resolves targets inside the document's collection.
//! - Limits are reported as errors; nothing is cut.

use crate::document::{Document, ExtensionKind, ParseError, ParseOptions};
use crate::profile::DocumentKind;
use crate::source::{LineIndex, Span, utf16_offset};
use comrak::nodes::{AstNode, NodeValue};
use std::fmt;

/// Editing mode (MRK-R8: explicit source and reading modes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Literal source everywhere. No decorations.
    Source,
    /// Preview everywhere except the active unit.
    Live,
    /// Preview everywhere. No active unit.
    Reading,
}

/// What a decoration means. A native editor maps roles to attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// Delimiter bytes (for example `**`, `[`, `](url)`, `# `) that the
    /// preview hides. Checked before it is emitted.
    Syntax,
    Emphasis,
    Strong,
    Strikethrough,
    /// Inline code content.
    Code,
    /// Link text. Destinations are never exposed as actions here.
    Link,
    /// Image alt text. Images are not loaded by the core.
    Image,
    /// ATX or setext heading content, with its level 1-6.
    Heading(u8),
    /// A fence line of a fenced code block. Kept visible, styled as syntax.
    FenceMarker,
    /// Body of a fenced or indented code block.
    CodeBlock,
    /// A GFM table or a valid `markright-table` body, shown as a grid:
    /// monospaced, with the roles below on its rows.
    Table,
    /// One unescaped `|` cell separator of a table row.
    TablePipe,
    /// The header row of a table.
    TableHeader,
    /// The delimiter row of a table (`| --- | :-: |`).
    TableDelimiter,
    /// Extra space after this one character, in columns of the monospaced
    /// advance, so the next pipe lines up with its column (MRK-70).
    TablePad(u16),
    /// Raw HTML (block or inline), shown as escaped literal text.
    Html,
    /// A Markright directive (include, file card, snippet marker, data,
    /// typed table or script fence), shown as inert literal source.
    Directive,
    /// A thematic break.
    Rule,
    /// The destination of an inline image, checked to equal the parsed URL.
    /// The host may resolve it inside the document's collection; the core
    /// never loads it.
    ImageTarget,
    /// The `src` value of an include directive, checked byte for byte.
    IncludeTarget,
    /// The lines of a block that the host may follow with this many media
    /// previews (1-8): the block's image targets in order, or one include.
    /// The core only reserves the place; it never reads the target.
    MediaBlock(u8),
}

/// Most media previews one block asks for.
pub const MAX_MEDIA_PER_BLOCK: u8 = 8;
/// Largest table pad, in columns.
pub const MAX_TABLE_PAD: u16 = 512;

/// One decoration over exact source coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoration {
    pub span: Span,
    pub role: Role,
}

/// Why the active unit is larger than the touched lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveKind {
    /// Only the touched physical lines.
    Lines,
    /// Grown to an inline construct that crosses a line.
    Inline,
    /// Grown to a fenced or indented code block.
    CodeBlock,
    /// Grown to a GFM table.
    Table,
    /// Grown to an HTML block.
    Html,
    /// Grown to a setext heading.
    Heading,
    /// Grown to a Markright directive unit (data, typed table or script
    /// fence; include line; snippet marker line).
    Directive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveUnit {
    pub span: Span,
    pub kind: ActiveKind,
}

#[derive(Clone, Copy, Debug)]
pub struct PreviewOptions {
    pub mode: Mode,
    pub parse: ParseOptions,
    /// Maximum decorations. Over it, the call fails; it never truncates.
    pub max_decorations: usize,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        PreviewOptions {
            mode: Mode::Live,
            parse: ParseOptions::default(),
            max_decorations: 1_000_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewError {
    TooLarge {
        bytes: usize,
        limit: usize,
    },
    Cancelled,
    /// The selection is out of range, reversed or splits a UTF-16 pair.
    InvalidSelection {
        start: usize,
        end: usize,
    },
    TooManyDecorations {
        limit: usize,
    },
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PreviewError::TooLarge { bytes, limit } => write!(
                f,
                "Preview is off: the document is {bytes} bytes, over the {limit}-byte limit. \
                 The source is unchanged."
            ),
            PreviewError::Cancelled => write!(f, "Preview was cancelled. The source is unchanged."),
            PreviewError::InvalidSelection { start, end } => write!(
                f,
                "Preview is off: the selection {start}..{end} is not a valid range in this source."
            ),
            PreviewError::TooManyDecorations { limit } => write!(
                f,
                "Preview is off: the document needs more than {limit} preview ranges. \
                 The source is unchanged."
            ),
        }
    }
}

impl std::error::Error for PreviewError {}

impl From<ParseError> for PreviewError {
    fn from(e: ParseError) -> Self {
        match e {
            ParseError::TooLarge { bytes, limit } => PreviewError::TooLarge { bytes, limit },
            ParseError::Cancelled => PreviewError::Cancelled,
        }
    }
}

/// The projection for one source and selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LivePreview {
    pub mode: Mode,
    /// `None` in source and reading modes.
    pub active: Option<ActiveUnit>,
    /// Sorted by start, non-overlapping for `Syntax`; style roles may nest
    /// (for example `Strong` inside `Link`).
    pub decorations: Vec<Decoration>,
}

/// Build the projection. `selection` is a zero-based, half-open UTF-16 range
/// (`start <= end`); a caret is `start == end`.
pub fn live_preview(
    source: &str,
    kind: DocumentKind,
    selection: (usize, usize),
    options: PreviewOptions,
    should_cancel: &dyn Fn() -> bool,
) -> Result<LivePreview, PreviewError> {
    if source.len() > options.parse.max_bytes {
        return Err(PreviewError::TooLarge {
            bytes: source.len(),
            limit: options.parse.max_bytes,
        });
    }
    let sel = byte_selection(source, selection)?;
    if options.mode == Mode::Source {
        return Ok(LivePreview {
            mode: Mode::Source,
            active: None,
            decorations: vec![],
        });
    }
    // One parse per request (MRK-69). Extensions (include, snippet, data,
    // table, script) come from the production recognizer, run on the same
    // tree, so the preview never disagrees with it.
    let arena = comrak::Arena::new();
    let root =
        comrak::try_parse_document(&arena, source, &crate::baseline_options(), should_cancel)
            .map_err(|_| PreviewError::Cancelled)?;
    let doc = Document::from_root(source, kind, options.parse, root);
    if should_cancel() {
        return Err(PreviewError::Cancelled);
    }
    let index = LineIndex::new(source);

    let mut p = Projector {
        source,
        index: &index,
        units: vec![],
        out: vec![],
    };
    p.collect_units(root, &doc);
    if should_cancel() {
        return Err(PreviewError::Cancelled);
    }
    let active = match options.mode {
        Mode::Live => Some(p.active_unit(sel)),
        _ => None,
    };
    let skip = active.map(|a| (a.span.start, a.span.end));
    p.decorate(root, &doc, skip, options.max_decorations, should_cancel)?;
    let mut decorations = p.out;
    decorations.sort_by_key(|d| (d.span.start, std::cmp::Reverse(d.span.end)));
    Ok(LivePreview {
        mode: options.mode,
        active,
        decorations,
    })
}

fn byte_selection(
    source: &str,
    (start, end): (usize, usize),
) -> Result<(usize, usize), PreviewError> {
    let bad = PreviewError::InvalidSelection { start, end };
    if start > end {
        return Err(bad);
    }
    let s = byte_of_utf16(source, start).ok_or_else(|| bad.clone())?;
    let e = byte_of_utf16(source, end).ok_or(bad)?;
    Ok((s, e))
}

/// Byte offset of a UTF-16 offset, or `None` when it is past the end or
/// inside a surrogate pair.
pub fn byte_of_utf16(source: &str, utf16: usize) -> Option<usize> {
    let mut u = 0;
    for (b, c) in source.char_indices() {
        if u == utf16 {
            return Some(b);
        }
        u += c.len_utf16();
        if u > utf16 {
            return None;
        }
    }
    (u == utf16).then_some(source.len())
}

/// A multi-line unit the active range must take whole.
#[derive(Clone, Copy)]
struct Unit {
    start: usize,
    end: usize,
    kind: ActiveKind,
}

/// Is `(s, e)` inside one of `intervals`? `intervals` is sorted by start and
/// `reach[i]` is the largest end among `intervals[..=i]`.
fn contained(intervals: &[(usize, usize)], reach: &[usize], (s, e): (usize, usize)) -> bool {
    let i = intervals.partition_point(|&(a, _)| a <= s);
    i > 0 && reach[i - 1] >= e
}

fn reach_of(intervals: &[(usize, usize)]) -> Vec<usize> {
    let mut m = 0;
    intervals
        .iter()
        .map(|&(_, b)| {
            m = m.max(b);
            m
        })
        .collect()
}

struct Projector<'s, 'i> {
    source: &'s str,
    index: &'i LineIndex,
    units: Vec<Unit>,
    out: Vec<Decoration>,
}

impl<'s> Projector<'s, '_> {
    fn span(&self, start: usize, end: usize) -> Span {
        self.index.span(self.source, start, end)
    }

    fn range<'a>(&self, node: &'a AstNode<'a>) -> Option<(usize, usize)> {
        self.index
            .byte_range(self.source, node.data.borrow().sourcepos)
    }

    /// Range without trailing line endings (Comrak block ends may include
    /// the final newline of a code block).
    fn trimmed(&self, (s, mut e): (usize, usize)) -> (usize, usize) {
        let b = self.source.as_bytes();
        while e > s && (b[e - 1] == b'\n' || b[e - 1] == b'\r') {
            e -= 1;
        }
        (s, e)
    }

    fn spans_lines(&self, (s, e): (usize, usize)) -> bool {
        e > s && self.index.line_of(s) != self.index.line_of(e - 1)
    }

    fn collect_units<'a>(&mut self, root: &'a AstNode<'a>, doc: &Document) {
        for node in root.descendants() {
            let Some(r) = self.range(node) else { continue };
            let r = self.trimmed(r);
            let kind = match &node.data.borrow().value {
                NodeValue::CodeBlock(_) => Some(ActiveKind::CodeBlock),
                NodeValue::Table(_) => Some(ActiveKind::Table),
                NodeValue::HtmlBlock(_) => Some(ActiveKind::Html),
                NodeValue::Heading(h) if h.setext => Some(ActiveKind::Heading),
                NodeValue::Emph
                | NodeValue::Strong
                | NodeValue::Strikethrough
                | NodeValue::Code(_)
                | NodeValue::Link(_)
                | NodeValue::Image(_)
                | NodeValue::HtmlInline(_)
                    if self.spans_lines(r) =>
                {
                    Some(ActiveKind::Inline)
                }
                _ => None,
            };
            if let Some(kind) = kind {
                self.units.push(Unit {
                    start: r.0,
                    end: r.1,
                    kind,
                });
            }
        }
        for ext in doc.extensions() {
            let (s, e) = self.trimmed((ext.span.start, ext.span.end));
            match &ext.kind {
                // A snippet's body is ordinary Markdown and previews normally.
                // Only its opener and closer lines are directive units.
                ExtensionKind::Snippet { content, .. } => {
                    let open_end = self.line_end(s);
                    self.units.push(Unit {
                        start: s,
                        end: open_end,
                        kind: ActiveKind::Directive,
                    });
                    if content.1 < e {
                        self.units.push(Unit {
                            start: content.1,
                            end: e,
                            kind: ActiveKind::Directive,
                        });
                    }
                }
                _ => self.units.push(Unit {
                    start: s,
                    end: e,
                    kind: ActiveKind::Directive,
                }),
            }
        }
    }

    fn line_start(&self, byte: usize) -> usize {
        self.index
            .line_start(self.index.line_of(byte))
            .unwrap_or(byte)
    }

    fn line_end(&self, byte: usize) -> usize {
        self.index
            .line_range(self.source, self.index.line_of(byte))
            .map(|r| r.1)
            .unwrap_or(byte)
    }

    /// Touched lines, then grow to enclosing units until stable.
    fn active_unit(&self, (s, e): (usize, usize)) -> ActiveUnit {
        let first = self.index.line_of(s);
        // A non-empty selection ending at a line start does not touch it.
        let last_byte = if e > s { e - 1 } else { e };
        let last = self.index.line_of(last_byte).max(first);
        let mut start = self.index.line_start(first).unwrap_or(0);
        let mut end = self
            .index
            .line_range(self.source, last)
            .map(|r| r.1)
            .unwrap_or(self.source.len());
        let mut kind = ActiveKind::Lines;
        loop {
            let mut grew = false;
            for u in &self.units {
                // Touch test is inclusive at both ends, so a caret at the end
                // of a fence line or table row still takes the whole unit.
                let touches = u.start <= end && u.end >= start;
                if !touches {
                    continue;
                }
                if u.start < start || u.end > end {
                    grew = true;
                    start = start.min(u.start);
                    end = end.max(u.end);
                }
                if rank(u.kind) > rank(kind) {
                    kind = u.kind;
                }
            }
            if !grew {
                break;
            }
            // Widen to whole lines after growth.
            start = self.line_start(start);
            end = self.line_end(end.max(start));
        }
        ActiveUnit {
            span: self.span(start, end),
            kind,
        }
    }

    fn push(&mut self, s: usize, e: usize, role: Role) {
        if e > s {
            let span = self.span(s, e);
            self.out.push(Decoration { span, role });
        }
    }

    fn children_range<'a>(&self, node: &'a AstNode<'a>) -> Option<(usize, usize)> {
        let mut r: Option<(usize, usize)> = None;
        for c in node.children() {
            if let Some((s, e)) = self.range(c) {
                r = Some(match r {
                    None => (s, e),
                    Some((a, b)) => (a.min(s), b.max(e)),
                });
            }
        }
        r
    }

    /// Emit hidden markers around `content` inside `outer` when both markers
    /// pass their checks; otherwise emit nothing and return false.
    fn markers(
        &mut self,
        outer: (usize, usize),
        content: (usize, usize),
        open_ok: impl Fn(&str) -> bool,
        close_ok: impl Fn(&str) -> bool,
    ) -> bool {
        let (s, e) = outer;
        let (cs, ce) = content;
        if !(s <= cs && cs <= ce && ce <= e) {
            return false;
        }
        let (Some(open), Some(close)) = (self.source.get(s..cs), self.source.get(ce..e)) else {
            return false;
        };
        if !open_ok(open) || !close_ok(close) {
            return false;
        }
        self.push(s, cs, Role::Syntax);
        self.push(ce, e, Role::Syntax);
        true
    }

    fn decorate<'a>(
        &mut self,
        root: &'a AstNode<'a>,
        doc: &Document,
        skip: Option<(usize, usize)>,
        limit: usize,
        should_cancel: &dyn Fn() -> bool,
    ) -> Result<(), PreviewError> {
        let outside = |(s, e): (usize, usize)| match skip {
            None => true,
            Some((a, b)) => e < a || s > b,
        };
        // Directive extensions are literal; remember them so nodes inside
        // them get no Markdown styling.
        let mut directive: Vec<(usize, usize)> = vec![];
        // Byte ranges of the tables to lay out as grids.
        let mut tables: Vec<(usize, usize)> = vec![];
        // Blocks with image previews: block start -> (block end, count).
        let mut media: Vec<(usize, usize, u8)> = vec![];
        for ext in doc.extensions() {
            let r = self.trimmed((ext.span.start, ext.span.end));
            match &ext.kind {
                ExtensionKind::Snippet { content, .. } => {
                    let open = (r.0, self.line_end(r.0));
                    if outside(open) {
                        self.push(open.0, open.1, Role::Directive);
                    }
                    if content.1 < r.1 {
                        let close = (content.1, r.1);
                        if outside(close) {
                            self.push(close.0, close.1, Role::Directive);
                        }
                    }
                }
                ExtensionKind::Table { id, content, .. } => {
                    directive.push(r);
                    if !outside(r) {
                        continue;
                    }
                    let body = self.trimmed(*content);
                    // Only a valid typed table is a grid. An invalid one stays
                    // literal, so its errors are read against plain source.
                    if body.1 > body.0 && doc.table(id).is_ok() {
                        let open_end = self.line_end(r.0);
                        self.push(r.0, open_end, Role::FenceMarker);
                        if content.1 < r.1 {
                            self.push(content.1, r.1, Role::FenceMarker);
                        }
                        self.push(body.0, body.1, Role::Table);
                        tables.push(body);
                    } else {
                        self.push(r.0, r.1, Role::Directive);
                    }
                }
                ExtensionKind::Include { src, .. } => {
                    directive.push(r);
                    if outside(r) {
                        self.push(r.0, r.1, Role::Directive);
                        let line = &self.source[r.0..r.1];
                        if let Some(at) = line.find("src=\"") {
                            let t = r.0 + at + 5;
                            if self.source.get(t..t + src.len()) == Some(src.as_str())
                                && self.source.as_bytes().get(t + src.len()) == Some(&b'"')
                            {
                                self.push(t, t + src.len(), Role::IncludeTarget);
                                self.push(r.0, r.1, Role::MediaBlock(1));
                            }
                        }
                    }
                }
                _ => {
                    directive.push(r);
                    if outside(r) {
                        self.push(r.0, r.1, Role::Directive);
                    }
                }
            }
        }
        directive.sort_unstable();
        let directive_reach = reach_of(&directive);
        let in_directive = |r: (usize, usize)| contained(&directive, &directive_reach, r);

        for (n, node) in root.descendants().enumerate() {
            if n % 1024 == 0 && should_cancel() {
                return Err(PreviewError::Cancelled);
            }
            if self.out.len() > limit {
                return Err(PreviewError::TooManyDecorations { limit });
            }
            let Some(raw) = self.range(node) else {
                continue;
            };
            let r = self.trimmed(raw);
            if !outside(r) || in_directive(r) {
                continue;
            }
            let data = node.data.borrow();
            match &data.value {
                NodeValue::Emph => {
                    if let Some(c) = self.children_range(node) {
                        let d =
                            |m: &str| !m.is_empty() && m.bytes().all(|b| b == b'*' || b == b'_');
                        self.markers(r, c, d, d);
                    }
                    self.push(r.0, r.1, Role::Emphasis);
                }
                NodeValue::Strong => {
                    if let Some(c) = self.children_range(node) {
                        let d = |m: &str| m.len() >= 2 && m.bytes().all(|b| b == b'*' || b == b'_');
                        self.markers(r, c, d, d);
                    }
                    self.push(r.0, r.1, Role::Strong);
                }
                NodeValue::Strikethrough => {
                    if let Some(c) = self.children_range(node) {
                        let d = |m: &str| !m.is_empty() && m.bytes().all(|b| b == b'~');
                        self.markers(r, c, d, d);
                    }
                    self.push(r.0, r.1, Role::Strikethrough);
                }
                NodeValue::Code(_) => {
                    let text = &self.source[r.0..r.1];
                    let open = text.bytes().take_while(|&b| b == b'`').count();
                    let close = text.bytes().rev().take_while(|&b| b == b'`').count();
                    if open > 0 && open == close && text.len() > 2 * open {
                        self.push(r.0, r.0 + open, Role::Syntax);
                        self.push(r.1 - close, r.1, Role::Syntax);
                        self.push(r.0 + open, r.1 - close, Role::Code);
                    } else {
                        self.push(r.0, r.1, Role::Code);
                    }
                }
                NodeValue::Link(_) => match self.children_range(node) {
                    Some(c) if c != r => {
                        let ok = self.markers(
                            r,
                            c,
                            |m| m == "[" || m == "<",
                            |m| m.starts_with(']') || m == ">",
                        );
                        let role_range = if ok { c } else { r };
                        self.push(role_range.0, role_range.1, Role::Link);
                    }
                    // Bare extended autolink: no markers.
                    _ => self.push(r.0, r.1, Role::Link),
                },
                NodeValue::Image(link) => match self.children_range(node) {
                    Some(c) => {
                        let ok = self.markers(r, c, |m| m == "![", |m| m.starts_with(']'));
                        let role_range = if ok { c } else { r };
                        self.push(role_range.0, role_range.1, Role::Image);
                        if ok && let Some(t) = self.image_target((c.1, r.1), &link.url) {
                            self.push(t.0, t.1, Role::ImageTarget);
                            if let Some(b) = self.media_block(node)
                                && outside(b)
                            {
                                match media.last_mut() {
                                    Some(m) if m.0 == b.0 => {
                                        m.2 = (m.2 + 1).min(MAX_MEDIA_PER_BLOCK)
                                    }
                                    _ => media.push((b.0, b.1, 1)),
                                }
                            }
                        }
                    }
                    // Empty alt text: keep the whole source visible.
                    None => self.push(r.0, r.1, Role::Image),
                },
                NodeValue::HtmlInline(_) | NodeValue::HtmlBlock(_) => {
                    self.push(r.0, r.1, Role::Html)
                }
                NodeValue::Heading(h) => {
                    let level = h.level.clamp(1, 6);
                    match self.children_range(node) {
                        Some(c) if !h.setext => {
                            let ok = self.markers(
                                r,
                                c,
                                |m| {
                                    let t = m.trim_end_matches([' ', '\t']);
                                    let t = t.trim_start_matches(' ');
                                    !t.is_empty() && t.bytes().all(|b| b == b'#')
                                },
                                |m| m.bytes().all(|b| b == b'#' || b == b' ' || b == b'\t'),
                            );
                            let role_range = if ok { c } else { r };
                            self.push(role_range.0, role_range.1, Role::Heading(level));
                        }
                        Some(c) => {
                            // Setext: hide the underline line, keep the text.
                            let under = self.line_start(r.1.saturating_sub(1).max(r.0));
                            let u = &self.source[under..r.1];
                            let t = u.trim_matches([' ', '\t']);
                            if under > c.1
                                && !t.is_empty()
                                && (t.bytes().all(|b| b == b'=') || t.bytes().all(|b| b == b'-'))
                            {
                                self.push(under, r.1, Role::Syntax);
                            }
                            self.push(c.0, c.1, Role::Heading(level));
                        }
                        None => self.push(r.0, r.1, Role::Heading(level)),
                    }
                }
                NodeValue::CodeBlock(cb) => {
                    if cb.fenced {
                        let first_end = self.line_end(r.0);
                        self.push(r.0, first_end, Role::FenceMarker);
                        let last_start = self.line_start(r.1.max(r.0));
                        let has_closer = cb.closed && last_start > first_end;
                        if has_closer {
                            self.push(last_start, r.1, Role::FenceMarker);
                        }
                        let next_line = self.index.line_of(r.0) + 1;
                        let body_start = self.index.line_start(next_line).unwrap_or(r.1).min(r.1);
                        let body_end = if has_closer { last_start } else { r.1 };
                        let body = self.trimmed((body_start.min(body_end), body_end));
                        if body.0 > first_end {
                            self.push(body.0, body.1, Role::CodeBlock);
                        }
                    } else {
                        self.push(r.0, r.1, Role::CodeBlock);
                    }
                }
                NodeValue::Table(_) => {
                    self.push(r.0, r.1, Role::Table);
                    tables.push(r);
                }
                NodeValue::ThematicBreak => self.push(r.0, r.1, Role::Rule),
                _ => {}
            }
        }
        for (s, e, n) in media {
            self.push(s, e, Role::MediaBlock(n));
        }
        // A role inside a code block would double-style literal source.
        // Table cells keep their inline roles; the grid pass counts them.
        let mut literal: Vec<(usize, usize)> = self
            .out
            .iter()
            .filter(|d| d.role == Role::CodeBlock)
            .map(|d| (d.span.start, d.span.end))
            .collect();
        literal.sort_unstable();
        let literal_reach = reach_of(&literal);
        self.out.retain(|d| {
            matches!(d.role, Role::Table | Role::CodeBlock | Role::FenceMarker)
                || !contained(&literal, &literal_reach, (d.span.start, d.span.end))
        });
        if !tables.is_empty() {
            let mut hidden: Vec<(usize, usize)> = self
                .out
                .iter()
                .filter(|d| d.role == Role::Syntax)
                .map(|d| (d.span.start, d.span.end))
                .collect();
            hidden.sort_unstable();
            for t in tables {
                if should_cancel() {
                    return Err(PreviewError::Cancelled);
                }
                self.grid(t, &hidden);
                if self.out.len() > limit {
                    return Err(PreviewError::TooManyDecorations { limit });
                }
            }
        }
        if self.out.len() > limit {
            return Err(PreviewError::TooManyDecorations { limit });
        }
        Ok(())
    }

    /// The destination bytes of an inline image when they equal the parsed
    /// URL. `close` is the source after the alt text (`](...)`). A reference
    /// image, an escaped or entity-coded destination gets `None`, so the
    /// host never guesses a target.
    fn image_target(&self, close: (usize, usize), url: &str) -> Option<(usize, usize)> {
        let text = self.source.get(close.0..close.1)?;
        let inner = text.strip_prefix("](")?.strip_suffix(')')?;
        let lead = inner.len() - inner.trim_start_matches([' ', '\t', '\n', '\r']).len();
        let rest = &inner[lead..];
        let (off, raw) = if let Some(r) = rest.strip_prefix('<') {
            (1, &r[..r.find('>')?])
        } else {
            let end = rest
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(rest.len());
            (0, &rest[..end])
        };
        if raw.is_empty() || raw != url {
            return None;
        }
        let start = close.0 + 2 + lead + off;
        Some((start, start + raw.len()))
    }

    /// The whole lines of the paragraph or heading that holds an image, or
    /// `None` when the image sits in a table cell or another inline context
    /// a preview cannot follow.
    fn media_block<'a>(&self, node: &'a AstNode<'a>) -> Option<(usize, usize)> {
        let mut at = node.parent();
        while let Some(n) = at {
            match &n.data.borrow().value {
                NodeValue::Paragraph | NodeValue::Heading(_) => {
                    let (s, e) = self.trimmed(self.range(n)?);
                    return Some((
                        self.line_start(s),
                        self.line_end(e.saturating_sub(1).max(s)),
                    ));
                }
                NodeValue::Link(_)
                | NodeValue::Emph
                | NodeValue::Strong
                | NodeValue::Strikethrough => at = n.parent(),
                _ => return None,
            }
        }
        None
    }

    /// Grid roles for the table rows in `t` (whole lines from the line of
    /// `t.0`; the first is the header, the second the delimiter row).
    /// `hidden` holds the sorted byte ranges of hidden syntax.
    fn grid(&mut self, t: (usize, usize), hidden: &[(usize, usize)]) {
        let first = self.index.line_of(t.0);
        let last = self.index.line_of(t.1.saturating_sub(1).max(t.0));
        // Container prefix (blockquote, list indent) of the first row.
        let prefix = t.0 - self.line_start(t.0);
        struct Row {
            start: usize,
            end: usize,
            /// Byte offsets of the closing pipes, in order.
            closing: Vec<usize>,
            /// Visible width of the cell before each closing pipe.
            widths: Vec<usize>,
        }
        let mut rows: Vec<Row> = vec![];
        for line in first..=last {
            let Some((ls, le)) = self.index.line_range(self.source, line) else {
                break;
            };
            let start = (ls + prefix).min(le);
            let text = &self.source[start..le];
            let end = start + text.trim_end_matches([' ', '\t']).len();
            let bytes = self.source.as_bytes();
            let mut pipes = vec![];
            let mut slashes = 0;
            for (i, &b) in bytes.iter().enumerate().take(end).skip(start) {
                if b == b'|' && slashes % 2 == 0 {
                    pipes.push(i);
                }
                slashes = if b == b'\\' { slashes + 1 } else { 0 };
            }
            let lead = self.source[start..end].trim_start_matches([' ', '\t']);
            let leading = lead.starts_with('|');
            for &p in &pipes {
                self.push(p, p + 1, Role::TablePipe);
            }
            let closing: Vec<usize> = pipes.into_iter().skip(usize::from(leading)).collect();
            let mut widths = vec![];
            let mut from = start;
            for &p in &closing {
                widths.push(self.visible((from, p), hidden));
                from = p + 1;
            }
            rows.push(Row {
                start,
                end,
                closing,
                widths,
            });
        }
        let columns = rows.iter().map(|r| r.widths.len()).max().unwrap_or(0);
        let mut max = vec![0usize; columns];
        for r in &rows {
            for (k, &w) in r.widths.iter().enumerate() {
                max[k] = max[k].max(w);
            }
        }
        for (i, r) in rows.iter().enumerate() {
            match i {
                0 => self.push(r.start, r.end, Role::TableHeader),
                1 => {
                    let row = &self.source[r.start..r.end];
                    if row.contains('-')
                        && row
                            .bytes()
                            .all(|b| matches!(b, b'|' | b':' | b'-' | b' ' | b'\t'))
                    {
                        self.push(r.start, r.end, Role::TableDelimiter);
                    }
                }
                _ => {}
            }
            for (k, &p) in r.closing.iter().enumerate() {
                let pad = max[k] - r.widths[k];
                if pad == 0 || p == r.start {
                    continue;
                }
                let before = self.source[..p]
                    .char_indices()
                    .next_back()
                    .map_or(p, |(b, _)| b);
                let pad = u16::try_from(pad).unwrap_or(u16::MAX).min(MAX_TABLE_PAD);
                self.push(before, p, Role::TablePad(pad));
            }
        }
    }

    /// Characters in `(s, e)` that are not hidden syntax.
    fn visible(&self, (s, e): (usize, usize), hidden: &[(usize, usize)]) -> usize {
        let chars = |a: usize, b: usize| self.source[a..b].chars().count();
        let mut n = chars(s, e);
        let mut k = hidden.partition_point(|h| h.1 <= s);
        while let Some(&(a, b)) = hidden.get(k) {
            if a >= e {
                break;
            }
            let (a, b) = (a.max(s), b.min(e));
            if b > a {
                n -= chars(a, b);
            }
            k += 1;
        }
        n
    }
}

fn rank(k: ActiveKind) -> u8 {
    match k {
        ActiveKind::Lines => 0,
        ActiveKind::Inline => 1,
        ActiveKind::Heading => 2,
        ActiveKind::Html => 3,
        ActiveKind::Table => 4,
        ActiveKind::CodeBlock => 5,
        ActiveKind::Directive => 6,
    }
}

/// What a host must restyle after a session update (MRK-69).
///
/// The host keeps the attributes it applied last time. Text storage moves
/// those attributes with the characters when text is edited. Outside
/// `ranges`, the moved attributes already match the new projection, so
/// the host resets and restyles only inside `ranges`, using `changed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restyle {
    /// Sorted, disjoint, non-empty UTF-16 ranges of the new source.
    pub ranges: Vec<(usize, usize)>,
    /// The decorations of the new projection that overlap `ranges`, in
    /// projection order. Apply them clipped to each range.
    pub changed: Vec<Decoration>,
    /// True when `ranges` is the whole source (first update, mode or kind
    /// change, or after `reset`).
    pub full: bool,
}

/// An edit the host saw, in UTF-16 units of the new source: the characters
/// in `start..end` are new or replaced. Text storage may reset attributes
/// over a wider range than the characters that differ (for example when a
/// host replaces the whole string), so a hint widens the restyle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditHint {
    pub start: usize,
    pub end: usize,
}

struct Applied {
    source: String,
    utf16_len: usize,
    kind: DocumentKind,
    mode: Mode,
    decorations: Vec<Decoration>,
}

/// Keeps the last projection so the next request can report only what
/// changed. One parse per update. An error resets the session, so the next
/// update after an error is a full restyle.
#[derive(Default)]
pub struct PreviewSession {
    applied: Option<Applied>,
}

impl PreviewSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the last projection. The next update is a full restyle. Call
    /// it when the host changed attributes itself.
    pub fn reset(&mut self) {
        self.applied = None;
    }

    pub fn update(
        &mut self,
        source: &str,
        kind: DocumentKind,
        selection: (usize, usize),
        options: PreviewOptions,
        hint: Option<EditHint>,
        should_cancel: &dyn Fn() -> bool,
    ) -> Result<(LivePreview, Restyle), PreviewError> {
        let previous = self.applied.take();
        let preview = live_preview(source, kind, selection, options, should_cancel)?;
        let utf16_len = utf16_len(source);
        let restyle = match previous {
            Some(old) if old.kind == kind && old.mode == options.mode => {
                incremental(&old, source, utf16_len, hint, &preview.decorations)
            }
            _ => Restyle {
                ranges: if utf16_len > 0 {
                    vec![(0, utf16_len)]
                } else {
                    vec![]
                },
                changed: preview.decorations.clone(),
                full: true,
            },
        };
        self.applied = Some(Applied {
            source: source.to_owned(),
            utf16_len,
            kind,
            mode: options.mode,
            decorations: preview.decorations.clone(),
        });
        Ok((preview, restyle))
    }
}

/// The edit between two sources as (start, old end, new end) in UTF-16.
///
/// Start from the longest common prefix and suffix. When the edit is a
/// pure insertion or deletion inside a run of repeated text (typing `a` in
/// `aa`), the text alone cannot tell where it happened, and text storage
/// moved attributes by the real position. So the edit slides over every
/// position that gives the same text, and the result covers all of them.
fn edit_between(old: &Applied, new: &str, new_len16: usize) -> (usize, usize, usize) {
    let (a, b) = (old.source.as_bytes(), new.as_bytes());
    let mut p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let max_s = a.len().min(b.len()) - p;
    let s = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(max_s)
        .take_while(|(x, y)| x == y)
        .count();
    let (old_end, mut new_end) = (a.len() - s, b.len() - s);
    // Pure insertion (`b` has extra bytes) or deletion (`a` has them).
    let (longer, k) = if old_end == p {
        (Some(b), new_end - p)
    } else if new_end == p {
        (Some(a), old_end - p)
    } else {
        (None, 0)
    };
    if let Some(t) = longer.filter(|_| k > 0) {
        let mut left = 0;
        while p > left && t[p - left - 1] == t[p - left - 1 + k] {
            left += 1;
        }
        let end = p + k;
        let mut right = 0;
        while end + right < t.len() && t[end + right] == t[end + right - k] {
            right += 1;
        }
        p -= left;
        new_end += right;
    }
    // Widen to char boundaries. Bytes before `p` and after the ends are
    // shared, so a boundary in one source is a boundary in the other.
    while !new.is_char_boundary(p) {
        p -= 1;
    }
    while !new.is_char_boundary(new_end) {
        new_end += 1;
    }
    let p16 = utf16_offset(new, p).unwrap_or(0);
    let s16 = new[new_end..].encode_utf16().count();
    (p16, old.utf16_len - s16, new_len16 - s16)
}

fn incremental(
    old: &Applied,
    source: &str,
    len16: usize,
    hint: Option<EditHint>,
    decorations: &[Decoration],
) -> Restyle {
    let (mut p, mut old_end, mut new_end) = edit_between(old, source, len16);
    if let Some(h) = hint {
        // Widen the edit to the hint. A shorter common prefix or suffix is
        // still common, so the widened edit stays consistent.
        let (hs, he) = (h.start.min(len16), h.end.min(len16));
        if hs <= he {
            let suffix = len16 - new_end;
            let suffix = suffix.min(len16 - he);
            p = p.min(hs);
            new_end = len16 - suffix;
            old_end = old.utf16_len - suffix;
        }
    }
    let delta = |x: usize| x + new_end - old_end;
    // Where an old range sits now. Characters inside the edit are new and
    // restyled anyway, so ends inside it map to the edit's bounds.
    let map = |(a, b): (usize, usize)| {
        let a = if a < p {
            a
        } else if a >= old_end {
            delta(a)
        } else {
            p
        };
        let b = if b <= p {
            b
        } else if b >= old_end {
            delta(b)
        } else {
            new_end
        };
        (a, b.max(a))
    };
    let key = |d: &Decoration| (d.span.utf16_start, d.span.utf16_end, d.role);
    let mut before: Vec<(usize, usize, Role)> = old
        .decorations
        .iter()
        .map(|d| {
            let (a, b) = map((d.span.utf16_start, d.span.utf16_end));
            (a, b, d.role)
        })
        .collect();
    let mut after: Vec<(usize, usize, Role)> = decorations.iter().map(key).collect();
    before.sort_unstable();
    after.sort_unstable();
    // Ranges whose set of covering decorations may differ.
    let mut dirty: Vec<(usize, usize)> = vec![];
    if new_end > p {
        dirty.push((p, new_end));
    }
    let (mut i, mut j) = (0, 0);
    while i < before.len() || j < after.len() {
        match (before.get(i), after.get(j)) {
            (Some(x), Some(y)) if x == y => {
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x < y => {
                dirty.push((x.0, x.1));
                i += 1;
            }
            (Some(_), Some(y)) | (None, Some(y)) => {
                dirty.push((y.0, y.1));
                j += 1;
            }
            (Some(x), None) => {
                dirty.push((x.0, x.1));
                i += 1;
            }
            (None, None) => break,
        }
    }
    dirty.retain(|&(a, b)| b > a);
    dirty.sort_unstable();
    let mut ranges: Vec<(usize, usize)> = vec![];
    for (a, b) in dirty {
        match ranges.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => ranges.push((a, b.min(len16))),
        }
    }
    let changed = decorations
        .iter()
        .filter(|d| {
            let (a, b) = (d.span.utf16_start, d.span.utf16_end);
            let k = ranges.partition_point(|r| r.1 <= a);
            ranges.get(k).is_some_and(|r| r.0 < b)
        })
        .copied()
        .collect();
    let full = ranges == [(0, len16)];
    Restyle {
        ranges,
        changed,
        full,
    }
}

/// UTF-16 length of the source, for callers that hold only bytes.
pub fn utf16_len(source: &str) -> usize {
    utf16_offset(source, source.len()).unwrap_or(0)
}
