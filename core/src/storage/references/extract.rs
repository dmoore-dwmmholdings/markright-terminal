//! Find the references a document makes (MRK-14 / MRK-R2).
//!
//! Ordinary Markdown links, images and link reference definitions come
//! from the one production parse (Comrak, `baseline_options()`); Markright
//! file cards and includes come from the production extension recognizer on
//! the same tree, so this never disagrees with the parser or the preview.
//! Each reference records the byte range of its target text so a managed
//! rename can rewrite exactly those bytes and nothing else.

use std::collections::HashSet;

use comrak::nodes::{AstNode, NodeValue};

use crate::DocumentKind;
use crate::document::{Document, ExtensionKind, ParseError, ParseOptions};
use crate::source::{LineIndex, Span};

/// What kind of construct a reference is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReferenceKind {
    /// `[text](target)`.
    Link,
    /// `![alt](target)`.
    Image,
    /// `[label]: target`, used by reference-style links and images.
    Definition,
    /// Markright `:file[label]{src="target"}`: a typed file card.
    FileCard,
    /// Markright `::include{src="target"}`.
    Include,
}

/// One reference as written in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundReference {
    pub kind: ReferenceKind,
    /// The target as the parser reads it (Markdown backslash escapes and
    /// entities already removed; percent escapes kept).
    pub target: String,
    /// The whole construct.
    pub span: Span,
    /// Byte range of the target text in the source, or `None` when the
    /// target cannot be located exactly (a managed rename then reports the
    /// reference instead of guessing).
    pub dest: Option<(usize, usize)>,
    /// The Markdown destination is written in `<...>`.
    pub angle: bool,
}

/// What other documents may need from this one: its references, heading
/// anchors (GFM algorithm, as Comrak renders them) and snippet IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentFacts {
    pub references: Vec<FoundReference>,
    pub anchors: Vec<String>,
    pub snippets: Vec<String>,
}

impl DocumentFacts {
    pub fn has_anchor(&self, fragment: &str) -> bool {
        self.anchors.iter().any(|a| a == fragment)
    }
    pub fn has_snippet(&self, id: &str) -> bool {
        self.snippets.iter().any(|s| s == id)
    }
}

/// Parse `source` once and collect its references, anchors and snippets.
pub fn document_facts(source: &str, kind: DocumentKind) -> Result<DocumentFacts, ParseError> {
    let options = ParseOptions::default();
    if source.len() > options.max_bytes {
        return Err(ParseError::TooLarge {
            bytes: source.len(),
            limit: options.max_bytes,
        });
    }
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, source, &crate::baseline_options());
    let doc = Document::from_root(source, kind, options, root);
    let index = LineIndex::new(source);
    let mut facts = DocumentFacts::default();

    // Markright extensions.
    let mut owned: Vec<(usize, usize)> = Vec::new();
    for ext in doc.extensions() {
        let (kind, src) = match &ext.kind {
            ExtensionKind::FileCard { src, .. } => (ReferenceKind::FileCard, src),
            ExtensionKind::Include { src, .. } => (ReferenceKind::Include, src),
            ExtensionKind::Snippet { id, .. } => {
                facts.snippets.push(id.clone());
                continue;
            }
            _ => continue,
        };
        owned.push((ext.span.start, ext.span.end));
        let dest = source
            .get(ext.span.start..ext.span.end)
            .and_then(|text| text.find("src=\"").map(|i| ext.span.start + i + 5))
            .and_then(|s| source[s..].find('"').map(|n| (s, s + n)))
            .filter(|&(s, e)| &source[s..e] == src.as_str());
        facts.references.push(FoundReference {
            kind,
            target: src.clone(),
            span: ext.span,
            dest,
            angle: false,
        });
    }

    // Markdown links, images, anchors and the blocks definitions cannot be in.
    let mut walker = Walker {
        source,
        index: &index,
        owned: &owned,
        anchorizer: comrak::Anchorizer::new(),
        blocked: Vec::new(),
        paragraphs: Vec::new(),
        reference_urls: HashSet::new(),
        facts: &mut facts,
    };
    walker.walk(root);
    let blocked = std::mem::take(&mut walker.blocked);
    let paragraphs = std::mem::take(&mut walker.paragraphs);
    let reference_urls = std::mem::take(&mut walker.reference_urls);
    definitions(
        source,
        &index,
        &blocked,
        &paragraphs,
        &owned,
        &reference_urls,
        &mut facts,
    );
    facts.references.sort_by_key(|r| (r.span.start, r.span.end));
    Ok(facts)
}

