//! Explicit storage error state (MRK-R6.AC2).

use std::fmt;
use std::io;

/// What went wrong, in terms a client can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageErrorKind {
    /// No space left on the volume, or a quota was reached.
    DiskFull,
    /// Access to the file or folder was lost or refused, or the file or
    /// volume is read-only.
    PermissionDenied,
    /// The file or folder does not exist.
    NotFound,
    /// A file with this name (compared case-insensitively) already exists.
    AlreadyExists,
    /// The name or relative path is not allowed in a collection.
    InvalidName,
    /// The path is a symbolic link. Links are never followed.
    Symlink,
    /// The file on disk is not the revision this edit started from.
    Conflict,
    /// Metadata (journal, trash record) could not be read back.
    Corrupt,
    /// The file is larger than the storage limit.
    TooLarge,
    /// The operation does not apply in the current state.
    InvalidState,
    /// Any other I/O failure.
    Io,
}

/// A storage failure. Every variant leaves the source files as they were
/// before the operation, unless `StorageError::committed` says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError {
    pub kind: StorageErrorKind,
    /// The operation that failed, for example `"save"`.
    pub operation: &'static str,
    /// Collection-relative path (or the given path) the operation was for.
    pub path: String,
    /// Low-level detail, for logs. Not localized.
    pub detail: String,
}

impl StorageError {
    pub fn new(
        kind: StorageErrorKind,
        operation: &'static str,
        path: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            operation,
            path: path.into(),
            detail: detail.into(),
        }
    }

    /// Classify an I/O error. Disk-full and permission errors are mapped
    /// from both the portable `io::ErrorKind` and raw OS codes.
    pub fn from_io(operation: &'static str, path: impl Into<String>, error: &io::Error) -> Self {
        Self::new(classify(error), operation, path, error.to_string())
    }

    /// A message for the person using the app.
    pub fn message(&self) -> String {
        let what = match self.kind {
            StorageErrorKind::DiskFull => {
                "The disk is full. Nothing on disk was changed and your edits are kept. Free some space, then try again."
            }
            StorageErrorKind::PermissionDenied => {
                "Markright cannot write here (permission denied or read-only). Nothing on disk was changed and your edits are kept."
            }
            StorageErrorKind::NotFound => "The file or folder no longer exists.",
            StorageErrorKind::AlreadyExists => {
                "A file with this name already exists. Choose another name."
            }
            StorageErrorKind::InvalidName => "This name cannot be used in a collection.",
            StorageErrorKind::Symlink => "Markright does not follow symbolic links.",
            StorageErrorKind::Conflict => {
                "The file changed outside Markright. Nothing was overwritten. Choose which version to keep."
            }
            StorageErrorKind::Corrupt => {
                "Saved Markright metadata could not be read. It was left in place."
            }
            StorageErrorKind::TooLarge => "The file is too large.",
            StorageErrorKind::InvalidState => "This action is not available now.",
            StorageErrorKind::Io => {
                "The file could not be written. Nothing on disk was changed and your edits are kept."
            }
        };
        format!("{what} ({}: {})", self.operation, self.path)
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}: {:?}: {}",
            self.operation, self.path, self.kind, self.detail
        )
    }
}

impl std::error::Error for StorageError {}

pub type StorageResult<T> = Result<T, StorageError>;

fn classify(error: &io::Error) -> StorageErrorKind {
    if let Some(kind) = error.raw_os_error().and_then(classify_os) {
        return kind;
    }
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => StorageErrorKind::DiskFull,
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
            StorageErrorKind::PermissionDenied
        }
        io::ErrorKind::NotFound => StorageErrorKind::NotFound,
        io::ErrorKind::AlreadyExists => StorageErrorKind::AlreadyExists,
        io::ErrorKind::FileTooLarge => StorageErrorKind::TooLarge,
        io::ErrorKind::InvalidFilename => StorageErrorKind::InvalidName,
        _ => StorageErrorKind::Io,
    }
}

#[cfg(target_os = "macos")]
fn classify_os(code: i32) -> Option<StorageErrorKind> {
    match code {
        28 | 69 => Some(StorageErrorKind::DiskFull), // ENOSPC, EDQUOT
        1 | 13 | 30 => Some(StorageErrorKind::PermissionDenied), // EPERM, EACCES, EROFS
        62 => Some(StorageErrorKind::Symlink),       // ELOOP (O_NOFOLLOW)
        _ => None,
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn classify_os(code: i32) -> Option<StorageErrorKind> {
    match code {
        28 | 122 => Some(StorageErrorKind::DiskFull),
        1 | 13 | 30 => Some(StorageErrorKind::PermissionDenied),
        40 => Some(StorageErrorKind::Symlink),
        _ => None,
    }
}

#[cfg(windows)]
fn classify_os(code: i32) -> Option<StorageErrorKind> {
    match code {
        39 | 112 => Some(StorageErrorKind::DiskFull), // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL
        5 | 19 | 32 => Some(StorageErrorKind::PermissionDenied), // ACCESS_DENIED, WRITE_PROTECT, SHARING_VIOLATION
        _ => None,
    }
}

#[cfg(not(any(unix, windows)))]
fn classify_os(_code: i32) -> Option<StorageErrorKind> {
    None
}
