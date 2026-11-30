//! Portable static export (MRK-17, Disegno MRK-R5.AC1).
//!
//! A static export is a document with every include resolved by the MRK-15
//! composer ([`Collection::compose`]) and written in two forms that need
//! no Markright runtime and no network:
//!
//! - Flattened Markdown. Includes are placed inline between
//!   `<!-- markright-include ... -->` comments that keep their origin.
//!   Raw HTML from the source becomes visible code or text, and links with
//!   a scheme that can run code lose their target.
//! - One self-contained HTML file. It uses the composer's sanitized, inert
//!   HTML, embeds collection images as `data:` URIs, has no script, and
//!   carries a Content-Security-Policy that blocks every network load.
//!
//! Scripts never run during export. Each `markright-js` block is followed
//! by its last valid result from [`FrozenResults`], labeled `current`
//! (frozen from the same script and inputs), `stale` (the script or its
//! inputs changed since), or `missing` (no valid result). The script source
//! stays visible as a code block.
//!
//! No reference rule is added here: includes resolve in the composer and
//! images resolve with the MRK-14 [`check`]. External files are embedded
//! only with [`BundleOptions::include_external`] (MRK-R2.AC2).

use std::collections::{BTreeMap, HashMap};

use comrak::nodes::{AstNode, NodeValue};

use super::extract::{FoundReference, ReferenceKind, plain_text};
use super::include::{Composition, IncludeLimits};
use super::index::{BundleOptions, ExternalGrants, Lookup, ReferenceIndex, ReferenceStatus, check};
use crate::document::{Document, ExtensionKind, ParseError};
use crate::profile::DocumentKind;
use crate::source::{LineIndex, Span};
use crate::storage::bundle::sha256_hex;
use crate::storage::collection::Collection;

/// The output of a script, as data. It is shown as text or a table and is
/// never interpreted as Markdown or HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputedContent {
    Text(String),
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

/// The last valid result of one script, as the runtime recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenResult {
    /// [`ScriptFingerprint::source_hash`] of the script that produced it.
    pub source_hash: String,
    /// [`ScriptFingerprint::inputs`] the script read.
    pub inputs: Vec<(String, Option<String>)>,
    /// Runtime name and version, for the label.
    pub runtime: String,
    /// When it was computed, as the runtime wrote it (for the label only).
    pub computed_at: String,
    pub content: ComputedContent,
}

/// Last valid script results by `(document path, script id)`.
#[derive(Debug, Clone, Default)]
pub struct FrozenResults {
    results: BTreeMap<(String, String), FrozenResult>,
}

impl FrozenResults {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the last valid result of `script` in the document `path`.
    pub fn insert(&mut self, path: &str, script: &str, result: FrozenResult) {
        self.results
            .insert((path.to_owned(), script.to_owned()), result);
    }

    pub fn get(&self, path: &str, script: &str) -> Option<&FrozenResult> {
        self.results.get(&(path.to_owned(), script.to_owned()))
    }
}

/// What a script result depends on: the SHA-256 of the whole script block
/// and of each declared input data block (`None` when the input is not a
/// valid single definition in the document).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptFingerprint {
    pub id: String,
    pub source_hash: String,
    pub inputs: Vec<(String, Option<String>)>,
}

/// Fingerprints of every script block in `document`, in source order. A
/// runtime stores the fingerprint with each result it freezes.
pub fn script_fingerprints(document: &Document) -> Vec<ScriptFingerprint> {
    located_fingerprints(document)
        .into_iter()
        .map(|(_, f)| f)
        .collect()
}

fn located_fingerprints(document: &Document) -> Vec<(usize, ScriptFingerprint)> {
    let source = document.source();
    let input_hash = |id: &str| {
        let e = document.definition(id)?;
        match &e.kind {
            ExtensionKind::Data { content, .. } | ExtensionKind::Table { content, .. } => {
                Some(sha256_hex(&source.as_bytes()[content.0..content.1]))
            }
            _ => None,
        }
    };
    document
        .extensions()
        .iter()
        .filter_map(|e| match &e.kind {
            ExtensionKind::Script { id, inputs } => Some((
                e.span.start,
                ScriptFingerprint {
                    id: id.clone(),
                    source_hash: sha256_hex(&source.as_bytes()[e.span.start..e.span.end]),
                    inputs: inputs.iter().map(|i| (i.clone(), input_hash(i))).collect(),
                },
            )),
            _ => None,
        })
        .collect()
}

