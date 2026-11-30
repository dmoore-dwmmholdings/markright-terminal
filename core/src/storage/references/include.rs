//! Document and snippet inclusion (MRK-15, Disegno MRK-R3).
//!
//! `::include{src="doc.mrk"}` places a whole document, and
//! `::include{src="doc.mrk#snippet=id"}` places one named snippet region, as
//! a Comrak AST subtree in the including document. The rules:
//!
//! - Targets resolve with the MRK-14 reference rules ([`super::index`]):
//!   relative to the document that contains the include (never to the
//!   embedding document), with the same traversal, hidden-name, symbolic
//!   link, Unicode and case checks.
//! - Each included subtree keeps its origin: an [`Inclusion`] records the
//!   source path, snippet, byte range and first line, and the HTML wraps it
//!   in `<div class="mr-include" data-mr-origin=...>`.
//! - Relative links and images in included text keep pointing at what they
//!   pointed at from their own source file. They are rewritten relative to
//!   the root document's folder.
//! - Heading anchors are namespaced per inclusion, so nested and repeated
//!   includes have unique ids. Same-document `#fragment` links inside an
//!   included subtree follow its namespace.
//! - `headingOffset` adds to heading levels, cumulatively through nested
//!   includes. A level above 6 is reported, not silently clamped.
//! - Missing targets and snippets, cycles, and depth, count and size limits
//!   are local: the include is replaced by a visible inert error block and
//!   a diagnostic, and the rest of the document still renders.
//! - External (granted) files are not included: an include brings its own
//!   relative references with it, and a single-file grant does not give
//!   access to them (NFR: no recursive access from a user-selected file).
//! - A [`Composition`] lists every file it read or tried to read with a
//!   content hash. [`CompositionCache`] drops every cached preview or export
//!   that depends on a changed path, and [`ReferenceIndex::include_dependents`]
//!   lists the open documents a change affects (MRK-R3.AC3).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Mutex;

use comrak::nodes::{Ast, AstNode, LineColumn, NodeValue};

use super::extract::{FoundReference, ReferenceKind, plain_text};
use super::index::{ExternalGrants, Lookup, ReferenceIndex, ReferenceStatus, check};
use super::resolve::{Spelling, Target, encode_path, parent_of, relative_path, resolve_target};
use super::static_export::{
    ExportState, INCLUDE_CLOSE_MARKDOWN, embed_images, freeze_scripts, include_error_markdown,
    include_open_markdown, markdown_blocks, prepare_html, sanitize_markdown,
};
use crate::diagnostic::{Diagnostic, Severity};
use crate::document::{Document, ExtensionKind, ParseError, ParseOptions};
use crate::profile::DocumentKind;
use crate::source::{LineIndex, Span};
use crate::storage::collection::{Collection, content_hash};
use crate::storage::name;

/// Limits on one composition. A limit that is reached stops only the
/// include that reached it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncludeLimits {
    /// Most nested includes below the root document.
    pub max_depth: usize,
    /// Most inclusions in one composition.
    pub max_includes: usize,
    /// Most bytes of included source text in one composition (the root
    /// document is not counted).
    pub max_bytes: usize,
}

impl Default for IncludeLimits {
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_includes: 256,
            max_bytes: 16 * 1024 * 1024,
        }
    }
}

/// One placed subtree. Index 0 of [`Composition::inclusions`] is the root
/// document itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inclusion {
    /// The inclusion whose source holds the `::include` (none for the root).
    pub parent: Option<usize>,
    /// Collection-relative path of the source document.
    pub path: String,
    /// Snippet id, or `None` for the whole document.
    pub snippet: Option<String>,
    /// Byte range of the included text in the source document.
    pub range: (usize, usize),
    /// One-based source line of `range.0`.
    pub line: usize,
    /// The `::include` directive in the parent's source.
    pub directive: Option<Span>,
    /// Cumulative heading offset applied to this subtree.
    pub heading_offset: u8,
    /// Prefix of this subtree's heading ids (`""` for the root).
    pub namespace: String,
    /// Nesting depth (0 for the root).
    pub depth: usize,
}

/// A heading id in the composed output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    /// Unique id in the composed HTML.
    pub id: String,
    /// The id the heading has in its own source document.
    pub local: String,
    /// Index into [`Composition::inclusions`].
    pub inclusion: usize,
}

