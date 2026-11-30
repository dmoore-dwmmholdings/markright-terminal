//! C ABI for the revision protocol (MRK-R18 AC3): conflicts, compare,
//! resolve and safe garbage collection for native hosts.
//!
//! The matching header is `bridge/apple/include/markright_revisions.h`. It
//! is separate from the live-preview ABI and versioned on its own
//! (`mrk_rev_abi_version`), so adding it changes nothing for existing hosts.
//!
//! Contract:
//! - Strings and bytes are borrowed for the call only. Document IDs, paths
//!   and revision IDs must be UTF-8.
//! - Handles and results are owned by the core and freed once with their
//!   `_free` function. Freeing null does nothing.
//! - Every entry point catches panics; nothing unwinds across the ABI.
//! - A handle must not be used on two threads at once.
//! - `MrkMemoryRemote` is the in-memory remote of the protocol tests. It is
//!   for tests and previews only; it is not a sync transport.

use std::ffi::c_char;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::{
    Comparison, Conflict, GcPolicy, LocalError, MemoryRemote, Replica, Resolution, RevisionId,
    SyncError,
};

pub const MRK_REV_ABI_VERSION: u32 = 1;

pub const MRK_REV_OK: i32 = 0;
pub const MRK_REV_INVALID_ARGUMENT: i32 = 1;
pub const MRK_REV_UNKNOWN_DOCUMENT: i32 = 2;
pub const MRK_REV_UNKNOWN_CONFLICT: i32 = 3;
pub const MRK_REV_DELETED: i32 = 4;
pub const MRK_REV_NOT_RECOVERABLE: i32 = 5;
pub const MRK_REV_ALREADY_EXISTS: i32 = 6;
pub const MRK_REV_REMOTE_UNAVAILABLE: i32 = 7;
pub const MRK_REV_DIVERGED: i32 = 8;
pub const MRK_REV_CORRUPT: i32 = 9;
pub const MRK_REV_INTERNAL: i32 = 10;
pub const MRK_REV_NOT_DELETED: i32 = 11;

pub const MRK_CONFLICT_CONTENT: u32 = 1;
pub const MRK_CONFLICT_RENAME: u32 = 2;
pub const MRK_CONFLICT_EDIT_DELETE: u32 = 3;

pub const MRK_RESOLVE_KEEP_CURRENT: u32 = 0;
pub const MRK_RESOLVE_TAKE_OTHER: u32 = 1;
pub const MRK_RESOLVE_MERGED: u32 = 2;

pub const MRK_PART_CURRENT: u32 = 0;
pub const MRK_PART_OTHER: u32 = 1;
pub const MRK_PART_BASE: u32 = 2;
pub const MRK_PART_CURRENT_PATH: u32 = 3;
pub const MRK_PART_OTHER_PATH: u32 = 4;
pub const MRK_PART_OTHER_REVISION: u32 = 5;
pub const MRK_PART_CURRENT_REVISION: u32 = 6;

/// One device's revision store.
pub struct MrkReplica {
    inner: Replica,
}

/// In-memory remote, for tests and previews.
pub struct MrkMemoryRemote {
    inner: MemoryRemote,
}

/// Owned bytes returned by the core.
pub struct MrkBytes {
    bytes: Vec<u8>,
}

/// Compare-view data for one open conflict.
pub struct MrkComparison {
    inner: Comparison,
    other_revision: String,
}

/// What one garbage collection removed.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MrkGcReport {
    pub revisions: u64,
    pub blobs: u64,
    pub bytes: u64,
}

fn guard<F: FnOnce() -> Result<(), i32>>(f: F) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => MRK_REV_OK,
        Ok(Err(status)) => status,
        Err(_) => MRK_REV_INTERNAL,
    }
}

/// # Safety
/// `ptr` must point to `len` readable bytes, or `len` must be 0.
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> Result<&'a [u8], i32> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(MRK_REV_INVALID_ARGUMENT);
    }
    // SAFETY: caller contract.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// # Safety
/// As [`bytes`].
unsafe fn text<'a>(ptr: *const u8, len: usize) -> Result<&'a str, i32> {
    // SAFETY: caller contract.
    let b = unsafe { bytes(ptr, len) }?;
    std::str::from_utf8(b).map_err(|_| MRK_REV_INVALID_ARGUMENT)
}