/// How a computed result in an export relates to the current source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputedState {
    /// Frozen from the same script and inputs.
    Current,
    /// The last valid result, but the script or an input changed since.
    Stale,
    /// No valid result exists; only the script source is shown.
    Missing,
}

impl ComputedState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Stale => "stale",
            Self::Missing => "missing",
        }
    }
}

/// One script block in an export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputedOutput {
    /// Document that holds the script.
    pub path: String,
    pub script: String,
    pub state: ComputedState,
}

/// Something the export could not carry, such as an image it did not embed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportNote {
    pub code: &'static str,
    /// The target as written in the composed document.
    pub target: String,
    pub message: String,
}

/// Options of a static export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    pub limits: IncludeLimits,
    /// `include_external` embeds granted external images. Off by default.
    pub bundle: BundleOptions,
    /// Largest image embedded into the HTML.
    pub max_image_bytes: u64,
    /// Most image bytes embedded into one HTML file.
    pub max_embedded_bytes: u64,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            limits: IncludeLimits::default(),
            bundle: BundleOptions::default(),
            max_image_bytes: 16 * 1024 * 1024,
            max_embedded_bytes: 64 * 1024 * 1024,
        }
    }
}

/// A document exported for reading without Markright.
#[derive(Debug, Clone)]
pub struct StaticExport {
    pub root: String,
    /// Flattened Markdown (CommonMark + GFM).
    pub markdown: String,
    /// One self-contained, script-free HTML file.
    pub html: String,
    /// The composition the HTML was made from (origins, anchors, include
    /// diagnostics, dependencies).
    pub composition: Composition,
    /// Every script block and the state of its frozen result.
    pub computed: Vec<ComputedOutput>,
    /// Collection paths (or external paths) of embedded images.
    pub embedded: Vec<String>,
    pub notes: Vec<ExportNote>,
}

impl StaticExport {
    /// The export still matches `root_text` and the files in `index`.
    /// Use [`super::CompositionCache::invalidate`] or this check before
    /// reusing a cached export (MRK-R3.AC3).
    pub fn is_current(&self, index: &ReferenceIndex, root_text: &str) -> bool {
        self.composition.is_current(index, root_text)
    }
}

/// Export state carried by the composer.
pub(super) struct ExportState<'c> {
    pub(super) markdown: bool,
    pub(super) frozen: &'c FrozenResults,
    pub(super) options: ExportOptions,
    pub(super) computed: Vec<ComputedOutput>,
    pub(super) notes: Vec<ExportNote>,
    pub(super) embedded: Vec<String>,
    embedded_bytes: u64,
    data_uris: HashMap<String, String>,
}

impl<'c> ExportState<'c> {
    pub(super) fn new(markdown: bool, frozen: &'c FrozenResults, options: ExportOptions) -> Self {
        Self {
            markdown,
            frozen,
            options,
            computed: Vec::new(),
            notes: Vec::new(),
            embedded: Vec::new(),
            embedded_bytes: 0,
            data_uris: HashMap::new(),
        }
    }
}

impl Collection {
    /// Export `root` (its current text `root_text`) as flattened Markdown
    /// and self-contained HTML. Scripts are not run; `frozen` supplies
    /// their last valid results. Fails only when the root itself is over
    /// the parse limit.
    pub fn export_static(
        &self,
        index: &ReferenceIndex,
        grants: &ExternalGrants,
        root: &str,
        root_text: &str,
        frozen: &FrozenResults,
        options: ExportOptions,
    ) -> Result<StaticExport, ParseError> {
        let (_, markdown, md_state) = self.compose_with(
            index,
            grants,
            root,
            root_text,
            options.limits,
            Some(ExportState::new(true, frozen, options)),
        )?;
        let (composition, _, html_state) = self.compose_with(
            index,
            grants,
            root,
            root_text,
            options.limits,
            Some(ExportState::new(false, frozen, options)),
        )?;
        let md_state = md_state.expect("export state is returned");
        let state = html_state.expect("export state is returned");
        let mut notes = state.notes;
        for n in md_state.notes {
            if !notes.contains(&n) {
                notes.push(n);
            }
        }
        Ok(StaticExport {
            root: root.to_owned(),
            markdown,
            html: html_document(root, &composition.html),
            composition,
            computed: state.computed,
            embedded: state.embedded,
            notes,
        })
    }
}

