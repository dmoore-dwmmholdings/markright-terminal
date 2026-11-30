//! Name and relative-path rules. Names are validated, never rewritten.

use unicode_normalization::UnicodeNormalization;

use crate::DocumentKind;

/// Longest file name, in UTF-8 bytes, on the target file systems.
pub const MAX_NAME_BYTES: usize = 255;
/// Deepest folder nesting the storage layer walks.
pub const MAX_DEPTH: usize = 32;

/// Device names Windows reserves with any extension (`CON.md` is `CON`).
/// The superscript-digit ports are reserved too.
const WINDOWS_RESERVED: [&str; 30] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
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

/// Comparison key for collisions: Unicode NFC, then lower case, then NFC
/// again. Case-insensitive volumes (APFS default, NTFS) and
/// normalization-insensitive volumes (APFS, HFS+) treat names with the same
/// key as one file; case-sensitive volumes (ext4, case-sensitive APFS) do
/// not, so two such names in one folder are a portability collision. The
/// name on disk is never rewritten; this key is only compared.
pub fn fold_key(name: &str) -> String {
    name.nfc()
        .collect::<String>()
        .to_lowercase()
        .nfc()
        .collect()
}

/// Unicode NFC form of a name or path, for normalization-only comparison.
pub fn nfc(name: &str) -> String {
    name.nfc().collect()
}

/// Case- and normalization-insensitive comparison used for collisions.
pub fn same_name(a: &str, b: &str) -> bool {
    a == b || fold_key(a) == fold_key(b)
}

/// Names of in-flight temporary files written by this layer.
pub(crate) const STAGING_PREFIX: &str = ".mrk-tmp-";

pub fn is_staging(name: &str) -> bool {
    name.starts_with(STAGING_PREFIX)
}