/// A diagnostic in one of the composed source documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeDiagnostic {
    /// Collection-relative path of the document the span refers to.
    pub path: String,
    /// The inclusion being composed when it was found.
    pub inclusion: usize,
    pub diagnostic: Diagnostic,
}

/// A document with its includes resolved.
#[derive(Debug, Clone)]
pub struct Composition {
    /// Collection-relative path of the root document.
    pub root: String,
    /// Hash of the root text that was composed.
    pub root_hash: u64,
    /// Sanitized, inert HTML.
    pub html: String,
    pub inclusions: Vec<Inclusion>,
    pub anchors: Vec<Anchor>,
    pub diagnostics: Vec<IncludeDiagnostic>,
    /// Every collection path the composition read (with the hash of the
    /// bytes used) or looked for and did not find (`None`).
    pub dependencies: BTreeMap<String, Option<u64>>,
}

impl Composition {
    /// The composition used `path` or looked for it.
    pub fn depends_on(&self, path: &str) -> bool {
        path == self.root || self.dependencies.contains_key(path)
    }

    /// The composition still matches `root_text` and the files in `index`.
    pub fn is_current(&self, index: &ReferenceIndex, root_text: &str) -> bool {
        content_hash(root_text.as_bytes()) == self.root_hash
            && self
                .dependencies
                .iter()
                .all(|(path, hash)| index.sources.get(path).map(|b| content_hash(b)) == *hash)
    }

    /// Diagnostics with severity `Error`.
    pub fn errors(&self) -> impl Iterator<Item = &IncludeDiagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.diagnostic.severity == Severity::Error)
    }
}

/// Cached compositions (live previews and exports) by root path. A source
/// change drops every entry that depends on it (MRK-R3.AC3).
#[derive(Debug, Clone, Default)]
pub struct CompositionCache {
    entries: BTreeMap<String, Composition>,
}

impl CompositionCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The cached composition of `root`, only while it is still current.
    pub fn get(&self, root: &str, root_text: &str, index: &ReferenceIndex) -> Option<&Composition> {
        self.entries
            .get(root)
            .filter(|c| c.is_current(index, root_text))
    }

    pub fn insert(&mut self, composition: Composition) {
        self.entries.insert(composition.root.clone(), composition);
    }

    /// Drop every entry that depends on `changed` (an edit, create, delete
    /// or rename of that path). Returns the dropped roots, sorted.
    pub fn invalidate(&mut self, changed: &str) -> Vec<String> {
        let gone: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, c)| c.depends_on(changed))
            .map(|(k, _)| k.clone())
            .collect();
        for k in &gone {
            self.entries.remove(k);
        }
        gone
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl ReferenceIndex {
    /// Documents whose composition changes when `path` changes: every
    /// document that includes it, directly or through other includes,
    /// including includes of `path` that are currently missing. Sorted;
    /// `path` itself is not listed.
    pub fn include_dependents(&self, path: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        let mut queue = VecDeque::from([path.to_owned()]);
        while let Some(p) = queue.pop_front() {
            for d in self.documents() {
                let hit = d.references.iter().any(|r| {
                    r.kind == ReferenceKind::Include
                        && (r.file.as_deref() == Some(&p) || r.normalized.as_deref() == Some(&p))
                });
                if hit && d.path != path && out.insert(d.path.clone()) {
                    queue.push_back(d.path.clone());
                }
            }
        }
        out.into_iter().collect()
    }
}

impl Collection {
    /// Compose `root` (collection-relative path) from `root_text` (the
    /// editor's current text, which may be unsaved) with every include
    /// resolved against `index`. Fails only when the root itself is over
    /// the parse limit; every problem below the root is local.
    pub fn compose(
        &self,
        index: &ReferenceIndex,
        grants: &ExternalGrants,
        root: &str,
        root_text: &str,
        limits: IncludeLimits,
    ) -> Result<Composition, ParseError> {
        self.compose_with(index, grants, root, root_text, limits, None)
            .map(|(c, _, _)| c)
    }

