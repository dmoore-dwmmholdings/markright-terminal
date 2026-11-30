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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// A GFM table, kept as literal source in this version.
    Table,
    /// Raw HTML (block or inline), shown as escaped literal text.
    Html,
    /// A Markright directive (include, file card, snippet marker, data,
    /// typed table or script fence), shown as inert literal source.
    Directive,
    /// A thematic break.
    Rule,
}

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
    let index = LineIndex::new(source);
    let sel = byte_selection(source, selection)?;
    if options.mode == Mode::Source {
        return Ok(LivePreview {
            mode: Mode::Source,
            active: None,
            decorations: vec![],
        });
    }
    // Extensions (include, snippet, data, table, script) come from the
    // production recognizer, so the preview never disagrees with it.
    let doc = Document::parse_cancellable(source, kind, options.parse, should_cancel)?;
    let arena = comrak::Arena::new();
    let root =
        comrak::try_parse_document(&arena, source, &crate::baseline_options(), should_cancel)
            .map_err(|_| PreviewError::Cancelled)?;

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

struct Projector<'s, 'i> {
    source: &'s str,
    index: &'i LineIndex,
    units: Vec<Unit>,
    out: Vec<Decoration>,
}

impl<'s> Projector<'s, '_> {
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
            span: self.index.span(self.source, start, end),
            kind,
        }
    }

    fn push(&mut self, s: usize, e: usize, role: Role) {
        if e > s {
            self.out.push(Decoration {
                span: self.index.span(self.source, s, e),
                role,
            });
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
                _ => {
                    directive.push(r);
                    if outside(r) {
                        self.push(r.0, r.1, Role::Directive);
                    }
                }
            }
        }
        let in_directive =
            |(s, e): (usize, usize)| directive.iter().any(|&(a, b)| s >= a && e <= b);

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
            let value = node.data.borrow().value.clone();
            match value {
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
                NodeValue::Image(_) => match self.children_range(node) {
                    Some(c) => {
                        let ok = self.markers(r, c, |m| m == "![", |m| m.starts_with(']'));
                        let role_range = if ok { c } else { r };
                        self.push(role_range.0, role_range.1, Role::Image);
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
                NodeValue::Table(_) => self.push(r.0, r.1, Role::Table),
                NodeValue::ThematicBreak => self.push(r.0, r.1, Role::Rule),
                _ => {}
            }
        }
        // A role inside a table or code block would double-style literal
        // source; tables and code stay literal in this version.
        let literal: Vec<(usize, usize)> = self
            .out
            .iter()
            .filter(|d| matches!(d.role, Role::Table | Role::CodeBlock))
            .map(|d| (d.span.start, d.span.end))
            .collect();
        self.out.retain(|d| {
            matches!(d.role, Role::Table | Role::CodeBlock | Role::FenceMarker)
                || !literal
                    .iter()
                    .any(|&(a, b)| d.span.start >= a && d.span.end <= b)
        });
        if self.out.len() > limit {
            return Err(PreviewError::TooManyDecorations { limit });
        }
        Ok(())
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

/// UTF-16 length of the source, for callers that hold only bytes.
pub fn utf16_len(source: &str) -> usize {
    utf16_offset(source, source.len()).unwrap_or(0)
}
