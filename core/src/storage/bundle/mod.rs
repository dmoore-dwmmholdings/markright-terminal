//! Portable bundles (MRK-17, Disegno MRK-R5.AC2 and AC3).
//!
//! A bundle is one POSIX ustar archive:
//!
//! - `manifest.json`, always the first entry: the roots, and the path,
//!   role, size and SHA-256 of every other entry, plus the external
//!   targets left out and the references that do not resolve.
//! - `source/<collection path>`: the original bytes of every collection
//!   file the roots reference (MRK-14 [`ReferenceIndex::bundle_plan`]),
//!   roots included. Nothing is converted, so the source stays plain text
//!   for any editor.
//! - `export/<root path without extension>.md` and `.html`: the static
//!   export of each root ([`Collection::export_static`]).
//! - `external/<n>-<name>`: granted external files, only with
//!   [`super::BundleOptions::include_external`]. Off by default (MRK-R2.AC2).
//!
//! Import ([`import_bundle`]) streams (MRK-81). It reads and checks the
//! manifest first: every listed path (no `..`, no absolute or hidden
//! names, no reserved names, no invisible or text-direction characters, no
//! case or Unicode duplicates, no file that is also a folder), the roots,
//! and the `broken` and `excluded_external` strings. Then each entry is
//! checked (type, path, listing, size) before its data is read, and hashed
//! while it is written into a new staging folder next to the destination.
//! Only when every entry has passed is the staging folder moved into place,
//! with an exclusive rename that never replaces an existing folder. A
//! failed import leaves no destination folder. Memory is bounded by the
//! manifest and fixed buffers, not by the bundle size. [`read_bundle`]
//! applies the same checks and keeps the files in memory.
//!
//! The archive code and SHA-256 are in this crate (no new dependency).

mod sha256;
mod tar;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub use sha256::{Sha256, sha256, sha256_hex};

use super::collection::{Collection, MAX_ASSET_BYTES, MAX_DOCUMENT_BYTES, unique_token};
use super::error::StorageError;
use super::fs::{EntryKind, Fs};
use super::name::{self, STAGING_PREFIX};
use super::references::{ExportOptions, ExternalGrants, FrozenResults, ReferenceIndex};
use crate::data::{JsonValue, parse_json};

/// The value of `format` in a bundle manifest.
pub const BUNDLE_FORMAT: &str = "markright-bundle";
/// The manifest version this code writes and reads.
pub const BUNDLE_VERSION: i64 = 1;

const MANIFEST: &str = "manifest.json";
const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;

/// Limits on a bundle, applied on export and on import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleLimits {
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for BundleLimits {
    fn default() -> Self {
        Self {
            max_entries: 10_000,
            max_file_bytes: 256 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024,
        }
    }
}

/// What an entry of a bundle is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BundleRole {
    /// An original collection file, byte for byte.
    Source,
    /// A static export of a root (Markdown or HTML).
    Export,
    /// A granted external file (only when asked for).
    External,
}

impl BundleRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Export => "export",
            Self::External => "external",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Source => "source/",
            Self::Export => "export/",
            Self::External => "external/",
        }
    }

    fn of(path: &str) -> Option<(Self, &str)> {
        [Self::Source, Self::Export, Self::External]
            .into_iter()
            .find_map(|r| path.strip_prefix(r.prefix()).map(|rest| (r, rest)))
    }
}

/// One file in a bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleEntry {
    /// Path in the archive (`source/...`, `export/...` or `external/...`).
    pub path: String,
    pub role: BundleRole,
    pub size: u64,
    /// Lowercase hex SHA-256 of the bytes.
    pub sha256: String,
}

/// The manifest of a bundle.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BundleManifest {
    /// Root documents (collection paths).
    pub roots: Vec<String>,
    pub files: Vec<BundleEntry>,
    /// External targets left out, as written.
    pub excluded_external: Vec<String>,
    /// `(source, target)` of references that do not resolve.
    pub broken: Vec<(String, String)>,
}

