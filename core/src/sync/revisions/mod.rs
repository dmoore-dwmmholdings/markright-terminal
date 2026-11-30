//! Conflict-safe revision protocol (MRK-30, Disegno MRK-R18).
//!
//! A local, transport-free model of the protocol that ADR 0004 and the
//! MRK-31 rules (`service/firebase/firestore.rules`) describe:
//!
//! - A [`Revision`] is immutable. Its [`RevisionId`] is a digest of its
//!   canonical encoding, so a retried upload is the same record and a
//!   reused ID with other data is detectable.
//! - Each revision belongs to one document, keyed by the stable ID from
//!   the collection manifest (`storage::identity`, MRK-19). Paths are part
//!   of the revision state, never the key.
//! - `parent` is the head the revision was written on. It is the field the
//!   rules check. `merged` lists further parents of a merge revision, so
//!   the history is a DAG and nothing a device wrote becomes unreachable.
//! - The remote head moves only by compare-and-swap ([`Remote::compare_and_swap`])
//!   from the expected head to a revision whose `parent` is that head and
//!   whose blob is verified. There is no last-writer-wins write.
//! - A device that loses the race merges ([`merge`]): non-overlapping text
//!   edits are combined; overlapping edits keep the head's content and
//!   record a [`Conflict`] that points to the other version, which stays
//!   whole and reachable. Renames and deletes are three-way merged on
//!   their own; rename/rename and edit/delete races are explicit conflicts.
//! - Deletes are tombstone revisions. A stale edit cannot resurrect a
//!   deleted document; [`Replica::restore`] makes an explicit new revision.
//!
//! - Open conflicts are compared and resolved with [`Replica::compare`]
//!   and [`Replica::resolve_with`]. A resolution is a new revision; both
//!   originals stay in the graph (MRK-R18 AC3).
//! - [`Replica::collect_garbage`] removes only acknowledged revisions the
//!   remote holds, never an unacknowledged one or one an open conflict
//!   names; [`Replica::recover`] fetches a collected one back.
//! - [`ffi`] exposes a replica to native hosts (`markright_revisions.h`).
//!
//! Not in this module: the host compare/resolve views, encryption
//! (`src/sync-crypto.mjs`), and any Firebase wiring.

pub mod ffi;
mod gc;
mod merge;
mod remote;
mod replica;
mod resolve;

pub use gc::{GcPolicy, GcReport};
pub use merge::{TextMerge, merge_text};
pub use remote::{CasOutcome, MemoryRemote, Remote, RemoteError, RemoteFault, RemoteOp};
pub use replica::{DocOutcome, LocalError, Replica, SyncError, SyncReport};
pub use resolve::{Comparison, Resolution};

use std::fmt;

use crate::storage::content_hash;

/// Digest of 128 bits from two domain-separated 64-bit hashes.
///
/// This is an identity check for honest peers, not a defence against a
/// hostile server. The transport binds revisions with the SHA-256 envelope
/// digest and AES-GCM associated data (MRK-31).
fn digest128(domain: &str, data: &[u8]) -> String {
    let mut a = Vec::with_capacity(domain.len() + data.len() + 4);
    a.extend_from_slice(domain.as_bytes());
    a.extend_from_slice(b"\0a\0");
    a.extend_from_slice(data);
    let ha = content_hash(&a);
    let n = domain.len() + 1;
    a[n] = b'b';
    let hb = content_hash(&a);
    format!("{ha:016x}{hb:016x}")
}

/// ID of an immutable revision: 32 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RevisionId(String);

impl RevisionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RevisionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Content address of a blob: 32 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobRef(String);

impl BlobRef {
    /// The address of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        BlobRef(digest128("mrk-blob-1", bytes))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BlobRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The state of one document at one revision.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DocState {
    Live {
        path: String,
        blob: BlobRef,
    },
    /// The document is deleted. The path is the last one it had.
    Tombstone {
        path: String,
    },
}

impl DocState {
    pub fn path(&self) -> &str {
        match self {
            DocState::Live { path, .. } | DocState::Tombstone { path } => path,
        }
    }

    pub fn blob(&self) -> Option<&BlobRef> {
        match self {
            DocState::Live { blob, .. } => Some(blob),
            DocState::Tombstone { .. } => None,
        }
    }

    pub fn is_tombstone(&self) -> bool {
        matches!(self, DocState::Tombstone { .. })
    }
}

