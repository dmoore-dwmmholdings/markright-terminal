//! An open document: unsaved edits, the recovery journal, explicit error
//! state and reconciliation with external changes (MRK-R6.AC2, AC3).

use super::collection::Collection;
use super::error::{StorageError, StorageErrorKind as K, StorageResult};
use super::journal::RecoveryEntry;
use super::name;
use crate::DocumentKind;

/// How the file on disk differs from the session's baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    ChangedOnDisk,
    DeletedOnDisk,
}

/// What a client shows for the document. Every failure is explicit; edits
/// stay in the session in every state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStatus {
    /// The text on disk equals the text in the session.
    Saved,
    /// There are edits that are not yet saved.
    Unsaved,
    /// The last save failed. The file on disk is unchanged.
    SaveFailed(StorageError),
    /// The file changed or was deleted outside the app while there were
    /// unsaved edits. Saving is refused until the person resolves it.
    Conflict(ConflictKind),
}

/// Result of checking the file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalChange {
    Unchanged,
    /// The file changed outside the app and there were no local edits: the
    /// session now shows the new text.
    Reloaded,
    Conflict(ConflictKind),
}

/// How to resolve a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Save the local text as a new "(conflicted copy)" document and show
    /// the version on disk. Nothing is lost.
    KeepBoth,
    /// Discard the local edits and show the version on disk.
    UseDisk,
    /// Replace the version on disk with the local text (explicit choice).
    UseLocal,
}

#[derive(Debug, Clone)]
pub struct DocumentSession {
    path: String,
    baseline: Option<Vec<u8>>,
    text: Vec<u8>,
    status: SessionStatus,
    journal_error: Option<StorageError>,
    durability_warning: bool,
}

impl DocumentSession {
    /// Open an existing document.
    pub fn open(collection: &Collection, rel: &str) -> StorageResult<Self> {
        let bytes = collection.read_document(rel)?;
        Ok(Self {
            path: rel.to_owned(),
            baseline: Some(bytes.clone()),
            text: bytes,
            status: SessionStatus::Saved,
            journal_error: None,
            durability_warning: false,
        })
    }

    /// Create a new document in `dir` of the collection and open it. The
    /// file exists on disk as soon as this returns.
    pub fn create(
        collection: &Collection,
        dir: &str,
        stem: Option<&str>,
        kind: DocumentKind,
        initial: &[u8],
    ) -> StorageResult<Self> {
        let c = collection.create_document(dir, stem, kind, initial)?;
        Ok(Self {
            path: c.value,
            baseline: Some(initial.to_vec()),
            text: initial.to_vec(),
            status: SessionStatus::Saved,
            journal_error: None,
            durability_warning: !c.durable,
        })
    }

    /// Reopen unsaved edits from the journal, then compare with the disk.
    pub fn recover(collection: &Collection, entry: RecoveryEntry) -> StorageResult<Self> {
        let mut s = Self {
            path: entry.path,
            baseline: entry.baseline,
            text: entry.text,
            status: SessionStatus::Unsaved,
            journal_error: None,
            durability_warning: false,
        };
        s.check_external(collection)?;
        if s.status == SessionStatus::Unsaved && !s.is_dirty() {
            s.status = SessionStatus::Saved;
        }
        Ok(s)
    }

    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn text(&self) -> &[u8] {
        &self.text
    }
    pub fn baseline(&self) -> Option<&[u8]> {
        self.baseline.as_deref()
    }
    pub fn status(&self) -> &SessionStatus {
        &self.status
    }
    /// Set when the last journal write failed: the edits are in memory
    /// only. Clients must show this.
    pub fn journal_error(&self) -> Option<&StorageError> {
        self.journal_error.as_ref()
    }
    /// Set when a save reached the disk but the final flush failed.
    pub fn durability_warning(&self) -> bool {
        self.durability_warning
    }
    pub fn is_dirty(&self) -> bool {
        self.baseline.as_deref() != Some(self.text.as_slice())
    }

    /// Replace the text with the edited text and journal it. The returned
    /// error (also kept in [`Self::journal_error`]) means the edits are in
    /// memory only; they are never dropped.
    pub fn edit(&mut self, collection: &Collection, text: impl Into<Vec<u8>>) -> StorageResult<()> {
        self.text = text.into();
        if !matches!(self.status, SessionStatus::Conflict(_)) {
            self.status = if self.is_dirty() {
                SessionStatus::Unsaved
            } else {
                SessionStatus::Saved
            };
        }
        self.checkpoint(collection)
    }

    /// Journal the current edits (or clear the journal if there are none).
    pub fn checkpoint(&mut self, collection: &Collection) -> StorageResult<()> {
        let result = if self.is_dirty() {
            collection
                .write_journal(&self.path, self.baseline.as_deref(), &self.text)
                .map(|_| ())
        } else {
            collection.clear_journal(&self.path)
        };
        self.journal_error = result.as_ref().err().cloned();
        result
    }

