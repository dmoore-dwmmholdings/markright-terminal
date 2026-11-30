//! Production parse: Comrak for CommonMark/GFM, then Markright 0.1
//! extension recognition for `.mrk` sources (format 0.1, "Productions").
//!
//! Recognition never edits the source. A construct that is not valid is
//! left as ordinary Markdown text or code and gets a diagnostic.

use crate::data::{
    BlockSpec, Column, DataBlock, DataError, DataLimits, DataLookupError, DataValue, JsonValue,
    Table, Validator, parse_columns,
};
use crate::diagnostic::{Diagnostic, Severity};
use crate::profile::{DocumentKind, Profile, detect_profile};
use crate::source::{LineIndex, Span};
use comrak::nodes::{AstNode, NodeValue};
use std::collections::HashMap;
use std::fmt;

/// Host limits. A source over a limit is refused with an error; it is never
/// truncated (format 0.1: report limits rather than truncate silently).
#[derive(Clone, Copy, Debug)]
pub struct ParseOptions {
    pub max_bytes: usize,
    /// Limits for named data blocks (MRK-16).
    pub data: DataLimits,
}

impl Default for ParseOptions {
    fn default() -> Self {
        ParseOptions {
            max_bytes: 16 * 1024 * 1024,
            data: DataLimits::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    TooLarge { bytes: usize, limit: usize },
    Cancelled,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::TooLarge { bytes, limit } => write!(
                f,
                "The document is {bytes} bytes, over this app's {limit}-byte limit. \
                 It was not opened, and nothing was changed or cut."
            ),
            ParseError::Cancelled => write!(f, "Parsing was cancelled. Nothing was changed."),
        }
    }
}

impl std::error::Error for ParseError {}