/// Why a bundle could not be written or read. Nothing is materialized when
/// any of these is returned.
#[derive(Debug)]
pub enum BundleError {
    Storage(StorageError),
    Io(String),
    /// A root is over the parse limit.
    Parse(String),
    TooLarge(String),
    /// A path that is not allowed (traversal, absolute, hidden, reserved,
    /// too deep, or outside the known folders).
    InvalidPath {
        path: String,
        reason: String,
    },
    /// Two paths that are the same after case folding or Unicode
    /// normalization, or a file that is also a folder.
    DuplicatePath(String),
    /// An entry that is not a regular file (link, folder, device).
    UnsupportedEntry {
        path: String,
        kind: char,
    },
    Corrupt(String),
    Manifest(String),
    /// Listed in the manifest but not in the archive.
    Missing(String),
    /// In the archive but not listed in the manifest.
    Unlisted(String),
    SizeMismatch {
        path: String,
        listed: u64,
        actual: u64,
    },
    HashMismatch(String),
    DestinationExists(PathBuf),
    PathTooLong(String),
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(e) => write!(f, "{}", e.message()),
            Self::Io(e) => write!(f, "The bundle could not be read or written: {e}"),
            Self::Parse(e) => write!(f, "A root document could not be exported: {e}"),
            Self::TooLarge(e) => write!(f, "The bundle is too large: {e}"),
            Self::InvalidPath { path, reason } => {
                write!(f, "The bundle path {path:?} is not allowed: {reason}")
            }
            Self::DuplicatePath(p) => write!(
                f,
                "The bundle path {p:?} collides with another path (same name on a \
                 case-insensitive or normalizing volume, or a file that is also a folder)"
            ),
            Self::UnsupportedEntry { path, kind } => write!(
                f,
                "The bundle entry {path:?} is not a regular file (type {kind:?}); links and \
                 special files are refused"
            ),
            Self::Corrupt(e) => write!(f, "The bundle is damaged: {e}"),
            Self::Manifest(e) => write!(f, "The bundle manifest is not valid: {e}"),
            Self::Missing(p) => write!(
                f,
                "The manifest lists {p:?}, but the bundle does not have it"
            ),
            Self::Unlisted(p) => {
                write!(f, "The bundle has {p:?}, but the manifest does not list it")
            }
            Self::SizeMismatch {
                path,
                listed,
                actual,
            } => write!(
                f,
                "{path:?} is {actual} bytes, but the manifest says {listed} bytes"
            ),
            Self::HashMismatch(p) => {
                write!(f, "{p:?} does not match the SHA-256 in the manifest")
            }
            Self::DestinationExists(p) => {
                write!(
                    f,
                    "{} already exists; import into a new folder",
                    p.display()
                )
            }
            Self::PathTooLong(p) => write!(f, "The path {p:?} is too long for a bundle"),
        }
    }
}

impl std::error::Error for BundleError {}

