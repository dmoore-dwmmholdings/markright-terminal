//! Compare and resolve open conflicts (MRK-R18 AC3).
//!
//! A resolution is a new revision on the local tip. It never rewrites or
//! removes a revision, so both originals of a conflict stay in the graph:
//! the kept side is the merge revision's first parent and the preserved
//! side is its merged parent. Garbage collection keeps both while the
//! conflict is open and until the resolution is acknowledged; after that
//! the remote holds them and [`Replica::recover`] fetches them back.

use super::replica::{LocalError, Replica};
use super::{Conflict, DocState, RevisionId};

/// How to close one conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// Keep the current version.
    KeepCurrent,
    /// Take the other version: the preserved content, the other path, or
    /// the edit that a delete raced with (which restores the document).
    TakeOther,
    /// Use content the person composed from both versions.
    Merged(Vec<u8>),
}

/// What a compare view shows for one conflict. Content is `None` for a
/// deleted side or for a revision that is no longer stored locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub conflict: Conflict,
    /// The document as it is now (the local tip).
    pub current: Option<Vec<u8>>,
    /// The local tip revision `current` was read from. It stays
    /// recoverable after any resolution.
    pub current_revision: RevisionId,
    pub current_path: String,
    /// The other version, as it was written.
    pub other: Option<Vec<u8>>,
    pub other_path: String,
    pub other_revision: RevisionId,
    /// Common ancestor content, for a three-way compare (content conflicts).
    pub base: Option<Vec<u8>>,
}

impl Replica {
    /// Compare view data for an open conflict of `document`.
    pub fn compare(&self, document: &str, conflict: &Conflict) -> Result<Comparison, LocalError> {
        let tip = self.tip_rev(document)?;
        if !tip.conflicts.contains(conflict) {
            return Err(LocalError::UnknownConflict);
        }
        let other_revision = conflict.preserved().clone();
        let other_rev = self.revision(&other_revision);
        let other_path = match conflict {
            Conflict::Rename { other_path, .. } => other_path.clone(),
            _ => other_rev
                .map(|r| r.state.path().to_owned())
                .unwrap_or_else(|| tip.state.path().to_owned()),
        };
        let base = match conflict {
            Conflict::Content { base: Some(b), .. } => self.content_of(b).map(<[u8]>::to_vec),
            _ => None,
        };
        Ok(Comparison {
            conflict: conflict.clone(),
            current: self.content(document).map(<[u8]>::to_vec),
            current_revision: tip.id.clone(),
            current_path: tip.state.path().to_owned(),
            other: self.content_of(&other_revision).map(<[u8]>::to_vec),
            other_path,
            other_revision,
            base,
        })
    }

    /// Close an open conflict with `resolution`. The result is a new
    /// revision; both original versions stay recoverable.
    pub fn resolve_with(
        &mut self,
        document: &str,
        conflict: &Conflict,
        resolution: Resolution,
    ) -> Result<RevisionId, LocalError> {
        let tip = self.tip_rev(document)?.clone();
        if !tip.conflicts.contains(conflict) {
            return Err(LocalError::UnknownConflict);
        }
        let conflicts: Vec<Conflict> = tip
            .conflicts
            .iter()
            .filter(|c| *c != conflict)
            .cloned()
            .collect();
        let source = |id: &RevisionId| -> Result<DocState, LocalError> {
            match self.revision(id) {
                Some(r) if r.document == document && !r.state.is_tombstone() => Ok(r.state.clone()),
                _ => Err(LocalError::BadSource),
            }
        };
        let state = match (resolution, conflict, &tip.state) {
            (Resolution::KeepCurrent, ..) => tip.state.clone(),
            (
                Resolution::TakeOther,
                Conflict::Content { preserved, .. },
                DocState::Live { path, .. },
            ) => {
                let blob = source(preserved)?.blob().cloned().expect("live");
                DocState::Live {
                    path: path.clone(),
                    blob,
                }
            }
            (
                Resolution::TakeOther,
                Conflict::Rename { other_path, .. },
                DocState::Live { blob, .. },
            ) => DocState::Live {
                path: other_path.clone(),
                blob: blob.clone(),
            },
            (Resolution::TakeOther, Conflict::EditDelete { edited, .. }, current) => {
                let edit = source(edited)?;
                let path = match current {
                    DocState::Live { path, .. } => path.clone(),
                    DocState::Tombstone { .. } => edit.path().to_owned(),
                };
                DocState::Live {
                    path,
                    blob: edit.blob().cloned().expect("live"),
                }
            }
            (Resolution::Merged(bytes), conflict, current) => {
                let path = match (current, conflict) {
                    (DocState::Live { path, .. }, _) => path.clone(),
                    (DocState::Tombstone { .. }, Conflict::EditDelete { edited, .. }) => {
                        source(edited)?.path().to_owned()
                    }
                    (DocState::Tombstone { .. }, _) => return Err(LocalError::Deleted),
                };
                let blob = self.store_blob(&bytes);
                DocState::Live { path, blob }
            }
            (Resolution::TakeOther, _, DocState::Tombstone { .. }) => {
                return Err(LocalError::Deleted);
            }
        };
        self.advance(document, state, conflicts)
    }
}
