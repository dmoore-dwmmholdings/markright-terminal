//! The reference index of a collection: every reference, validated against
//! the files on disk, with dependencies and backlinks (MRK-14 / MRK-R2).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use super::extract::{DocumentFacts, ReferenceKind, document_facts};
use super::resolve::{Note, ResolveError, Target, resolve_target};
use crate::source::Span;
use crate::storage::collection::{Collection, SkipReason};
use crate::storage::error::{StorageErrorKind, StorageResult};
use crate::storage::fs::EntryKind;
use crate::storage::name;

/// Files outside the collection that the person picked one by one (for
/// example in an open panel). A grant covers exactly one regular file: it
/// never grants its folder or anything below it (MRK-R2.AC2; NFR "user-
/// selected external file access does not grant recursive filesystem
/// access"). The core cannot tell who chose a path; clients add a grant
/// only from a user selection and persist it themselves (for example as a
/// security-scoped bookmark).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalGrants {
    files: BTreeSet<PathBuf>,
    home: Option<PathBuf>,
}

/// Why a grant was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantError {
    /// Grants take absolute paths only.
    NotAbsolute,
    /// `.` or `..` in the path.
    Traversal,
}

impl ExternalGrants {
    pub fn new() -> Self {
        Self::default()
    }

    /// The person's home folder, used to read `~/...` targets. Without it a
    /// `~` target is never granted.
    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = Some(home);
        self
    }

    /// Grant one user-selected file.
    pub fn grant_user_selected(&mut self, file: PathBuf) -> Result<(), GrantError> {
        if !file.is_absolute() {
            return Err(GrantError::NotAbsolute);
        }
        if file
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        {
            return Err(GrantError::Traversal);
        }
        self.files.insert(file);
        Ok(())
    }

    pub fn revoke(&mut self, file: &Path) -> bool {
        self.files.remove(file)
    }

    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(PathBuf::as_path)
    }

    /// The local path an external target names (`~` expanded), if it is
    /// exactly a granted file.
    fn granted(&self, target: &str) -> Option<PathBuf> {
        let unified = if cfg!(windows) {
            target.to_owned()
        } else {
            target.replace('\\', "/")
        };
        let path = match unified.strip_prefix('~') {
            Some(rest) => self.home.as_ref()?.join(rest.trim_start_matches('/')),
            None => PathBuf::from(unified),
        };
        self.files.contains(&path).then_some(path)
    }
}

/// The result of checking one reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceStatus {
    /// A URL with a scheme: an ordinary link, not checked or read.
    Url,
    /// The target exists with exactly this spelling (and the fragment, if
    /// any, exists).
    Resolved,
    /// The target exists only when Unicode normalization (NFC/NFD) is
    /// ignored. APFS and HFS+ open it; ext4 and other byte-exact volumes do
    /// not.
    NormalizationMismatch,
    /// The target exists only when case is ignored. Case-insensitive
    /// volumes (default APFS, NTFS) open it; case-sensitive ones do not.
    CaseMismatch,
    /// Several files match when case and normalization are ignored.
    Ambiguous(Vec<String>),
    /// No such file.
    Missing,
    /// The path goes through or ends at a symbolic link, which is never
    /// followed.
    Symlink,
    /// The path names a folder.
    NotAFile,
    /// An include must name a `.md` or `.mrk` document.
    NotADocument,
    /// The file exists but the heading anchor or snippet does not.
    MissingFragment(String),
    /// The target text is refused before any file is looked at.
    Invalid(ResolveError),
    /// An exactly granted external file.
    ExternalGranted,
    /// An external path without a user-selected grant. Never read.
    ExternalNotGranted,
    /// A granted external path that is missing, a link or not a file.
    ExternalUnavailable,
}

impl ReferenceStatus {
    /// The reference does not work as written on every platform.
    pub fn is_error(&self) -> bool {
        !matches!(
            self,
            Self::Url
                | Self::Resolved
                | Self::ExternalGranted
                | Self::NormalizationMismatch
                | Self::CaseMismatch
        )
    }

    /// Works here but not on every volume type.
    pub fn is_warning(&self) -> bool {
        matches!(self, Self::NormalizationMismatch | Self::CaseMismatch)
    }