// ------------------------------------------------------------ composer hooks

/// Parse `text` as Markdown into `arena` and return its top-level blocks,
/// detached, ready to insert.
pub(super) fn markdown_blocks<'a>(
    arena: &'a comrak::Arena<'a>,
    options: &comrak::Options,
    text: &str,
) -> Vec<&'a AstNode<'a>> {
    let doc = comrak::parse_document(arena, text, options);
    let blocks: Vec<_> = doc.children().collect();
    for b in &blocks {
        b.detach();
    }
    blocks
}

fn raw_node<'a>(arena: &'a comrak::Arena<'a>, html: String) -> &'a AstNode<'a> {
    arena.alloc(AstNode::new(std::cell::RefCell::new(
        comrak::nodes::Ast::new(
            NodeValue::Raw(html),
            comrak::nodes::LineColumn { line: 0, column: 0 },
        ),
    )))
}

/// Backslash-escape every ASCII punctuation character, so the text is
/// literal in CommonMark. Line breaks become spaces.
pub(super) fn escape_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\n' | '\r' => out.push(' '),
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A value that is safe inside an HTML comment attribute: no `"`, `>` or
/// `--`.
fn comment_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = '\0';
    for c in s.chars() {
        let keep = c.is_alphanumeric()
            || matches!(c, '/' | '.' | '_' | '~' | ' ')
            || (c == '-' && last != '-');
        if keep {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        last = c;
    }
    out
}

/// Opening origin comment of an include in flattened Markdown.
pub(super) fn include_open_markdown(
    file: &str,
    snippet: Option<&str>,
    line: usize,
    inclusion: usize,
) -> String {
    let mut s = format!("<!-- markright-include origin=\"{}\"", comment_value(file));
    if let Some(id) = snippet {
        s.push_str(&format!(" snippet=\"{}\"", comment_value(id)));
    }
    s.push_str(&format!(" line=\"{line}\" inclusion=\"{inclusion}\" -->\n"));
    s
}

pub(super) const INCLUDE_CLOSE_MARKDOWN: &str = "<!-- /markright-include -->\n";