impl From<StorageError> for BundleError {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

impl From<tar::TarError> for BundleError {
    fn from(e: tar::TarError) -> Self {
        match e {
            tar::TarError::Io(e) => Self::Io(e),
            tar::TarError::Corrupt(e) => Self::Corrupt(e),
            tar::TarError::Unsupported { path, kind } => Self::UnsupportedEntry { path, kind },
            tar::TarError::TooLarge(e) => Self::TooLarge(e),
            tar::TarError::PathTooLong(p) => Self::PathTooLong(p),
        }
    }
}

// ------------------------------------------------------------------ export

impl Collection {
    /// Write a bundle of `roots` to `out`: the manifest, the original
    /// files they reference, and a static export of each root. External
    /// files are added only with `options.bundle.include_external`.
    #[allow(clippy::too_many_arguments)]
    pub fn export_bundle(
        &self,
        index: &ReferenceIndex,
        grants: &ExternalGrants,
        roots: &[&str],
        frozen: &FrozenResults,
        options: ExportOptions,
        limits: BundleLimits,
        out: &mut dyn Write,
    ) -> Result<BundleManifest, BundleError> {
        let mut roots_sorted: Vec<String> = roots.iter().map(|r| (*r).to_owned()).collect();
        roots_sorted.sort();
        roots_sorted.dedup();
        for r in &roots_sorted {
            if name::document_kind(r).is_none() {
                return Err(BundleError::InvalidPath {
                    path: r.clone(),
                    reason: "a root must be a .md or .mrk document".into(),
                });
            }
        }
        let refs: Vec<&str> = roots_sorted.iter().map(String::as_str).collect();
        let plan = index.bundle_plan(&refs, options.bundle);

        let mut entries: Vec<(String, BundleRole, Vec<u8>)> = Vec::new();
        let mut total: u64 = 0;
        let mut push = |path: String, role: BundleRole, data: Vec<u8>| {
            total += data.len() as u64;
            if entries.len() + 1 >= limits.max_entries
                || data.len() as u64 > limits.max_file_bytes
                || total > limits.max_total_bytes
            {
                return Err(BundleError::TooLarge(format!(
                    "{path} goes over the bundle limits ({} files, {} bytes per file, {} bytes)",
                    limits.max_entries, limits.max_file_bytes, limits.max_total_bytes
                )));
            }
            entries.push((path, role, data));
            Ok(())
        };
        for file in &plan.files {
            let limit = if name::document_kind(file).is_some() {
                MAX_DOCUMENT_BYTES
            } else {
                MAX_ASSET_BYTES.min(limits.max_file_bytes)
            };
            let data = self.read_file(file, limit)?;
            push(format!("source/{file}"), BundleRole::Source, data)?;
        }
        for root in &roots_sorted {
            let text = self.read_document(root)?;
            let text = String::from_utf8(text)
                .map_err(|_| BundleError::Parse(format!("{root} is not UTF-8")))?;
            let export = self
                .export_static(index, grants, root, &text, frozen, options)
                .map_err(|e| BundleError::Parse(format!("{root}: {e:?}")))?;
            let (stem, _) = name::split_ext(root);
            push(
                format!("export/{stem}.md"),
                BundleRole::Export,
                export.markdown.into_bytes(),
            )?;
            push(
                format!("export/{stem}.html"),
                BundleRole::Export,
                export.html.into_bytes(),
            )?;
        }
        for (n, path) in plan.external.iter().enumerate() {
            let data = self
                .fs()
                .read(path, limits.max_file_bytes)
                .map_err(|e| BundleError::Io(format!("an external file could not be read: {e}")))?;
            let file_name = path
                .file_name()
                .and_then(|f| f.to_str())
                .filter(|f| name::name_problem(f).is_none());
            let entry = match file_name {
                Some(f) => format!("external/{}-{f}", n + 1),
                None => format!("external/{}", n + 1),
            };
            push(entry, BundleRole::External, data)?;
        }

        let manifest = BundleManifest {
            roots: roots_sorted,
            files: entries
                .iter()
                .map(|(path, role, data)| BundleEntry {
                    path: path.clone(),
                    role: *role,
                    size: data.len() as u64,
                    sha256: sha256_hex(data),
                })
                .collect(),
            excluded_external: plan.excluded_external.clone(),
            broken: plan.broken.clone(),
        };
        // The archive must pass the same checks an import applies,
        // including the `broken` and `excluded_external` strings (MRK-81).
        check_manifest(&manifest, limits)?;

        tar::write_entry(out, MANIFEST, manifest_json(&manifest).as_bytes())?;
        for (path, _, data) in &entries {
            tar::write_entry(out, path, data)?;
        }
        tar::finish(out)?;
        Ok(manifest)
    }
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The manifest as JSON (stable member order, one file per line).
pub fn manifest_json(m: &BundleManifest) -> String {
    let list = |v: &[String]| {
        v.iter()
            .map(|s| json_string(s))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut s = String::new();
    s.push_str("{\n");
    s.push_str(&format!("  \"format\": {},\n", json_string(BUNDLE_FORMAT)));
    s.push_str(&format!("  \"version\": {BUNDLE_VERSION},\n"));
    s.push_str(&format!(
        "  \"markright\": {},\n",
        json_string(crate::FORMAT_VERSION)
    ));
    s.push_str(&format!("  \"roots\": [{}],\n", list(&m.roots)));
    s.push_str("  \"files\": [\n");
    let files: Vec<String> = m
        .files
        .iter()
        .map(|e| {
            format!(
                "    {{\"path\": {}, \"role\": {}, \"size\": {}, \"sha256\": {}}}",
                json_string(&e.path),
                json_string(e.role.as_str()),
                e.size,
                json_string(&e.sha256)
            )
        })
        .collect();
    s.push_str(&files.join(",\n"));
    s.push_str("\n  ],\n");
    s.push_str(&format!(
        "  \"excluded_external\": [{}],\n",
        list(&m.excluded_external)
    ));
    let broken: Vec<String> = m
        .broken
        .iter()
        .map(|(a, b)| format!("[{}, {}]", json_string(a), json_string(b)))
        .collect();
    s.push_str(&format!("  \"broken\": [{}]\n", broken.join(", ")));
    s.push_str("}\n");
    s
}

// ------------------------------------------------------------------ import

/// Check one archive path: a known prefix, then a collection-safe relative
/// path (MRK-14 name rules: no `.`/`..`, no empty, hidden or reserved
/// names, no separators or control characters, depth and length limits).
fn check_entry_path(path: &str) -> Result<BundleRole, BundleError> {
    let invalid = |reason: &str| BundleError::InvalidPath {
        path: path.to_owned(),
        reason: reason.to_owned(),
    };
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(invalid("absolute paths and backslashes are not allowed"));
    }
    let Some((role, rest)) = BundleRole::of(path) else {
        return Err(invalid("it is not in source/, export/ or external/"));
    };
    if rest.is_empty() {
        return Err(invalid("empty file name"));
    }
    if name::nfc(rest) != rest {
        return Err(invalid("the name is not in Unicode NFC form"));
    }
    name::components(rest).map_err(invalid)?;
    if role == BundleRole::External && rest.contains('/') {
        return Err(invalid("external files are stored without folders"));
    }
    if role == BundleRole::Export && name::document_kind(rest).is_none() && !rest.ends_with(".html")
    {
        return Err(invalid("exports are .md or .html files"));
    }
    Ok(role)
}

/// Refuse two paths that would land on the same file on a case-insensitive
/// or normalizing volume, and a file that is also a folder of another
/// path. `.markright/` maps of export and external are separate folders.
fn check_collisions<'p>(paths: impl Iterator<Item = &'p str>) -> Result<(), BundleError> {
    let mut seen = Collisions::default();
    for p in paths {
        seen.add(p)?;
    }
    Ok(())
}

/// [`check_collisions`] one path at a time, for a streamed archive.
#[derive(Debug, Default)]
struct Collisions {
    files: BTreeSet<String>,
    folders: BTreeSet<String>,
}

impl Collisions {
    fn add(&mut self, p: &str) -> Result<(), BundleError> {
        let dup = || BundleError::DuplicatePath(p.to_owned());
        let key: Vec<String> = p.split('/').map(name::fold_key).collect();
        let full = key.join("/");
        if self.files.contains(&full) || self.folders.contains(&full) {
            return Err(dup());
        }
        for i in 1..key.len() {
            let folder = key[..i].join("/");
            if self.files.contains(&folder) {
                return Err(dup());
            }
            self.folders.insert(folder);
        }
        self.files.insert(full);
        Ok(())
    }
}

/// Longest `broken` or `excluded_external` string in a manifest.
pub const MAX_NOTE_BYTES: usize = 4096;

/// Check one `broken` or `excluded_external` string (MRK-81). These are
/// only shown to the user, but they come from the bundle author, so they
/// must be short, plain, single-line text with no invisible or
/// text-direction characters.
fn check_note(key: &str, s: &str) -> Result<(), BundleError> {
    if s.is_empty() {
        return Err(manifest_error(format!("{key} holds an empty string")));
    }
    if s.len() > MAX_NOTE_BYTES {
        return Err(manifest_error(format!(
            "{key} holds a string longer than {MAX_NOTE_BYTES} bytes"
        )));
    }
    if s.chars().any(char::is_control) {
        return Err(manifest_error(format!(
            "{key} holds {s:?}, which has a control character"
        )));
    }
    if let Some(c) = name::hidden_char(s) {
        return Err(manifest_error(format!(
            "{key} holds {s:?}, which has an invisible or text-direction character \
             (U+{:04X})",
            c as u32
        )));
    }
    Ok(())
}

/// Every check of a parsed manifest: the listing size, each path and its
/// role, collisions, the roots, and the `broken` and `excluded_external`
/// strings. Applied on export and on import.
fn check_manifest(m: &BundleManifest, limits: BundleLimits) -> Result<(), BundleError> {
    // The listing is bounded like the archive (MRK-79), so a small manifest
    // cannot make the path and collision checks do unbounded work.
    if m.files.len() > limits.max_entries
        || m.broken.len() > limits.max_entries
        || m.excluded_external.len() > limits.max_entries
    {
        return Err(BundleError::TooLarge(format!(
            "the manifest lists more than {} files, broken references or external targets",
            limits.max_entries
        )));
    }
    for e in &m.files {
        let role = check_entry_path(&e.path)?;
        if role != e.role {
            return Err(manifest_error(format!(
                "{} is listed as {} but stored under {}",
                e.path,
                e.role.as_str(),
                role.prefix()
            )));
        }
    }
    check_collisions(m.files.iter().map(|e| e.path.as_str()))?;
    let sources: BTreeSet<&str> = m
        .files
        .iter()
        .filter_map(|e| e.path.strip_prefix("source/"))
        .collect();
    for r in &m.roots {
        if name::document_kind(r).is_none() || !sources.contains(r.as_str()) {
            return Err(manifest_error(format!(
                "the root {r:?} is not a document in source/"
            )));
        }
    }
    for t in &m.excluded_external {
        check_note("excluded_external", t)?;
    }
    for (source, target) in &m.broken {
        check_note("broken", source)?;
        check_note("broken", target)?;
        if name::document_kind(source).is_none() || !sources.contains(source.as_str()) {
            return Err(manifest_error(format!(
                "broken names {source:?} as a source, but it is not a document in source/"
            )));
        }
    }
    Ok(())
}

/// A bundle that passed every check. Nothing has been written yet.
#[derive(Debug, Clone)]
pub struct VerifiedBundle {
    pub manifest: BundleManifest,
    files: Vec<(String, Vec<u8>)>,
}

impl VerifiedBundle {
    /// The bytes of an archive entry, e.g. `source/notes.mrk`.
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, d)| d.as_slice())
    }

    /// Where an entry goes, relative to the destination folder: sources
    /// at their collection path, exports and external files in
    /// `.markright/` (rebuildable metadata, skipped by collection scans).
    pub fn destination_of(path: &str) -> Option<String> {
        match BundleRole::of(path)? {
            (BundleRole::Source, rest) => Some(rest.to_owned()),
            (BundleRole::Export, rest) => Some(format!(".markright/export/{rest}")),
            (BundleRole::External, rest) => Some(format!(".markright/external/{rest}")),
        }
    }

    /// Write the files into a new folder `dest` (which must not exist).
    /// They are written to a staging folder next to `dest` and renamed into
    /// place with an exclusive rename, so an interrupted import never
    /// leaves a partial `dest` and never replaces one made meanwhile.
    pub fn materialize(&self, fs: &dyn Fs, dest: &Path) -> Result<(), BundleError> {
        publish(fs, dest, |stage| {
            for (path, data) in &self.files {
                let rel = Self::destination_of(path).expect("verified paths have a role");
                stage
                    .file(&rel, &mut data.as_slice())
                    .map_err(|e| BundleError::Io(e.to_string()))?;
            }
            Ok(())
        })
    }
}