    /// [`Collection::compose`] with optional export hooks. In Markdown
    /// export mode the second value is the flattened Markdown and the
    /// composition's HTML is empty.
    pub(super) fn compose_with<'e>(
        &self,
        index: &ReferenceIndex,
        grants: &ExternalGrants,
        root: &str,
        root_text: &str,
        limits: IncludeLimits,
        export: Option<ExportState<'e>>,
    ) -> Result<(Composition, String, Option<ExportState<'e>>), ParseError> {
        let max = ParseOptions::default().max_bytes;
        if root_text.len() > max {
            return Err(ParseError::TooLarge {
                bytes: root_text.len(),
                limit: max,
            });
        }
        let empty = Lookup {
            disk: super::index::Disk::default(),
            facts: BTreeMap::new(),
        };
        let lookup = index.lookup.as_deref().unwrap_or(&empty);
        let arena = comrak::Arena::new();
        let mut c = Composer {
            arena: &arena,
            options: crate::baseline_options(),
            collection: self,
            index,
            lookup,
            grants,
            limits,
            root: root.to_owned(),
            root_text,
            root_dir: parent_of(root).to_owned(),
            inclusions: Vec::new(),
            anchors: Vec::new(),
            diagnostics: Vec::new(),
            dependencies: BTreeMap::new(),
            ids: HashMap::new(),
            used_ids: HashSet::new(),
            namespaces: comrak::Anchorizer::new(),
            stack: vec![(root.to_owned(), None)],
            included_bytes: 0,
            export,
        };
        c.inclusions.push(Inclusion {
            parent: None,
            path: root.to_owned(),
            snippet: None,
            range: (0, root_text.len()),
            line: 1,
            directive: None,
            heading_offset: 0,
            namespace: String::new(),
            depth: 0,
        });
        let kind = name::document_kind(root).unwrap_or(DocumentKind::Markdown);
        let tree = c.unit(root, kind, root_text, None, 0);
        let mut queue = VecDeque::new();
        for node in tree.descendants() {
            if matches!(node.data.borrow().value, NodeValue::Heading(_))
                && let Some(id) = c.ids.get(&(node as *const _ as usize))
            {
                queue.push_back(id.clone());
            }
        }
        let mut html = String::new();
        let mut markdown = String::new();
        let markdown_mode = c.export.as_ref().is_some_and(|e| e.markdown);
        if markdown_mode {
            if let Some(state) = c.export.as_mut() {
                sanitize_markdown(c.arena, &c.options, tree, state);
            }
            comrak::format_commonmark(tree, &c.options, &mut markdown)
                .expect("writing to a String cannot fail");
        } else {
            if let Some(state) = c.export.as_mut() {
                prepare_html(c.arena, tree);
                embed_images(c.arena, tree, c.collection, c.lookup, c.grants, root, state);
            }
            let adapter = HeadingIds(Mutex::new(queue));
            let mut plugins = comrak::options::Plugins::default();
            plugins.render.heading_adapter = Some(&adapter);
            comrak::format_html_with_plugins(tree, &c.options, &mut html, &plugins)
                .expect("writing to a String cannot fail");
        }
        let Composer {
            inclusions,
            anchors,
            mut diagnostics,
            dependencies,
            export,
            ..
        } = c;
        diagnostics.sort_by(|a, b| {
            (a.inclusion, a.diagnostic.span.start).cmp(&(b.inclusion, b.diagnostic.span.start))
        });
        Ok((
            Composition {
                root: root.to_owned(),
                root_hash: content_hash(root_text.as_bytes()),
                html,
                inclusions,
                anchors,
                diagnostics,
                dependencies,
            },
            markdown,
            export,
        ))
    }
}

/// Writes each heading's composed id, in document order.
struct HeadingIds(Mutex<VecDeque<String>>);

impl comrak::adapters::HeadingAdapter for HeadingIds {
    fn enter(
        &self,
        output: &mut dyn fmt::Write,
        heading: &comrak::adapters::HeadingMeta,
        _sourcepos: Option<comrak::nodes::Sourcepos>,
    ) -> fmt::Result {
        let id = self.0.lock().ok().and_then(|mut q| q.pop_front());
        match id {
            Some(id) => write!(output, "<h{} id=\"{}\">", heading.level, escape(&id)),
            None => write!(output, "<h{}>", heading.level),
        }
    }

    fn exit(
        &self,
        output: &mut dyn fmt::Write,
        heading: &comrak::adapters::HeadingMeta,
    ) -> fmt::Result {
        writeln!(output, "</h{}>", heading.level)
    }
}