/// An open conflict. It names the revision that holds the version that is
/// not in the head, so the other version stays recoverable as a whole.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Conflict {
    /// Both sides changed the content in overlapping places. The head keeps
    /// the content of `kept`; `preserved` holds the other content.
    /// `base` is the common ancestor, for a three-way compare.
    Content {
        base: Option<RevisionId>,
        kept: RevisionId,
        preserved: RevisionId,
    },
    /// Both sides renamed to different paths. The head keeps `kept_path`.
    Rename {
        kept_path: String,
        other_path: String,
        preserved: RevisionId,
    },
    /// One side deleted the document while the other edited its content.
    /// The head is a tombstone; `edited` holds the edit for a restore.
    EditDelete {
        deleted_by: RevisionId,
        edited: RevisionId,
    },
}

impl Conflict {
    /// The revision that holds the version not in the head.
    pub fn preserved(&self) -> &RevisionId {
        match self {
            Conflict::Content { preserved, .. } | Conflict::Rename { preserved, .. } => preserved,
            Conflict::EditDelete { edited, .. } => edited,
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Conflict::Content {
                base,
                kept,
                preserved,
            } => {
                field(out, b"content");
                opt_field(out, base.as_ref().map(|r| r.as_str()));
                field(out, kept.as_str().as_bytes());
                field(out, preserved.as_str().as_bytes());
            }
            Conflict::Rename {
                kept_path,
                other_path,
                preserved,
            } => {
                field(out, b"rename");
                field(out, kept_path.as_bytes());
                field(out, other_path.as_bytes());
                field(out, preserved.as_str().as_bytes());
            }
            Conflict::EditDelete { deleted_by, edited } => {
                field(out, b"edit-delete");
                field(out, deleted_by.as_str().as_bytes());
                field(out, edited.as_str().as_bytes());
            }
        }
    }
}

/// One immutable revision of one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub id: RevisionId,
    /// Stable document ID from the collection manifest.
    pub document: String,
    /// The head this revision was written on (`None` for the first one).
    pub parent: Option<RevisionId>,
    /// Further parents of a merge revision, sorted.
    pub merged: Vec<RevisionId>,
    /// Device that wrote it, and that device's counter.
    pub device: String,
    pub seq: u64,
    pub state: DocState,
    /// Open conflicts at this revision, sorted.
    pub conflicts: Vec<Conflict>,
}

const REVISION_FORMAT: &[u8] = b"mrk-revision-1";

fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn opt_field(out: &mut Vec<u8>, value: Option<&str>) {
    match value {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            field(out, v.as_bytes());
        }
    }
}

impl Revision {
    /// A new revision. `merged` and `conflicts` are sorted and deduplicated
    /// so equal content always gives the same ID.
    pub fn new(
        document: &str,
        parent: Option<RevisionId>,
        mut merged: Vec<RevisionId>,
        device: &str,
        seq: u64,
        state: DocState,
        mut conflicts: Vec<Conflict>,
    ) -> Self {
        merged.sort();
        merged.dedup();
        conflicts.sort();
        conflicts.dedup();
        let mut rev = Revision {
            id: RevisionId(String::new()),
            document: document.to_owned(),
            parent,
            merged,
            device: device.to_owned(),
            seq,
            state,
            conflicts,
        };
        rev.id = rev.computed_id();
        rev
    }

    /// Canonical, length-prefixed encoding of everything but the ID.
    pub fn canonical(&self) -> Vec<u8> {
        let mut out = Vec::new();
        field(&mut out, REVISION_FORMAT);
        field(&mut out, self.document.as_bytes());
        opt_field(&mut out, self.parent.as_ref().map(|r| r.as_str()));
        out.extend_from_slice(&(self.merged.len() as u64).to_le_bytes());
        for m in &self.merged {
            field(&mut out, m.as_str().as_bytes());
        }
        field(&mut out, self.device.as_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        match &self.state {
            DocState::Live { path, blob } => {
                field(&mut out, b"live");
                field(&mut out, path.as_bytes());
                field(&mut out, blob.as_str().as_bytes());
            }
            DocState::Tombstone { path } => {
                field(&mut out, b"tombstone");
                field(&mut out, path.as_bytes());
            }
        }
        out.extend_from_slice(&(self.conflicts.len() as u64).to_le_bytes());
        for c in &self.conflicts {
            c.encode(&mut out);
        }
        out
    }

    fn computed_id(&self) -> RevisionId {
        RevisionId(digest128("mrk-revision-id-1", &self.canonical()))
    }

    /// Whether the ID matches the content (a tampered or corrupt record
    /// fails this).
    pub fn verify_id(&self) -> bool {
        self.id == self.computed_id()
    }

    /// `parent` first, then `merged`.
    pub fn parents(&self) -> impl Iterator<Item = &RevisionId> {
        self.parent.iter().chain(self.merged.iter())
    }
}