/// A staging folder being filled. Everything it creates is recorded, so a
/// failure removes exactly what this import wrote.
struct Stage<'f> {
    fs: &'f dyn Fs,
    root: PathBuf,
    created: Vec<(PathBuf, bool)>,
    dirs: BTreeSet<String>,
}

impl Stage<'_> {
    /// Write `rel` (a checked destination path) from `src`, creating its
    /// folders. Memory use does not depend on the file size.
    fn file(&mut self, rel: &str, src: &mut dyn Read) -> std::io::Result<u64> {
        let parts: Vec<&str> = rel.split('/').collect();
        for i in 1..parts.len() {
            let d = parts[..i].join("/");
            if !self.dirs.contains(&d) {
                let abs = self.root.join(&d);
                self.fs.create_dir(&abs)?;
                self.created.push((abs, true));
                self.dirs.insert(d);
            }
        }
        let abs = self.root.join(rel);
        match self.fs.write_new_from(&abs, src) {
            Ok(n) => {
                self.created.push((abs, false));
                Ok(n)
            }
            Err(e) => {
                // A failed write can leave part of the file (disk full, or
                // a damaged archive). It is in the fresh staging folder, so
                // it is ours to remove; without this the staging folder
                // stays behind (MRK-79). `AlreadyExists` means it was never
                // created.
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    let _ = self.fs.remove_file(&abs);
                }
                Err(e)
            }
        }
    }

    fn sync(&self) -> std::io::Result<()> {
        for d in self.dirs.iter().rev() {
            self.fs.sync_dir(&self.root.join(d))?;
        }
        self.fs.sync_dir(&self.root)
    }
}