    /// Short, user-facing reason.
    pub fn message(&self) -> String {
        match self {
            Self::Url => "Web link.".into(),
            Self::Resolved => "Found.".into(),
            Self::NormalizationMismatch => {
                "Found, but the name uses a different Unicode form. It may not open on Linux."
                    .into()
            }
            Self::CaseMismatch => {
                "Found, but the capitalization differs. It will not open on case-sensitive disks."
                    .into()
            }
            Self::Ambiguous(paths) => format!("Several files match: {}.", paths.join(", ")),
            Self::Missing => "The file was not found.".into(),
            Self::Symlink => "Links to other locations are not followed.".into(),
            Self::NotAFile => "The path is a folder.".into(),
            Self::NotADocument => "Only .md and .mrk documents can be included.".into(),
            Self::MissingFragment(f) => format!("The file has no heading or snippet \"{f}\"."),
            Self::Invalid(e) => e.message().into(),
            Self::ExternalGranted => "A file outside the collection that you selected.".into(),
            Self::ExternalNotGranted => {
                "A file outside the collection. Select it to allow access.".into()
            }
            Self::ExternalUnavailable => {
                "The selected file outside the collection is missing or not a file.".into()
            }
        }
    }
}

/// One checked reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub kind: ReferenceKind,
    /// The target as written (Markdown escapes removed).
    pub target: String,
    pub span: Span,
    /// Byte range of the target text, when it can be rewritten exactly.
    pub dest: Option<(usize, usize)>,
    pub angle: bool,
    /// Collection path the text names after `.`/`..` and decoding, before
    /// it is matched against the disk.
    pub normalized: Option<String>,
    /// The file on disk it resolves to (exact spelling on disk). Set for
    /// `Resolved`, the mismatch warnings and `MissingFragment`.
    pub file: Option<String>,
    /// A granted external file.
    pub external: Option<PathBuf>,
    pub fragment: Option<String>,
    pub notes: Vec<Note>,
    pub status: ReferenceStatus,
}

/// A document the index could not read or parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableDocument {
    pub path: String,
    pub kind: StorageErrorKind,
    pub reason: String,
}

/// References of one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentReferences {
    pub path: String,
    pub references: Vec<Reference>,
}

/// Every reference in a collection, checked against the files on disk.
/// Rebuilt from the folder (it is not a cache that can go stale on disk).
#[derive(Debug, Clone, Default)]
pub struct ReferenceIndex {
    documents: BTreeMap<String, DocumentReferences>,
    unreadable: Vec<UnreadableDocument>,
    /// Source bytes as read, for managed renames.
    pub(super) sources: BTreeMap<String, Vec<u8>>,
    /// Raw bytes of documents that are not UTF-8.
    pub(super) raw_unreadable: BTreeMap<String, Vec<u8>>,
    /// The scan and parsed facts the index was checked against, kept so
    /// inclusion (MRK-15) resolves new references with the same rules.
    pub(super) lookup: Option<Arc<Lookup>>,
}

/// What [`check`] needs, frozen at index build time.
pub(super) struct Lookup {
    pub(super) disk: Disk,
    pub(super) facts: BTreeMap<String, DocumentFacts>,
}

impl std::fmt::Debug for Lookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lookup")
            .field("documents", &self.facts.len())
            .finish_non_exhaustive()
    }
}

/// What to put in a bundle (MRK-R5 uses this plan).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BundleOptions {
    /// Include granted external files. Off by default (MRK-R2.AC2).
    pub include_external: bool,
}

/// The files a bundle of some root documents needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundlePlan {
    /// Collection files, roots included, sorted.
    pub files: Vec<String>,
    /// External files included (only with `include_external`).
    pub external: Vec<PathBuf>,
    /// External targets left out, as written.
    pub excluded_external: Vec<String>,
    /// `(source, target)` of references that do not resolve.
    pub broken: Vec<(String, String)>,
}

#[derive(Default)]
pub(super) struct Disk {
    files: BTreeSet<String>,
    documents: BTreeSet<String>,
    folders: BTreeSet<String>,
    nfc: HashMap<String, Vec<String>>,
    fold: HashMap<String, Vec<String>>,
    folder_fold: BTreeSet<String>,
    links: Vec<String>,
}

enum Match {
    Exact(String),
    Normalization(String),
    Case(String),
    Ambiguous(Vec<String>),
    Folder,
    Symlink,
    Missing,
}

impl Disk {
    fn find(&self, path: &str) -> Match {
        let key = name::fold_key(path);
        if self
            .links
            .iter()
            .any(|l| key == *l || key.starts_with(&format!("{l}/")))
        {
            return Match::Symlink;
        }
        if self.files.contains(path) {
            return Match::Exact(path.to_owned());
        }
        if let Some(v) = self.nfc.get(&name::nfc(path)) {
            if v.len() == 1 {
                return Match::Normalization(v[0].clone());
            }
            return Match::Ambiguous(v.clone());
        }
        if let Some(v) = self.fold.get(&key) {
            if v.len() == 1 {
                return Match::Case(v[0].clone());
            }
            return Match::Ambiguous(v.clone());
        }
        if self.folders.contains(path) || self.folder_fold.contains(&key) {
            return Match::Folder;
        }
        Match::Missing
    }
}

