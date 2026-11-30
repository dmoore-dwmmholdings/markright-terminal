//! One device's copy of the revision graph, its local edits and sync.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use super::merge::{TextMerge, merge_text};
use super::remote::{CasOutcome, Remote, RemoteError};
use super::{BlobRef, Conflict, DocState, Revision, RevisionId};
use crate::storage::name::document_kind;

/// Compare-and-swap races one document may lose in one sync before the
/// sync gives up on it (the next sync tries again).
const MAX_RACES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalError {
    UnknownDocument,
    AlreadyExists,
    /// The document is deleted. Restore it first.
    Deleted,
    /// The document is not deleted, so there is nothing to restore.
    NotDeleted,
    /// The revision is unknown, of another document or not live.
    BadSource,
    UnknownConflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    Remote(RemoteError),
    /// The remote head does not descend from the last head this device
    /// acknowledged: a rollback, a replayed old head or a forked history.
    /// Nothing local changes.
    RollbackOrDivergence {
        document: String,
        last_seen: Option<RevisionId>,
        remote_head: Option<RevisionId>,
    },
    /// The remote returned a record that fails verification.
    Corrupt {
        document: String,
        reason: &'static str,
    },
    /// The head kept moving. Local state is kept; sync again later.
    TooManyRaces {
        document: String,
    },
}