/// A visible error in flattened Markdown in place of an include.
pub(super) fn include_error_markdown(code: &str, message: &str) -> String {
    format!(
        "> **Not included** (`{code}`): {}\n",
        escape_markdown(message)
    )
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn label(state: ComputedState, script: &str, result: Option<&FrozenResult>) -> String {
    let when = |r: &FrozenResult| {
        let mut parts = Vec::new();
        if !r.runtime.is_empty() {
            parts.push(format!("runtime {}", r.runtime));
        }
        if !r.computed_at.is_empty() {
            parts.push(format!("computed {}", r.computed_at));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    };
    match (state, result) {
        (ComputedState::Current, Some(r)) => format!(
            "Frozen output of script {script}{}. It matches the current script and inputs. \
             Scripts do not run in this export.",
            when(r)
        ),
        (ComputedState::Stale, Some(r)) => format!(
            "Stale output of script {script}{}. The script or its inputs changed after this \
             result was computed. It is the last valid result, shown as it was.",
            when(r)
        ),
        _ => format!(
            "No output for script {script}. It has no valid result to freeze, so only its \
             source is shown."
        ),
    }
}

fn computed_html(
    path: &str,
    script: &str,
    state: ComputedState,
    r: Option<&FrozenResult>,
) -> String {
    let mut s = format!(
        "<figure class=\"mr-computed\" data-mr-state=\"{}\" data-mr-script=\"{}\" \
         data-mr-origin=\"{}\">\n<figcaption>{}</figcaption>\n",
        state.as_str(),
        escape_html(script),
        escape_html(path),
        escape_html(&label(state, script, r))
    );
    match r.map(|r| &r.content) {
        Some(ComputedContent::Text(t)) => {
            s.push_str(&format!(
                "<pre class=\"mr-computed-output\">{}</pre>\n",
                escape_html(t)
            ));
        }
        Some(ComputedContent::Table { columns, rows }) => {
            s.push_str("<table class=\"mr-computed-output\">\n<thead><tr>");
            for c in columns {
                s.push_str(&format!("<th>{}</th>", escape_html(c)));
            }
            s.push_str("</tr></thead>\n<tbody>\n");
            for row in rows {
                s.push_str("<tr>");
                for c in row {
                    s.push_str(&format!("<td>{}</td>", escape_html(c)));
                }
                s.push_str("</tr>\n");
            }
            s.push_str("</tbody>\n</table>\n");
        }
        None => {}
    }
    s.push_str("</figure>\n");
    s
}

fn computed_markdown(script: &str, state: ComputedState, r: Option<&FrozenResult>) -> String {
    let title = match state {
        ComputedState::Current => "Computed output (frozen)",
        ComputedState::Stale => "Computed output (stale)",
        ComputedState::Missing => "Computed output (missing)",
    };
    let mut lines = vec![format!(
        "**{title}.** {}",
        escape_markdown(&label(state, script, r))
    )];
    match r.map(|r| &r.content) {
        Some(ComputedContent::Text(t)) => {
            let mut longest = 0;
            let mut run = 0;
            for c in t.chars() {
                run = if c == '`' { run + 1 } else { 0 };
                longest = longest.max(run);
            }
            let fence = "`".repeat((longest + 1).max(3));
            lines.push(String::new());
            lines.push(format!("{fence}text"));
            lines.extend(t.lines().map(str::to_owned));
            lines.push(fence);
        }
        Some(ComputedContent::Table { columns, rows }) if !columns.is_empty() => {
            let cell = |c: &str| escape_markdown(c);
            lines.push(String::new());
            lines.push(format!(
                "| {} |",
                columns
                    .iter()
                    .map(|c| cell(c))
                    .collect::<Vec<_>>()
                    .join(" | ")
            ));
            lines.push(format!("|{}", " --- |".repeat(columns.len())));
            for row in rows {
                let mut cells: Vec<String> = row.iter().map(|c| cell(c)).collect();
                cells.resize(columns.len(), String::new());
                lines.push(format!("| {} |", cells.join(" | ")));
            }
        }
        _ => {}
    }
    let mut out = String::new();
    for l in lines {
        if l.is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str("> ");
            out.push_str(&l);
            out.push('\n');
        }
    }
    out
}

/// After each script block of one unit, insert its frozen result (or a
/// `missing` label). `source` is the unit's full, unmasked text, so the
/// fingerprints match what a runtime computes for the whole document;
/// only scripts inside `region` are in this unit.
#[allow(clippy::too_many_arguments)]
pub(super) fn freeze_scripts<'a>(
    arena: &'a comrak::Arena<'a>,
    options: &comrak::Options,
    tree: &'a AstNode<'a>,
    path: &str,
    kind: DocumentKind,
    source: &str,
    region: Option<(usize, usize)>,
    lines: &LineIndex,
    state: &mut ExportState<'_>,
) {
    if kind != DocumentKind::Markright {
        return;
    }
    let Ok(document) = Document::parse(source, kind) else {
        return;
    };
    for (start, fp) in located_fingerprints(&document) {
        if region.is_some_and(|(s, e)| start < s || start >= e) {
            continue;
        }
        let line = lines.line_of(start);
        let Some(block) = tree.descendants().find(|n| {
            let d = n.data.borrow();
            matches!(d.value, NodeValue::CodeBlock(_)) && d.sourcepos.start.line == line
        }) else {
            continue;
        };
        let result = state.frozen.get(path, &fp.id);
        let computed = match result {
            None => ComputedState::Missing,
            Some(r) if r.source_hash == fp.source_hash && r.inputs == fp.inputs => {
                ComputedState::Current
            }
            Some(_) => ComputedState::Stale,
        };
        let nodes = if state.markdown {
            markdown_blocks(arena, options, &computed_markdown(&fp.id, computed, result))
        } else {
            let html = computed_html(path, &fp.id, computed, result);
            vec![raw_node(arena, html)]
        };
        for n in nodes.into_iter().rev() {
            block.insert_after(n);
        }
        state.computed.push(ComputedOutput {
            path: path.to_owned(),
            script: fp.id,
            state: computed,
        });
    }
}