/// A recognized Markright 0.1 extension. Values are exact source strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtensionKind {
    FileCard {
        label: String,
        src: String,
        display: Option<String>,
    },
    Include {
        src: String,
        heading_offset: u8,
    },
    /// `content` is the byte range of the body lines, exclusive of the
    /// opener and closer lines.
    Snippet {
        id: String,
        content: (usize, usize),
    },
    /// A `markright-data` JSON block. `content` is the byte range of the
    /// body lines between the fences.
    Data {
        id: String,
        content: (usize, usize),
    },
    /// A `markright-table` typed table block.
    Table {
        id: String,
        columns: Vec<Column>,
        content: (usize, usize),
    },
    Script {
        id: String,
        inputs: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extension {
    pub kind: ExtensionKind,
    pub span: Span,
}

impl Extension {
    fn id(&self) -> Option<&str> {
        match &self.kind {
            ExtensionKind::Snippet { id, .. }
            | ExtensionKind::Data { id, .. }
            | ExtensionKind::Table { id, .. }
            | ExtensionKind::Script { id, .. } => Some(id),
            _ => None,
        }
    }
}

/// A parsed document. It owns the exact source; everything else refers to it.
#[derive(Clone, Debug)]
pub struct Document {
    source: String,
    profile: Profile,
    extensions: Vec<Extension>,
    diagnostics: Vec<Diagnostic>,
    data: Vec<DataBlock>,
    data_errors: Vec<DataError>,
}

impl Document {
    pub fn parse(source: &str, kind: DocumentKind) -> Result<Self, ParseError> {
        Self::parse_cancellable(source, kind, ParseOptions::default(), &|| false)
    }

    /// Parse with host limits and a cancellation check. Comrak polls
    /// `should_cancel` during block parsing.
    pub fn parse_cancellable(
        source: &str,
        kind: DocumentKind,
        options: ParseOptions,
        should_cancel: &dyn Fn() -> bool,
    ) -> Result<Self, ParseError> {
        if source.len() > options.max_bytes {
            return Err(ParseError::TooLarge {
                bytes: source.len(),
                limit: options.max_bytes,
            });
        }
        let arena = comrak::Arena::new();
        let root =
            comrak::try_parse_document(&arena, source, &crate::baseline_options(), should_cancel)
                .map_err(|_| ParseError::Cancelled)?;
        Ok(Self::from_root(source, kind, options, root))
    }

    /// Build a document from a Comrak tree that was parsed from `source`
    /// with `baseline_options()`. The live preview (MRK-69) parses once and
    /// shares the tree with this step, so both always see the same parse.
    /// The caller checks `max_bytes` first.
    pub(crate) fn from_root<'a>(
        source: &str,
        kind: DocumentKind,
        options: ParseOptions,
        root: &'a AstNode<'a>,
    ) -> Self {
        let profile = detect_profile(source, kind);
        let mut diagnostics = profile.diagnostics.clone();
        let mut extensions = Vec::new();
        let mut data = Vec::new();
        let mut data_errors = Vec::new();
        if profile.extensions_enabled {
            let mut r = Recognizer::new(source);
            r.run(root);
            extensions = r.extensions;
            diagnostics.extend(r.diagnostics);
            extensions.sort_by_key(|e| e.span.start);
            // Data validation runs on the exact source, after recognition, and
            // never feeds back into prose parsing or rendering.
            let mut v = Validator::new(source, &r.index, options.data);
            for e in &extensions {
                let span = (e.span.start, e.span.end);
                match &e.kind {
                    ExtensionKind::Data { id, content } => {
                        v.block(id, BlockSpec::Json, span, *content)
                    }
                    ExtensionKind::Table {
                        id,
                        columns,
                        content,
                    } => v.block(id, BlockSpec::Table(columns), span, *content),
                    _ => {}
                }
            }
            data = v.blocks_out;
            data_errors = v.errors;
            diagnostics.extend(data_errors.iter().map(DataError::diagnostic));
        }
        diagnostics.sort_by_key(|d| d.span.start);
        Document {
            source: source.to_owned(),
            profile,
            extensions,
            diagnostics,
            data,
            data_errors,
        }
    }

    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn kind(&self) -> DocumentKind {
        self.profile.kind
    }
    pub fn profile(&self) -> &Profile {
        &self.profile
    }
    pub fn extensions(&self) -> &[Extension] {
        &self.extensions
    }
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// The single definition with this id, or `None` when it is missing or
    /// duplicated. Duplicates never shadow each other.
    pub fn definition(&self, id: &str) -> Option<&Extension> {
        let mut found = self.extensions.iter().filter(|e| e.id() == Some(id));
        let first = found.next()?;
        found.next().is_none().then_some(first)
    }

    // ------------------------------------------------ read-only data API

    /// Every data block that validated, in source order. Blocks whose id is
    /// duplicated are listed but cannot be fetched by id.
    pub fn data_blocks(&self) -> &[DataBlock] {
        &self.data
    }

    /// Typed validation errors of all data blocks, in source order.
    pub fn data_errors(&self) -> &[DataError] {
        &self.data_errors
    }

    /// The validated data block with this id.
    pub fn data(&self, id: &str) -> Result<&DataBlock, DataLookupError> {
        if !self.profile.extensions_enabled {
            return Err(DataLookupError::ExtensionsOff);
        }
        let defs: Vec<&Extension> = self
            .extensions
            .iter()
            .filter(|e| e.id() == Some(id))
            .collect();
        match defs.as_slice() {
            [] => Err(DataLookupError::NotFound { id: id.into() }),
            [one] => match one.kind {
                ExtensionKind::Data { .. } | ExtensionKind::Table { .. } => self
                    .data
                    .iter()
                    .find(|b| b.span.start == one.span.start)
                    .ok_or_else(|| DataLookupError::Invalid {
                        id: id.into(),
                        errors: self
                            .data_errors
                            .iter()
                            .filter(|e| {
                                e.span.start >= one.span.start && e.span.end <= one.span.end
                            })
                            .cloned()
                            .collect(),
                    }),
                _ => Err(DataLookupError::NotData { id: id.into() }),
            },
            many => Err(DataLookupError::Duplicate {
                id: id.into(),
                spans: many.iter().map(|e| e.span).collect(),
            }),
        }
    }

    /// The JSON value of the `markright-data` block with this id.
    pub fn json(&self, id: &str) -> Result<&JsonValue, DataLookupError> {
        match &self.data(id)?.value {
            DataValue::Json(v) => Ok(v),
            DataValue::Table(_) => Err(DataLookupError::WrongType {
                id: id.into(),
                expected: "JSON block",
            }),
        }
    }

    /// The typed table of the `markright-table` block with this id.
    pub fn table(&self, id: &str) -> Result<&Table, DataLookupError> {
        match &self.data(id)?.value {
            DataValue::Table(t) => Ok(t),
            DataValue::Json(_) => Err(DataLookupError::WrongType {
                id: id.into(),
                expected: "typed table",
            }),
        }
    }
}

struct OpenSnippet {
    id: String,
    opener: (usize, usize),
    content_start: usize,
    poisoned: bool,
}

