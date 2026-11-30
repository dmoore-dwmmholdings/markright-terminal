//! A collection: an ordinary folder of documents and assets, plus an
//! optional `.markright` metadata directory (MRK-R6).

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::error::{StorageError, StorageErrorKind as K, StorageResult};
use super::fs::{EntryKind, Fs};
use super::name::{self, STAGING_PREFIX};
use crate::DocumentKind;

/// Name of the optional metadata directory at the collection root.
pub const METADATA_DIR: &str = ".markright";
/// Folder that attached assets are copied into.
pub const ASSETS_DIR: &str = "assets";
/// Largest document the storage layer reads or writes.
pub const MAX_DOCUMENT_BYTES: u64 = 16 * 1024 * 1024;
/// Largest asset that can be attached.
pub const MAX_ASSET_BYTES: u64 = 1024 * 1024 * 1024;
/// Most entries a scan visits before it stops with an error.
pub const MAX_SCAN_ENTRIES: usize = 200_000;

/// The result of a write that reached the disk. `durable` is false when the
/// change is in place but the final directory flush failed; the client
/// shows a warning and may retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed<T> {
    pub value: T,
    pub durable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    /// Collection-relative path with `/` separators.
    pub path: String,
    pub len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Hidden,
    Symlink,
    NonUtf8Name,
    InvalidName,
    NotRegular,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub path: String,
    pub reason: SkipReason,
}

/// What a collection folder holds. Built from the folder itself: this is
/// the authoritative listing, not a cache.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    pub documents: Vec<ScannedFile>,
    pub assets: Vec<ScannedFile>,
    pub folders: Vec<String>,
    /// Entries that are not followed or listed (hidden, links, bad names).
    pub skipped: Vec<Skipped>,
    /// Temporary files left by an interrupted write. Never deleted
    /// automatically.
    pub staging: Vec<String>,
    pub has_metadata: bool,
}

/// A document in the collection trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    pub id: String,
    /// Where the document was before it was deleted.
    pub original: String,
    /// Seconds since the Unix epoch.
    pub deleted_at: u64,
}

/// Rebuildable cache of document sizes and content hashes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Index {
    pub entries: Vec<IndexEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub path: String,
    pub len: u64,
    pub hash: u64,
}

/// An open collection.
#[derive(Debug, Clone)]
pub struct Collection {
    root: PathBuf,
    fs: Arc<dyn Fs>,
}