impl ReferenceIndex {
    /// Documents with references, by path.
    pub fn documents(&self) -> impl Iterator<Item = &DocumentReferences> {
        self.documents.values()
    }

    pub fn unreadable(&self) -> &[UnreadableDocument] {
        &self.unreadable
    }

    /// The references a document makes.
    pub fn outgoing(&self, path: &str) -> &[Reference] {
        self.documents
            .get(path)
            .map_or(&[], |d| d.references.as_slice())
    }

    /// Files a document depends on (distinct, sorted, itself excluded).
    pub fn dependencies(&self, path: &str) -> Vec<String> {
        let set: BTreeSet<String> = self
            .outgoing(path)
            .iter()
            .filter_map(|r| r.file.clone())
            .filter(|f| f != path)
            .collect();
        set.into_iter().collect()
    }

    /// `(source document, reference)` for every reference to `path` from
    /// another document or from itself by path.
    pub fn backlinks(&self, path: &str) -> Vec<(&str, &Reference)> {
        self.documents
            .values()
            .flat_map(|d| d.references.iter().map(move |r| (d.path.as_str(), r)))
            .filter(|(_, r)| r.file.as_deref() == Some(path))
            .collect()
    }

    /// Every reference that is an error or a warning.
    pub fn problems(&self) -> Vec<(&str, &Reference)> {
        self.documents
            .values()
            .flat_map(|d| d.references.iter().map(move |r| (d.path.as_str(), r)))
            .filter(|(_, r)| r.status.is_error() || r.status.is_warning())
            .collect()
    }

    /// The files a bundle of `roots` needs: the roots, then everything they
    /// reference, following references of referenced documents.
    pub fn bundle_plan(&self, roots: &[&str], options: BundleOptions) -> BundlePlan {
        let mut plan = BundlePlan::default();
        let mut files = BTreeSet::new();
        let mut external = BTreeSet::new();
        let mut excluded = BTreeSet::new();
        let mut broken = BTreeSet::new();
        let mut queue: Vec<String> = roots.iter().map(|r| (*r).to_owned()).collect();
        while let Some(path) = queue.pop() {
            if !files.insert(path.clone()) {
                continue;
            }
            for r in self.outgoing(&path) {
                match &r.status {
                    ReferenceStatus::Url => {}
                    ReferenceStatus::ExternalGranted if options.include_external => {
                        if let Some(p) = &r.external {
                            external.insert(p.clone());
                        }
                    }
                    ReferenceStatus::ExternalGranted
                    | ReferenceStatus::ExternalNotGranted
                    | ReferenceStatus::ExternalUnavailable => {
                        excluded.insert(r.target.clone());
                        if r.status != ReferenceStatus::ExternalGranted {
                            broken.insert((path.clone(), r.target.clone()));
                        }
                    }
                    _ => {
                        if let Some(f) = &r.file {
                            queue.push(f.clone());
                        }
                        if r.status.is_error()
                            && !matches!(r.status, ReferenceStatus::MissingFragment(_))
                        {
                            broken.insert((path.clone(), r.target.clone()));
                        }
                    }
                }
            }
        }
        plan.files = files.into_iter().collect();
        plan.external = external.into_iter().collect();
        plan.excluded_external = excluded.into_iter().collect();
        plan.broken = broken.into_iter().collect();
        plan
    }
}

/// Check one found reference.
pub(super) fn check(
    source_path: &str,
    found: &super::extract::FoundReference,
    disk: &Disk,
    facts: &BTreeMap<String, DocumentFacts>,
    grants: &ExternalGrants,
    collection: &Collection,
) -> Reference {
    let mut r = Reference {
        kind: found.kind,
        target: found.target.clone(),
        span: found.span,
        dest: found.dest,
        angle: found.angle,
        normalized: None,
        file: None,
        external: None,
        fragment: None,
        notes: Vec::new(),
        status: ReferenceStatus::Missing,
    };
    let resolved = match resolve_target(source_path, &found.target) {
        Ok(v) => v,
        Err(e) => {
            r.status = ReferenceStatus::Invalid(e);
            return r;
        }
    };
    r.notes = resolved.notes;
    match resolved.target {
        Target::Url { .. } => r.status = ReferenceStatus::Url,
        Target::SameDocument { fragment } => {
            r.file = Some(source_path.to_owned());
            r.status = fragment_status(facts.get(source_path), &fragment);
            r.fragment = Some(fragment);
        }
        Target::External { path, fragment } => {
            r.fragment = fragment;
            r.status = match grants.granted(&path) {
                None => ReferenceStatus::ExternalNotGranted,
                Some(p) => match collection.fs().entry(&p) {
                    Ok(info) if info.kind == EntryKind::File => {
                        r.external = Some(p);
                        ReferenceStatus::ExternalGranted
                    }
                    _ => ReferenceStatus::ExternalUnavailable,
                },
            };
        }
        Target::Collection { path, fragment } => {
            r.normalized = Some(path.clone());
            r.fragment = fragment.clone();
            let (file, mut status) = match disk.find(&path) {
                Match::Exact(f) => (Some(f), ReferenceStatus::Resolved),
                Match::Normalization(f) => (Some(f), ReferenceStatus::NormalizationMismatch),
                Match::Case(f) => (Some(f), ReferenceStatus::CaseMismatch),
                Match::Ambiguous(v) => (None, ReferenceStatus::Ambiguous(v)),
                Match::Folder => (None, ReferenceStatus::NotAFile),
                Match::Symlink => (None, ReferenceStatus::Symlink),
                Match::Missing => (None, ReferenceStatus::Missing),
            };
            if let Some(f) = &file {
                let is_doc = disk.documents.contains(f);
                if found.kind == ReferenceKind::Include && !is_doc {
                    status = ReferenceStatus::NotADocument;
                } else if let Some(frag) = &fragment
                    && is_doc
                {
                    let s = fragment_status(facts.get(f), frag);
                    if s != ReferenceStatus::Resolved {
                        status = s;
                    }
                }
            }
            r.file = file;
            r.status = status;
        }
    }
    r
}