/// Check that `dest` is free and its parent is a folder, fill a new
/// staging folder next to it with `fill`, then move it to `dest` with an
/// exclusive rename (MRK-81). Any failure before the rename removes what
/// was staged; a folder created at `dest` meanwhile is never replaced.
fn publish(
    fs: &dyn Fs,
    dest: &Path,
    fill: impl FnOnce(&mut Stage<'_>) -> Result<(), BundleError>,
) -> Result<(), BundleError> {
    let io = |e: std::io::Error| BundleError::Io(e.to_string());
    match fs.entry(dest) {
        Ok(_) => return Err(BundleError::DestinationExists(dest.to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(e)),
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| BundleError::Io("the destination has no parent folder".into()))?;
    match fs.entry(parent) {
        Ok(i) if i.kind == EntryKind::Dir => {}
        Ok(_) => {
            return Err(BundleError::Io(
                "the destination parent is not a folder".into(),
            ));
        }
        Err(e) => return Err(io(e)),
    }
    let mut stage = Stage {
        fs,
        root: parent.join(format!("{STAGING_PREFIX}import-{}", unique_token())),
        created: Vec::new(),
        dirs: BTreeSet::new(),
    };
    let mut renamed = false;
    let result = fs
        .create_dir(&stage.root)
        .map_err(io)
        .and_then(|()| {
            stage.created.push((stage.root.clone(), true));
            fill(&mut stage)
        })
        .and_then(|()| stage.sync().map_err(io))
        .and_then(|()| {
            // One atomic step: no check-then-rename window in which a
            // folder made at `dest` by another process could be replaced.
            fs.rename_noreplace(&stage.root, dest).map_err(|e| {
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::DirectoryNotEmpty
                ) {
                    BundleError::DestinationExists(dest.to_owned())
                } else {
                    io(e)
                }
            })?;
            renamed = true;
            fs.sync_dir(parent).map_err(io)
        });
    // Once the rename is done, `dest` is complete and the staging paths
    // no longer exist; only a failure before it is cleaned up.
    if result.is_err() && !renamed {
        for (p, dir) in stage.created.iter().rev() {
            let _ = if *dir {
                fs.remove_dir(p)
            } else {
                fs.remove_file(p)
            };
        }
    }
    result
}

/// Hashes and counts the bytes read through it.
struct Hashing<'r> {
    inner: &'r mut dyn Read,
    sha: Sha256,
}