struct Recognizer<'s> {
    source: &'s str,
    index: LineIndex,
    extensions: Vec<Extension>,
    diagnostics: Vec<Diagnostic>,
    /// Inline ranges that own their bytes: code spans, raw HTML, links, images.
    /// Sorted by start once collected.
    owned: Vec<(usize, usize)>,
    /// `owned_reach[i]` is the largest end among `owned[..=i]`, so "is this
    /// offset inside an owned range" is a binary search, not a scan (MRK-69).
    owned_reach: Vec<usize>,
    /// Byte ranges of lines handled as block directives.
    directive_lines: Vec<(usize, usize)>,
    ids: HashMap<String, usize>,
    snippet: Option<OpenSnippet>,
}

impl<'s> Recognizer<'s> {
    fn new(source: &'s str) -> Self {
        Recognizer {
            source,
            index: LineIndex::new(source),
            extensions: vec![],
            diagnostics: vec![],
            owned: vec![],
            owned_reach: vec![],
            directive_lines: vec![],
            ids: HashMap::new(),
            snippet: None,
        }
    }

    fn range<'a>(&self, node: &'a AstNode<'a>) -> Option<(usize, usize)> {
        self.index
            .byte_range(self.source, node.data.borrow().sourcepos)
    }

    fn diag(
        &mut self,
        code: &'static str,
        severity: Severity,
        start: usize,
        end: usize,
        message: String,
    ) {
        let span = self.index.span(self.source, start, end);
        self.diagnostics.push(Diagnostic {
            code,
            severity,
            message,
            span,
        });
    }

    fn push(&mut self, kind: ExtensionKind, start: usize, end: usize) {
        let span = self.index.span(self.source, start, end);
        let ext = Extension { kind, span };
        if let Some(id) = ext.id().map(str::to_owned) {
            let n = self.ids.entry(id.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                self.diag(
                    "duplicate-id",
                    Severity::Error,
                    start,
                    end,
                    format!(
                        "The id `{id}` is defined more than once. Both definitions are kept, \
                         but neither can be used until one is renamed."
                    ),
                );
            }
        }
        self.extensions.push(ext);
    }

    fn run<'a>(&mut self, root: &'a AstNode<'a>) {
        for node in root.descendants() {
            let owned = matches!(
                node.data.borrow().value,
                NodeValue::Code(_)
                    | NodeValue::HtmlInline(_)
                    | NodeValue::Link(_)
                    | NodeValue::Image(_)
            );
            if owned && let Some(r) = self.range(node) {
                self.owned.push(r);
            }
        }
        self.owned.sort_unstable();
        let mut reach = 0;
        self.owned_reach = self
            .owned
            .iter()
            .map(|&(_, b)| {
                reach = reach.max(b);
                reach
            })
            .collect();
        for node in root.children() {
            let value = node.data.borrow().value.clone();
            match value {
                NodeValue::CodeBlock(cb) if cb.fenced => self.fence(node, cb.closed, true),
                NodeValue::Paragraph => self.block_directives(node),
                NodeValue::Heading(h) if h.setext => self.block_directives(node),
                _ => {}
            }
        }
        for node in root.descendants() {
            let value = node.data.borrow().value.clone();
            let top = node.parent().is_some_and(|p| p.same_node(root));
            match value {
                NodeValue::CodeBlock(cb) if cb.fenced && !top => self.fence(node, cb.closed, false),
                NodeValue::Paragraph | NodeValue::Heading(_) | NodeValue::TableRow(_) => {
                    if let Some((s, e)) = self.range(node) {
                        self.inline_extensions(s, e);
                    }
                }
                _ => {}
            }
        }
        if let Some(open) = self.snippet.take() {
            let end = self.source.len();
            self.diag(
                "unclosed-snippet",
                Severity::Error,
                open.opener.0,
                end,
                format!(
                    "The snippet `{}` has no closing `:::` line. Its text is kept as ordinary \
                     Markdown and it cannot be included.",
                    open.id
                ),
            );
        }
    }

    /// The exact info string from source (Comrak's `info` is unescaped).
    fn raw_info(&self, start: usize) -> &'s str {
        let line = self.index.line_of(start);
        let (ls, le) = self
            .index
            .line_range(self.source, line)
            .unwrap_or((start, start));
        let text = &self.source[start.max(ls)..le];
        let text = text.trim_start_matches(' ');
        let fence = text.chars().next().unwrap_or('`');
        text.trim_start_matches(fence).trim_matches([' ', '\t'])
    }

    fn fence<'a>(&mut self, node: &'a AstNode<'a>, closed: bool, top: bool) {
        let Some((start, end)) = self.range(node) else {
            return;
        };
        let info = self.raw_info(start);
        if !info.starts_with("markright-") {
            return;
        }
        let word = info.split([' ', '\t']).next().unwrap_or(info);
        if !top {
            self.diag(
                "extension-in-container",
                Severity::Warning,
                start,
                end,
                format!(
                    "A `{word}` block only works at the top level of the document, not inside \
                     a list or quote. It is shown as an ordinary code block."
                ),
            );
            return;
        }
        if !matches!(word, "markright-data" | "markright-table" | "markright-js") {
            self.diag(
                "unknown-extension",
                Severity::Warning,
                start,
                end,
                format!(
                    "`{word}` is not a Markright 0.1 block. It is kept and shown as an ordinary \
                     code block. Markright 0.1 defines `markright-data`, `markright-table` and \
                     `markright-js`."
                ),
            );
            return;
        }
        if !closed {
            self.diag(
                "unclosed-extension-fence",
                Severity::Error,
                start,
                end,
                format!(
                    "This `{word}` block has no closing fence. Everything after it is kept as \
                     code text, and the block is not used."
                ),
            );
            return;
        }
        match parse_fence_info(info, self.body(start, end)) {
            Some(kind) => self.push(kind, start, end),
            None => self.diag(
                "invalid-fence-attributes",
                Severity::Error,
                start,
                end,
                format!(
                    "The `{word}` block header `{info}` is not valid. Use `markright-data \
                     id=\"name\"`, `markright-table id=\"name\" columns=\"a:string\"` or `markright-js id=\"name\" inputs=\"a,b\"`. The block is \
                     kept as code and not used."
                ),
            ),
        }
    }

    /// Byte range of the body lines of a closed fence spanning `[start, end)`:
    /// from the line after the opener to the start of the closer line.
    fn body(&self, start: usize, end: usize) -> (usize, usize) {
        let opener = self.index.line_of(start);
        let closer = self.index.line_of(end.saturating_sub(1).max(start));
        let s = self.index.line_start(opener + 1).unwrap_or(end).min(end);
        let e = self.index.line_start(closer).unwrap_or(end).max(s);
        (s, e)
    }

    fn block_directives<'a>(&mut self, node: &'a AstNode<'a>) {
        let Some((start, end)) = self.range(node) else {
            return;
        };
        let first = self.index.line_of(start);
        let last = self.index.line_of(end.saturating_sub(1).max(start));
        for line in first..=last {
            let Some((ls, le)) = self.index.line_range(self.source, line) else {
                continue;
            };
            if ls < start && line != first {
                continue;
            }
            let bom = if ls == 0 && self.source.starts_with('\u{FEFF}') {
                3
            } else {
                0
            };
            let cs = ls + bom;
            // Column zero only, and not inside a multi-line code span, link or HTML.
            if cs < start || self.owned_strictly_inside(cs) {
                continue;
            }
            let text = &self.source[cs..le];
            if text.starts_with("::") {
                self.directive(text, cs, le);
            }
        }
    }

    fn directive(&mut self, text: &'s str, start: usize, end: usize) {
        let trimmed = text.trim_end_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix(":::snippet") {
            self.directive_lines.push((start, end));
            let id = rest
                .strip_prefix("{id=\"")
                .and_then(|r| r.strip_suffix("\"}"))
                .filter(|id| is_identifier(id));
            let Some(id) = id else {
                return self.diag(
                    "invalid-snippet",
                    Severity::Error,
                    start,
                    end,
                    "This snippet opener is not valid. Use `:::snippet{id=\"name\"}` on its own \
                     line. The line is kept as text."
                        .into(),
                );
            };
            if let Some(open) = self.snippet.as_mut() {
                open.poisoned = true;
                let outer = open.id.clone();
                return self.diag(
                    "nested-snippet",
                    Severity::Error,
                    start,
                    end,
                    format!(
                        "The snippet `{id}` starts inside the snippet `{outer}`. Snippets cannot \
                         nest in Markright 0.1, so neither can be included. Their text is kept."
                    ),
                );
            }
            let content_start = self
                .index
                .line_start(self.index.line_of(start) + 1)
                .unwrap_or(self.source.len());
            self.snippet = Some(OpenSnippet {
                id: id.into(),
                opener: (start, end),
                content_start,
                poisoned: false,
            });
        } else if trimmed == ":::" {
            self.directive_lines.push((start, end));
            match self.snippet.take() {
                Some(open) if !open.poisoned => {
                    let content = (open.content_start.min(start), start);
                    self.push(
                        ExtensionKind::Snippet {
                            id: open.id,
                            content,
                        },
                        open.opener.0,
                        end,
                    );
                }
                Some(_) => {}
                None => self.diag(
                    "stray-snippet-close",
                    Severity::Warning,
                    start,
                    end,
                    "This `:::` line does not close a snippet. It is kept as text.".into(),
                ),
            }
        } else if let Some(rest) = trimmed.strip_prefix("::include") {
            self.directive_lines.push((start, end));
            match parse_include(rest) {
                Some(kind) => self.push(kind, start, end),
                None => self.diag(
                    "invalid-include",
                    Severity::Error,
                    start,
                    end,
                    "This include is not valid. Use `::include{src=\"path\"}`, optionally with \
                     ` headingOffset=\"0\"` to `\"5\"`. The line is kept as text and nothing is \
                     included."
                        .into(),
                ),
            }
        } else {
            let name: String = trimmed
                .trim_start_matches(':')
                .chars()
                .take_while(|c| is_ident_char(*c))
                .collect();
            if trimmed
                .trim_start_matches(':')
                .starts_with(|c: char| c.is_ascii_alphabetic())
            {
                self.directive_lines.push((start, end));
                self.diag(
                    "unknown-extension",
                    Severity::Warning,
                    start,
                    end,
                    format!(
                        "`::{name}` is not a Markright 0.1 directive. The line is kept as \
                         ordinary text. Markright 0.1 defines `::include` and `:::snippet`."
                    ),
                );
            }
        }
    }

    /// Same as `owned.iter().any(|&(a, b)| a < at && at < b)`.
    fn owned_strictly_inside(&self, at: usize) -> bool {
        let i = self.owned.partition_point(|&(a, _)| a < at);
        i > 0 && self.owned_reach[i - 1] > at
    }

    /// Same as `owned.iter().any(|&(a, b)| a <= at && at < b)`.
    fn owned_covers(&self, at: usize) -> bool {
        let i = self.owned.partition_point(|&(a, _)| a <= at);
        i > 0 && self.owned_reach[i - 1] > at
    }

    fn inline_extensions(&mut self, start: usize, end: usize) {
        let bytes = self.source.as_bytes();
        let mut i = start;
        while i < end {
            if bytes[i] != b':' || i + 1 >= end || !bytes[i + 1].is_ascii_alphabetic() {
                i += 1;
                continue;
            }
            let at = i;
            i += 1;
            let backslashes = bytes[start..at]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count();
            if backslashes % 2 == 1
                || (at > start && bytes[at - 1] == b':')
                || self.directive_lines.iter().any(|&(a, b)| a <= at && at < b)
                || self.owned_covers(at)
            {
                continue;
            }
            let Some(card) = InlineCandidate::scan(self.source, at, end) else {
                continue;
            };
            if self.owned.iter().any(|&(a, b)| {
                let owns_label = a == card.label_start - 1;
                !owns_label && a < card.end && card.start < b
            }) {
                continue;
            }
            i = card.end;
            if card.name != "file" {
                self.diag(
                    "unknown-extension",
                    Severity::Warning,
                    card.start,
                    card.end,
                    format!(
                        "`:{}[…]{{…}}` is not a Markright 0.1 inline extension. It is kept as \
                         ordinary text. Markright 0.1 defines `:file[label]{{src=\"path\"}}`.",
                        card.name
                    ),
                );
                continue;
            }
            match parse_file_card(card.label, card.attrs) {
                Some(kind) => self.push(kind, card.start, card.end),
                None => self.diag(
                    "invalid-file-card",
                    Severity::Error,
                    card.start,
                    card.end,
                    "This file card is not valid. Use `:file[Label]{src=\"path\"}`, optionally \
                     with ` display=\"card\"` or ` display=\"inline\"`. It is kept as text."
                        .into(),
                ),
            }
        }
    }
}