struct Location {
    abs: PathBuf,
    dir_abs: PathBuf,
    dir_rel: String,
    name: String,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn unique_token() -> String {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{:x}-{:x}", std::process::id(), nanos, n)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// FNV-1a 64-bit hash, used for cache keys only (never for conflict
/// decisions, which compare bytes).
pub fn content_hash(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in data {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub(super) fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

fn link_unsupported(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    // ENOTSUP / EOPNOTSUPP (macOS 45, 102; Linux 95), EMLINK, Windows
    // ERROR_INVALID_FUNCTION (1) and ERROR_NOT_SUPPORTED (50).
    #[cfg(target_os = "macos")]
    let codes: &[i32] = &[45, 102, 31];
    #[cfg(all(unix, not(target_os = "macos")))]
    let codes: &[i32] = &[95, 31];
    #[cfg(windows)]
    let codes: &[i32] = &[1, 50];
    #[cfg(not(any(unix, windows)))]
    let codes: &[i32] = &[];
    e.raw_os_error().is_some_and(|c| codes.contains(&c))
}

impl Collection {
    /// Create a new, empty collection folder `name` inside `parent`. No
    /// metadata is written; the folder is ordinary.
    pub fn create(fs: Arc<dyn Fs>, parent: &Path, name: &str) -> StorageResult<Self> {
        if let Some(p) = name::name_problem(name) {
            return Err(StorageError::new(
                K::InvalidName,
                "create collection",
                name,
                p,
            ));
        }
        let parent = std::fs::canonicalize(parent).map_err(|e| {
            StorageError::from_io("create collection", parent.display().to_string(), &e)
        })?;
        let root = parent.join(name);
        fs.create_dir(&root).map_err(|e| {
            StorageError::from_io("create collection", root.display().to_string(), &e)
        })?;
        let _ = fs.sync_dir(&parent);
        Self::open(fs, &root)
    }

    /// Open an existing folder as a collection. The folder is selected by
    /// the person; nothing in it is changed by opening.
    pub fn open(fs: Arc<dyn Fs>, root: &Path) -> StorageResult<Self> {
        let shown = root.display().to_string();
        let root = std::fs::canonicalize(root)
            .map_err(|e| StorageError::from_io("open collection", shown.clone(), &e))?;
        let info = fs
            .entry(&root)
            .map_err(|e| StorageError::from_io("open collection", shown.clone(), &e))?;
        if info.kind != EntryKind::Dir {
            return Err(StorageError::new(
                K::InvalidState,
                "open collection",
                shown,
                "not a folder",
            ));
        }
        Ok(Self { root, fs })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn fs(&self) -> &Arc<dyn Fs> {
        &self.fs
    }

    fn io_err(&self, op: &'static str, rel: &str, e: &io::Error) -> StorageError {
        StorageError::from_io(op, rel, e)
    }

    /// Check a relative path and that every parent folder is a real folder
    /// inside the collection (no symbolic links on the way).
    fn locate(&self, op: &'static str, rel: &str) -> StorageResult<Location> {
        let parts =
            name::components(rel).map_err(|p| StorageError::new(K::InvalidName, op, rel, p))?;
        let Some((name, dirs)) = parts.split_last() else {
            return Err(StorageError::new(K::InvalidName, op, rel, "empty path"));
        };
        let mut dir_abs = self.root.clone();
        for d in dirs {
            dir_abs.push(d);
            let info = self
                .fs
                .entry(&dir_abs)
                .map_err(|e| self.io_err(op, rel, &e))?;
            match info.kind {
                EntryKind::Dir => {}
                EntryKind::Symlink => {
                    return Err(StorageError::new(K::Symlink, op, rel, "folder is a link"));
                }
                _ => {
                    return Err(StorageError::new(
                        K::InvalidName,
                        op,
                        rel,
                        "parent is not a folder",
                    ));
                }
            }
        }
        Ok(Location {
            abs: dir_abs.join(name),
            dir_abs,
            dir_rel: dirs.join("/"),
            name: (*name).to_owned(),
        })
    }

    fn locate_document(&self, op: &'static str, rel: &str) -> StorageResult<Location> {
        let loc = self.locate(op, rel)?;
        if name::document_kind(&loc.name).is_none() {
            return Err(StorageError::new(
                K::InvalidName,
                op,
                rel,
                "not a .md or .mrk document",
            ));
        }
        Ok(loc)
    }

    /// Resolve a folder path (the empty string is the root).
    fn locate_dir(&self, op: &'static str, rel: &str) -> StorageResult<PathBuf> {
        if rel.is_empty() {
            return Ok(self.root.clone());
        }
        let loc = self.locate(op, rel)?;
        let info = self
            .fs
            .entry(&loc.abs)
            .map_err(|e| self.io_err(op, rel, &e))?;
        match info.kind {
            EntryKind::Dir => Ok(loc.abs),
            EntryKind::Symlink => Err(StorageError::new(K::Symlink, op, rel, "folder is a link")),
            _ => Err(StorageError::new(K::InvalidName, op, rel, "not a folder")),
        }
    }

    fn names_in(&self, op: &'static str, dir: &Path, rel: &str) -> StorageResult<Vec<String>> {
        let entries = self
            .fs
            .read_dir(dir)
            .map_err(|e| self.io_err(op, rel, &e))?;
        Ok(entries
            .into_iter()
            .filter_map(|e| e.name.into_string().ok())
            .collect())
    }

    /// Refuse a name that collides (case-insensitively) with an existing
    /// entry other than `except`.
    fn ensure_free(
        &self,
        op: &'static str,
        dir: &Path,
        rel: &str,
        name: &str,
        except: Option<&str>,
    ) -> StorageResult<()> {
        for existing in self.names_in(op, dir, rel)? {
            if Some(existing.as_str()) == except {
                continue;
            }
            if name::same_name(&existing, name) {
                return Err(StorageError::new(
                    K::AlreadyExists,
                    op,
                    rel,
                    format!("{existing} exists"),
                ));
            }
        }
        Ok(())
    }

    fn unique_name(
        &self,
        op: &'static str,
        dir: &Path,
        dir_rel: &str,
        stem: &str,
        ext: &str,
    ) -> StorageResult<String> {
        let taken: HashSet<String> = self
            .names_in(op, dir, dir_rel)?
            .into_iter()
            .map(|n| name::fold_key(&n))
            .collect();
        for n in 1..10_000u32 {
            let candidate = if n == 1 {
                format!("{stem}{ext}")
            } else {
                format!("{stem} {n}{ext}")
            };
            if let Some(p) = name::name_problem(&candidate) {
                return Err(StorageError::new(
                    K::InvalidName,
                    op,
                    join_rel(dir_rel, &candidate),
                    p,
                ));
            }
            if !taken.contains(&name::fold_key(&candidate)) {
                return Ok(candidate);
            }
        }
        Err(StorageError::new(
            K::AlreadyExists,
            op,
            dir_rel,
            "no free name",
        ))
    }

    fn staging_path(dir: &Path) -> PathBuf {
        dir.join(format!("{STAGING_PREFIX}{}", unique_token()))
    }

    /// Write a staged temporary file with `stage`, then publish it at
    /// `dir/name` without replacing anything (hard link, then unlink the
    /// temporary name).
    pub(super) fn publish_new(
        &self,
        op: &'static str,
        rel: &str,
        dir: &Path,
        name: &str,
        stage: impl FnOnce(&Path) -> io::Result<()>,
    ) -> StorageResult<bool> {
        let tmp = Self::staging_path(dir);
        let target = dir.join(name);
        if let Err(e) = stage(&tmp) {
            let _ = self.fs.remove_file(&tmp);
            return Err(self.io_err(op, rel, &e));
        }
        match self.fs.hard_link(&tmp, &target) {
            Ok(()) => {
                let _ = self.fs.remove_file(&tmp);
            }
            Err(e) if link_unsupported(&e) => {
                // Volumes without hard links: check, then rename. This has a
                // small race with other writers that a link does not have.
                if self.fs.entry(&target).is_ok() {
                    let _ = self.fs.remove_file(&tmp);
                    return Err(StorageError::new(
                        K::AlreadyExists,
                        op,
                        rel,
                        "target exists",
                    ));
                }
                if let Err(e) = self.fs.rename(&tmp, &target) {
                    let _ = self.fs.remove_file(&tmp);
                    return Err(self.io_err(op, rel, &e));
                }
            }
            Err(e) => {
                let _ = self.fs.remove_file(&tmp);
                return Err(self.io_err(op, rel, &e));
            }
        }
        Ok(self.fs.sync_dir(dir).is_ok())
    }

    /// Atomically replace `target` with `data`: staged temporary file,
    /// `fsync`, then rename over the old file. Before the rename the old
    /// file is untouched; after it the new bytes are complete.
    pub(super) fn publish_replace(
        &self,
        op: &'static str,
        rel: &str,
        dir: &Path,
        target: &Path,
        data: &[u8],
    ) -> StorageResult<bool> {
        let tmp = Self::staging_path(dir);
        if let Err(e) = self.fs.write_new(&tmp, data) {
            let _ = self.fs.remove_file(&tmp);
            return Err(self.io_err(op, rel, &e));
        }
        let _ = self.fs.copy_permissions(target, &tmp);
        if let Err(e) = self.fs.rename(&tmp, target) {
            let _ = self.fs.remove_file(&tmp);
            return Err(self.io_err(op, rel, &e));
        }
        Ok(self.fs.sync_dir(dir).is_ok())
    }

    /// Read one document. A missing file is `NotFound`.
    pub fn read_document(&self, rel: &str) -> StorageResult<Vec<u8>> {
        let loc = self.locate_document("read", rel)?;
        self.read_at(&loc, rel, MAX_DOCUMENT_BYTES)
    }

    /// Read any regular file of the collection (an asset or a document),
    /// at most `limit` bytes, with the same path, folder and symbolic link
    /// checks as [`Collection::read_document`]. Used by exports and
    /// bundles.
    pub fn read_file(&self, rel: &str, limit: u64) -> StorageResult<Vec<u8>> {
        let loc = self.locate("read", rel)?;
        self.read_at(&loc, rel, limit)
    }

    fn read_at(&self, loc: &Location, rel: &str, limit: u64) -> StorageResult<Vec<u8>> {
        let info = self
            .fs
            .entry(&loc.abs)
            .map_err(|e| self.io_err("read", rel, &e))?;
        match info.kind {
            EntryKind::File => {}
            EntryKind::Symlink => {
                return Err(StorageError::new(
                    K::Symlink,
                    "read",
                    rel,
                    "document is a link",
                ));
            }
            _ => {
                return Err(StorageError::new(
                    K::InvalidName,
                    "read",
                    rel,
                    "not a regular file",
                ));
            }
        }
        self.fs
            .read(&loc.abs, limit)
            .map_err(|e| self.io_err("read", rel, &e))
    }

    /// Read a document, or `None` if it does not exist.
    pub fn read_document_opt(&self, rel: &str) -> StorageResult<Option<Vec<u8>>> {
        match self.read_document(rel) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind == K::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Walk the collection folder. Hidden entries and symbolic links are
    /// reported and not followed.
    pub fn scan(&self) -> StorageResult<Scan> {
        let mut scan = Scan::default();
        let mut stack = vec![(String::new(), self.root.clone(), 0usize)];
        let mut visited = 0usize;
        while let Some((rel, abs, depth)) = stack.pop() {
            let entries = self
                .fs
                .read_dir(&abs)
                .map_err(|e| self.io_err("scan", &rel, &e))?;
            for entry in entries {
                visited += 1;
                if visited > MAX_SCAN_ENTRIES {
                    return Err(StorageError::new(
                        K::TooLarge,
                        "scan",
                        "",
                        "too many entries",
                    ));
                }
                let Ok(name) = entry.name.into_string() else {
                    scan.skipped.push(Skipped {
                        path: join_rel(&rel, "?"),
                        reason: SkipReason::NonUtf8Name,
                    });
                    continue;
                };
                let path = join_rel(&rel, &name);
                if name.starts_with('.') {
                    if rel.is_empty() && name == METADATA_DIR {
                        scan.has_metadata = true;
                    } else if name::is_staging(&name) {
                        scan.staging.push(path);
                    } else {
                        scan.skipped.push(Skipped {
                            path,
                            reason: SkipReason::Hidden,
                        });
                    }
                    continue;
                }
                if name::name_problem(&name).is_some() {
                    scan.skipped.push(Skipped {
                        path,
                        reason: SkipReason::InvalidName,
                    });
                    continue;
                }
                match entry.kind {
                    EntryKind::Symlink => scan.skipped.push(Skipped {
                        path,
                        reason: SkipReason::Symlink,
                    }),
                    EntryKind::Other => scan.skipped.push(Skipped {
                        path,
                        reason: SkipReason::NotRegular,
                    }),
                    EntryKind::Dir => {
                        if depth + 1 >= name::MAX_DEPTH {
                            scan.skipped.push(Skipped {
                                path,
                                reason: SkipReason::InvalidName,
                            });
                        } else {
                            scan.folders.push(path.clone());
                            stack.push((path, abs.join(&name), depth + 1));
                        }
                    }
                    EntryKind::File => {
                        let len = self
                            .fs
                            .entry(&abs.join(&name))
                            .map(|i| i.len)
                            .map_err(|e| self.io_err("scan", &path, &e))?;
                        let file = ScannedFile { path, len };
                        if name::document_kind(&name).is_some() {
                            scan.documents.push(file);
                        } else {
                            scan.assets.push(file);
                        }
                    }
                }
            }
        }
        scan.documents.sort_by(|a, b| a.path.cmp(&b.path));
        scan.assets.sort_by(|a, b| a.path.cmp(&b.path));
        scan.folders.sort();
        scan.skipped.sort_by(|a, b| a.path.cmp(&b.path));
        scan.staging.sort();
        Ok(scan)
    }

    /// Create a folder inside the collection.
    pub fn create_folder(&self, rel: &str) -> StorageResult<Committed<String>> {
        let loc = self.locate("create folder", rel)?;
        self.ensure_free("create folder", &loc.dir_abs, rel, &loc.name, None)?;
        self.fs
            .create_dir(&loc.abs)
            .map_err(|e| self.io_err("create folder", rel, &e))?;
        let durable = self.fs.sync_dir(&loc.dir_abs).is_ok();
        Ok(Committed {
            value: rel.to_owned(),
            durable,
        })
    }

    /// Create a new document in folder `dir` (empty = collection root). The
    /// name is `stem` (default "Untitled") plus a number if it is taken.
    /// Returns the new relative path.
    pub fn create_document(
        &self,
        dir: &str,
        stem: Option<&str>,
        kind: DocumentKind,
        contents: &[u8],
    ) -> StorageResult<Committed<String>> {
        let op = "create document";
        if contents.len() as u64 > MAX_DOCUMENT_BYTES {
            return Err(StorageError::new(
                K::TooLarge,
                op,
                dir,
                "document is too large",
            ));
        }
        let dir_abs = self.locate_dir(op, dir)?;
        let stem = stem.unwrap_or("Untitled");
        let ext = format!(".{}", name::extension(kind));
        let mut last = None;
        for _ in 0..8 {
            let name = self.unique_name(op, &dir_abs, dir, stem, &ext)?;
            let rel = join_rel(dir, &name);
            match self.publish_new(op, &rel, &dir_abs, &name, |tmp| {
                self.fs.write_new(tmp, contents)
            }) {
                Ok(durable) => {
                    return Ok(Committed {
                        value: rel,
                        durable,
                    });
                }
                Err(e) if e.kind == K::AlreadyExists => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| StorageError::new(K::AlreadyExists, op, dir, "no free name")))
    }

    /// Save `data` to `rel` only if the file still holds `expected` (or does
    /// not exist, when `expected` is `None`). Otherwise nothing is written
    /// and the error is `Conflict`.
    pub fn save_document(
        &self,
        rel: &str,
        expected: Option<&[u8]>,
        data: &[u8],
    ) -> StorageResult<Committed<()>> {
        let op = "save";
        if data.len() as u64 > MAX_DOCUMENT_BYTES {
            return Err(StorageError::new(
                K::TooLarge,
                op,
                rel,
                "document is too large",
            ));
        }
        let loc = self.locate_document(op, rel)?;
        let current = match self.read_at(&loc, rel, MAX_DOCUMENT_BYTES) {
            Ok(b) => Some(b),
            Err(e) if e.kind == K::NotFound => None,
            Err(e) => return Err(StorageError { operation: op, ..e }),
        };
        let matches = match (expected, current.as_deref()) {
            (Some(e), Some(c)) => e == c,
            (None, None) => true,
            _ => false,
        };
        if !matches {
            let detail = if current.is_none() {
                "deleted on disk"
            } else {
                "changed on disk"
            };
            return Err(StorageError::new(K::Conflict, op, rel, detail));
        }
        if current.as_deref() == Some(data) {
            return Ok(Committed {
                value: (),
                durable: true,
            });
        }
        let durable = match current {
            None => self.publish_new(op, rel, &loc.dir_abs, &loc.name, |tmp| {
                self.fs.write_new(tmp, data)
            })?,
            Some(_) => {
                let info = self
                    .fs
                    .entry(&loc.abs)
                    .map_err(|e| self.io_err(op, rel, &e))?;
                if info.readonly {
                    return Err(StorageError::new(
                        K::PermissionDenied,
                        op,
                        rel,
                        "file is read-only",
                    ));
                }
                self.publish_replace(op, rel, &loc.dir_abs, &loc.abs, data)?
            }
        };
        Ok(Committed { value: (), durable })
    }

    /// Move a file to a new name without replacing anything. A change of
    /// case only in the same folder is a plain rename.
    fn relink(
        &self,
        op: &'static str,
        rel: &str,
        from: &Location,
        to: &Location,
    ) -> StorageResult<bool> {
        let case_only = from.dir_abs == to.dir_abs && name::same_name(&from.name, &to.name);
        if case_only {
            self.fs
                .rename(&from.abs, &to.abs)
                .map_err(|e| self.io_err(op, rel, &e))?;
        } else {
            match self.fs.hard_link(&from.abs, &to.abs) {
                Ok(()) => {
                    if let Err(e) = self.fs.remove_file(&from.abs) {
                        // Roll back: keep the original name only.
                        let _ = self.fs.remove_file(&to.abs);
                        return Err(self.io_err(op, rel, &e));
                    }
                }
                Err(e) if link_unsupported(&e) => {
                    if self.fs.entry(&to.abs).is_ok() {
                        return Err(StorageError::new(
                            K::AlreadyExists,
                            op,
                            rel,
                            "target exists",
                        ));
                    }
                    self.fs
                        .rename(&from.abs, &to.abs)
                        .map_err(|e| self.io_err(op, rel, &e))?;
                }
                Err(e) => return Err(self.io_err(op, rel, &e)),
            }
        }
        let mut durable = self.fs.sync_dir(&to.dir_abs).is_ok();
        if from.dir_abs != to.dir_abs {
            durable &= self.fs.sync_dir(&from.dir_abs).is_ok();
        }
        Ok(durable)
    }

    fn require_file(&self, op: &'static str, rel: &str, loc: &Location) -> StorageResult<()> {
        let info = self
            .fs
            .entry(&loc.abs)
            .map_err(|e| self.io_err(op, rel, &e))?;
        match info.kind {
            EntryKind::File => Ok(()),
            EntryKind::Symlink => Err(StorageError::new(K::Symlink, op, rel, "document is a link")),
            _ => Err(StorageError::new(
                K::InvalidName,
                op,
                rel,
                "not a regular file",
            )),
        }
    }

    pub(super) fn move_to(
        &self,
        op: &'static str,
        rel: &str,
        new_rel: &str,
    ) -> StorageResult<Committed<String>> {
        let from = self.locate_document(op, rel)?;
        self.require_file(op, rel, &from)?;
        let to = self.locate_document(op, new_rel)?;
        let _ = self.locate_dir(op, &to.dir_rel)?;
        if from.abs == to.abs {
            return Ok(Committed {
                value: rel.to_owned(),
                durable: true,
            });
        }
        let except = (from.dir_abs == to.dir_abs).then_some(from.name.as_str());
        self.ensure_free(op, &to.dir_abs, new_rel, &to.name, except)?;
        let durable = self.relink(op, rel, &from, &to)?;
        // A pending recovery journal follows its document.
        let _ = self.move_journal(rel, new_rel);
        // The document keeps its stable ID (MRK-R7). Best effort: a later
        // `sync_manifest` repairs a manifest this could not update.
        self.note_moved(rel, new_rel);
        Ok(Committed {
            value: new_rel.to_owned(),
            durable,
        })
    }

    /// Rename a document within its folder.
    pub fn rename_document(&self, rel: &str, new_name: &str) -> StorageResult<Committed<String>> {
        let from = self.locate_document("rename", rel)?;
        if let Some(p) = name::name_problem(new_name) {
            return Err(StorageError::new(K::InvalidName, "rename", new_name, p));
        }
        let new_rel = join_rel(&from.dir_rel, new_name);
        self.move_to("rename", rel, &new_rel)
    }

    /// Move a document into folder `dir` (empty = root), keeping its name.
    pub fn move_document(&self, rel: &str, dir: &str) -> StorageResult<Committed<String>> {
        let from = self.locate_document("move", rel)?;
        let new_rel = join_rel(dir, &from.name);
        self.move_to("move", rel, &new_rel)
    }

    /// Metadata sub-folder, created on first use.
    pub(super) fn metadata_dir(&self, op: &'static str, sub: &str) -> StorageResult<PathBuf> {
        let mut dir = self.root.clone();
        for part in [METADATA_DIR, sub].into_iter().filter(|p| !p.is_empty()) {
            dir.push(part);
            match self.fs.entry(&dir) {
                Ok(i) if i.kind == EntryKind::Dir => continue,
                Ok(_) => {
                    return Err(StorageError::new(
                        K::Corrupt,
                        op,
                        part,
                        "metadata path is not a folder",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(self.io_err(op, part, &e)),
            }
            match self.fs.create_dir(&dir) {
                Ok(()) => {
                    let _ = self.fs.sync_dir(dir.parent().unwrap_or(&self.root));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(self.io_err(op, part, &e)),
            }
        }
        Ok(dir)
    }

    /// Path of an existing metadata sub-folder, if any.
    pub(super) fn existing_metadata_dir(&self, sub: &str) -> Option<PathBuf> {
        let dir = self.root.join(METADATA_DIR).join(sub);
        match self.fs.entry(&dir) {
            Ok(i) if i.kind == EntryKind::Dir => Some(dir),
            _ => None,
        }
    }

    /// Move a document to the collection trash (`.markright/trash`). It can
    /// be restored with [`Collection::restore`].
    pub fn delete_document(&self, rel: &str) -> StorageResult<Committed<TrashEntry>> {
        let op = "delete";
        let from = self.locate_document(op, rel)?;
        self.require_file(op, rel, &from)?;
        let trash = self.metadata_dir(op, "trash")?;
        let id = unique_token();
        let entry_dir = trash.join(&id);
        self.fs
            .create_dir(&entry_dir)
            .map_err(|e| self.io_err(op, rel, &e))?;
        let deleted_at = now_secs();
        let record = encode_trash_record(rel, deleted_at);
        let cleanup = |c: &Self| {
            let _ = c.fs.remove_file(&entry_dir.join("record"));
            let _ = c.fs.remove_dir(&entry_dir);
        };
        if let Err(e) = self.publish_new(op, rel, &entry_dir, "record", |tmp| {
            self.fs.write_new(tmp, &record)
        }) {
            cleanup(self);
            return Err(e);
        }
        let to = Location {
            abs: entry_dir.join(&from.name),
            dir_abs: entry_dir.clone(),
            dir_rel: String::new(),
            name: from.name.clone(),
        };
        let durable = match self.relink(op, rel, &from, &to) {
            Ok(d) => d,
            Err(e) => {
                cleanup(self);
                return Err(e);
            }
        };
        self.note_deleted(rel, &id);
        Ok(Committed {
            value: TrashEntry {
                id,
                original: rel.to_owned(),
                deleted_at,
            },
            durable,
        })
    }

    fn trash_content(&self, entry_dir: &Path, original: &str) -> PathBuf {
        let name = original.rsplit('/').next().unwrap_or(original);
        entry_dir.join(name)
    }

    /// Documents in the trash, newest first. Unreadable entries are left in
    /// place and not listed.
    pub fn trash(&self) -> StorageResult<Vec<TrashEntry>> {
        let Some(trash) = self.existing_metadata_dir("trash") else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in self
            .fs
            .read_dir(&trash)
            .map_err(|e| self.io_err("trash", "", &e))?
        {
            let Ok(id) = entry.name.into_string() else {
                continue;
            };
            if entry.kind != EntryKind::Dir || name::is_staging(&id) {
                continue;
            }
            let Ok(bytes) = self.fs.read(&trash.join(&id).join("record"), 64 * 1024) else {
                continue;
            };
            if let Some((original, deleted_at)) = decode_trash_record(&bytes) {
                out.push(TrashEntry {
                    id,
                    original,
                    deleted_at,
                });
            }
        }
        out.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    /// Restore a trashed document to its original path, or to `target`.
    /// Missing parent folders are recreated. An occupied target is refused
    /// with `AlreadyExists`; nothing is replaced.
    pub fn restore(&self, id: &str, target: Option<&str>) -> StorageResult<Committed<String>> {
        let op = "restore";
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Err(StorageError::new(
                K::InvalidName,
                op,
                id,
                "unknown trash id",
            ));
        }
        let trash = self
            .existing_metadata_dir("trash")
            .ok_or_else(|| StorageError::new(K::NotFound, op, id, "trash is empty"))?;
        let entry_dir = trash.join(id);
        let record = self
            .fs
            .read(&entry_dir.join("record"), 64 * 1024)
            .map_err(|e| self.io_err(op, id, &e))?;
        let (original, _) = decode_trash_record(&record)
            .ok_or_else(|| StorageError::new(K::Corrupt, op, id, "trash record"))?;
        let dest_rel = target.unwrap_or(&original).to_owned();
        // Recreate missing parent folders, refusing links on the way.
        let parts = name::components(&dest_rel)
            .map_err(|p| StorageError::new(K::InvalidName, op, &dest_rel, p))?;
        let mut dir = self.root.clone();
        for d in &parts[..parts.len().saturating_sub(1)] {
            dir.push(d);
            match self.fs.entry(&dir) {
                Ok(i) if i.kind == EntryKind::Dir => {}
                Ok(i) if i.kind == EntryKind::Symlink => {
                    return Err(StorageError::new(
                        K::Symlink,
                        op,
                        &dest_rel,
                        "folder is a link",
                    ));
                }
                Ok(_) => {
                    return Err(StorageError::new(
                        K::InvalidName,
                        op,
                        &dest_rel,
                        "parent is not a folder",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    self.fs
                        .create_dir(&dir)
                        .map_err(|e| self.io_err(op, &dest_rel, &e))?;
                }
                Err(e) => return Err(self.io_err(op, &dest_rel, &e)),
            }
        }
        let to = self.locate_document(op, &dest_rel)?;
        self.ensure_free(op, &to.dir_abs, &dest_rel, &to.name, None)?;
        let content = self.trash_content(&entry_dir, &original);
        let from = Location {
            name: content
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            abs: content,
            dir_abs: entry_dir.clone(),
            dir_rel: String::new(),
        };
        let durable = self.relink(op, &dest_rel, &from, &to)?;
        let _ = self.fs.remove_file(&entry_dir.join("record"));
        let _ = self.fs.remove_dir(&entry_dir);
        self.note_restored(id, &dest_rel);
        Ok(Committed {
            value: dest_rel,
            durable,
        })
    }

    /// Copy a file into the collection's `assets` folder and return its
    /// relative path for a link. The source is read, never moved. A taken
    /// name gets a number.
    pub fn attach_asset(
        &self,
        source: &Path,
        preferred_name: Option<&str>,
    ) -> StorageResult<Committed<String>> {
        let op = "attach asset";
        let shown = source.display().to_string();
        // A symbolic link is never followed into the collection (MRK-R7
        // AC2): the person picks the real file.
        if let Ok(info) = self.fs.entry(source)
            && info.kind == EntryKind::Symlink
        {
            return Err(StorageError::new(
                K::Symlink,
                op,
                &shown,
                "the file is a link",
            ));
        }
        let file_name = match preferred_name {
            Some(n) => n.to_owned(),
            None => source
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| {
                    StorageError::new(K::InvalidName, op, &shown, "no usable file name")
                })?
                .to_owned(),
        };
        if let Some(p) = name::name_problem(&file_name) {
            return Err(StorageError::new(K::InvalidName, op, &file_name, p));
        }
        let dir = self.root.join(ASSETS_DIR);
        match self.fs.entry(&dir) {
            Ok(i) if i.kind == EntryKind::Dir => {}
            Ok(i) if i.kind == EntryKind::Symlink => {
                return Err(StorageError::new(
                    K::Symlink,
                    op,
                    ASSETS_DIR,
                    "assets folder is a link",
                ));
            }
            Ok(_) => {
                return Err(StorageError::new(
                    K::InvalidName,
                    op,
                    ASSETS_DIR,
                    "assets is not a folder",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.fs
                    .create_dir(&dir)
                    .map_err(|e| self.io_err(op, ASSETS_DIR, &e))?;
                let _ = self.fs.sync_dir(&self.root);
            }
            Err(e) => return Err(self.io_err(op, ASSETS_DIR, &e)),
        }
        let (stem, ext) = name::split_ext(&file_name);
        let mut last = None;
        for _ in 0..8 {
            let name = self.unique_name(op, &dir, ASSETS_DIR, stem, ext)?;
            let rel = join_rel(ASSETS_DIR, &name);
            let stage = |tmp: &Path| self.fs.copy_new(source, tmp, MAX_ASSET_BYTES).map(|_| ());
            match self.publish_new(op, &rel, &dir, &name, stage) {
                Ok(durable) => {
                    return Ok(Committed {
                        value: rel,
                        durable,
                    });
                }
                Err(e) if e.kind == K::AlreadyExists => last = Some(e),
                Err(mut e) => {
                    if e.kind == K::NotFound {
                        e.path = shown.clone();
                    }
                    return Err(e);
                }
            }
        }
        Err(last
            .unwrap_or_else(|| StorageError::new(K::AlreadyExists, op, ASSETS_DIR, "no free name")))
    }

    /// Rebuild the cache index from the documents on disk.
    pub fn rebuild_index(&self) -> StorageResult<Committed<Index>> {
        let op = "rebuild index";
        let scan = self.scan()?;
        let mut index = Index::default();
        for doc in &scan.documents {
            let bytes = self.read_document(&doc.path)?;
            index.entries.push(IndexEntry {
                path: doc.path.clone(),
                len: bytes.len() as u64,
                hash: content_hash(&bytes),
            });
        }
        let mut text = String::from("MRKIDX1\n");
        for e in &index.entries {
            text.push_str(&format!("{:016x}\t{}\t{}\n", e.hash, e.len, e.path));
        }
        let dir = self.metadata_dir(op, "cache")?;
        let target = dir.join("index");
        let durable = if self.fs.entry(&target).is_ok() {
            self.publish_replace(op, "index", &dir, &target, text.as_bytes())?
        } else {
            self.publish_new(op, "index", &dir, "index", |tmp| {
                self.fs.write_new(tmp, text.as_bytes())
            })?
        };
        Ok(Committed {
            value: index,
            durable,
        })
    }

    /// The cached index, or `None` if it is missing or unreadable. A
    /// missing index is never an error: rebuild it.
    pub fn load_index(&self) -> Option<Index> {
        let dir = self.existing_metadata_dir("cache")?;
        let bytes = self.fs.read(&dir.join("index"), 64 * 1024 * 1024).ok()?;
        let text = String::from_utf8(bytes).ok()?;
        let mut lines = text.lines();
        if lines.next()? != "MRKIDX1" {
            return None;
        }
        let mut index = Index::default();
        for line in lines {
            let mut parts = line.splitn(3, '\t');
            let hash = u64::from_str_radix(parts.next()?, 16).ok()?;
            let len = parts.next()?.parse().ok()?;
            let path = parts.next()?.to_owned();
            index.entries.push(IndexEntry { path, len, hash });
        }
        Some(index)
    }

    // Journal storage (see journal.rs for the record format).

    pub(crate) fn journal_file(&self, rel: &str) -> String {
        format!("{:016x}.mrj", content_hash(rel.as_bytes()))
    }

    pub(crate) fn write_journal_bytes(&self, rel: &str, bytes: &[u8]) -> StorageResult<bool> {
        let op = "write recovery journal";
        let dir = self.metadata_dir(op, "journal")?;
        let file = self.journal_file(rel);
        let target = dir.join(&file);
        match self.fs.entry(&target) {
            Ok(_) => self.publish_replace(op, rel, &dir, &target, bytes),
            Err(_) => self.publish_new(op, rel, &dir, &file, |tmp| self.fs.write_new(tmp, bytes)),
        }
    }

    pub(crate) fn remove_journal(&self, rel: &str) -> StorageResult<()> {
        let Some(dir) = self.existing_metadata_dir("journal") else {
            return Ok(());
        };
        match self.fs.remove_file(&dir.join(self.journal_file(rel))) {
            Ok(()) => {
                let _ = self.fs.sync_dir(&dir);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(self.io_err("clear recovery journal", rel, &e)),
        }
    }

    pub(crate) fn read_journal_files(&self) -> StorageResult<Vec<(String, io::Result<Vec<u8>>)>> {
        let Some(dir) = self.existing_metadata_dir("journal") else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in self
            .fs
            .read_dir(&dir)
            .map_err(|e| self.io_err("read recovery journal", "", &e))?
        {
            let Ok(name) = entry.name.into_string() else {
                continue;
            };
            if !name.ends_with(".mrj") || entry.kind != EntryKind::File {
                continue;
            }
            let bytes = self.fs.read(&dir.join(&name), 4 * MAX_DOCUMENT_BYTES);
            out.push((name, bytes));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    fn move_journal(&self, rel: &str, new_rel: &str) -> StorageResult<()> {
        let Some(dir) = self.existing_metadata_dir("journal") else {
            return Ok(());
        };
        let Ok(bytes) = self
            .fs
            .read(&dir.join(self.journal_file(rel)), 4 * MAX_DOCUMENT_BYTES)
        else {
            return Ok(());
        };
        if let Ok(entry) = super::journal::decode(&bytes) {
            let moved = super::journal::encode(new_rel, entry.baseline.as_deref(), &entry.text);
            self.write_journal_bytes(new_rel, &moved)?;
            self.remove_journal(rel)?;
        }
        Ok(())
    }
}

fn encode_trash_record(original: &str, deleted_at: u64) -> Vec<u8> {
    format!("MRKTRASH1\ndeleted {deleted_at}\noriginal {original}\n").into_bytes()
}

fn decode_trash_record(bytes: &[u8]) -> Option<(String, u64)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    if lines.next()? != "MRKTRASH1" {
        return None;
    }
    let deleted_at = lines.next()?.strip_prefix("deleted ")?.parse().ok()?;
    let original = lines.next()?.strip_prefix("original ")?.to_owned();
    name::components(&original).ok()?;
    Some((original, deleted_at))
}