impl Read for Hashing<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.sha.update(&buf[..n]);
        Ok(n)
    }
}

fn manifest_error(s: impl Into<String>) -> BundleError {
    BundleError::Manifest(s.into())
}

fn parse_manifest(text: &str) -> Result<BundleManifest, BundleError> {
    let v = parse_json(text, 8).map_err(manifest_error)?;
    if v.get("format").and_then(JsonValue::as_str) != Some(BUNDLE_FORMAT) {
        return Err(manifest_error("it is not a Markright bundle manifest"));
    }
    match v.get("version").and_then(JsonValue::as_i64) {
        Some(BUNDLE_VERSION) => {}
        Some(n) => {
            return Err(manifest_error(format!(
                "version {n} is not supported (this build reads version {BUNDLE_VERSION})"
            )));
        }
        None => return Err(manifest_error("it has no version")),
    }
    let strings = |key: &str| -> Result<Vec<String>, BundleError> {
        match v.get(key) {
            Some(JsonValue::Array(a)) => a
                .iter()
                .map(|s| {
                    s.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| manifest_error(format!("{key} must hold strings")))
                })
                .collect(),
            None => Ok(Vec::new()),
            _ => Err(manifest_error(format!("{key} must be a list"))),
        }
    };
    let roots = strings("roots")?;
    let excluded_external = strings("excluded_external")?;
    let mut broken = Vec::new();
    match v.get("broken") {
        None => {}
        Some(JsonValue::Array(a)) => {
            for pair in a {
                match (
                    pair.index(0).and_then(JsonValue::as_str),
                    pair.index(1).and_then(JsonValue::as_str),
                ) {
                    (Some(s), Some(t)) => broken.push((s.to_owned(), t.to_owned())),
                    _ => return Err(manifest_error("broken must hold [source, target] pairs")),
                }
            }
        }
        Some(_) => return Err(manifest_error("broken must be a list")),
    }
    let Some(JsonValue::Array(list)) = v.get("files") else {
        return Err(manifest_error("files must be a list"));
    };
    let mut files = Vec::with_capacity(list.len());
    for f in list {
        let path = f
            .get("path")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| manifest_error("a file has no path"))?
            .to_owned();
        let role = match f.get("role").and_then(JsonValue::as_str) {
            Some("source") => BundleRole::Source,
            Some("export") => BundleRole::Export,
            Some("external") => BundleRole::External,
            _ => return Err(manifest_error(format!("{path} has no valid role"))),
        };
        let size = f
            .get("size")
            .and_then(JsonValue::as_i64)
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| manifest_error(format!("{path} has no valid size")))?;
        let sha = f
            .get("sha256")
            .and_then(JsonValue::as_str)
            .filter(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .ok_or_else(|| manifest_error(format!("{path} has no valid sha256")))?
            .to_owned();
        files.push(BundleEntry {
            path,
            role,
            size,
            sha256: sha,
        });
    }
    Ok(BundleManifest {
        roots,
        files,
        excluded_external,
        broken,
    })
}

