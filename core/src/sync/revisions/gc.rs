//! Safe garbage collection of the local revision store (MRK-R18 AC3).
//!
//! A revision may be collected only when all of these are true:
//!
//! - It is acknowledged: it is the last remote head this device saw
//!   acknowledged for its document, or an ancestor of that head, and the
//!   remote is known to hold it. So the remote keeps a copy, and
//!   [`Replica::recover`] can fetch it back.
//! - It is not the acknowledged head or the local tip.
//! - It is not in the most recent `keep_history` first-parent ancestors of
//!   the acknowledged head.
//! - No open conflict of a kept revision names it (the conflict's kept,
//!   preserved, base, deleting or edited revision).
//!
//! Everything else is kept, in particular every unacknowledged revision:
//! local edits not yet published, revisions uploaded without a completed
//! compare-and-swap, merges, and remote revisions fetched by a sync that
//! did not finish. Blobs are dropped only when no kept revision names them.

use std::collections::{HashSet, VecDeque};

use super::remote::Remote;
use super::replica::{Replica, SyncError};
use super::{BlobRef, Conflict, RevisionId};

/// What to keep beyond the revisions that are never collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcPolicy {
    /// Acknowledged first-parent ancestors of each acknowledged head to
    /// keep, for quick local history.
    pub keep_history: usize,
}

impl Default for GcPolicy {
    fn default() -> Self {
        GcPolicy { keep_history: 8 }
    }
}

/// What one collection removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcReport {
    pub revisions: usize,
    pub blobs: usize,
    pub bytes: usize,
}

fn conflict_refs(c: &Conflict) -> Vec<&RevisionId> {
    match c {
        Conflict::Content {
            base,
            kept,
            preserved,
        } => base.iter().chain([kept, preserved]).collect(),
        Conflict::Rename { preserved, .. } => vec![preserved],
        Conflict::EditDelete { deleted_by, edited } => vec![deleted_by, edited],
    }
}

impl Replica {
    /// Acknowledged revisions: each document's acknowledged head and its
    /// ancestors in the local store that the remote is known to hold.
    fn acknowledged_set(&self) -> HashSet<RevisionId> {
        let mut out = HashSet::new();
        let mut queue: VecDeque<RevisionId> =
            self.docs.values().filter_map(|d| d.base.clone()).collect();
        while let Some(id) = queue.pop_front() {
            if !self.published.contains(&id) || !out.insert(id.clone()) {
                continue;
            }
            if let Some(r) = self.revisions.get(&id) {
                queue.extend(r.parents().cloned());
            } else if let Some(parents) = self.pruned.get(&id) {
                // Collected earlier: its parent links are kept, so older
                // revisions above it stay reachable and collectable.
                queue.extend(parents.iter().cloned());
            }
        }
        out
    }

    /// Revisions garbage collection must keep under `policy`.
    pub fn retained(&self, policy: &GcPolicy) -> HashSet<RevisionId> {
        let acknowledged = self.acknowledged_set();
        let mut keep: HashSet<RevisionId> = self
            .revisions
            .keys()
            .filter(|id| !acknowledged.contains(*id))
            .cloned()
            .collect();
        for d in self.docs.values() {
            keep.insert(d.tip.clone());
            let mut cur = d.base.clone();
            let mut n = 0;
            while let Some(id) = cur {
                if n > policy.keep_history {
                    break;
                }
                cur = self.revisions.get(&id).and_then(|r| r.parent.clone());
                keep.insert(id);
                n += 1;
            }
        }
        let named: Vec<RevisionId> = keep
            .iter()
            .filter_map(|id| self.revisions.get(id))
            .flat_map(|r| r.conflicts.iter().flat_map(conflict_refs))
            .cloned()
            .collect();
        keep.extend(named);
        keep.retain(|id| self.revisions.contains_key(id));
        keep
    }

    /// Whether this revision is not in the local store because garbage
    /// collection removed it. [`Replica::recover`] fetches it back.
    pub fn is_pruned(&self, id: &RevisionId) -> bool {
        self.pruned.contains_key(id)
    }

    /// Remove acknowledged revisions and unreferenced blobs (see the module
    /// documentation). Never removes an unacknowledged revision.
    pub fn collect_garbage(&mut self, policy: &GcPolicy) -> GcReport {
        let keep = self.retained(policy);
        let acknowledged = self.acknowledged_set();
        let collect: Vec<RevisionId> = self
            .revisions
            .keys()
            .filter(|id| !keep.contains(*id))
            .cloned()
            .collect();
        let mut report = GcReport::default();
        for id in collect {
            // Defence in depth: `retained` keeps every unacknowledged one.
            if !acknowledged.contains(&id) {
                continue;
            }
            if let Some(r) = self.revisions.remove(&id) {
                self.pruned.insert(id, r.parents().cloned().collect());
            }
            report.revisions += 1;
        }
        let used: HashSet<BlobRef> = self
            .revisions
            .values()
            .filter_map(|r| r.state.blob().cloned())
            .collect();
        self.blobs.retain(|b, bytes| {
            let keep = used.contains(b);
            if !keep {
                report.blobs += 1;
                report.bytes += bytes.len();
            }
            keep
        });
        report
    }

    /// Fetch a collected revision and its blob back from the remote, after
    /// verifying both. A revision still in the store needs nothing.
    pub fn recover(&mut self, remote: &mut dyn Remote, id: &RevisionId) -> Result<(), SyncError> {
        if self.revisions.contains_key(id) {
            return Ok(());
        }
        let corrupt = |document: &str, reason| SyncError::Corrupt {
            document: document.to_owned(),
            reason,
        };
        if !self.pruned.contains_key(id) {
            return Err(corrupt("", "revision was never in this store"));
        }
        let rev = remote
            .get_revision(id)?
            .ok_or_else(|| corrupt("", "missing revision"))?;
        if rev.id != *id || !rev.verify_id() {
            return Err(corrupt(&rev.document, "revision does not match its id"));
        }
        if !self.docs.contains_key(&rev.document) {
            return Err(corrupt(&rev.document, "revision of an unknown document"));
        }
        if let Some(blob) = rev.state.blob()
            && !self.blobs.contains_key(blob)
        {
            let bytes = remote
                .get_blob(blob)?
                .ok_or_else(|| corrupt(&rev.document, "missing blob"))?;
            if BlobRef::of(&bytes) != *blob {
                return Err(corrupt(&rev.document, "blob does not match its address"));
            }
            self.blobs.insert(blob.clone(), bytes);
        }
        self.pruned.remove(id);
        self.revisions.insert(id.clone(), rev);
        Ok(())
    }
}