struct Walker<'s, 'f> {
    source: &'s str,
    index: &'s LineIndex,
    owned: &'s [(usize, usize)],
    anchorizer: comrak::Anchorizer,
    /// Byte ranges where a line is not a link reference definition: code,
    /// HTML, paragraphs and headings that remain after Comrak removed
    /// definitions, tables.
    blocked: Vec<(usize, usize)>,
    /// Paragraph ranges. Comrak removes leading link reference
    /// definitions from a paragraph but keeps its start position.
    paragraphs: Vec<(usize, usize)>,
    /// URLs used by reference-style links and images.
    reference_urls: HashSet<String>,
    facts: &'f mut DocumentFacts,
}

fn overlaps(ranges: &[(usize, usize)], (s, e): (usize, usize)) -> bool {
    ranges.iter().any(|&(a, b)| s < b && a < e)
}

pub(super) fn plain_text<'a>(node: &'a AstNode<'a>, out: &mut String) {
    for child in node.children() {
        match &child.data.borrow().value {
            NodeValue::Text(t) => out.push_str(t),
            NodeValue::Code(c) => out.push_str(&c.literal),
            NodeValue::SoftBreak | NodeValue::LineBreak => out.push(' '),
            _ => plain_text(child, out),
        }
    }
}

impl<'a> Walker<'_, '_> {
    fn range(&self, node: &'a AstNode<'a>) -> Option<(usize, usize)> {
        self.index
            .byte_range(self.source, node.data.borrow().sourcepos)
    }

    fn walk(&mut self, node: &'a AstNode<'a>) {
        let value = node.data.borrow().value.clone();
        match &value {
            NodeValue::Paragraph => {
                if let Some(r) = self.range(node) {
                    self.paragraphs.push(r);
                }
            }
            NodeValue::CodeBlock(_) | NodeValue::HtmlBlock(_) | NodeValue::Table(_) => {
                if let Some(r) = self.range(node) {
                    self.blocked.push(r);
                }
            }
            NodeValue::Heading(_) => {
                if let Some(r) = self.range(node) {
                    self.blocked.push(r);
                }
                let mut text = String::new();
                plain_text(node, &mut text);
                let anchor = self.anchorizer.anchorize(&text);
                self.facts.anchors.push(anchor);
            }
            NodeValue::Link(link) | NodeValue::Image(link) => {
                let image = matches!(value, NodeValue::Image(_));
                if let Some(r) = self.range(node)
                    && !overlaps(self.owned, r)
                {
                    match inline_destination(self.source, r, &link.url) {
                        Some((dest, angle)) => {
                            self.facts.references.push(FoundReference {
                                kind: if image {
                                    ReferenceKind::Image
                                } else {
                                    ReferenceKind::Link
                                },
                                target: link.url.clone(),
                                span: self.index.span(self.source, r.0, r.1),
                                dest: Some(dest),
                                angle,
                            });
                        }
                        None if is_autolink(self.source, r) => {}
                        None => {
                            self.reference_urls.insert(link.url.clone());
                        }
                    }
                }
            }
            _ => {}
        }
        for child in node.children() {
            self.walk(child);
        }
    }
}

/// `<scheme:...>`, `<mail@x>` or a GFM bare URL: not a file reference
/// (its URL has a scheme), and there is no `](` destination to rewrite.
fn is_autolink(source: &str, (s, _): (usize, usize)) -> bool {
    !matches!(source.as_bytes().get(s), Some(b'[') | Some(b'!'))
}

