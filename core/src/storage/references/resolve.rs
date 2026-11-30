//! Pure target resolution (MRK-14 / MRK-R2.AC1, AC2).
//!
//! A reference target is the text a document wrote: a Markdown link or
//! image destination, a file card `src` or an include `src`. This module
//! turns it into one of:
//!
//! - a collection-relative path (with `/` separators), resolved against the
//!   folder of the document that contains the reference, never against an
//!   embedding document;
//! - a fragment in the same document (`#heading`);
//! - an absolute path outside the collection, usable only with an explicit
//!   user-selected grant ([`super::ExternalGrants`]);
//! - a URL with a scheme, which stays an ordinary link and is never read.
//!
//! The rules are the same as the Mac live-preview media scope
//! (`LivePreviewMediaScope.split`/`normalize`, MRK-70): percent decoding
//! happens before the path is split, so a decoded `/` is a separator and a
//! decoded `..` is a parent; a `..` above the collection root is refused;
//! hidden components are refused. In addition this resolver accepts `\` as
//! a separator (Windows authors) and reports it, and it refuses drive-
//! relative Windows paths. It touches no file system; matching against the
//! files on disk (Unicode and case differences, links) is done by the index.

use std::fmt;

use crate::storage::name;

/// Where a target points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A URL with a scheme (`https:`, `mailto:`, ...). Kept as an ordinary
    /// link; never read.
    Url { scheme: String },
    /// A fragment in the same document (`#heading`).
    SameDocument { fragment: String },
    /// A collection-relative path. `path` is never empty.
    Collection {
        path: String,
        fragment: Option<String>,
    },
    /// An absolute path outside the collection (`/x`, `~/x`, `C:\x`,
    /// `\\server\x`, `file:///x`). Usable only with an explicit grant.
    External {
        path: String,
        fragment: Option<String>,
    },
}

/// Something about how a target was written that resolution tolerated but
/// a client may want to show or fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// `\` was read as a path separator. Portable text uses `/`.
    BackslashSeparator,
    /// The target contained percent escapes.
    PercentEncoded,
}

/// Why a target cannot be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    /// The target is empty (or only a `?query`).
    Empty,
    /// `//host/...`: a network path without a scheme.
    NetworkPath,
    /// A `..` would leave the collection.
    OutsideCollection,
    /// A component starts with `.` (reserved for metadata and hidden files).
    Hidden,
    /// A component is not a valid collection name (reserved character,
    /// Windows device name, trailing dot or space, too long).
    InvalidName(&'static str),
    /// Percent escapes that are not valid UTF-8, or a decoded NUL.
    BadEncoding,
    /// A query string (`?`) on a file target.
    Query,
    /// `C:name`: relative to the current folder of a Windows drive.
    DriveRelative,
    /// `~user/...`: another account's home folder.
    OtherHome,
    /// `..` or `.` inside an absolute path.
    AbsoluteTraversal,
    /// The path is nested deeper than the storage layer walks.
    TooDeep,
}

impl ResolveError {
    /// Short, user-facing reason.
    pub fn message(&self) -> &'static str {
        match self {
            Self::Empty => "The reference has no target.",
            Self::NetworkPath => "Network paths are not read.",
            Self::OutsideCollection => "The path leaves the collection.",
            Self::Hidden => "Hidden files are not referenced.",
            Self::InvalidName(_) => "The path contains a name that is not portable.",
            Self::BadEncoding => "The path has invalid percent escapes.",
            Self::Query => "File references cannot have a query.",
            Self::DriveRelative => "Drive-relative Windows paths are not supported.",
            Self::OtherHome => "Paths in another account's home folder are not supported.",
            Self::AbsoluteTraversal => "Absolute paths cannot contain . or .. parts.",
            Self::TooDeep => "The path is nested too deeply.",
        }
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// A resolved target and the notes collected on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub target: Target,
    pub notes: Vec<Note>,
}

/// Parent folder of a collection-relative path (`""` at the root).
pub fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// `[A-Za-z][A-Za-z0-9+.-]+:` (two or more characters, so `C:` is a
/// drive letter, not a scheme).
fn scheme_of(raw: &str) -> Option<&str> {
    let colon = raw.find(':')?;
    let s = &raw[..colon];
    let mut chars = s.chars();
    let first = chars.next()?;
    if s.len() < 2 || !first.is_ascii_alphabetic() {
        return None;
    }
    chars
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        .then_some(s)
}