fn local(e: LocalError) -> i32 {
    match e {
        LocalError::UnknownDocument => MRK_REV_UNKNOWN_DOCUMENT,
        LocalError::AlreadyExists => MRK_REV_ALREADY_EXISTS,
        LocalError::Deleted => MRK_REV_DELETED,
        LocalError::NotDeleted => MRK_REV_NOT_DELETED,
        LocalError::BadSource => MRK_REV_NOT_RECOVERABLE,
        LocalError::UnknownConflict => MRK_REV_UNKNOWN_CONFLICT,
    }
}

fn sync_status(e: SyncError) -> i32 {
    match e {
        SyncError::Remote(_) | SyncError::TooManyRaces { .. } => MRK_REV_REMOTE_UNAVAILABLE,
        SyncError::RollbackOrDivergence { .. } => MRK_REV_DIVERGED,
        SyncError::Corrupt { .. } => MRK_REV_CORRUPT,
    }
}

fn conflict_kind(c: &Conflict) -> u32 {
    match c {
        Conflict::Content { .. } => MRK_CONFLICT_CONTENT,
        Conflict::Rename { .. } => MRK_CONFLICT_RENAME,
        Conflict::EditDelete { .. } => MRK_CONFLICT_EDIT_DELETE,
    }
}

fn out_bytes(out: *mut *mut MrkBytes, bytes: Vec<u8>) {
    // SAFETY: callers checked `out` is not null.
    unsafe { *out = Box::into_raw(Box::new(MrkBytes { bytes })) };
}

#[unsafe(no_mangle)]
pub extern "C" fn mrk_rev_abi_version() -> u32 {
    MRK_REV_ABI_VERSION
}

/// Fixed, NUL-terminated English message for a status. Never null.
#[unsafe(no_mangle)]
pub extern "C" fn mrk_rev_status_message(status: i32) -> *const c_char {
    let s: &'static [u8] = match status {
        MRK_REV_OK => b"OK.\0",
        MRK_REV_INVALID_ARGUMENT => b"The request was not valid. Nothing changed.\0",
        MRK_REV_UNKNOWN_DOCUMENT => b"The document is not in this revision store.\0",
        MRK_REV_UNKNOWN_CONFLICT => b"The conflict is no longer open. Compare again.\0",
        MRK_REV_DELETED => b"The document is deleted. Restore it first.\0",
        MRK_REV_NOT_RECOVERABLE => {
            b"That version is not stored on this device. Recover it from the sync service first.\0"
        }
        MRK_REV_ALREADY_EXISTS => b"The document already exists.\0",
        MRK_REV_REMOTE_UNAVAILABLE => {
            b"The sync service is not available. Local changes are kept.\0"
        }
        MRK_REV_DIVERGED => {
            b"The sync service history does not match this device. Nothing changed.\0"
        }
        MRK_REV_CORRUPT => {
            b"The sync service returned data that failed verification. Nothing changed.\0"
        }
        MRK_REV_INTERNAL => b"Internal error. Nothing changed.\0",
        MRK_REV_NOT_DELETED => b"The document is not deleted.\0",
        _ => b"Unknown status.\0",
    };
    s.as_ptr().cast()
}

/// A new, empty replica for device `device`. Null on an invalid argument.
///
/// # Safety
/// `device` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_new(device: *const u8, len: usize) -> *mut MrkReplica {
    catch_unwind(|| {
        // SAFETY: caller contract.
        match unsafe { text(device, len) } {
            Ok(d) if !d.is_empty() => Box::into_raw(Box::new(MrkReplica {
                inner: Replica::new(d),
            })),
            _ => std::ptr::null_mut(),
        }
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `replica` must be null or from `mrk_replica_new`, not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_free(replica: *mut MrkReplica) {
    if !replica.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(replica) })));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn mrk_memory_remote_new() -> *mut MrkMemoryRemote {
    catch_unwind(|| {
        Box::into_raw(Box::new(MrkMemoryRemote {
            inner: MemoryRemote::new(),
        }))
    })
    .unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `remote` must be null or from `mrk_memory_remote_new`, not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_memory_remote_free(remote: *mut MrkMemoryRemote) {
    if !remote.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(remote) })));
    }
}

/// # Safety
/// `replica` must be a live replica; buffers as documented in the header.
unsafe fn with_replica<F>(replica: *mut MrkReplica, f: F) -> i32
where
    F: FnOnce(&mut Replica) -> Result<(), i32>,
{
    guard(|| {
        // SAFETY: caller contract.
        let r = unsafe { replica.as_mut() }.ok_or(MRK_REV_INVALID_ARGUMENT)?;
        f(&mut r.inner)
    })
}