fn read_limits(limits: BundleLimits) -> tar::ReadLimits {
    tar::ReadLimits {
        max_entries: limits.max_entries,
        max_file_bytes: limits.max_file_bytes,
        max_total_bytes: limits.max_total_bytes,
    }
}

/// Read the first entry, which must be the manifest, and check it whole.
fn read_manifest(
    reader: &mut tar::Reader<'_>,
    limits: BundleLimits,
) -> Result<BundleManifest, BundleError> {
    let Some(first) = reader.next_header()? else {
        return Err(BundleError::Manifest("the bundle is empty".into()));
    };
    if first.path != MANIFEST {
        return Err(BundleError::Manifest(format!(
            "the first entry must be {MANIFEST}, not {:?}",
            first.path
        )));
    }
    if first.size > MAX_MANIFEST_BYTES as u64 {
        return Err(BundleError::TooLarge("the manifest is over 8 MiB".into()));
    }
    let mut bytes = Vec::with_capacity(first.size as usize);
    reader.data().copy_to(&mut bytes)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| BundleError::Manifest("the manifest is not UTF-8".into()))?;
    let manifest = parse_manifest(&text)?;
    check_manifest(&manifest, limits)?;
    Ok(manifest)
}

/// Check every entry after the manifest as it streams past (MRK-81): its
/// path, that the manifest lists it once, its size (before its data is
/// read) and its SHA-256 (while it is read). `on_entry` gets the entry's
/// archive path and its data; it may stop reading early. Memory use is the
/// manifest plus fixed buffers, whatever the size of the bundle.
fn stream_entries(
    reader: &mut tar::Reader<'_>,
    manifest: &BundleManifest,
    mut on_entry: impl FnMut(&str, &mut dyn Read) -> Result<(), BundleError>,
) -> Result<(), BundleError> {
    let listed: BTreeMap<&str, &BundleEntry> = manifest
        .files
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut collisions = Collisions::default();
    while let Some(header) = reader.next_header()? {
        let path = header.path;
        if path == MANIFEST {
            return Err(BundleError::DuplicatePath(path));
        }
        check_entry_path(&path)?;
        collisions.add(&path)?;
        let Some(e) = listed.get(path.as_str()) else {
            return Err(BundleError::Unlisted(path));
        };
        if e.size != header.size {
            return Err(BundleError::SizeMismatch {
                path,
                listed: e.size,
                actual: header.size,
            });
        }
        let mut data = reader.data();
        let mut hashing = Hashing {
            inner: &mut data,
            sha: Sha256::new(),
        };
        let used = on_entry(&path, &mut hashing);
        // Read whatever `on_entry` left, so the hash covers every byte.
        let rest = used.and_then(|()| {
            std::io::copy(&mut hashing, &mut std::io::sink())
                .map(drop)
                .map_err(|e| BundleError::Io(e.to_string()))
        });
        let sha = hashing.sha.finish_hex();
        // A damaged archive is reported as such, not as a write failure.
        if let Some(t) = data.take_error() {
            return Err(t.into());
        }
        rest?;
        if sha != e.sha256 {
            return Err(BundleError::HashMismatch(path));
        }
        seen.insert(path);
    }
    if let Some(e) = manifest.files.iter().find(|e| !seen.contains(&e.path)) {
        return Err(BundleError::Missing(e.path.clone()));
    }
    Ok(())
}