/// `snippet=ID` names a snippet; anything else a heading anchor. A
/// document that could not be parsed has no known fragments.
fn fragment_status(facts: Option<&DocumentFacts>, fragment: &str) -> ReferenceStatus {
    let Some(f) = facts else {
        return ReferenceStatus::MissingFragment(fragment.to_owned());
    };
    let ok = match fragment.strip_prefix("snippet=") {
        Some(id) => f.has_snippet(id),
        None => fragment.is_empty() || f.has_anchor(fragment),
    };
    if ok {
        ReferenceStatus::Resolved
    } else {
        ReferenceStatus::MissingFragment(fragment.to_owned())
    }
}

impl Collection {
    /// Build the reference index: scan the folder, read and parse every
    /// document once, then check every reference against the scan.
    pub fn reference_index(&self, grants: &ExternalGrants) -> StorageResult<ReferenceIndex> {
        let scan = self.scan()?;
        let mut disk = Disk {
            files: BTreeSet::new(),
            documents: BTreeSet::new(),
            folders: scan.folders.iter().cloned().collect(),
            nfc: HashMap::new(),
            fold: HashMap::new(),
            folder_fold: scan.folders.iter().map(|f| name::fold_key(f)).collect(),
            links: scan
                .skipped
                .iter()
                .filter(|s| s.reason == SkipReason::Symlink)
                .map(|s| name::fold_key(&s.path))
                .collect(),
        };
        for f in scan.documents.iter().chain(scan.assets.iter()) {
            disk.files.insert(f.path.clone());
            disk.nfc
                .entry(name::nfc(&f.path))
                .or_default()
                .push(f.path.clone());
            disk.fold
                .entry(name::fold_key(&f.path))
                .or_default()
                .push(f.path.clone());
        }
        for d in &scan.documents {
            disk.documents.insert(d.path.clone());
        }

        let mut index = ReferenceIndex::default();
        let mut facts = BTreeMap::new();
        for d in &scan.documents {
            let bytes = match self.read_document(&d.path) {
                Ok(b) => b,
                Err(e) => {
                    index.unreadable.push(UnreadableDocument {
                        path: d.path.clone(),
                        kind: e.kind,
                        reason: e.message(),
                    });
                    continue;
                }
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                index.unreadable.push(UnreadableDocument {
                    path: d.path.clone(),
                    kind: StorageErrorKind::Corrupt,
                    reason: "The document is not UTF-8 text.".into(),
                });
                index.raw_unreadable.insert(d.path.clone(), bytes);
                continue;
            };
            let kind = name::document_kind(&d.path).unwrap_or(crate::DocumentKind::Markdown);
            match document_facts(text, kind) {
                Ok(f) => {
                    facts.insert(d.path.clone(), f);
                }
                Err(_) => {
                    index.unreadable.push(UnreadableDocument {
                        path: d.path.clone(),
                        kind: StorageErrorKind::TooLarge,
                        reason: "The document is too large to index.".into(),
                    });
                    index.raw_unreadable.insert(d.path.clone(), bytes);
                    continue;
                }
            }
            index.sources.insert(d.path.clone(), bytes);
        }
        for (path, f) in &facts {
            let references = f
                .references
                .iter()
                .map(|found| check(path, found, &disk, &facts, grants, self))
                .collect();
            index.documents.insert(
                path.clone(),
                DocumentReferences {
                    path: path.clone(),
                    references,
                },
            );
        }
        index.lookup = Some(Arc::new(Lookup { disk, facts }));
        Ok(index)
    }
}