fn escape(s: &str) -> String {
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

/// Replace every byte in `[s, e)` except line endings. Byte offsets and
/// line numbers stay the same, so spans map to the original source.
fn blank(bytes: &mut [u8], s: usize, e: usize) {
    for b in &mut bytes[s..e] {
        if *b != b'\n' && *b != b'\r' {
            *b = b' ';
        }
    }
}

type Key = (String, Option<String>);

struct Composer<'a, 'c, 'e> {
    arena: &'a comrak::Arena<'a>,
    options: comrak::Options<'static>,
    collection: &'c Collection,
    index: &'c ReferenceIndex,
    lookup: &'c Lookup,
    grants: &'c ExternalGrants,
    limits: IncludeLimits,
    root: String,
    root_text: &'c str,
    root_dir: String,
    inclusions: Vec<Inclusion>,
    anchors: Vec<Anchor>,
    diagnostics: Vec<IncludeDiagnostic>,
    dependencies: BTreeMap<String, Option<u64>>,
    /// Heading node address to composed id.
    ids: HashMap<usize, String>,
    used_ids: HashSet<String>,
    namespaces: comrak::Anchorizer,
    stack: Vec<Key>,
    included_bytes: usize,
    /// Static export hooks (MRK-17); `None` for previews.
    export: Option<ExportState<'e>>,
}

/// An `::include` found in a unit, by source line.
struct Directive {
    line: usize,
    src: String,
    heading_offset: u8,
    span: Span,
}

impl<'a> Composer<'a, '_, '_> {
    fn node(&self, value: NodeValue) -> &'a AstNode<'a> {
        self.arena.alloc(AstNode::new(RefCell::new(Ast::new(
            value,
            LineColumn { line: 0, column: 0 },
        ))))
    }

    fn diag(
        &mut self,
        path: &str,
        inclusion: usize,
        code: &'static str,
        severity: Severity,
        span: Span,
        message: String,
    ) {
        self.diagnostics.push(IncludeDiagnostic {
            path: path.to_owned(),
            inclusion,
            diagnostic: Diagnostic {
                code,
                severity,
                message,
                span,
            },
        });
    }

    /// Parse one unit (a whole document, or the region of one snippet) into
    /// a Comrak tree with its own headings and links adjusted and its
    /// includes replaced by their subtrees.
    fn unit(
        &mut self,
        path: &str,
        kind: DocumentKind,
        source: &str,
        region: Option<(usize, usize)>,
        inclusion: usize,
    ) -> &'a AstNode<'a> {
        let lines = LineIndex::new(source);
        let mut bytes = source.as_bytes().to_vec();
        if let Some((s, e)) = region {
            blank(&mut bytes, 0, s);
            let len = bytes.len();
            blank(&mut bytes, e, len);
        }
        let masked = String::from_utf8(bytes).expect("only whole characters are replaced");
        // Recognize extensions on the same text the tree is parsed from.
        let pre_arena = comrak::Arena::new();
        let pre = comrak::parse_document(&pre_arena, &masked, &self.options);
        let doc = Document::from_root(&masked, kind, ParseOptions::default(), pre);
        let mut bytes = masked.into_bytes();
        let mut directives = Vec::new();
        for ext in doc.extensions() {
            match &ext.kind {
                ExtensionKind::Include {
                    src,
                    heading_offset,
                } => {
                    let (s, e) = (ext.span.start, ext.span.end);
                    // A thematic break marks the place; the line keeps its
                    // length so every other position is unchanged.
                    blank(&mut bytes, s, e);
                    bytes[s..s + 3].copy_from_slice(b"***");
                    directives.push(Directive {
                        line: lines.line_of(s),
                        src: src.clone(),
                        heading_offset: *heading_offset,
                        span: lines.span(source, s, e),
                    });
                }
                ExtensionKind::Snippet { .. } if region.is_none() => {
                    // The region renders in place; its marker lines do not.
                    for at in [ext.span.start, ext.span.end.saturating_sub(1)] {
                        if let Some((s, e)) = lines.line_range(source, lines.line_of(at)) {
                            blank(&mut bytes, s, e);
                        }
                    }
                }
                _ => {}
            }
        }
        let text = String::from_utf8(bytes).expect("only whole characters are replaced");
        let tree = comrak::parse_document(self.arena, &text, &self.options);
        self.adjust(tree, path, source, &lines, inclusion);
        if let Some(state) = self.export.as_mut() {
            freeze_scripts(
                self.arena,
                &self.options,
                tree,
                path,
                kind,
                source,
                region,
                &lines,
                state,
            );
        }

        let placeholders: Vec<(usize, &'a AstNode<'a>)> = tree
            .children()
            .filter(|n| matches!(n.data.borrow().value, NodeValue::ThematicBreak))
            .map(|n| (n.data.borrow().sourcepos.start.line, n))
            .collect();
        for d in directives {
            let replacement = self.include(path, &d, inclusion);
            match placeholders.iter().find(|(l, _)| *l == d.line) {
                Some((_, at)) => {
                    for n in replacement {
                        at.insert_before(n);
                    }
                    at.detach();
                }
                None => {
                    for n in replacement {
                        tree.append(n);
                    }
                }
            }
        }
        tree
    }