/// Add a document under its stable manifest ID.
///
/// # Safety
/// `replica` must be live; each pointer must point to its length in bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_create(
    replica: *mut MrkReplica,
    document: *const u8,
    document_len: usize,
    path: *const u8,
    path_len: usize,
    content: *const u8,
    content_len: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let doc = text(document, document_len)?;
            let path = text(path, path_len)?;
            let content = bytes(content, content_len)?;
            if doc.is_empty() || path.is_empty() {
                return Err(MRK_REV_INVALID_ARGUMENT);
            }
            r.create(doc, path, content).map(drop).map_err(local)
        })
    }
}

/// Replace a live document's content.
///
/// # Safety
/// As `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_edit(
    replica: *mut MrkReplica,
    document: *const u8,
    document_len: usize,
    content: *const u8,
    content_len: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let doc = text(document, document_len)?;
            let content = bytes(content, content_len)?;
            r.edit(doc, content).map(drop).map_err(local)
        })
    }
}

/// Delete a document (a tombstone revision).
///
/// # Safety
/// As `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_delete(
    replica: *mut MrkReplica,
    document: *const u8,
    document_len: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let doc = text(document, document_len)?;
            r.delete(doc).map(drop).map_err(local)
        })
    }
}

/// Rename a live document.
///
/// # Safety
/// As `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_rename(
    replica: *mut MrkReplica,
    document: *const u8,
    document_len: usize,
    path: *const u8,
    path_len: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let doc = text(document, document_len)?;
            let path = text(path, path_len)?;
            if path.is_empty() {
                return Err(MRK_REV_INVALID_ARGUMENT);
            }
            r.rename(doc, path).map(drop).map_err(local)
        })
    }
}

/// Sync every document with the in-memory remote.
///
/// # Safety
/// `replica` and `remote` must be live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_sync(
    replica: *mut MrkReplica,
    remote: *mut MrkMemoryRemote,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let remote = remote.as_mut().ok_or(MRK_REV_INVALID_ARGUMENT)?;
            r.sync(&mut remote.inner).map(drop).map_err(sync_status)
        })
    }
}

/// Read-only access to a replica and a document ID.
///
/// # Safety
/// As `mrk_replica_create`.
unsafe fn read<T, F>(
    replica: *const MrkReplica,
    document: *const u8,
    document_len: usize,
    fallback: T,
    f: F,
) -> T
where
    F: FnOnce(&Replica, &str) -> T,
{
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: caller contract.
        let r = unsafe { replica.as_ref() }?;
        // SAFETY: caller contract.
        let doc = unsafe { text(document, document_len) }.ok()?;
        Some(f(&r.inner, doc))
    }))
    .ok()
    .flatten()
    .unwrap_or(fallback)
}

/// Open conflicts at the document's tip. 0 for an unknown document.
///
/// # Safety
/// As `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_conflict_count(
    replica: *const MrkReplica,
    document: *const u8,
    document_len: usize,
) -> usize {
    // SAFETY: caller contract.
    unsafe {
        read(replica, document, document_len, 0, |r, d| {
            r.conflicts(d).len()
        })
    }
}

/// Local revisions of the document the remote has not acknowledged.
/// Garbage collection never removes these.
///
/// # Safety
/// As `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_unacknowledged_count(
    replica: *const MrkReplica,
    document: *const u8,
    document_len: usize,
) -> usize {
    // SAFETY: caller contract.
    unsafe {
        read(replica, document, document_len, 0, |r, d| {
            r.unacknowledged(d).len()
        })
    }
}

/// Whether the document is deleted (its tip is a tombstone).
///
/// # Safety
/// As `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_is_deleted(
    replica: *const MrkReplica,
    document: *const u8,
    document_len: usize,
) -> bool {
    // SAFETY: caller contract.
    unsafe {
        read(replica, document, document_len, false, |r, d| {
            r.state(d).is_some_and(|s| s.is_tombstone())
        })
    }
}