    /// Save the edits. Writes are atomic and conditional on the baseline:
    /// a file changed outside the app is never overwritten.
    pub fn save(&mut self, collection: &Collection) -> StorageResult<()> {
        if let SessionStatus::Conflict(kind) = self.status {
            let detail = match kind {
                ConflictKind::ChangedOnDisk => "changed on disk",
                ConflictKind::DeletedOnDisk => "deleted on disk",
            };
            return Err(StorageError::new(K::Conflict, "save", &self.path, detail));
        }
        if !self.is_dirty() {
            self.status = SessionStatus::Saved;
            return Ok(());
        }
        match collection.save_document(&self.path, self.baseline.as_deref(), &self.text) {
            Ok(c) => {
                self.baseline = Some(self.text.clone());
                self.status = SessionStatus::Saved;
                self.durability_warning = !c.durable;
                // A stale record is harmless: its text equals the disk.
                self.journal_error = collection.clear_journal(&self.path).err();
                Ok(())
            }
            Err(e) if e.kind == K::Conflict => {
                self.check_external(collection)?;
                Err(e)
            }
            Err(e) => {
                self.status = SessionStatus::SaveFailed(e.clone());
                // Make sure the edits survive a crash after the failure.
                let _ = self.checkpoint(collection);
                Err(e)
            }
        }
    }

    /// Compare with the file on disk (call on focus, on a file-watcher
    /// event and before closing). Never writes the document.
    pub fn check_external(&mut self, collection: &Collection) -> StorageResult<ExternalChange> {
        let disk = collection.read_document_opt(&self.path)?;
        if disk == self.baseline {
            if let SessionStatus::Conflict(_) = self.status {
                self.status = if self.is_dirty() {
                    SessionStatus::Unsaved
                } else {
                    SessionStatus::Saved
                };
            }
            return Ok(ExternalChange::Unchanged);
        }
        if disk.as_deref() == Some(self.text.as_slice()) {
            // Both sides reached the same text.
            self.baseline = disk;
            self.status = SessionStatus::Saved;
            let _ = self.checkpoint(collection);
            return Ok(ExternalChange::Unchanged);
        }
        let kind = if disk.is_some() {
            ConflictKind::ChangedOnDisk
        } else {
            ConflictKind::DeletedOnDisk
        };
        if !self.is_dirty()
            && let Some(d) = disk
        {
            self.baseline = Some(d.clone());
            self.text = d;
            self.status = SessionStatus::Saved;
            return Ok(ExternalChange::Reloaded);
        }
        self.status = SessionStatus::Conflict(kind);
        // Keep the journal: it now holds the only copy of the local text.
        let _ = self.checkpoint(collection);
        Ok(ExternalChange::Conflict(kind))
    }

    /// Resolve a conflict. Returns the path of the conflicted copy for
    /// [`Resolution::KeepBoth`].
    pub fn resolve(
        &mut self,
        collection: &Collection,
        resolution: Resolution,
    ) -> StorageResult<Option<String>> {
        let SessionStatus::Conflict(_) = self.status else {
            return Err(StorageError::new(
                K::InvalidState,
                "resolve conflict",
                &self.path,
                "no conflict",
            ));
        };
        let disk = collection.read_document_opt(&self.path)?;
        match resolution {
            Resolution::KeepBoth => {
                let Some(disk) = disk else {
                    // Deleted on disk: keeping both means recreating it.
                    self.baseline = None;
                    self.status = SessionStatus::Unsaved;
                    self.save(collection)?;
                    return Ok(None);
                };
                let (dir, file) = match self.path.rsplit_once('/') {
                    Some((d, f)) => (d.to_owned(), f.to_owned()),
                    None => (String::new(), self.path.clone()),
                };
                let (stem, _) = name::split_ext(&file);
                let kind = name::document_kind(&file).unwrap_or(DocumentKind::Markdown);
                let copy = collection.create_document(
                    &dir,
                    Some(&format!("{stem} (conflicted copy)")),
                    kind,
                    &self.text,
                )?;
                self.baseline = Some(disk.clone());
                self.text = disk;
                self.status = SessionStatus::Saved;
                let _ = self.checkpoint(collection);
                Ok(Some(copy.value))
            }
            Resolution::UseDisk => {
                let Some(disk) = disk else {
                    return Err(StorageError::new(
                        K::InvalidState,
                        "resolve conflict",
                        &self.path,
                        "the file was deleted; keep both or close the document",
                    ));
                };
                self.baseline = Some(disk.clone());
                self.text = disk;
                self.status = SessionStatus::Saved;
                let _ = self.checkpoint(collection);
                Ok(None)
            }
            Resolution::UseLocal => {
                self.baseline = disk;
                self.status = SessionStatus::Unsaved;
                self.save(collection)?;
                Ok(None)
            }
        }
    }

    /// Rename the document; the journal follows it.
    pub fn rename(&mut self, collection: &Collection, new_name: &str) -> StorageResult<()> {
        self.path = collection.rename_document(&self.path, new_name)?.value;
        Ok(())
    }

    /// Move the document to folder `dir`; the journal follows it.
    pub fn move_to(&mut self, collection: &Collection, dir: &str) -> StorageResult<()> {
        self.path = collection.move_document(&self.path, dir)?.value;
        Ok(())
    }
}
