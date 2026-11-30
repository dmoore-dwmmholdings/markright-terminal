//! The remote a replica syncs with, and an in-memory fake of it.
//!
//! [`MemoryRemote`] enforces the same invariants as the MRK-31 Firestore
//! and Storage rules: immutable revisions (identical retry only), parents
//! in the same document, blobs that are verified before a head may name
//! them, and heads that move only by compare-and-swap from the expected
//! head to a revision whose `parent` is that head. It can inject faults:
//! failed requests, lost acknowledgements (the write happened, the reply
//! did not arrive) and interrupted blob uploads.

use std::collections::{BTreeMap, HashMap, VecDeque};

use super::{BlobRef, Revision, RevisionId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    /// The request failed or its reply was lost. Retry later.
    Unavailable,
    /// The remote refused the request. Retrying the same request fails.
    Rejected(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CasOutcome {
    /// The head moved from the expected revision to the new one.
    Advanced,
    /// The head already is the new revision (a retried request).
    AlreadyAtHead,
    /// The head is not the expected revision.
    Conflict { current: Option<RevisionId> },
}

/// The service a replica talks to. All requests are per document and
/// none needs a client clock.
pub trait Remote {
    /// IDs of every document that has a head.
    fn documents(&mut self) -> Result<Vec<String>, RemoteError>;
    fn head(&mut self, document: &str) -> Result<Option<RevisionId>, RemoteError>;
    fn get_revision(&mut self, id: &RevisionId) -> Result<Option<Revision>, RemoteError>;
    /// Bytes of a verified blob.
    fn get_blob(&mut self, blob: &BlobRef) -> Result<Option<Vec<u8>>, RemoteError>;
    /// Whether a blob is uploaded and verified.
    fn has_blob(&mut self, blob: &BlobRef) -> Result<bool, RemoteError>;
    /// Upload a blob. It is verified (digest and length) before it counts.
    fn put_blob(&mut self, blob: &BlobRef, bytes: &[u8]) -> Result<(), RemoteError>;
    /// Store an immutable revision. An identical retry succeeds.
    fn put_revision(&mut self, revision: &Revision) -> Result<(), RemoteError>;
    /// Move the head of `document` from `expected` to `new`.
    fn compare_and_swap(
        &mut self,
        document: &str,
        expected: Option<&RevisionId>,
        new: &RevisionId,
    ) -> Result<CasOutcome, RemoteError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteOp {
    Read,
    PutBlob,
    PutRevision,
    CompareAndSwap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteFault {
    /// The request fails before it has any effect.
    Fail,
    /// The request takes effect but the reply is lost.
    LostAck,
    /// A blob upload stops halfway: staged, never verified.
    Interrupt,
}

/// In-memory remote with fault injection. Deterministic for a given seed.
#[derive(Debug, Default)]
pub struct MemoryRemote {
    heads: BTreeMap<String, RevisionId>,
    revisions: HashMap<RevisionId, Revision>,
    blobs: HashMap<BlobRef, Vec<u8>>,
    /// Partial uploads. Never readable and never verified.
    staged: HashMap<BlobRef, Vec<u8>>,
    queued: HashMap<RemoteOp, VecDeque<RemoteFault>>,
    random: Option<(u64, u32)>,
    /// Head updates that took effect.
    pub head_moves: u64,
    /// Compare-and-swap requests that found another head.
    pub cas_conflicts: u64,
    /// Identical retries of a stored revision.
    pub duplicate_revisions: u64,
    /// Faults injected so far.
    pub faults: u64,
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

impl MemoryRemote {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inject `fault` into the next request of kind `op`.
    pub fn inject(&mut self, op: RemoteOp, fault: RemoteFault) {
        self.queued.entry(op).or_default().push_back(fault);
    }

    /// Inject faults at random: each request fails with probability
    /// `percent` / 100. `None` stops random faults.
    pub fn random_faults(&mut self, seed_and_percent: Option<(u64, u32)>) {
        self.random = seed_and_percent;
    }

    fn fault(&mut self, op: RemoteOp) -> Option<RemoteFault> {
        let f = self
            .queued
            .get_mut(&op)
            .and_then(|q| q.pop_front())
            .or_else(|| {
                let (state, percent) = self.random.as_mut()?;
                let r = splitmix(state);
                if (r % 100) as u32 >= *percent {
                    return None;
                }
                Some(match (op, (r >> 32) % 3) {
                    (RemoteOp::Read, _) => RemoteFault::Fail,
                    (_, 0) => RemoteFault::Fail,
                    (RemoteOp::PutBlob, 1) => RemoteFault::Interrupt,
                    _ => RemoteFault::LostAck,
                })
            });
        if f.is_some() {
            self.faults += 1;
        }
        f
    }

    fn read_fault(&mut self) -> Result<(), RemoteError> {
        match self.fault(RemoteOp::Read) {
            None => Ok(()),
            Some(_) => Err(RemoteError::Unavailable),
        }
    }

    /// Current head, without faults (test inspection).
    pub fn peek_head(&self, document: &str) -> Option<&RevisionId> {
        self.heads.get(document)
    }

    /// A stored revision, without faults (test inspection).
    pub fn peek_revision(&self, id: &RevisionId) -> Option<&Revision> {
        self.revisions.get(id)
    }

    /// A verified blob, without faults (test inspection).
    pub fn peek_blob(&self, blob: &BlobRef) -> Option<&[u8]> {
        self.blobs.get(blob).map(Vec::as_slice)
    }

    /// Whether a blob upload was started but never verified.
    pub fn is_staged_only(&self, blob: &BlobRef) -> bool {
        self.staged.contains_key(blob) && !self.blobs.contains_key(blob)
    }

    /// Every revision reachable from the head of `document` through
    /// `parent` and `merged` links.
    pub fn reachable(&self, document: &str) -> Vec<RevisionId> {
        let mut seen = std::collections::BTreeSet::new();
        let mut stack: Vec<RevisionId> = self.heads.get(document).cloned().into_iter().collect();
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(r) = self.revisions.get(&id) {
                stack.extend(r.parents().cloned());
            }
        }
        seen.into_iter().collect()
    }

    /// Hostile or broken server: set a head with no checks (rollback test).
    pub fn force_head(&mut self, document: &str, head: Option<RevisionId>) {
        match head {
            Some(h) => self.heads.insert(document.to_owned(), h),
            None => self.heads.remove(document),
        };
    }

    /// Hostile or broken server: replace a stored revision (tamper test).
    pub fn force_revision(&mut self, revision: Revision) {
        self.revisions.insert(revision.id.clone(), revision);
    }
}

impl Remote for MemoryRemote {
    fn documents(&mut self) -> Result<Vec<String>, RemoteError> {
        self.read_fault()?;
        Ok(self.heads.keys().cloned().collect())
    }

    fn head(&mut self, document: &str) -> Result<Option<RevisionId>, RemoteError> {
        self.read_fault()?;
        Ok(self.heads.get(document).cloned())
    }

    fn get_revision(&mut self, id: &RevisionId) -> Result<Option<Revision>, RemoteError> {
        self.read_fault()?;
        Ok(self.revisions.get(id).cloned())
    }

    fn get_blob(&mut self, blob: &BlobRef) -> Result<Option<Vec<u8>>, RemoteError> {
        self.read_fault()?;
        Ok(self.blobs.get(blob).cloned())
    }

    fn has_blob(&mut self, blob: &BlobRef) -> Result<bool, RemoteError> {
        self.read_fault()?;
        Ok(self.blobs.contains_key(blob))
    }

    fn put_blob(&mut self, blob: &BlobRef, bytes: &[u8]) -> Result<(), RemoteError> {
        let fault = self.fault(RemoteOp::PutBlob);
        match fault {
            Some(RemoteFault::Fail) => return Err(RemoteError::Unavailable),
            Some(RemoteFault::Interrupt) => {
                self.staged
                    .insert(blob.clone(), bytes[..bytes.len() / 2].to_vec());
                return Err(RemoteError::Unavailable);
            }
            _ => {}
        }
        // Finalizer stand-in: verify the digest of the complete bytes.
        if BlobRef::of(bytes) != *blob {
            return Err(RemoteError::Rejected("blob digest mismatch"));
        }
        self.staged.remove(blob);
        self.blobs
            .entry(blob.clone())
            .or_insert_with(|| bytes.to_vec());
        match fault {
            Some(RemoteFault::LostAck) => Err(RemoteError::Unavailable),
            _ => Ok(()),
        }
    }

    fn put_revision(&mut self, revision: &Revision) -> Result<(), RemoteError> {
        let fault = self.fault(RemoteOp::PutRevision);
        if fault == Some(RemoteFault::Fail) {
            return Err(RemoteError::Unavailable);
        }
        if !revision.verify_id() {
            return Err(RemoteError::Rejected("revision id does not match content"));
        }
        if let Some(existing) = self.revisions.get(&revision.id) {
            if existing != revision {
                return Err(RemoteError::Rejected("revision is immutable"));
            }
            self.duplicate_revisions += 1;
        } else {
            for p in revision.parents() {
                match self.revisions.get(p) {
                    Some(r) if r.document == revision.document => {}
                    Some(_) => return Err(RemoteError::Rejected("parent in another document")),
                    None => return Err(RemoteError::Rejected("unknown parent")),
                }
            }
            self.revisions.insert(revision.id.clone(), revision.clone());
        }
        match fault {
            Some(RemoteFault::LostAck) => Err(RemoteError::Unavailable),
            _ => Ok(()),
        }
    }

    fn compare_and_swap(
        &mut self,
        document: &str,
        expected: Option<&RevisionId>,
        new: &RevisionId,
    ) -> Result<CasOutcome, RemoteError> {
        let fault = self.fault(RemoteOp::CompareAndSwap);
        if fault == Some(RemoteFault::Fail) {
            return Err(RemoteError::Unavailable);
        }
        let current = self.heads.get(document);
        let outcome = if current == Some(new) {
            CasOutcome::AlreadyAtHead
        } else if current != expected {
            self.cas_conflicts += 1;
            CasOutcome::Conflict {
                current: current.cloned(),
            }
        } else {
            let Some(rev) = self.revisions.get(new) else {
                return Err(RemoteError::Rejected("unknown revision"));
            };
            if rev.document != document {
                return Err(RemoteError::Rejected("revision of another document"));
            }
            if rev.parent.as_ref() != expected {
                return Err(RemoteError::Rejected("parent is not the expected head"));
            }
            if let Some(blob) = rev.state.blob()
                && !self.blobs.contains_key(blob)
            {
                return Err(RemoteError::Rejected("blob not verified"));
            }
            self.heads.insert(document.to_owned(), new.clone());
            self.head_moves += 1;
            CasOutcome::Advanced
        };
        match fault {
            Some(RemoteFault::LostAck) => Err(RemoteError::Unavailable),
            _ => Ok(outcome),
        }
    }
}