/// Current content of a live document. `*out` is null on an error.
///
/// # Safety
/// As `mrk_replica_create`; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_content(
    replica: *const MrkReplica,
    document: *const u8,
    document_len: usize,
    out: *mut *mut MrkBytes,
) -> i32 {
    if out.is_null() {
        return MRK_REV_INVALID_ARGUMENT;
    }
    // SAFETY: checked above.
    unsafe { *out = std::ptr::null_mut() };
    guard(|| {
        // SAFETY: caller contract.
        let r = unsafe { replica.as_ref() }.ok_or(MRK_REV_INVALID_ARGUMENT)?;
        // SAFETY: caller contract.
        let doc = unsafe { text(document, document_len) }?;
        let state = r.inner.state(doc).ok_or(MRK_REV_UNKNOWN_DOCUMENT)?;
        if state.is_tombstone() {
            return Err(MRK_REV_DELETED);
        }
        let content = r.inner.content(doc).ok_or(MRK_REV_NOT_RECOVERABLE)?;
        out_bytes(out, content.to_vec());
        Ok(())
    })
}

/// Content of one stored revision (for example a conflict's other side).
/// `MRK_REV_NOT_RECOVERABLE` when it is not stored locally.
///
/// # Safety
/// As `mrk_replica_create`; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_revision_content(
    replica: *const MrkReplica,
    revision: *const u8,
    revision_len: usize,
    out: *mut *mut MrkBytes,
) -> i32 {
    if out.is_null() {
        return MRK_REV_INVALID_ARGUMENT;
    }
    // SAFETY: checked above.
    unsafe { *out = std::ptr::null_mut() };
    guard(|| {
        // SAFETY: caller contract.
        let r = unsafe { replica.as_ref() }.ok_or(MRK_REV_INVALID_ARGUMENT)?;
        // SAFETY: caller contract.
        let id = RevisionId(unsafe { text(revision, revision_len) }?.to_owned());
        let content = r.inner.content_of(&id).ok_or(MRK_REV_NOT_RECOVERABLE)?;
        out_bytes(out, content.to_vec());
        Ok(())
    })
}

/// # Safety
/// `b` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_bytes_data(b: *const MrkBytes) -> *const u8 {
    // SAFETY: caller contract.
    unsafe { b.as_ref() }.map_or(std::ptr::null(), |b| b.bytes.as_ptr())
}

/// # Safety
/// `b` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_bytes_len(b: *const MrkBytes) -> usize {
    // SAFETY: caller contract.
    unsafe { b.as_ref() }.map_or(0, |b| b.bytes.len())
}

/// # Safety
/// `b` must be null or a result not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_bytes_free(b: *mut MrkBytes) {
    if !b.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(b) })));
    }
}

fn conflict_at(r: &Replica, doc: &str, index: usize) -> Result<Conflict, i32> {
    if r.state(doc).is_none() {
        return Err(MRK_REV_UNKNOWN_DOCUMENT);
    }
    r.conflicts(doc)
        .get(index)
        .cloned()
        .ok_or(MRK_REV_UNKNOWN_CONFLICT)
}

/// Compare-view data for open conflict `index` (0-based, in the stable
/// order of `mrk_replica_conflict_count`). `*out` is null on an error.
///
/// # Safety
/// As `mrk_replica_create`; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_compare(
    replica: *const MrkReplica,
    document: *const u8,
    document_len: usize,
    index: usize,
    out: *mut *mut MrkComparison,
) -> i32 {
    if out.is_null() {
        return MRK_REV_INVALID_ARGUMENT;
    }
    // SAFETY: checked above.
    unsafe { *out = std::ptr::null_mut() };
    guard(|| {
        // SAFETY: caller contract.
        let r = unsafe { replica.as_ref() }.ok_or(MRK_REV_INVALID_ARGUMENT)?;
        // SAFETY: caller contract.
        let doc = unsafe { text(document, document_len) }?;
        let c = conflict_at(&r.inner, doc, index)?;
        let inner = r.inner.compare(doc, &c).map_err(local)?;
        let other_revision = inner.other_revision.as_str().to_owned();
        // SAFETY: checked above.
        unsafe {
            *out = Box::into_raw(Box::new(MrkComparison {
                inner,
                other_revision,
            }))
        };
        Ok(())
    })
}

/// `MRK_CONFLICT_*`, or 0 for null.
///
/// # Safety
/// `c` must be null or a live comparison.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_comparison_kind(c: *const MrkComparison) -> u32 {
    // SAFETY: caller contract.
    unsafe { c.as_ref() }.map_or(0, |c| conflict_kind(&c.inner.conflict))
}