impl From<RemoteError> for SyncError {
    fn from(e: RemoteError) -> Self {
        SyncError::Remote(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocOutcome {
    Unchanged,
    /// Took the remote head.
    Pulled,
    /// Published local revisions.
    Pushed,
    /// Merged with the remote head and published the merge. `conflicts` is
    /// the number of new conflicts.
    Merged {
        conflicts: usize,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub documents: BTreeMap<String, DocOutcome>,
}

#[derive(Debug, Clone)]
pub(super) struct LocalDoc {
    /// Last remote head this device saw acknowledged. `tip` descends from it.
    pub(super) base: Option<RevisionId>,
    /// Current local revision.
    pub(super) tip: RevisionId,
}

/// One device. Every local change is an immutable revision. Only
/// [`Replica::collect_garbage`] removes revisions, and only acknowledged
/// ones the remote holds; no unacknowledged revision can be lost here.
#[derive(Debug, Clone)]
pub struct Replica {
    device: String,
    seq: u64,
    pub(super) revisions: HashMap<RevisionId, Revision>,
    pub(super) blobs: HashMap<BlobRef, Vec<u8>>,
    pub(super) docs: BTreeMap<String, LocalDoc>,
    /// Revisions the remote is known to hold.
    pub(super) published: HashSet<RevisionId>,
    /// Acknowledged revisions removed by garbage collection, with their
    /// parent links so later collections can still walk past them. The
    /// remote holds them; [`Replica::recover`] fetches one back.
    pub(super) pruned: HashMap<RevisionId, Vec<RevisionId>>,
}

impl Replica {
    pub fn new(device: &str) -> Self {
        Replica {
            device: device.to_owned(),
            seq: 0,
            revisions: HashMap::new(),
            blobs: HashMap::new(),
            docs: BTreeMap::new(),
            published: HashSet::new(),
            pruned: HashMap::new(),
        }
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    // ----- reading -----

    pub fn documents(&self) -> impl Iterator<Item = &str> {
        self.docs.keys().map(String::as_str)
    }

    /// Every revision this device holds. Only garbage collection removes
    /// any, and never an unacknowledged one.
    pub fn revisions(&self) -> impl Iterator<Item = &Revision> {
        self.revisions.values()
    }

    pub fn revision(&self, id: &RevisionId) -> Option<&Revision> {
        self.revisions.get(id)
    }

    pub fn blob(&self, blob: &BlobRef) -> Option<&[u8]> {
        self.blobs.get(blob).map(Vec::as_slice)
    }

    /// Current local revision of a document.
    pub fn tip(&self, document: &str) -> Option<&RevisionId> {
        self.docs.get(document).map(|d| &d.tip)
    }

    /// Last remote head acknowledged for a document.
    pub fn acknowledged(&self, document: &str) -> Option<&RevisionId> {
        self.docs.get(document).and_then(|d| d.base.as_ref())
    }

    pub fn state(&self, document: &str) -> Option<&DocState> {
        self.tip_rev(document).ok().map(|r| &r.state)
    }

    /// Content of a live document.
    pub fn content(&self, document: &str) -> Option<&[u8]> {
        self.state(document)?.blob().and_then(|b| self.blob(b))
    }

    /// Content of a live revision (for compare views).
    pub fn content_of(&self, id: &RevisionId) -> Option<&[u8]> {
        self.revision(id)?.state.blob().and_then(|b| self.blob(b))
    }

    pub fn conflicts(&self, document: &str) -> &[Conflict] {
        self.tip_rev(document)
            .map(|r| r.conflicts.as_slice())
            .unwrap_or(&[])
    }

    /// Local revisions the remote has not acknowledged, parents first.
    pub fn unacknowledged(&self, document: &str) -> Vec<RevisionId> {
        match self.docs.get(document) {
            Some(d) => self.unpublished(&d.tip),
            None => Vec::new(),
        }
    }

    pub(super) fn tip_rev(&self, document: &str) -> Result<&Revision, LocalError> {
        let d = self.docs.get(document).ok_or(LocalError::UnknownDocument)?;
        Ok(&self.revisions[&d.tip])
    }

    // ----- local changes -----

    pub(super) fn store_blob(&mut self, bytes: &[u8]) -> BlobRef {
        let blob = BlobRef::of(bytes);
        self.blobs
            .entry(blob.clone())
            .or_insert_with(|| bytes.to_vec());
        blob
    }

    fn commit(
        &mut self,
        document: &str,
        parent: Option<RevisionId>,
        merged: Vec<RevisionId>,
        state: DocState,
        conflicts: Vec<Conflict>,
    ) -> RevisionId {
        self.seq += 1;
        let rev = Revision::new(
            document,
            parent,
            merged,
            &self.device,
            self.seq,
            state,
            conflicts,
        );
        let id = rev.id.clone();
        self.revisions.insert(id.clone(), rev);
        id
    }

    /// A new revision on the local tip.
    pub(super) fn advance(
        &mut self,
        document: &str,
        state: DocState,
        conflicts: Vec<Conflict>,
    ) -> Result<RevisionId, LocalError> {
        let tip = self.tip_rev(document)?;
        if tip.state == state && tip.conflicts == conflicts {
            return Ok(tip.id.clone());
        }
        let parent = Some(tip.id.clone());
        let id = self.commit(document, parent, Vec::new(), state, conflicts);
        self.docs.get_mut(document).expect("checked").tip = id.clone();
        Ok(id)
    }

    fn live_tip(&self, document: &str) -> Result<(String, Vec<Conflict>), LocalError> {
        let tip = self.tip_rev(document)?;
        match &tip.state {
            DocState::Live { path, .. } => Ok((path.clone(), tip.conflicts.clone())),
            DocState::Tombstone { .. } => Err(LocalError::Deleted),
        }
    }

    /// Add a document under its stable manifest ID.
    pub fn create(
        &mut self,
        document: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<RevisionId, LocalError> {
        if self.docs.contains_key(document) {
            return Err(LocalError::AlreadyExists);
        }
        let blob = self.store_blob(bytes);
        let state = DocState::Live {
            path: path.to_owned(),
            blob,
        };
        let id = self.commit(document, None, Vec::new(), state, Vec::new());
        self.docs.insert(
            document.to_owned(),
            LocalDoc {
                base: None,
                tip: id.clone(),
            },
        );
        Ok(id)
    }

    pub fn edit(&mut self, document: &str, bytes: &[u8]) -> Result<RevisionId, LocalError> {
        let (path, conflicts) = self.live_tip(document)?;
        let blob = self.store_blob(bytes);
        self.advance(document, DocState::Live { path, blob }, conflicts)
    }

    pub fn rename(&mut self, document: &str, to: &str) -> Result<RevisionId, LocalError> {
        let (_, conflicts) = self.live_tip(document)?;
        let blob = self.tip_rev(document)?.state.blob().cloned().expect("live");
        let state = DocState::Live {
            path: to.to_owned(),
            blob,
        };
        self.advance(document, state, conflicts)
    }

    /// Delete: a tombstone revision. History is kept.
    pub fn delete(&mut self, document: &str) -> Result<RevisionId, LocalError> {
        let (path, conflicts) = self.live_tip(document)?;
        self.advance(document, DocState::Tombstone { path }, conflicts)
    }

    /// Restore a deleted document from one of its live revisions (for
    /// example the `edited` side of an edit/delete conflict). This is a new
    /// revision on the tombstone. It closes the edit/delete conflict of
    /// that revision only; other preserved edits stay open.
    pub fn restore(&mut self, document: &str, from: &RevisionId) -> Result<RevisionId, LocalError> {
        let tip = self.tip_rev(document)?;
        if !tip.state.is_tombstone() {
            return Err(LocalError::NotDeleted);
        }
        let conflicts: Vec<Conflict> = tip
            .conflicts
            .iter()
            .filter(|c| !matches!(c, Conflict::EditDelete { edited, .. } if edited == from))
            .cloned()
            .collect();
        let source = self.revisions.get(from).ok_or(LocalError::BadSource)?;
        if source.document != document || source.state.is_tombstone() {
            return Err(LocalError::BadSource);
        }
        let state = source.state.clone();
        self.advance(document, state, conflicts)
    }

    /// Mark a conflict resolved and keep the current version. The preserved
    /// revision stays in history. See [`Replica::resolve_with`] for the
    /// other choices of the compare/resolve UI (MRK-R18 AC3).
    pub fn resolve(
        &mut self,
        document: &str,
        conflict: &Conflict,
    ) -> Result<RevisionId, LocalError> {
        let tip = self.tip_rev(document)?;
        if !tip.conflicts.contains(conflict) {
            return Err(LocalError::UnknownConflict);
        }
        let state = tip.state.clone();
        let conflicts = tip
            .conflicts
            .iter()
            .filter(|c| *c != conflict)
            .cloned()
            .collect();
        self.advance(document, state, conflicts)
    }

    // ----- graph -----

    /// Whether `a` is `b` or an ancestor of `b` in the local store.
    /// No revision (`None`) is an ancestor of everything.
    pub(super) fn is_ancestor(&self, a: Option<&RevisionId>, b: Option<&RevisionId>) -> bool {
        let Some(a) = a else { return true };
        let Some(b) = b else { return false };
        let mut seen = HashSet::new();
        let mut stack = vec![b];
        while let Some(id) = stack.pop() {
            if id == a {
                return true;
            }
            if !seen.insert(id) {
                continue;
            }
            if let Some(r) = self.revisions.get(id) {
                stack.extend(r.parents());
            }
        }
        false
    }

    /// Revisions reachable from `tip` that the remote does not hold yet,
    /// parents before children.
    fn unpublished(&self, tip: &RevisionId) -> Vec<RevisionId> {
        let mut order = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![(tip.clone(), false)];
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                order.push(id);
                continue;
            }
            if self.published.contains(&id) || !seen.insert(id.clone()) {
                continue;
            }
            stack.push((id.clone(), true));
            if let Some(r) = self.revisions.get(&id) {
                for p in r.parents() {
                    if !self.published.contains(p) && !seen.contains(p) {
                        stack.push((p.clone(), false));
                    }
                }
            }
        }
        order
    }

    // ----- sync -----

    /// Sync every local document and every document the remote has.
    /// A transient error stops the sync; everything done so far is kept and
    /// the next sync resumes.
    pub fn sync(&mut self, remote: &mut dyn Remote) -> Result<SyncReport, SyncError> {
        let mut ids: BTreeSet<String> = self.docs.keys().cloned().collect();
        ids.extend(remote.documents()?);
        let mut report = SyncReport::default();
        for doc in ids {
            let outcome = self.sync_doc(remote, &doc)?;
            report.documents.insert(doc, outcome);
        }
        Ok(report)
    }

    /// Sync one document.
    pub fn sync_doc(
        &mut self,
        remote: &mut dyn Remote,
        doc: &str,
    ) -> Result<DocOutcome, SyncError> {
        let mut outcome = DocOutcome::Unchanged;
        for _ in 0..MAX_RACES {
            let head = remote.head(doc)?;
            if let Some(h) = &head {
                self.fetch(remote, doc, h)?;
            }
            let Some(local) = self.docs.get(doc).cloned() else {
                let Some(h) = head else { return Ok(outcome) };
                self.docs.insert(
                    doc.to_owned(),
                    LocalDoc {
                        base: Some(h.clone()),
                        tip: h,
                    },
                );
                return Ok(DocOutcome::Pulled);
            };
            if head.as_ref() == Some(&local.tip) {
                // Up to date, possibly after a lost acknowledgement.
                if local.base != head {
                    self.docs.get_mut(doc).expect("known").base = head;
                    if outcome == DocOutcome::Unchanged {
                        outcome = DocOutcome::Pushed;
                    }
                }
                return Ok(outcome);
            }
            if !self.is_ancestor(local.base.as_ref(), head.as_ref()) {
                return Err(SyncError::RollbackOrDivergence {
                    document: doc.to_owned(),
                    last_seen: local.base,
                    remote_head: head,
                });
            }
            if local.base.as_ref() == Some(&local.tip) {
                // Nothing local to publish: fast-forward.
                let h = head.expect("descends from base");
                let d = self.docs.get_mut(doc).expect("known");
                d.base = Some(h.clone());
                d.tip = h;
                return Ok(DocOutcome::Pulled);
            }
            if self.is_ancestor(head.as_ref(), Some(&local.tip)) {
                if self.publish(remote, doc, head.as_ref(), &local.tip)? {
                    if outcome == DocOutcome::Unchanged {
                        outcome = DocOutcome::Pushed;
                    }
                    return Ok(outcome);
                }
                continue;
            }
            let head = head.expect("a missing head descends from nothing");
            let conflicts = self.merge(doc, &head, &local.tip);
            outcome = DocOutcome::Merged { conflicts };
        }
        Err(SyncError::TooManyRaces {
            document: doc.to_owned(),
        })
    }

    /// Fetch every revision and blob reachable from `head` that is not
    /// local. All of it is verified before any of it is stored, so an
    /// interrupted fetch leaves no partial graph.
    fn fetch(
        &mut self,
        remote: &mut dyn Remote,
        doc: &str,
        head: &RevisionId,
    ) -> Result<(), SyncError> {
        let corrupt = |reason| SyncError::Corrupt {
            document: doc.to_owned(),
            reason,
        };
        let mut new_revs: Vec<Revision> = Vec::new();
        let mut new_blobs: HashMap<BlobRef, Vec<u8>> = HashMap::new();
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([head.clone()]);
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if self.revisions.contains_key(&id) || self.pruned.contains_key(&id) {
                // Known. A pruned revision and its ancestors are acknowledged
                // history the remote holds; they are not fetched again.
                self.published.insert(id);
                continue;
            }
            let rev = remote
                .get_revision(&id)?
                .ok_or_else(|| corrupt("missing revision"))?;
            if rev.id != id || !rev.verify_id() {
                return Err(corrupt("revision does not match its id"));
            }
            if rev.document != doc {
                return Err(corrupt("revision of another document"));
            }
            if let Some(blob) = rev.state.blob()
                && !self.blobs.contains_key(blob)
                && !new_blobs.contains_key(blob)
            {
                let bytes = remote
                    .get_blob(blob)?
                    .ok_or_else(|| corrupt("missing blob"))?;
                if BlobRef::of(&bytes) != *blob {
                    return Err(corrupt("blob does not match its address"));
                }
                new_blobs.insert(blob.clone(), bytes);
            }
            queue.extend(rev.parents().cloned());
            new_revs.push(rev);
        }
        self.blobs.extend(new_blobs);
        for rev in new_revs {
            self.published.insert(rev.id.clone());
            self.revisions.insert(rev.id.clone(), rev);
        }
        Ok(())
    }

    /// Upload what `tip` needs, then move the head from `from` along the
    /// first-parent chain to `tip`, one compare-and-swap per revision.
    /// Returns `false` when another device moved the head first.
    fn publish(
        &mut self,
        remote: &mut dyn Remote,
        doc: &str,
        from: Option<&RevisionId>,
        tip: &RevisionId,
    ) -> Result<bool, SyncError> {
        // Blobs before revisions, parents before children: an interrupted
        // upload never leaves a revision that names a missing blob, and a
        // head can only name a verified blob.
        for id in self.unpublished(tip) {
            let rev = self.revisions[&id].clone();
            if let Some(blob) = rev.state.blob()
                && !remote.has_blob(blob)?
            {
                remote.put_blob(blob, &self.blobs[blob])?;
            }
            remote.put_revision(&rev)?;
            self.published.insert(id);
        }
        let mut chain = Vec::new();
        let mut cur = Some(tip.clone());
        while cur.as_ref() != from {
            let Some(id) = cur else {
                return Err(SyncError::Corrupt {
                    document: doc.to_owned(),
                    reason: "remote head is not on the local first-parent chain",
                });
            };
            cur = self.revisions[&id].parent.clone();
            chain.push(id);
        }
        let mut expected = from.cloned();
        for id in chain.into_iter().rev() {
            match remote.compare_and_swap(doc, expected.as_ref(), &id)? {
                CasOutcome::Advanced | CasOutcome::AlreadyAtHead => {
                    self.docs.get_mut(doc).expect("known").base = Some(id.clone());
                    expected = Some(id);
                }
                CasOutcome::Conflict { .. } => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Make a merge revision on `head` that also has `tip` as a parent.
    /// Returns the number of new conflicts.
    fn merge(&mut self, doc: &str, head: &RevisionId, tip: &RevisionId) -> usize {
        // Merge base: the newest revision on the local first-parent chain
        // that the remote head also descends from.
        let mut base = None;
        let mut cur = Some(tip.clone());
        while let Some(id) = cur {
            if self.is_ancestor(Some(&id), Some(head)) {
                base = Some(id);
                break;
            }
            cur = self.revisions[&id].parent.clone();
        }
        let ours = self.revisions[tip].clone();
        let theirs = self.revisions[head].clone();
        let base_rev = base.as_ref().map(|b| self.revisions[b].clone());
        let (state, new_conflicts) = self.merge_states(base_rev.as_ref(), &ours, &theirs);

        // Open conflicts: three-way set merge, so a conflict one side
        // resolved stays resolved.
        let empty = Vec::new();
        let b: BTreeSet<&Conflict> = base_rev
            .as_ref()
            .map_or(&empty, |r| &r.conflicts)
            .iter()
            .collect();
        let o: BTreeSet<&Conflict> = ours.conflicts.iter().collect();
        let t: BTreeSet<&Conflict> = theirs.conflicts.iter().collect();
        let mut conflicts: Vec<Conflict> = o
            .union(&t)
            .filter(|c| !(b.contains(*c) && (!o.contains(*c) || !t.contains(*c))))
            .map(|c| (*c).clone())
            .collect();
        let n = new_conflicts.len();
        conflicts.extend(new_conflicts);

        let id = self.commit(doc, Some(head.clone()), vec![tip.clone()], state, conflicts);
        let d = self.docs.get_mut(doc).expect("known");
        d.base = Some(head.clone());
        d.tip = id;
        n
    }

    fn merge_states(
        &mut self,
        base: Option<&Revision>,
        ours: &Revision,
        theirs: &Revision,
    ) -> (DocState, Vec<Conflict>) {
        let b = base.map(|r| &r.state);
        if ours.state == theirs.state || Some(&ours.state) == b {
            return (theirs.state.clone(), Vec::new());
        }
        if Some(&theirs.state) == b {
            return (ours.state.clone(), Vec::new());
        }
        let base_blob = b.and_then(DocState::blob);
        match (&ours.state, &theirs.state) {
            (DocState::Tombstone { .. }, DocState::Tombstone { .. }) => {
                (theirs.state.clone(), Vec::new())
            }
            (DocState::Tombstone { .. }, DocState::Live { path, blob }) => {
                let state = DocState::Tombstone { path: path.clone() };
                if base_blob == Some(blob) {
                    // The other side only renamed: the delete stands.
                    (state, Vec::new())
                } else {
                    let c = Conflict::EditDelete {
                        deleted_by: ours.id.clone(),
                        edited: theirs.id.clone(),
                    };
                    (state, vec![c])
                }
            }
            (DocState::Live { blob, .. }, DocState::Tombstone { .. }) => {
                if base_blob == Some(blob) {
                    (theirs.state.clone(), Vec::new())
                } else {
                    let c = Conflict::EditDelete {
                        deleted_by: theirs.id.clone(),
                        edited: ours.id.clone(),
                    };
                    (theirs.state.clone(), vec![c])
                }
            }
            (DocState::Live { path: op, blob: ob }, DocState::Live { path: tp, blob: tb }) => {
                let mut conflicts = Vec::new();
                let base_path = b.map(DocState::path);
                let path = if op == tp || Some(op.as_str()) == base_path {
                    tp.clone()
                } else if Some(tp.as_str()) == base_path {
                    op.clone()
                } else {
                    conflicts.push(Conflict::Rename {
                        kept_path: tp.clone(),
                        other_path: op.clone(),
                        preserved: ours.id.clone(),
                    });
                    tp.clone()
                };
                let blob = if ob == tb || base_blob == Some(ob) {
                    tb.clone()
                } else if base_blob == Some(tb) {
                    ob.clone()
                } else {
                    match self.merge_blobs(base_blob, ob, tb, op, tp) {
                        Some(merged) => merged,
                        None => {
                            conflicts.push(Conflict::Content {
                                base: base.map(|r| r.id.clone()),
                                kept: theirs.id.clone(),
                                preserved: ours.id.clone(),
                            });
                            tb.clone()
                        }
                    }
                };
                (DocState::Live { path, blob }, conflicts)
            }
        }
    }

    /// Text merge of documents only. Assets are never merged.
    fn merge_blobs(
        &mut self,
        base: Option<&BlobRef>,
        ours: &BlobRef,
        theirs: &BlobRef,
        our_path: &str,
        their_path: &str,
    ) -> Option<BlobRef> {
        let is_doc = |p: &str| document_kind(p.rsplit('/').next().unwrap_or(p)).is_some();
        if !is_doc(our_path) || !is_doc(their_path) {
            return None;
        }
        let merged = match merge_text(
            self.blobs.get(base?)?,
            self.blobs.get(ours)?,
            self.blobs.get(theirs)?,
        ) {
            TextMerge::Clean(bytes) => bytes,
            TextMerge::Overlap => return None,
        };
        Some(self.store_blob(&merged))
    }
}
