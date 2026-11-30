//! Local collections and automatic storage (MRK-18, Disegno MRK-R6).
//!
//! A collection is an ordinary folder the person selects. Documents
//! (`.md`, `.mrk`) and assets are plain files in it. The optional
//! `.markright` folder at its root holds only rebuildable or recoverable
//! state: `cache/index`, `journal/` (unsaved edits) and `trash/` (deleted
//! documents until restored). Deleting `.markright` never damages a
//! document.
//!
//! Rules this layer keeps:
//! - File contents are authoritative. Bytes are never rewritten,
//!   normalized or truncated.
//! - Every write is staged in a temporary file, flushed, then published by
//!   rename (replace) or hard link (no-clobber create). A failed write
//!   leaves the previous file untouched.
//! - A save is conditional on the revision it started from. A file changed
//!   outside the app is never silently overwritten.
//! - Symbolic links and hidden entries are not followed.
//! - Documents and assets have stable IDs in a portable manifest
//!   (`.markright/manifest`, MRK-19 / MRK-R7); see [`Collection::sync_manifest`].
//! - No network, account or service is used. All of it works offline.
//!
//! Shared by the desktop (Tauri) and iOS (C-ABI bridge, MRK-20) clients per
//! ADR 0006. File-watcher events and cross-process locking are the client's
//! job; the client calls [`DocumentSession::check_external`] on them.

mod bundle;
mod collection;
mod error;
pub mod fs;
mod identity;
mod journal;
pub mod name;
mod references;
mod session;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use bundle::{
    BUNDLE_FORMAT, BUNDLE_VERSION, BundleEntry, BundleError, BundleLimits, BundleManifest,
    BundleRole, MAX_NOTE_BYTES, Sha256, VerifiedBundle, import_bundle, manifest_json, read_bundle,
    sha256, sha256_hex, verify_bundle,
};
pub use collection::{
    ASSETS_DIR, Collection, Committed, Index, IndexEntry, MAX_ASSET_BYTES, MAX_DOCUMENT_BYTES,
    METADATA_DIR, Scan, ScannedFile, SkipReason, Skipped, TrashEntry, content_hash,
};
pub use error::{StorageError, StorageErrorKind, StorageResult};
pub use fs::{Fault, FaultFs, Fs, InjectedError, Op, RealFs, STREAM_BUFFER, rename_noreplace};
pub use identity::{
    Collision, EntryClass, MANIFEST_FILE, MAX_HASHED_ASSET_BYTES, MAX_PATH_EVENTS, Manifest,
    ManifestEntry, ManifestReport, ManifestSource, PathEvent, PathEventKind, Tombstone, derived_id,
    find_collisions, new_id, valid_id,
};
pub use journal::{Recoveries, RecoveryEntry};
pub use references::{
    Anchor, BundleOptions, BundlePlan, Composition, CompositionCache, ComputedContent,
    ComputedOutput, ComputedState, DocumentFacts, DocumentReferences, ExportNote, ExportOptions,
    ExternalGrants, FoundReference, FrozenResult, FrozenResults, GrantError, IncludeDiagnostic,
    IncludeLimits, Inclusion, Note, PREVIEW_IMAGE_EXTENSIONS, PreviewComposition,
    PreviewDiagnostic, PreviewImage, PreviewInclude, PreviewRefusal, PreviewScope, RecoveredRename,
    Reference, ReferenceEdit, ReferenceIndex, ReferenceKind, ReferenceStatus, RenamePolicy,
    RenameReport, ResolveError, Resolved, ScriptFingerprint, StaticExport, Target,
    UnreadableDocument, UnresolvedReference, document_facts, relative_path, resolve_target,
    script_fingerprints,
};
pub use session::{ConflictKind, DocumentSession, ExternalChange, Resolution, SessionStatus};

use crate::DocumentKind;

/// The collections a client knows about and the active one. New documents
/// go into the active collection.
#[derive(Debug)]
pub struct Workspace {
    fs: Arc<dyn Fs>,
    active: Option<Collection>,
    recent: Vec<PathBuf>,
}

impl Workspace {
    pub fn new(fs: Arc<dyn Fs>) -> Self {
        Self {
            fs,
            active: None,
            recent: Vec::new(),
        }
    }

    /// A workspace on the real file system.
    pub fn local() -> Self {
        Self::new(Arc::new(RealFs))
    }

    /// Restore the recent list a client persisted.
    pub fn with_recent(mut self, recent: Vec<PathBuf>) -> Self {
        self.recent = recent;
        self
    }

    pub fn active(&self) -> Option<&Collection> {
        self.active.as_ref()
    }

    /// Collection roots, most recent first.
    pub fn recent(&self) -> &[PathBuf] {
        &self.recent
    }

    fn activate(&mut self, c: Collection) -> &Collection {
        let root = c.root().to_path_buf();
        self.recent.retain(|r| r != &root);
        self.recent.insert(0, root);
        self.active.insert(c)
    }

    /// Create a new collection folder and make it active.
    pub fn create_collection(&mut self, parent: &Path, name: &str) -> StorageResult<&Collection> {
        let c = Collection::create(self.fs.clone(), parent, name)?;
        Ok(self.activate(c))
    }

    /// Open (or switch to) a folder as the active collection.
    pub fn open_collection(&mut self, root: &Path) -> StorageResult<&Collection> {
        let c = Collection::open(self.fs.clone(), root)?;
        Ok(self.activate(c))
    }

    /// Create a new document in the active collection's root and open it.
    pub fn new_document(
        &self,
        kind: DocumentKind,
        initial: &[u8],
    ) -> StorageResult<DocumentSession> {
        let c = self.active.as_ref().ok_or_else(|| {
            StorageError::new(
                StorageErrorKind::InvalidState,
                "new document",
                "",
                "no collection is open",
            )
        })?;
        DocumentSession::create(c, "", None, kind, initial)
    }
}
