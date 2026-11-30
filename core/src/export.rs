//! Import and export. Source export is byte-exact. HTML export is inert:
//! raw HTML is escaped into visible text, dangerous URLs are removed with a
//! diagnostic, and nothing else is dropped.

use crate::diagnostic::{Diagnostic, Severity};
use crate::document::{Document, ParseError, ParseOptions};
use crate::profile::DocumentKind;
use crate::source::LineIndex;
use comrak::nodes::NodeValue;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The bytes are not UTF-8. Nothing is replaced or guessed.
    InvalidUtf8 {
        offset: usize,
    },
    Parse(ParseError),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::InvalidUtf8 { offset } => write!(
                f,
                "The file is not valid UTF-8 text (first bad byte at offset {offset}). It was \
                 not opened, so no text was replaced or lost."
            ),
            ImportError::Parse(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ImportError {}

/// Import file bytes. Invalid UTF-8 is refused, never lossily decoded. The
/// BOM and every line ending are kept.
pub fn import_bytes(
    bytes: &[u8],
    kind: DocumentKind,
    options: ParseOptions,
) -> Result<Document, ImportError> {
    let source = std::str::from_utf8(bytes).map_err(|e| ImportError::InvalidUtf8 {
        offset: e.valid_up_to(),
    })?;
    Document::parse_cancellable(source, kind, options, &|| false).map_err(ImportError::Parse)
}

/// Export the source. This is the exact imported byte sequence.
pub fn export_source(document: &Document) -> Vec<u8> {
    document.source().as_bytes().to_vec()
}

#[derive(Clone, Debug)]
pub struct HtmlExport {
    pub html: String,
    /// The document's diagnostics plus every change the HTML export made.
    pub diagnostics: Vec<Diagnostic>,
}

/// Render sanitized, inert HTML. Markright extensions are not resolved here
/// (MRK-14 to MRK-17); their source stays visible as text or code.
pub fn export_html(document: &Document) -> HtmlExport {
    let source = document.source();
    let options = crate::baseline_options();
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, source, &options);
    let index = LineIndex::new(source);
    let mut diagnostics = document.diagnostics().to_vec();
    let marker_line = document.kind() == DocumentKind::Markright;
    for node in root.descendants() {
        let data = node.data.borrow();
        let Some((start, end)) = index.byte_range(source, data.sourcepos) else {
            continue;
        };
        let mut add = |code, message: String| {
            diagnostics.push(Diagnostic {
                code,
                severity: Severity::Warning,
                message,
                span: index.span(source, start, end),
            })
        };
        match &data.value {
            NodeValue::Link(link) | NodeValue::Image(link)
                if comrak::html::dangerous_url(&link.url) =>
            {
                add(
                    "unsafe-url-removed",
                    format!(
                        "The link target `{}` uses a scheme that can run code, so the exported link \
                     has no target. The link text and the source are kept.",
                        link.url
                    ),
                )
            }
            NodeValue::HtmlBlock(b)
                if marker_line
                    && start == source.find("<!--").unwrap_or(usize::MAX)
                    && is_marker(&b.literal) => {}
            NodeValue::HtmlBlock(_) | NodeValue::HtmlInline(_) => add(
                "raw-html-escaped",
                "Raw HTML is not run in Markright. It is shown as text in the export.".into(),
            ),
            _ => {}
        }
    }
    let mut at = 0;
    while let Some(p) = source[at..].find('\0') {
        let s = at + p;
        diagnostics.push(Diagnostic {
            code: "nul-replaced",
            severity: Severity::Warning,
            message: "The source has a NUL character. CommonMark shows it as U+FFFD in the \
                      export; the source keeps the original character."
                .into(),
            span: index.span(source, s, s + 1),
        });
        at = s + 1;
    }
    diagnostics.sort_by_key(|d| d.span.start);
    let mut html = String::new();
    comrak::format_html(root, &options, &mut html).expect("writing to a String cannot fail");
    HtmlExport {
        html: stable_code_attributes(&html),
        diagnostics,
    }
}

/// Comrak 0.59 writes `class` and `data-meta` on `<code>` in hash-map order,
/// which varies between runs. Put `class` first so exports are reproducible.
/// Attribute values are escaped, so they hold no `"`.
fn stable_code_attributes(html: &str) -> String {
    const OPEN: &str = "<code data-meta=\"";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(p) = rest.find(OPEN) {
        out.push_str(&rest[..p]);
        let after = &rest[p + OPEN.len()..];
        let parsed = after.find('"').and_then(|m| {
            let tail = after[m..].strip_prefix("\" class=\"")?;
            let c = tail.find('"')?;
            tail[c..]
                .starts_with("\">")
                .then(|| (&after[..m], &tail[..c], &tail[c + 2..]))
        });
        match parsed {
            Some((meta, class, next)) => {
                out.push_str(&format!("<code class=\"{class}\" data-meta=\"{meta}\">"));
                rest = next;
            }
            None => {
                out.push_str(OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_marker(literal: &str) -> bool {
    literal
        .trim_start_matches('\u{FEFF}')
        .trim_end_matches(['\r', '\n'])
        == "<!-- markright: 0.1 -->"
}

#[cfg(test)]
mod tests {
    #[test]
    fn code_attributes_are_ordered() {
        let a = "<pre><code data-meta=\"id=&quot;a&quot;\" class=\"language-x\">1\n</code></pre>\n<code>x</code>";
        let b = "<pre><code class=\"language-x\" data-meta=\"id=&quot;a&quot;\">1\n</code></pre>\n<code>x</code>";
        assert_eq!(super::stable_code_attributes(a), b);
        assert_eq!(super::stable_code_attributes(b), b);
    }
}