/// Read and verify a bundle completely in memory. Nothing is written. Use
/// [`verify_bundle`] to only check one, and [`import_bundle`] to import
/// one; both keep memory bounded.
pub fn read_bundle(
    input: &mut dyn Read,
    limits: BundleLimits,
) -> Result<VerifiedBundle, BundleError> {
    let mut reader = tar::Reader::new(input, read_limits(limits));
    let manifest = read_manifest(&mut reader, limits)?;
    let mut files = Vec::with_capacity(manifest.files.len());
    stream_entries(&mut reader, &manifest, |path, data| {
        let mut bytes = Vec::new();
        data.read_to_end(&mut bytes)
            .map_err(|e| BundleError::Io(e.to_string()))?;
        files.push((path.to_owned(), bytes));
        Ok(())
    })?;
    Ok(VerifiedBundle { manifest, files })
}

/// Check a bundle completely without keeping its files: the same checks as
/// [`read_bundle`], with memory bounded independent of the bundle size.
pub fn verify_bundle(
    input: &mut dyn Read,
    limits: BundleLimits,
) -> Result<BundleManifest, BundleError> {
    let mut reader = tar::Reader::new(input, read_limits(limits));
    let manifest = read_manifest(&mut reader, limits)?;
    stream_entries(&mut reader, &manifest, |_, _| Ok(()))?;
    Ok(manifest)
}

/// Import a bundle into the new folder `dest`, streaming (MRK-81).
///
/// The manifest is read and checked first. Then each entry is checked and
/// written into a staging folder next to `dest` while it is hashed, with
/// fixed-size buffers, so memory does not grow with the bundle. Bytes reach
/// `dest` only after every entry has passed: the staging folder is moved to
/// `dest` with an exclusive rename. Any failure removes the staging folder
/// and leaves no `dest`.
pub fn import_bundle(
    fs: &dyn Fs,
    input: &mut dyn Read,
    dest: &Path,
    limits: BundleLimits,
) -> Result<BundleManifest, BundleError> {
    let mut reader = tar::Reader::new(input, read_limits(limits));
    let manifest = read_manifest(&mut reader, limits)?;
    publish(fs, dest, |stage| {
        stream_entries(&mut reader, &manifest, |path, data| {
            let rel = VerifiedBundle::destination_of(path).expect("checked paths have a role");
            stage
                .file(&rel, data)
                .map(drop)
                .map_err(|e| BundleError::Io(e.to_string()))
        })
    })?;
    Ok(manifest)
}