/// One complete HTML comment and nothing else.
fn is_single_comment(literal: &str) -> bool {
    let t = literal.trim_matches(['\n', '\r', ' ', '\t']);
    t.starts_with("<!--")
        && t.len() >= 7
        && t.ends_with("-->")
        && t.find("-->") == Some(t.len() - 3)
        && !t[4..t.len() - 3].contains("--!>")
}

/// Make the flattened Markdown inert for any Markdown reader: raw HTML
/// becomes visible code or text (single comments stay, they are inert),
/// and links with a scheme that can run code lose their target.
pub(super) fn sanitize_markdown<'a>(
    arena: &'a comrak::Arena<'a>,
    options: &comrak::Options,
    tree: &'a AstNode<'a>,
    state: &mut ExportState<'_>,
) {
    let nodes: Vec<_> = tree.descendants().collect();
    for node in nodes {
        let mut data = node.data.borrow_mut();
        match &mut data.value {
            NodeValue::HtmlBlock(b) if !is_single_comment(&b.literal) => {
                let literal = b.literal.clone();
                drop(data);
                let mut longest = 0;
                let mut run = 0;
                for c in literal.chars() {
                    run = if c == '`' { run + 1 } else { 0 };
                    longest = longest.max(run);
                }
                let fence = "`".repeat((longest + 1).max(3));
                let text = format!(
                    "{fence}html\n{}\n{fence}\n",
                    literal.trim_end_matches(['\n', '\r'])
                );
                for n in markdown_blocks(arena, options, &text) {
                    node.insert_before(n);
                }
                node.detach();
            }
            NodeValue::HtmlInline(lit) if !is_single_comment(lit) => {
                let text = std::mem::take(lit);
                data.value = NodeValue::Text(text.into());
            }
            NodeValue::Link(link) | NodeValue::Image(link)
                if comrak::html::dangerous_url(&link.url) =>
            {
                state.notes.push(ExportNote {
                    code: "unsafe-url-removed",
                    target: link.url.clone(),
                    message: "The link uses a scheme that can run code, so the export has no \
                              target for it."
                        .into(),
                });
                link.url.clear();
            }
            _ => {}
        }
    }
}

/// Prepare the composed tree for the HTML file. Single HTML comments
/// (such as the `<!-- markright: 0.1 -->` header) are dropped instead of
/// shown as escaped text, and code blocks are written here so their
/// attributes are always in the same order (the export is reproducible).
pub(super) fn prepare_html<'a>(arena: &'a comrak::Arena<'a>, tree: &'a AstNode<'a>) {
    let nodes: Vec<_> = tree.descendants().collect();
    for node in nodes {
        let replacement = match &node.data.borrow().value {
            NodeValue::HtmlBlock(b) if is_single_comment(&b.literal) => Some(None),
            NodeValue::CodeBlock(cb) => {
                let info = cb.info.trim();
                let (lang, meta) = match info.split_once(char::is_whitespace) {
                    Some((l, m)) => (l, m.trim()),
                    None => (info, ""),
                };
                let mut html = String::from("<pre><code");
                if !lang.is_empty() {
                    html.push_str(&format!(" class=\"language-{}\"", escape_html(lang)));
                }
                if !meta.is_empty() {
                    html.push_str(&format!(" data-meta=\"{}\"", escape_html(meta)));
                }
                html.push('>');
                html.push_str(&escape_html(&cb.literal));
                html.push_str("</code></pre>\n");
                Some(Some(html))
            }
            _ => None,
        };
        match replacement {
            Some(Some(html)) => {
                node.insert_before(raw_node(arena, html));
                node.detach();
            }
            Some(None) => node.detach(),
            None => {}
        }
    }
}