    /// Heading levels and ids, and links and images of one unit. Runs
    /// before the unit's includes are placed, so each subtree is adjusted
    /// once, by its own unit.
    fn adjust(
        &mut self,
        tree: &'a AstNode<'a>,
        path: &str,
        source: &str,
        lines: &LineIndex,
        inclusion: usize,
    ) {
        let (offset, namespace) = {
            let i = &self.inclusions[inclusion];
            (i.heading_offset, i.namespace.clone())
        };
        let mut local = comrak::Anchorizer::new();
        let mut local_ids: HashMap<String, String> = HashMap::new();
        for node in tree.descendants() {
            let mut data = node.data.borrow_mut();
            let NodeValue::Heading(h) = &mut data.value else {
                continue;
            };
            let level = h.level + offset;
            if level > 6 {
                h.level = 6;
                let pos = data.sourcepos;
                drop(data);
                let span = lines
                    .byte_range(source, pos)
                    .map(|(s, e)| lines.span(source, s, e))
                    .unwrap_or_else(|| lines.span(source, 0, 0));
                self.diag(
                    path,
                    inclusion,
                    "heading-level-overflow",
                    Severity::Warning,
                    span,
                    format!(
                        "With a heading offset of {offset}, this heading would be level {level}. \
                         HTML stops at level 6, so it is shown as level 6. Lower the offset."
                    ),
                );
            } else {
                h.level = level;
                drop(data);
            }
            let mut text = String::new();
            plain_text(node, &mut text);
            let slug = local.anchorize(&text);
            let mut id = if namespace.is_empty() {
                slug.clone()
            } else {
                format!("{namespace}--{slug}")
            };
            if self.used_ids.contains(&id) {
                let mut n = 1;
                while self.used_ids.contains(&format!("{id}-{n}")) {
                    n += 1;
                }
                id = format!("{id}-{n}");
            }
            self.used_ids.insert(id.clone());
            local_ids.insert(slug.clone(), id.clone());
            self.ids.insert(node as *const _ as usize, id.clone());
            self.anchors.push(Anchor {
                id,
                local: slug,
                inclusion,
            });
        }
        if inclusion == 0 {
            // The root's own links already resolve from the root's folder.
            return;
        }
        for node in tree.descendants() {
            let mut data = node.data.borrow_mut();
            let (NodeValue::Link(link) | NodeValue::Image(link)) = &mut data.value else {
                continue;
            };
            if let Some(url) = self.rebase(path, &link.url, &local_ids) {
                link.url = url;
            }
        }
    }

    /// A link target written in `path`, made relative to the root
    /// document's folder. `None` leaves it as written.
    fn rebase(&self, path: &str, url: &str, local_ids: &HashMap<String, String>) -> Option<String> {
        let raw_fragment = url.split_once('#').map(|(_, f)| f);
        match resolve_target(path, url).ok()?.target {
            Target::SameDocument { fragment } => match local_ids.get(&fragment) {
                Some(id) => Some(format!("#{id}")),
                None => Some(format!(
                    "{}#{}",
                    encode_path(&relative_path(&self.root_dir, path), Spelling::default()),
                    raw_fragment.unwrap_or("")
                )),
            },
            Target::Collection { path: target, .. } => {
                let mut out =
                    encode_path(&relative_path(&self.root_dir, &target), Spelling::default());
                if let Some(f) = raw_fragment {
                    out.push('#');
                    out.push_str(f);
                }
                Some(out)
            }
            Target::Url { .. } | Target::External { .. } => None,
        }
    }

