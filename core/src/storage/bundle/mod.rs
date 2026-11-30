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
//! Import ([`read_bundle`]) checks everything in memory before it writes
//! one byte: entry types, every path (no `..`, no absolute or hidden
//! names, no reserved names, no case or Unicode duplicates, no file that is
//! also a folder), the manifest listing, sizes and hashes. Only then does
//! [`VerifiedBundle::materialize`] write the files into a new staging
//! folder next to the destination and rename it into place. A failed
//! import leaves no destination folder.
//!
//! The archive code and SHA-256 are in this crate (no new dependency).

mod sha256;
mod tar;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub use sha256::{sha256, sha256_hex};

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
        // The archive must pass the same checks an import applies.
        for e in &manifest.files {
            check_entry_path(&e.path)?;
        }
        check_collisions(manifest.files.iter().map(|e| e.path.as_str()))?;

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
    let mut files: BTreeMap<String, &str> = BTreeMap::new();
    let mut folders: BTreeSet<String> = BTreeSet::new();
    for p in paths {
        let key: Vec<String> = p.split('/').map(name::fold_key).collect();
        for i in 1..key.len() {
            folders.insert(key[..i].join("/"));
        }
        if files.insert(key.join("/"), p).is_some() {
            return Err(BundleError::DuplicatePath(p.to_owned()));
        }
    }
    if let Some((_, p)) = files.iter().find(|(k, _)| folders.contains(*k)) {
        return Err(BundleError::DuplicatePath((*p).to_owned()));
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
    /// place, so an interrupted import never leaves a partial `dest`.
    pub fn materialize(&self, fs: &dyn Fs, dest: &Path) -> Result<(), BundleError> {
        let exists = |p: &Path| match fs.entry(p) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(BundleError::Io(e.to_string())),
        };
        if exists(dest)? {
            return Err(BundleError::DestinationExists(dest.to_owned()));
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
            Err(e) => return Err(BundleError::Io(e.to_string())),
        }
        let stage = parent.join(format!("{STAGING_PREFIX}import-{}", unique_token()));
        let mut created: Vec<(PathBuf, bool)> = Vec::new();
        let mut renamed = false;
        let result = self.write_stage(fs, &stage, &mut created).and_then(|()| {
            if exists(dest)? {
                return Err(BundleError::DestinationExists(dest.to_owned()));
            }
            fs.rename(&stage, dest)
                .map_err(|e| BundleError::Io(e.to_string()))?;
            renamed = true;
            fs.sync_dir(parent)
                .map_err(|e| BundleError::Io(e.to_string()))
        });
        // Once the rename is done, `dest` is complete and the staging paths
        // no longer exist; only a failure before it is cleaned up.
        if result.is_err() && !renamed {
            for (p, dir) in created.iter().rev() {
                let _ = if *dir {
                    fs.remove_dir(p)
                } else {
                    fs.remove_file(p)
                };
            }
        }
        result
    }

    fn write_stage(
        &self,
        fs: &dyn Fs,
        stage: &Path,
        created: &mut Vec<(PathBuf, bool)>,
    ) -> Result<(), BundleError> {
        let io = |e: std::io::Error| BundleError::Io(e.to_string());
        fs.create_dir(stage).map_err(io)?;
        created.push((stage.to_owned(), true));
        let mut dirs: BTreeSet<String> = BTreeSet::new();
        for (path, data) in &self.files {
            let rel = Self::destination_of(path).expect("verified paths have a role");
            let parts: Vec<&str> = rel.split('/').collect();
            for i in 1..parts.len() {
                let d = parts[..i].join("/");
                if dirs.insert(d.clone()) {
                    let abs = stage.join(&d);
                    fs.create_dir(&abs).map_err(io)?;
                    created.push((abs, true));
                }
            }
            let abs = stage.join(&rel);
            if let Err(e) = fs.write_new(&abs, data) {
                // A failed write can leave part of the file (disk full).
                // It is in the fresh staging folder, so it is ours to
                // remove; without this the staging folder stays behind
                // (MRK-79). `AlreadyExists` means it was never created.
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    let _ = fs.remove_file(&abs);
                }
                return Err(io(e));
            }
            created.push((abs, false));
        }
        for d in dirs.iter().rev() {
            fs.sync_dir(&stage.join(d)).map_err(io)?;
        }
        fs.sync_dir(stage).map_err(io)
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
    if let Some(JsonValue::Array(a)) = v.get("broken") {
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

/// Read and verify a bundle completely in memory. Nothing is written.
pub fn read_bundle(
    input: &mut dyn Read,
    limits: BundleLimits,
) -> Result<VerifiedBundle, BundleError> {
    let entries = tar::read_all(
        input,
        tar::ReadLimits {
            max_entries: limits.max_entries,
            max_file_bytes: limits.max_file_bytes,
            max_total_bytes: limits.max_total_bytes,
        },
    )?;
    let mut iter = entries.into_iter();
    let Some((first, manifest_bytes)) = iter.next() else {
        return Err(BundleError::Manifest("the bundle is empty".into()));
    };
    if first != MANIFEST {
        return Err(BundleError::Manifest(format!(
            "the first entry must be {MANIFEST}, not {first:?}"
        )));
    }
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(BundleError::TooLarge("the manifest is over 8 MiB".into()));
    }
    let text = String::from_utf8(manifest_bytes)
        .map_err(|_| BundleError::Manifest("the manifest is not UTF-8".into()))?;
    let manifest = parse_manifest(&text)?;
    // The listing is bounded like the archive (MRK-79), so a small manifest
    // cannot make the path and collision checks do unbounded work.
    if manifest.files.len() > limits.max_entries {
        return Err(BundleError::TooLarge(format!(
            "the manifest lists more than {} files",
            limits.max_entries
        )));
    }

    // Paths first, for the manifest and for the archive.
    for e in &manifest.files {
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
    check_collisions(manifest.files.iter().map(|e| e.path.as_str()))?;
    let files: Vec<(String, Vec<u8>)> = iter.collect();
    for (path, _) in &files {
        if path == MANIFEST {
            return Err(BundleError::DuplicatePath(path.clone()));
        }
        check_entry_path(path)?;
    }
    check_collisions(files.iter().map(|(p, _)| p.as_str()))?;

    // Listing, sizes and hashes.
    let listed: BTreeMap<&str, &BundleEntry> = manifest
        .files
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for (path, data) in &files {
        let Some(e) = listed.get(path.as_str()) else {
            return Err(BundleError::Unlisted(path.clone()));
        };
        if !seen.insert(path.as_str()) {
            return Err(BundleError::DuplicatePath(path.clone()));
        }
        if e.size != data.len() as u64 {
            return Err(BundleError::SizeMismatch {
                path: path.clone(),
                listed: e.size,
                actual: data.len() as u64,
            });
        }
        if sha256_hex(data) != e.sha256 {
            return Err(BundleError::HashMismatch(path.clone()));
        }
    }
    if let Some(e) = manifest
        .files
        .iter()
        .find(|e| !seen.contains(e.path.as_str()))
    {
        return Err(BundleError::Missing(e.path.clone()));
    }
    for r in &manifest.roots {
        let source = format!("source/{r}");
        if name::document_kind(r).is_none() || !listed.contains_key(source.as_str()) {
            return Err(manifest_error(format!(
                "the root {r:?} is not a document in source/"
            )));
        }
    }
    Ok(VerifiedBundle { manifest, files })
}

/// [`read_bundle`], then [`VerifiedBundle::materialize`] into `dest`.
pub fn import_bundle(
    fs: &dyn Fs,
    input: &mut dyn Read,
    dest: &Path,
    limits: BundleLimits,
) -> Result<VerifiedBundle, BundleError> {
    let bundle = read_bundle(input, limits)?;
    bundle.materialize(fs, dest)?;
    Ok(bundle)
}