/// One part (`MRK_PART_*`) of a comparison. Returns false and sets an empty
/// buffer when the part is absent (a deleted side, no base, or a version
/// not stored locally). The buffer lives as long as the comparison.
///
/// # Safety
/// `c` must be null or a live comparison; `data` and `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_comparison_part(
    c: *const MrkComparison,
    part: u32,
    data: *mut *const u8,
    len: *mut usize,
) -> bool {
    if data.is_null() || len.is_null() {
        return false;
    }
    // SAFETY: checked above.
    unsafe {
        *data = std::ptr::null();
        *len = 0;
    }
    // SAFETY: caller contract.
    let Some(c) = (unsafe { c.as_ref() }) else {
        return false;
    };
    let slice: Option<&[u8]> = match part {
        MRK_PART_CURRENT => c.inner.current.as_deref(),
        MRK_PART_OTHER => c.inner.other.as_deref(),
        MRK_PART_BASE => c.inner.base.as_deref(),
        MRK_PART_CURRENT_PATH => Some(c.inner.current_path.as_bytes()),
        MRK_PART_OTHER_PATH => Some(c.inner.other_path.as_bytes()),
        MRK_PART_OTHER_REVISION => Some(c.other_revision.as_bytes()),
        MRK_PART_CURRENT_REVISION => Some(c.inner.current_revision.as_str().as_bytes()),
        _ => None,
    };
    match slice {
        Some(s) => {
            // SAFETY: checked above.
            unsafe {
                *data = s.as_ptr();
                *len = s.len();
            }
            true
        }
        None => false,
    }
}

/// # Safety
/// `c` must be null or a comparison not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_comparison_free(c: *mut MrkComparison) {
    if !c.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(c) })));
    }
}

/// Close open conflict `index` with `choice` (`MRK_RESOLVE_*`).
/// `expected_other` is the comparison's `MRK_PART_OTHER_REVISION`: if the
/// conflict at `index` no longer names it, nothing changes and the result
/// is `MRK_REV_UNKNOWN_CONFLICT`. `merged` is used only with
/// `MRK_RESOLVE_MERGED`. The result is a new revision; both originals stay
/// recoverable.
///
/// # Safety
/// As `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_resolve(
    replica: *mut MrkReplica,
    document: *const u8,
    document_len: usize,
    index: usize,
    expected_other: *const u8,
    expected_other_len: usize,
    choice: u32,
    merged: *const u8,
    merged_len: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let doc = text(document, document_len)?;
            let expected = text(expected_other, expected_other_len)?;
            let c = conflict_at(r, doc, index)?;
            if c.preserved().as_str() != expected {
                return Err(MRK_REV_UNKNOWN_CONFLICT);
            }
            let resolution = match choice {
                MRK_RESOLVE_KEEP_CURRENT => Resolution::KeepCurrent,
                MRK_RESOLVE_TAKE_OTHER => Resolution::TakeOther,
                MRK_RESOLVE_MERGED => Resolution::Merged(bytes(merged, merged_len)?.to_vec()),
                _ => return Err(MRK_REV_INVALID_ARGUMENT),
            };
            r.resolve_with(doc, &c, resolution).map(drop).map_err(local)
        })
    }
}

/// Remove acknowledged revisions and unreferenced blobs, keeping
/// `keep_history` acknowledged ancestors per document. Never removes an
/// unacknowledged revision or one an open conflict names.
///
/// # Safety
/// `replica` must be live; `out` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_collect_garbage(
    replica: *mut MrkReplica,
    keep_history: u32,
    out: *mut MrkGcReport,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let rep = r.collect_garbage(&GcPolicy {
                keep_history: keep_history as usize,
            });
            if let Some(out) = out.as_mut() {
                *out = MrkGcReport {
                    revisions: rep.revisions as u64,
                    blobs: rep.blobs as u64,
                    bytes: rep.bytes as u64,
                };
            }
            Ok(())
        })
    }
}

/// Fetch a collected revision back from the in-memory remote.
///
/// # Safety
/// `replica` and `remote` must be live; `revision` as `mrk_replica_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_replica_recover(
    replica: *mut MrkReplica,
    remote: *mut MrkMemoryRemote,
    revision: *const u8,
    revision_len: usize,
) -> i32 {
    // SAFETY: caller contract.
    unsafe {
        with_replica(replica, |r| {
            let remote = remote.as_mut().ok_or(MRK_REV_INVALID_ARGUMENT)?;
            let id = RevisionId(text(revision, revision_len)?.to_owned());
            r.recover(&mut remote.inner, &id).map_err(sync_status)
        })
    }
}