    /// An inert, visible error block in place of an include.
    fn error_block(
        &mut self,
        path: &str,
        inclusion: usize,
        d: &Directive,
        code: &'static str,
        message: String,
    ) -> Vec<&'a AstNode<'a>> {
        let html = format!(
            "<p class=\"mr-include-error\" data-mr-code=\"{code}\">Not included: {}</p>\n",
            escape(&message)
        );
        let markdown = self
            .export
            .as_ref()
            .is_some_and(|e| e.markdown)
            .then(|| include_error_markdown(code, &message));
        self.diag(path, inclusion, code, Severity::Error, d.span, message);
        match markdown {
            Some(md) => markdown_blocks(self.arena, &self.options, &md),
            None => vec![self.node(NodeValue::Raw(html))],
        }
    }

    fn include(&mut self, path: &str, d: &Directive, parent: usize) -> Vec<&'a AstNode<'a>> {
        let found = FoundReference {
            kind: ReferenceKind::Include,
            target: d.src.clone(),
            span: d.span,
            dest: None,
            angle: false,
        };
        let r = check(
            path,
            &found,
            &self.lookup.disk,
            &self.lookup.facts,
            self.grants,
            self.collection,
        );
        if let Some(n) = &r.normalized
            && r.file.as_deref() != Some(n.as_str())
        {
            self.dependencies.entry(n.clone()).or_insert(None);
        }
        let self_root = r.file.as_deref() == Some(self.root.as_str());
        match &r.status {
            ReferenceStatus::Resolved => {}
            // The root's unsaved text may define a snippet the index has
            // not seen; it is looked up below.
            ReferenceStatus::MissingFragment(_) if self_root => {}
            s if s.is_warning() => {
                let message = format!("{} The include still works here.", s.message());
                self.diag(
                    path,
                    parent,
                    "include-portability",
                    Severity::Warning,
                    d.span,
                    message,
                );
            }
            ReferenceStatus::ExternalGranted
            | ReferenceStatus::ExternalNotGranted
            | ReferenceStatus::ExternalUnavailable => {
                return self.error_block(
                    path,
                    parent,
                    d,
                    "include-external",
                    "Files outside the collection are not included, because their own \
                     references would need access beyond the selected file."
                        .into(),
                );
            }
            ReferenceStatus::MissingFragment(f) if f.starts_with("snippet=") => {
                let id = &f["snippet=".len()..];
                return self.error_block(
                    path,
                    parent,
                    d,
                    "include-missing-snippet",
                    format!("The document has no snippet \"{id}\"."),
                );
            }
            s => {
                let code = match s {
                    ReferenceStatus::Missing => "include-missing",
                    ReferenceStatus::MissingFragment(_) => "include-fragment",
                    _ => "include-invalid",
                };
                let message = s.message();
                return self.error_block(path, parent, d, code, message);
            }
        }
        let Some(file) = r.file.clone() else {
            return self.error_block(
                path,
                parent,
                d,
                "include-missing",
                ReferenceStatus::Missing.message(),
            );
        };
        let snippet = match r.fragment.as_deref() {
            None | Some("") => None,
            Some(f) => match f.strip_prefix("snippet=") {
                Some(id) => Some(id.to_owned()),
                None => {
                    return self.error_block(
                        path,
                        parent,
                        d,
                        "include-fragment",
                        format!(
                            "An include selects a snippet with `#snippet=name`, not a heading \
                             (`#{f}`). Wrap the part to include in a snippet."
                        ),
                    );
                }
            },
        };
        let key: Key = (file.clone(), snippet.clone());
        if let Some(at) = self.stack.iter().position(|k| *k == key) {
            let mut chain: Vec<String> = self.stack[at..].iter().map(describe).collect();
            chain.push(describe(&key));
            return self.error_block(
                path,
                parent,
                d,
                "include-cycle",
                format!(
                    "This include would repeat forever: {}.",
                    chain.join(" includes ")
                ),
            );
        }
        let depth = self.stack.len();
        if depth > self.limits.max_depth {
            let limit = self.limits.max_depth;
            return self.error_block(
                path,
                parent,
                d,
                "include-too-deep",
                format!("Includes are nested more than {limit} levels deep here."),
            );
        }
        if self.inclusions.len() > self.limits.max_includes {
            let limit = self.limits.max_includes;
            return self.error_block(
                path,
                parent,
                d,
                "include-too-many",
                format!("The document already includes {limit} parts, the most allowed."),
            );
        }
        let text: String = if self_root {
            self.root_text.to_owned()
        } else {
            match self
                .index
                .sources
                .get(&file)
                .map(|b| std::str::from_utf8(b))
            {
                Some(Ok(t)) => {
                    self.dependencies
                        .insert(file.clone(), Some(content_hash(t.as_bytes())));
                    t.to_owned()
                }
                _ => {
                    self.dependencies.entry(file.clone()).or_insert(None);
                    return self.error_block(
                        path,
                        parent,
                        d,
                        "include-unreadable",
                        "The document could not be read as text.".into(),
                    );
                }
            }
        };
        let kind = name::document_kind(&file).unwrap_or(DocumentKind::Markdown);
        let region = match &snippet {
            None => (0, text.len()),
            Some(id) => {
                let doc = Document::parse(&text, kind).ok();
                let found: Vec<(usize, usize)> = doc
                    .iter()
                    .flat_map(|doc| doc.extensions())
                    .filter_map(|e| match &e.kind {
                        ExtensionKind::Snippet { id: i, content } if i == id => Some(*content),
                        _ => None,
                    })
                    .collect();
                match found.as_slice() {
                    [one] => *one,
                    [] => {
                        return self.error_block(
                            path,
                            parent,
                            d,
                            "include-missing-snippet",
                            format!("The document has no snippet \"{id}\"."),
                        );
                    }
                    _ => {
                        return self.error_block(
                            path,
                            parent,
                            d,
                            "include-duplicate-snippet",
                            format!(
                                "The document defines the snippet \"{id}\" more than once, so \
                                 neither can be included."
                            ),
                        );
                    }
                }
            }
        };
        let bytes = region.1 - region.0;
        if self.included_bytes + bytes > self.limits.max_bytes {
            let limit = self.limits.max_bytes;
            return self.error_block(
                path,
                parent,
                d,
                "include-too-large",
                format!(
                    "Including this would bring the included text over {limit} bytes. Nothing \
                     was cut; this part is left out."
                ),
            );
        }
        self.included_bytes += bytes;

        let heading_offset = self.inclusions[parent].heading_offset + d.heading_offset;
        let label = match &snippet {
            Some(id) => format!("{file} {id}"),
            None => file.clone(),
        };
        let namespace = self
            .namespaces
            .anchorize(&label.replace(['/', '.', '\\'], "-"));
        let lines = LineIndex::new(&text);
        let id = self.inclusions.len();
        self.inclusions.push(Inclusion {
            parent: Some(parent),
            path: file.clone(),
            snippet: snippet.clone(),
            range: region,
            line: lines.line_of(region.0),
            directive: Some(d.span),
            heading_offset,
            namespace,
            depth,
        });
        self.stack.push(key);
        let sub = self.unit(&file, kind, &text, snippet.as_ref().map(|_| region), id);
        self.stack.pop();

        let mut open = format!(
            "<div class=\"mr-include\" data-mr-origin=\"{}\"",
            escape(&file)
        );
        if let Some(s) = &snippet {
            open.push_str(&format!(" data-mr-snippet=\"{}\"", escape(s)));
        }
        open.push_str(&format!(
            " data-mr-line=\"{}\" data-mr-inclusion=\"{id}\">\n",
            lines.line_of(region.0)
        ));
        let markdown = self.export.as_ref().is_some_and(|e| e.markdown);
        let mut out = if markdown {
            markdown_blocks(
                self.arena,
                &self.options,
                &include_open_markdown(&file, snippet.as_deref(), lines.line_of(region.0), id),
            )
        } else {
            vec![self.node(NodeValue::Raw(open))]
        };
        out.extend(sub.children());
        if markdown {
            out.extend(markdown_blocks(
                self.arena,
                &self.options,
                INCLUDE_CLOSE_MARKDOWN,
            ));
        } else {
            out.push(self.node(NodeValue::Raw("</div>\n".into())));
        }
        for n in &out {
            n.detach();
        }
        out
    }
}

fn describe((path, snippet): &Key) -> String {
    match snippet {
        Some(id) => format!("{path}#snippet={id}"),
        None => path.clone(),
    }
}