/// `:name[label]{attrs}` on one line. Quoted braces are literal.
struct InlineCandidate<'s> {
    name: &'s str,
    label: &'s str,
    attrs: &'s str,
    start: usize,
    label_start: usize,
    end: usize,
}

impl<'s> InlineCandidate<'s> {
    fn scan(source: &'s str, at: usize, limit: usize) -> Option<Self> {
        let b = source.as_bytes();
        let mut i = at + 1;
        while i < limit && is_ident_char(b[i] as char) {
            i += 1;
        }
        let name = &source[at + 1..i];
        if b.get(i) != Some(&b'[') {
            return None;
        }
        let label_start = i + 1;
        let close = source[label_start..limit].find([']', '\n', '\r'])? + label_start;
        if b[close] != b']' || b.get(close + 1) != Some(&b'{') {
            return None;
        }
        let attrs_start = close + 2;
        let mut quoted = false;
        let mut j = attrs_start;
        while j < limit && b[j] != b'\n' && b[j] != b'\r' {
            match b[j] {
                b'"' => quoted = !quoted,
                b'}' if !quoted => break,
                _ => {}
            }
            j += 1;
        }
        let end = if j < limit && b[j] == b'}' { j + 1 } else { j };
        Some(InlineCandidate {
            name,
            label: &source[label_start..close],
            attrs: &source[attrs_start..end],
            start: at,
            label_start,
            end,
        })
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

pub(crate) fn is_identifier(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(is_ident_char)
}

fn is_target(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c == '"' || c.is_control())
}

/// Read `name="value"` at the start of `s`; return the value and the rest.
fn attr<'s>(s: &'s str, name: &str) -> Option<(&'s str, &'s str)> {
    let rest = s.strip_prefix(name)?.strip_prefix("=\"")?;
    let q = rest.find('"')?;
    Some((&rest[..q], &rest[q + 1..]))
}

