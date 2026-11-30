//! Format profile dispatch (format 0.1, "Identity and baseline"). Mirrors
//! `src/format.mjs`; both run the shared `fixtures/format-markers-0.1.json`.

use crate::diagnostic::{Diagnostic, Severity};
use crate::source::LineIndex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentKind {
    /// Ordinary Markdown (`.md` and any non-`.mrk` extension).
    Markdown,
    /// Markright source (`.mrk`).
    Markright,
}

impl DocumentKind {
    /// Kind from a file extension, with or without the leading dot. Only
    /// `.mrk` (case-sensitive, as names are in 0.1) opts into extensions.
    pub fn from_extension(extension: &str) -> Self {
        if extension.trim_start_matches('.') == "mrk" {
            DocumentKind::Markright
        } else {
            DocumentKind::Markdown
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub kind: DocumentKind,
    /// Whether Markright extensions are interpreted.
    pub extensions_enabled: bool,
    /// The format version in effect, `None` when extensions are off.
    pub version: Option<&'static str>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Decide the profile from the first physical line. A `.md` file never opts
/// in. A `.mrk` file without a marker is 0.1. A marker candidate that is not
/// exactly `<!-- markright: 0.1 -->` fails closed with a diagnostic.
pub fn detect_profile(source: &str, kind: DocumentKind) -> Profile {
    if kind == DocumentKind::Markdown {
        return Profile {
            kind,
            extensions_enabled: false,
            version: None,
            diagnostics: vec![],
        };
    }
    let index = LineIndex::new(source);
    let (start, end) = index.line_range(source, 1).unwrap_or((0, 0));
    let first = &source[start..end];
    let bom = if first.starts_with('\u{FEFF}') { 3 } else { 0 };
    let line = &first[bom..];
    let ok = Profile {
        kind,
        extensions_enabled: true,
        version: Some("0.1"),
        diagnostics: vec![],
    };
    if !is_marker_candidate(line) {
        return ok;
    }
    if line == "<!-- markright: 0.1 -->" {
        return ok;
    }
    let declared = line
        .strip_prefix("<!-- markright: ")
        .and_then(|r| r.strip_suffix(" -->"))
        .filter(|v| is_version(v));
    let (code, message) = match declared {
        Some(v) => (
            "unsupported-format-version",
            format!(
                "This file declares Markright {v}, which this app does not support. \
                 It is shown as ordinary Markdown and extensions are off. Nothing was changed."
            ),
        ),
        None => (
            "invalid-format-marker",
            "The first line looks like a Markright format marker but is not exactly \
             `<!-- markright: 0.1 -->`. Extensions are off and the file is shown as \
             ordinary Markdown. Nothing was changed."
                .to_string(),
        ),
    };
    Profile {
        kind,
        extensions_enabled: false,
        version: None,
        diagnostics: vec![Diagnostic {
            code,
            severity: Severity::Error,
            message,
            span: index.span(source, start, end),
        }],
    }
}

/// `[ \t]*<!--[ \t]*markright` followed by space, tab, colon or end of line.
fn is_marker_candidate(line: &str) -> bool {
    let rest = line.trim_start_matches([' ', '\t']);
    let Some(rest) = rest.strip_prefix("<!--") else {
        return false;
    };
    let rest = rest.trim_start_matches([' ', '\t']);
    let Some(rest) = rest.strip_prefix("markright") else {
        return false;
    };
    matches!(rest.chars().next(), None | Some(' ' | '\t' | ':'))
}

fn is_version(v: &str) -> bool {
    let mut parts = v.split('.');
    let ok =
        |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}