/// Strict percent decoding: `%XX` escapes must form valid UTF-8 and must
/// not produce NUL. A `%` not followed by two hex digits is literal.
pub fn percent_decode(raw: &str) -> Result<String, ResolveError> {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    let s = String::from_utf8(out).map_err(|_| ResolveError::BadEncoding)?;
    if s.contains('\0') {
        return Err(ResolveError::BadEncoding);
    }
    Ok(s)
}

fn has_escape(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
}

/// Split `target` at the first `#`. The fragment is percent-decoded.
fn split_fragment(target: &str) -> Result<(&str, Option<String>), ResolveError> {
    match target.split_once('#') {
        Some((path, frag)) => Ok((path, Some(percent_decode(frag)?))),
        None => Ok((target, None)),
    }
}

/// Resolve `target`, written in the document at collection-relative path
/// `source`.
pub fn resolve_target(source: &str, target: &str) -> Result<Resolved, ResolveError> {
    let target = target.trim_matches(|c: char| c == ' ' || c == '\t');
    let mut notes = Vec::new();
    if target.is_empty() {
        return Err(ResolveError::Empty);
    }
    if let Some(frag) = target.strip_prefix('#') {
        return Ok(Resolved {
            target: Target::SameDocument {
                fragment: percent_decode(frag)?,
            },
            notes,
        });
    }
    if let Some(scheme) = scheme_of(target) {
        if scheme.eq_ignore_ascii_case("file") {
            return external_file_url(target, notes);
        }
        return Ok(Resolved {
            target: Target::Url {
                scheme: scheme.to_ascii_lowercase(),
            },
            notes,
        });
    }
    let (raw, fragment) = split_fragment(target)?;
    if raw.contains('?') {
        return Err(ResolveError::Query);
    }
    if raw.is_empty() {
        // `#x` handled above; this is `` with a fragment only via `?`.
        return Err(ResolveError::Empty);
    }
    if has_escape(raw) {
        notes.push(Note::PercentEncoded);
    }
    let decoded = percent_decode(raw)?;
    if decoded.contains('\\') {
        notes.push(Note::BackslashSeparator);
    }
    let unified = decoded.replace('\\', "/");

    // Absolute forms.
    if unified.starts_with("//") {
        // `\\server\share` (UNC) and `//host` are network paths.
        return Err(ResolveError::NetworkPath);
    }
    let b = unified.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() >= 3 && b[2] == b'/' {
            return external(decoded, fragment, notes);
        }
        return Err(ResolveError::DriveRelative);
    }
    if unified.starts_with('/') {
        return external(decoded, fragment, notes);
    }
    if let Some(rest) = unified.strip_prefix('~') {
        if rest.is_empty() || rest.starts_with('/') {
            return external(decoded, fragment, notes);
        }
        return Err(ResolveError::OtherHome);
    }

    let path = normalize(parent_of(source), &unified)?;
    if path.is_empty() {
        // `.` or `dir/..`: a folder, not a file. Treat it like the root.
        return Err(ResolveError::Empty);
    }
    Ok(Resolved {
        target: Target::Collection { path, fragment },
        notes,
    })
}

/// Join `rel` (already decoded, `/` separators) onto folder `base` and
/// remove `.` and `..`. Refuses `..` above the root and hidden or invalid
/// components.
pub fn normalize(base: &str, rel: &str) -> Result<String, ResolveError> {
    let mut out: Vec<&str> = if base.is_empty() {
        Vec::new()
    } else {
        base.split('/').collect()
    };
    for part in rel.split('/') {
        match part {
            "" | "." => continue,
            ".." => {
                if out.pop().is_none() {
                    return Err(ResolveError::OutsideCollection);
                }
            }
            p if p.starts_with('.') => return Err(ResolveError::Hidden),
            p => {
                if let Some(problem) = name::name_problem(p) {
                    return Err(ResolveError::InvalidName(problem));
                }
                out.push(p);
            }
        }
    }
    if out.len() > name::MAX_DEPTH {
        return Err(ResolveError::TooDeep);
    }
    Ok(out.join("/"))
}

fn external(
    decoded: String,
    fragment: Option<String>,
    notes: Vec<Note>,
) -> Result<Resolved, ResolveError> {
    let unified = decoded.replace('\\', "/");
    if unified.split('/').skip(1).any(|p| p == "." || p == "..") {
        return Err(ResolveError::AbsoluteTraversal);
    }
    Ok(Resolved {
        target: Target::External {
            path: decoded,
            fragment,
        },
        notes,
    })
}