fn parse_file_card(label: &str, attrs: &str) -> Option<ExtensionKind> {
    if label.is_empty() || label.contains('\\') {
        return None;
    }
    let body = attrs.strip_suffix('}')?;
    let (src, rest) = attr(body, "src")?;
    let display = match rest {
        "" => None,
        r => {
            let (d, tail) = attr(r.strip_prefix(' ')?, "display")?;
            if !tail.is_empty() || !matches!(d, "card" | "inline") {
                return None;
            }
            Some(d.to_owned())
        }
    };
    is_target(src).then(|| ExtensionKind::FileCard {
        label: label.into(),
        src: src.into(),
        display,
    })
}

fn parse_include(rest: &str) -> Option<ExtensionKind> {
    let body = rest.strip_prefix('{')?.strip_suffix('}')?;
    let (src, tail) = attr(body, "src")?;
    let heading_offset = match tail {
        "" => 0,
        t => {
            let (v, tail) = attr(t.strip_prefix(' ')?, "headingOffset")?;
            if !tail.is_empty() || v.len() != 1 || !matches!(v.as_bytes()[0], b'0'..=b'5') {
                return None;
            }
            v.as_bytes()[0] - b'0'
        }
    };
    is_target(src).then(|| ExtensionKind::Include {
        src: src.into(),
        heading_offset,
    })
}

