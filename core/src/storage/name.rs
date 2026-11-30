//! Name and relative-path rules. Names are validated, never rewritten.

use crate::DocumentKind;

/// Longest file name, in UTF-8 bytes, on the target file systems.
pub const MAX_NAME_BYTES: usize = 255;
/// Deepest folder nesting the storage layer walks.
pub const MAX_DEPTH: usize = 32;

const WINDOWS_RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Why a name is refused, or `None` when it is allowed. Hidden names
/// (leading `.`) are reserved for metadata and never used for user files.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() || name == "." || name == ".." {
        return Some("empty or relative name");
    }
    if name.len() > MAX_NAME_BYTES {
        return Some("name is longer than 255 bytes");
    }
    if name.starts_with('.') {
        return Some("hidden names are reserved");
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
    }) {
        return Some("name contains a separator, control or reserved character");
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Some("name ends with a space or dot");
    }
    let base = name.split('.').next().unwrap_or(name).trim_end();
    if WINDOWS_RESERVED
        .iter()
        .any(|r| r.eq_ignore_ascii_case(base))
    {
        return Some("reserved device name on Windows");
    }
    None
}

/// Split a `/`-separated collection-relative path into checked components.
/// The empty string is the collection root (no components).
pub fn components(rel: &str) -> Result<Vec<&str>, &'static str> {
    if rel.is_empty() {
        return Ok(Vec::new());
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() > MAX_DEPTH {
        return Err("path is nested too deeply");
    }
    for p in &parts {
        if let Some(problem) = name_problem(p) {
            return Err(problem);
        }
    }
    Ok(parts)
}

/// Document kind for a file name, or `None` if it is not a document.
pub fn document_kind(name: &str) -> Option<DocumentKind> {
    let (_, ext) = name.rsplit_once('.')?;
    if ext.eq_ignore_ascii_case("mrk") {
        Some(DocumentKind::Markright)
    } else if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
        Some(DocumentKind::Markdown)
    } else {
        None
    }
}

/// File extension (without the dot) for a new document of this kind.
pub fn extension(kind: DocumentKind) -> &'static str {
    match kind {
        DocumentKind::Markright => "mrk",
        DocumentKind::Markdown => "md",
    }
}

/// Split `name` into stem and extension (with the dot), at the last dot.
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// Case-insensitive comparison used for collisions. Case-insensitive
/// volumes (APFS default, NTFS) treat these names as the same file.
pub fn same_name(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// Names of in-flight temporary files written by this layer.
pub(crate) const STAGING_PREFIX: &str = ".mrk-tmp-";

pub fn is_staging(name: &str) -> bool {
    name.starts_with(STAGING_PREFIX)
}