/// `file:///abs/path` or `file://localhost/abs/path`.
fn external_file_url(target: &str, mut notes: Vec<Note>) -> Result<Resolved, ResolveError> {
    let rest = &target[5..];
    let rest = rest.strip_prefix("//").ok_or(ResolveError::NetworkPath)?;
    let path = if let Some(p) = rest.strip_prefix("localhost") {
        p
    } else {
        rest
    };
    if !path.starts_with('/') {
        return Err(ResolveError::NetworkPath);
    }
    let (raw, fragment) = split_fragment(path)?;
    if raw.contains('?') {
        return Err(ResolveError::Query);
    }
    if has_escape(raw) {
        notes.push(Note::PercentEncoded);
    }
    let mut decoded = percent_decode(raw)?;
    // `file:///C:/x` is the Windows drive path `C:/x`.
    let b = decoded.as_bytes();
    if b.len() >= 4 && b[1].is_ascii_alphabetic() && b[2] == b':' && b[3] == b'/' {
        decoded.remove(0);
    }
    external(decoded, fragment, notes)
}

/// Relative path from folder `from_dir` to collection path `to`, with `/`
/// separators (`../a/b.md`, `b.md`).
pub fn relative_path(from_dir: &str, to: &str) -> String {
    let from: Vec<&str> = if from_dir.is_empty() {
        Vec::new()
    } else {
        from_dir.split('/').collect()
    };
    let to: Vec<&str> = to.split('/').collect();
    let common = from
        .iter()
        .zip(to.iter())
        .take_while(|(a, b)| a == b)
        .count()
        // Never consume the file name itself.
        .min(to.len() - 1);
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    parts.extend_from_slice(&to[common..]);
    parts.join("/")
}

/// How a rewritten target is spelled. Taken from the original text so a
/// managed rename keeps the author's style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Spelling {
    /// Markdown destination in `<...>`: spaces may stay literal.
    pub angle: bool,
    /// A directive `src="..."` value: spaces may stay literal.
    pub quoted: bool,
    /// The original started with `./`.
    pub dot_slash: bool,
    /// The original percent-encoded non-ASCII characters.
    pub encode_non_ascii: bool,
}

impl Spelling {
    /// Infer the spelling of an existing target.
    pub fn of(raw: &str, angle: bool, quoted: bool) -> Self {
        let path = raw.split('#').next().unwrap_or("");
        let b = path.as_bytes();
        let encode_non_ascii = b.windows(3).any(|w| {
            w[0] == b'%'
                && w[1].is_ascii_hexdigit()
                && w[2].is_ascii_hexdigit()
                && (w[1] as char).to_digit(16).unwrap_or(0) >= 8
        });
        Self {
            angle,
            quoted,
            dot_slash: path.starts_with("./"),
            encode_non_ascii,
        }
    }
}

/// Encode a collection-relative path for a target. `%`, `#`, `?`, `<`,
/// `>`, `"`, parentheses and controls are always escaped; a space is
/// escaped unless the target is in `<...>` or quotes.
pub fn encode_path(path: &str, spelling: Spelling) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    if spelling.dot_slash && !path.starts_with("../") {
        out.push_str("./");
    }
    for c in path.chars() {
        let escape = match c {
            '%' | '#' | '?' | '<' | '>' | '"' | '(' | ')' | '\\' => true,
            ' ' => !(spelling.angle || spelling.quoted),
            c if c.is_control() => true,
            c if !c.is_ascii() => spelling.encode_non_ascii,
            _ => false,
        };
        if escape {
            let mut buf = [0u8; 4];
            for byte in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_is_strict() {
        assert_eq!(percent_decode("a%20b").unwrap(), "a b");
        assert_eq!(percent_decode("100%").unwrap(), "100%");
        assert_eq!(percent_decode("%zz").unwrap(), "%zz");
        assert_eq!(percent_decode("%C3%A9").unwrap(), "é");
        assert_eq!(percent_decode("%C3"), Err(ResolveError::BadEncoding));
        assert_eq!(percent_decode("a%00"), Err(ResolveError::BadEncoding));
    }

    #[test]
    fn relative_paths() {
        assert_eq!(relative_path("", "a.md"), "a.md");
        assert_eq!(relative_path("x", "x/a.md"), "a.md");
        assert_eq!(relative_path("x/y", "a.md"), "../../a.md");
        assert_eq!(relative_path("x/y", "x/z/a.md"), "../z/a.md");
        assert_eq!(relative_path("a", "a"), "../a");
    }
}