fn parse_fence_info(info: &str, content: (usize, usize)) -> Option<ExtensionKind> {
    if let Some(rest) = info.strip_prefix("markright-data ") {
        let (id, tail) = attr(rest, "id")?;
        return (tail.is_empty() && is_identifier(id)).then(|| ExtensionKind::Data {
            id: id.into(),
            content,
        });
    }
    if let Some(rest) = info.strip_prefix("markright-table ") {
        let (id, tail) = attr(rest, "id")?;
        let (list, tail) = attr(tail.strip_prefix(' ')?, "columns")?;
        if !tail.is_empty() || !is_identifier(id) {
            return None;
        }
        return Some(ExtensionKind::Table {
            id: id.into(),
            columns: parse_columns(list)?,
            content,
        });
    }
    let rest = info.strip_prefix("markright-js ")?;
    let (id, tail) = attr(rest, "id")?;
    if !is_identifier(id) {
        return None;
    }
    let inputs = match tail {
        "" => vec![],
        t => {
            let (list, tail) = attr(t.strip_prefix(' ')?, "inputs")?;
            let inputs: Vec<String> = list.split(',').map(str::to_owned).collect();
            if !tail.is_empty() || !inputs.iter().all(|i| is_identifier(i)) {
                return None;
            }
            inputs
        }
    };
    Some(ExtensionKind::Script {
        id: id.into(),
        inputs,
    })
}