fn unescape_backslashes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&n) = chars.peek()
            && n.is_ascii_punctuation()
        {
            out.push(n);
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

/// Parse an inline link destination starting at `at` (after `(` and
/// spaces). Returns the target text range, whether it is in `<...>`, and
/// the offset after it.
fn parse_destination(b: &[u8], at: usize) -> Option<((usize, usize), bool, usize)> {
    if b.get(at) == Some(&b'<') {
        let mut i = at + 1;
        while i < b.len() {
            match b[i] {
                b'\\' => i += 2,
                b'>' => return Some(((at + 1, i), true, i + 1)),
                b'<' | b'\n' | b'\r' => return None,
                _ => i += 1,
            }
        }
        return None;
    }
    let mut i = at;
    let mut depth = 0usize;
    while i < b.len() {
        match b[i] {
            b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => i += 2,
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' if depth == 0 => break,
            b')' => {
                depth -= 1;
                i += 1;
            }
            c if c <= b' ' => break,
            _ => i += 1,
        }
    }
    Some(((at, i), false, i))
}

/// Locate the destination of an inline link or image whose node covers
/// `range` and whose parsed URL is `url`. Tries each `](` from the last,
/// because the link text may itself contain an image, and accepts the one
/// that parses to the same URL and closes the node.
fn inline_destination(
    source: &str,
    (s, e): (usize, usize),
    url: &str,
) -> Option<((usize, usize), bool)> {
    let b = source.as_bytes();
    if e == 0 || b.get(e - 1) != Some(&b')') {
        return None;
    }
    let mut candidates: Vec<usize> = (s..e.saturating_sub(1))
        .filter(|&i| b[i] == b']' && b[i + 1] == b'(')
        .collect();
    candidates.reverse();
    for c in candidates {
        let mut at = c + 2;
        while at < e && matches!(b[at], b' ' | b'\t' | b'\n' | b'\r') {
            at += 1;
        }
        if url.is_empty() && at < e && b[at] == b')' {
            continue;
        }
        let Some(((ds, de), angle, _)) = parse_destination(b, at) else {
            continue;
        };
        if de > e {
            continue;
        }
        let raw = &source[ds..de];
        let matches = raw == url || unescape_backslashes(raw) == url || raw.contains('&');
        if matches {
            return Some(((ds, de), angle));
        }
    }
    None
}

/// Normalize a link label for matching (case-fold, collapse whitespace).
fn label_key(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Find `[label]: destination` definitions. A definition starts a line
/// (after up to three spaces and any `>` block quote markers), lies outside
/// code, HTML, tables, headings and remaining paragraphs, and has its
/// destination on the same line. A definition that a reference-style link
/// uses but that is written another way (destination on the next line) is
/// still indexed, without a rewritable range.
fn definitions(
    source: &str,
    index: &LineIndex,
    blocked: &[(usize, usize)],
    paragraphs: &[(usize, usize)],
    owned: &[(usize, usize)],
    used_urls: &HashSet<String>,
    facts: &mut DocumentFacts,
) {
    let mut seen_labels = HashSet::new();
    let mut found_urls = HashSet::new();
    // A paragraph may start with definitions; after its first other line
    // nothing in it is a definition.
    let mut ended = vec![false; paragraphs.len()];
    for line in 1..=index.line_count() {
        let Some((ls, le)) = index.line_range(source, line) else {
            continue;
        };
        if overlaps(blocked, (ls, ls + 1)) || overlaps(owned, (ls, ls + 1)) {
            continue;
        }
        let para = paragraphs.iter().position(|&(s, e)| ls >= s && ls < e);
        if para.is_some_and(|k| ended[k]) {
            continue;
        }
        let Some((label, (ds, de), angle)) = parse_definition(source, ls, le) else {
            if let Some(k) = para {
                ended[k] = true;
            }
            continue;
        };
        // The first definition of a label wins (CommonMark).
        if !seen_labels.insert(label_key(label)) {
            continue;
        }
        let target = unescape_backslashes(&source[ds..de]);
        found_urls.insert(target.clone());
        facts.references.push(FoundReference {
            kind: ReferenceKind::Definition,
            target,
            span: index.span(source, ls, le),
            dest: Some((ds, de)),
            angle,
        });
    }
    // Reference-style links whose definition was not found above.
    let mut missing: Vec<&String> = used_urls.difference(&found_urls).collect();
    missing.sort();
    for url in missing {
        facts.references.push(FoundReference {
            kind: ReferenceKind::Definition,
            target: url.clone(),
            span: index.span(source, 0, 0),
            dest: None,
            angle: false,
        });
    }
}

/// `[label]: destination ["title"]` on one line (after up to three
/// spaces and `>` markers): label, destination range, `<...>`.
fn parse_definition(source: &str, ls: usize, le: usize) -> Option<(&str, (usize, usize), bool)> {
    let b = source.as_bytes();
    let mut i = ls;
    loop {
        let mut spaces = 0;
        while i < le && b[i] == b' ' && spaces < 3 {
            i += 1;
            spaces += 1;
        }
        if i < le && b[i] == b'>' {
            i += 1;
            continue;
        }
        break;
    }
    if i >= le || b[i] != b'[' {
        return None;
    }
    // Label: up to `]` not escaped, no nested `[`.
    let mut j = i + 1;
    while j < le && b[j] != b']' {
        if b[j] == b'\\' {
            j += 1;
        } else if b[j] == b'[' {
            return None;
        }
        j += 1;
    }
    if j >= le || b[j] != b']' || b.get(j + 1) != Some(&b':') {
        return None;
    }
    let label = &source[i + 1..j];
    if label.trim().is_empty() || label.starts_with('^') {
        return None;
    }
    let mut at = j + 2;
    while at < le && matches!(b[at], b' ' | b'\t') {
        at += 1;
    }
    if at >= le {
        return None;
    }
    let ((ds, de), angle, after) = parse_destination(&b[..le], at)?;
    if ds == de && !angle {
        return None;
    }
    // Only a title may follow on the line.
    let rest = source[after..le].trim();
    if !(rest.is_empty()
        || rest.starts_with('"')
        || rest.starts_with('\'')
        || rest.starts_with('('))
        || (after < le && !matches!(b[after], b' ' | b'\t'))
    {
        return None;
    }
    Some((label, (ds, de), angle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(src: &str, kind: DocumentKind) -> Vec<(ReferenceKind, String, Option<String>)> {
        document_facts(src, kind)
            .unwrap()
            .references
            .into_iter()
            .map(|r| {
                let raw = r.dest.map(|(s, e)| src[s..e].to_owned());
                (r.kind, r.target, raw)
            })
            .collect()
    }

    #[test]
    fn inline_links_and_images() {
        let src = "See [a](x.md \"t\") and ![i](<my pic.png>) and [![n](b.png)](c.md#h).\n";
        let r = refs(src, DocumentKind::Markdown);
        assert_eq!(
            r,
            vec![
                (ReferenceKind::Link, "x.md".into(), Some("x.md".into())),
                (
                    ReferenceKind::Image,
                    "my pic.png".into(),
                    Some("my pic.png".into())
                ),
                (ReferenceKind::Link, "c.md#h".into(), Some("c.md#h".into())),
                (ReferenceKind::Image, "b.png".into(), Some("b.png".into())),
            ]
        );
    }

    #[test]
    fn definitions_and_reference_links() {
        let src =
            "Use [x][d] and [y].\n\n[d]: dir/x.md\n> [y]: <y y.md> \"T\"\n\n```\n[z]: no.md\n```\n";
        let r = refs(src, DocumentKind::Markdown);
        assert_eq!(
            r,
            vec![
                (
                    ReferenceKind::Definition,
                    "dir/x.md".into(),
                    Some("dir/x.md".into())
                ),
                (
                    ReferenceKind::Definition,
                    "y y.md".into(),
                    Some("y y.md".into())
                ),
            ]
        );
    }

    #[test]
    fn markright_cards_and_includes() {
        let src = "Card :file[Spec]{src=\"docs/spec.pdf\"} here.\n\n::include{src=\"parts/a.mrk#snippet=s1\"}\n";
        let r = refs(src, DocumentKind::Markright);
        assert_eq!(
            r,
            vec![
                (
                    ReferenceKind::FileCard,
                    "docs/spec.pdf".into(),
                    Some("docs/spec.pdf".into())
                ),
                (
                    ReferenceKind::Include,
                    "parts/a.mrk#snippet=s1".into(),
                    Some("parts/a.mrk#snippet=s1".into())
                ),
            ]
        );
        // `.md` never opts into extensions.
        assert!(refs(src, DocumentKind::Markdown).is_empty());
    }

    #[test]
    fn anchors_follow_gfm() {
        let f = document_facts(
            "# Hello World\n\n## Hello World\n\n## Café `x`\n",
            DocumentKind::Markdown,
        )
        .unwrap();
        assert_eq!(f.anchors, vec!["hello-world", "hello-world-1", "café-x"]);
    }
}