fn image_mime(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            A[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            A[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Embed the images of the composed tree as `data:` URIs. An image that
/// cannot be embedded is replaced by a visible, inert placeholder with its
/// alt text and the reason. URLs are already relative to the root's folder.
#[allow(clippy::too_many_arguments)]
pub(super) fn embed_images<'a>(
    arena: &'a comrak::Arena<'a>,
    tree: &'a AstNode<'a>,
    collection: &Collection,
    lookup: &Lookup,
    grants: &ExternalGrants,
    root: &str,
    state: &mut ExportState<'_>,
) {
    let images: Vec<_> = tree
        .descendants()
        .filter(|n| matches!(n.data.borrow().value, NodeValue::Image(_)))
        .collect();
    let zero = Span {
        line: 1,
        start: 0,
        end: 0,
        utf16_start: 0,
        utf16_end: 0,
    };
    for node in images {
        let url = match &node.data.borrow().value {
            NodeValue::Image(l) => l.url.clone(),
            _ => continue,
        };
        if url.is_empty() || url.starts_with("data:") {
            continue;
        }
        let found = FoundReference {
            kind: ReferenceKind::Image,
            target: url.clone(),
            span: zero,
            dest: None,
            angle: false,
        };
        let r = check(
            root,
            &found,
            &lookup.disk,
            &lookup.facts,
            grants,
            collection,
        );
        let source = match &r.status {
            ReferenceStatus::Resolved
            | ReferenceStatus::NormalizationMismatch
            | ReferenceStatus::CaseMismatch => r.file.clone().map(|f| (f, false)),
            ReferenceStatus::ExternalGranted if state.options.bundle.include_external => r
                .external
                .as_ref()
                .map(|p| (p.to_string_lossy().into_owned(), true)),
            _ => None,
        };
        let outcome: Result<String, (&'static str, String)> = match (&r.status, source) {
            (_, Some((file, external))) => embed_one(collection, state, &file, external),
            (ReferenceStatus::Url, None) => Err((
                "remote-image",
                "It is on the web, and the export does not use the network.".into(),
            )),
            (ReferenceStatus::ExternalGranted, None) => Err((
                "external-image",
                "It is outside the collection. External files are left out unless they are \
                 included on purpose."
                    .into(),
            )),
            (s, None) => Err(("image-unresolved", s.message())),
        };
        match outcome {
            // comrak's safe renderer blanks `data:` URIs other than PNG,
            // GIF, JPEG and WebP, so an embedded SVG or AVIF would become
            // `src=""` with no note (MRK-79). The URI is built here from a
            // fixed MIME type and base64, so it is written as raw HTML,
            // with the alt text and title escaped. An SVG in an `<img>`
            // cannot run script or load anything.
            Ok(uri) if comrak::html::dangerous_url(&uri) => {
                let mut alt = String::new();
                plain_text(node, &mut alt);
                let title = match &node.data.borrow().value {
                    NodeValue::Image(l) if !l.title.is_empty() => {
                        format!(" title=\"{}\"", escape_html(&l.title))
                    }
                    _ => String::new(),
                };
                let html = format!("<img src=\"{uri}\" alt=\"{}\"{title} />", escape_html(&alt));
                node.insert_before(raw_node(arena, html));
                node.detach();
            }
            Ok(uri) => {
                if let NodeValue::Image(l) = &mut node.data.borrow_mut().value {
                    l.url = uri;
                }
            }
            Err((code, reason)) => {
                let mut alt = String::new();
                plain_text(node, &mut alt);
                let html = format!(
                    "<span class=\"mr-missing-asset\" data-mr-code=\"{code}\">[Image not \
                     embedded: {}. {}]</span>",
                    escape_html(if alt.is_empty() { &url } else { &alt }),
                    escape_html(&reason)
                );
                node.insert_before(raw_node(arena, html));
                node.detach();
                state.notes.push(ExportNote {
                    code,
                    target: url,
                    message: reason,
                });
            }
        }
    }
}

fn embed_one(
    collection: &Collection,
    state: &mut ExportState<'_>,
    file: &str,
    external: bool,
) -> Result<String, (&'static str, String)> {
    if let Some(uri) = state.data_uris.get(file) {
        return Ok(uri.clone());
    }
    let Some(mime) = image_mime(file) else {
        return Err((
            "image-type",
            "Only PNG, JPEG, GIF, WebP, AVIF and SVG images are embedded.".into(),
        ));
    };
    let limit = state.options.max_image_bytes;
    let read = if external {
        collection
            .fs()
            .read(std::path::Path::new(file), limit)
            .map_err(|e| e.to_string())
    } else {
        collection.read_file(file, limit).map_err(|e| e.message())
    };
    let bytes = match read {
        Ok(b) => b,
        Err(e) => {
            return Err((
                "image-unreadable",
                format!("It could not be read (limit {limit} bytes): {e}"),
            ));
        }
    };
    if state.embedded_bytes + bytes.len() as u64 > state.options.max_embedded_bytes {
        return Err((
            "image-budget",
            format!(
                "The export already embeds {} bytes of images, the most allowed.",
                state.options.max_embedded_bytes
            ),
        ));
    }
    state.embedded_bytes += bytes.len() as u64;
    let uri = format!("data:{mime};base64,{}", base64(&bytes));
    state.data_uris.insert(file.to_owned(), uri.clone());
    state.embedded.push(file.to_owned());
    Ok(uri)
}

const STYLE: &str = "body{font:16px/1.5 -apple-system,system-ui,\"Segoe UI\",sans-serif;\
max-width:46rem;margin:2rem auto;padding:0 1rem;color:#1d1d1f;background:#fff}\
pre{overflow:auto;padding:.75rem;background:#f4f4f5;border-radius:4px}\
code{font-family:ui-monospace,Menlo,Consolas,monospace}\
img{max-width:100%}table{border-collapse:collapse}th,td{border:1px solid #ccc;padding:.25rem .5rem}\
.mr-include-error,.mr-missing-asset{color:#8a1c1c}\
.mr-computed{margin:1rem 0;padding:.5rem .75rem;border-left:4px solid #2f6f3e;background:#f3f8f4}\
.mr-computed[data-mr-state=stale]{border-color:#9a6700;background:#fff8e5}\
.mr-computed[data-mr-state=missing]{border-color:#8a1c1c;background:#fbeeee}\
figcaption{font-size:.9rem;font-weight:600}\
footer{margin-top:3rem;font-size:.85rem;color:#555}\
@media (prefers-color-scheme:dark){body{color:#e8e8ea;background:#18181b}\
pre{background:#27272a}.mr-computed{background:#1f2a22}\
.mr-computed[data-mr-state=stale]{background:#2d2614}\
.mr-computed[data-mr-state=missing]{background:#2d1818}footer{color:#aaa}\
.mr-include-error,.mr-missing-asset{color:#f19999}}";

/// Wrap composed HTML in a complete, script-free document. The policy
/// blocks every network request and every script; only inline styles and
/// `data:` images load.
fn html_document(root: &str, body: &str) -> String {
    let title = root.rsplit('/').next().unwrap_or(root);
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"generator\" content=\"Markright {} static export\">\n\
         <title>{}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n\
         <main class=\"mr-export\" data-mr-root=\"{}\">\n{body}</main>\n\
         <footer>Static export of {}. Includes are resolved and computed output is frozen; \
         nothing in this file runs code or uses the network.</footer>\n</body>\n</html>\n",
        crate::FORMAT_VERSION,
        escape_html(title),
        escape_html(root),
        escape_html(root),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (i, o) in cases {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn comment_values_cannot_close_the_comment() {
        let v = comment_value("a--b\"c>d-e.md");
        assert!(!v.contains("--") && !v.contains('"') && !v.contains('>'));
        assert!(v.contains("d-e.md"));
    }

    #[test]
    fn single_comments_are_recognized() {
        assert!(is_single_comment("<!-- markright: 0.1 -->\n"));
        assert!(!is_single_comment("<!-- a --><script>x</script>"));
        assert!(!is_single_comment("<div>"));
    }
}
