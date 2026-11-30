//! Managed renames and moves that keep references working (MRK-R2.AC3).
//!
//! A managed rename builds the reference index, plans every text edit,
//! and then either applies all of them with the move, or changes nothing
//! and reports each reference it cannot rewrite. The plan is written to
//! `.markright/transactions/` before anything changes, so a crash part way
//! is finished by [`Collection::recover_reference_renames`]. A failure
//! while the app runs is rolled back at once.

use super::extract::ReferenceKind;
use super::index::{ExternalGrants, Reference, ReferenceIndex, ReferenceStatus};
use super::resolve::{Spelling, encode_path, parent_of, relative_path};
use crate::source::Span;
use crate::storage::collection::{Collection, join_rel, unique_token};
use crate::storage::error::{StorageError, StorageErrorKind as K, StorageResult};
use crate::storage::fs::EntryKind;
use crate::storage::name;

const TRANSACTIONS_DIR: &str = "transactions";
const MAGIC: &[u8] = b"markright-rename 1\n";
const PENDING: &str = ".pending";
const ABORTED: &str = ".aborted";

/// What to do when some references cannot be rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenamePolicy {
    /// Change nothing and report every unresolved reference.
    #[default]
    AllOrNothing,
    /// Rename, rewrite what can be rewritten and report the rest.
    AllowUnresolved,
}

/// One rewritten reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceEdit {
    /// The document that holds the reference, after the move.
    pub document: String,
    pub kind: ReferenceKind,
    /// Span in the document before the edit.
    pub span: Span,
    pub old_target: String,
    pub new_target: String,
}

/// A reference a managed rename could not rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedReference {
    /// The document that holds the reference (before the move).
    pub document: String,
    /// `None` when the whole document could not be read.
    pub span: Option<Span>,
    pub target: String,
    pub reason: String,
}

/// The result of a managed rename or move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameReport {
    pub from: String,
    pub to: String,
    /// The file was moved and the edits were saved.
    pub applied: bool,
    pub edits: Vec<ReferenceEdit>,
    pub unresolved: Vec<UnresolvedReference>,
    /// Every write reached stable storage.
    pub durable: bool,
}

/// One document's new bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileEdit {
    path: String,
    old: Vec<u8>,
    new: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    from: String,
    to: String,
    files: Vec<FileEdit>,
}

impl Record {
    fn encode(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        let mut put = |b: &[u8]| {
            out.extend_from_slice(&(b.len() as u64).to_le_bytes());
            out.extend_from_slice(b);
        };
        put(self.from.as_bytes());
        put(self.to.as_bytes());
        put(&(self.files.len() as u64).to_le_bytes());
        for f in &self.files {
            put(f.path.as_bytes());
            put(&f.old);
            put(&f.new);
        }
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut rest = bytes.strip_prefix(MAGIC)?;
        let mut take = || -> Option<Vec<u8>> {
            let (len, tail) = rest.split_first_chunk::<8>()?;
            let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
            if tail.len() < len {
                return None;
            }
            let (v, tail) = tail.split_at(len);
            rest = tail;
            Some(v.to_vec())
        };
        let from = String::from_utf8(take()?).ok()?;
        let to = String::from_utf8(take()?).ok()?;
        let count = u64::from_le_bytes(take()?.try_into().ok()?);
        let mut files = Vec::new();
        for _ in 0..count {
            files.push(FileEdit {
                path: String::from_utf8(take()?).ok()?,
                old: take()?,
                new: take()?,
            });
        }
        Some(Self { from, to, files })
    }
}

/// A rename transaction found after a crash, and what recovery did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredRename {
    pub from: String,
    pub to: String,
    /// `true`: finished; `false`: undone.
    pub completed: bool,
    /// Documents changed on disk since, left as they are.
    pub skipped: Vec<String>,
}

/// The text of a reference target with its fragment, as written.
fn raw_parts(source: &[u8], dest: (usize, usize)) -> Option<(&str, &str)> {
    let raw = std::str::from_utf8(source.get(dest.0..dest.1)?).ok()?;
    Some(match raw.find('#') {
        Some(i) => raw.split_at(i),
        None => (raw, ""),
    })
}

fn new_target(
    source_doc: &[u8],
    r: &Reference,
    holder_after: &str,
    target_after: &str,
) -> Option<(String, String)> {
    let dest = r.dest?;
    let (path, fragment) = raw_parts(source_doc, dest)?;
    let quoted = matches!(r.kind, ReferenceKind::FileCard | ReferenceKind::Include);
    let spelling = Spelling::of(path, r.angle, quoted);
    let rel = relative_path(parent_of(holder_after), target_after);
    let text = format!("{}{fragment}", encode_path(&rel, spelling));
    let old = format!("{path}{fragment}");
    Some((old, text))
}

struct Plan {
    files: Vec<FileEdit>,
    edits: Vec<ReferenceEdit>,
    unresolved: Vec<UnresolvedReference>,
}

fn unresolved(doc: &str, r: &Reference, reason: &str) -> UnresolvedReference {
    UnresolvedReference {
        document: doc.to_owned(),
        span: Some(r.span),
        target: r.target.clone(),
        reason: reason.to_owned(),
    }
}

/// Plan the text edits for moving document `from` to `to`.
fn plan(index: &ReferenceIndex, from: &str, to: &str) -> Plan {
    let mut out = Plan {
        files: Vec::new(),
        edits: Vec::new(),
        unresolved: Vec::new(),
    };
    for u in index.unreadable() {
        out.unresolved.push(UnresolvedReference {
            document: u.path.clone(),
            span: None,
            target: String::new(),
            reason: format!("The document could not be read: {}", u.reason),
        });
    }
    let folder_changes = parent_of(from) != parent_of(to);
    for doc in index.documents() {
        let moved = doc.path == from;
        let holder_after = if moved { to } else { doc.path.as_str() };
        let Some(source) = index.sources.get(&doc.path) else {
            continue;
        };
        let mut replacements: Vec<((usize, usize), String)> = Vec::new();
        for r in &doc.references {
            // Same-document `#fragment` links never change.
            if r.normalized.is_none() && !matches!(r.status, ReferenceStatus::Invalid(_)) {
                continue;
            }
            let points_here = r.file.as_deref() == Some(from);
            let target_after = if points_here {
                to.to_owned()
            } else if moved && folder_changes {
                match (&r.file, &r.normalized, &r.status) {
                    (Some(f), _, _) => f.clone(),
                    // Keep a missing target pointing at the same place.
                    (None, Some(n), _) => n.clone(),
                    (None, None, ReferenceStatus::Invalid(e)) => {
                        out.unresolved.push(unresolved(
                            &doc.path,
                            r,
                            &format!("The target cannot be rewritten: {}", e.message()),
                        ));
                        continue;
                    }
                    _ => continue,
                }
            } else {
                if let ReferenceStatus::Ambiguous(paths) = &r.status
                    && paths.iter().any(|p| p == from)
                {
                    out.unresolved.push(unresolved(
                        &doc.path,
                        r,
                        "The target matches several files when case is ignored.",
                    ));
                }
                continue;
            };
            match new_target(source, r, holder_after, &target_after) {
                Some((old, new)) => {
                    if old != new {
                        out.edits.push(ReferenceEdit {
                            document: holder_after.to_owned(),
                            kind: r.kind,
                            span: r.span,
                            old_target: old,
                            new_target: new.clone(),
                        });
                        let dest = r.dest.expect("new_target needs a range");
                        replacements.push((dest, new));
                    }
                }
                None => out.unresolved.push(unresolved(
                    &doc.path,
                    r,
                    "The target text cannot be located exactly.",
                )),
            }
        }
        if replacements.is_empty() {
            continue;
        }
        replacements.sort_by_key(|((s, _), _)| *s);
        let mut new = Vec::with_capacity(source.len());
        let mut at = 0;
        for ((s, e), text) in &replacements {
            if *s < at {
                continue;
            }
            new.extend_from_slice(&source[at..*s]);
            new.extend_from_slice(text.as_bytes());
            at = *e;
        }
        new.extend_from_slice(&source[at..]);
        out.files.push(FileEdit {
            path: holder_after.to_owned(),
            old: source.clone(),
            new,
        });
    }
    out
}

impl Collection {
    /// Rename a document within its folder and rewrite every reference to it
    /// (and its own relative references when needed).
    pub fn rename_with_references(
        &self,
        rel: &str,
        new_name: &str,
        grants: &ExternalGrants,
        policy: RenamePolicy,
    ) -> StorageResult<RenameReport> {
        if let Some(p) = name::name_problem(new_name) {
            return Err(StorageError::new(K::InvalidName, "rename", new_name, p));
        }
        let to = join_rel(parent_of(rel), new_name);
        self.relocate("rename", rel, &to, grants, policy)
    }

    /// Move a document into folder `dir` (empty = root) and rewrite every
    /// reference to it and its own relative references.
    pub fn move_with_references(
        &self,
        rel: &str,
        dir: &str,
        grants: &ExternalGrants,
        policy: RenamePolicy,
    ) -> StorageResult<RenameReport> {
        let file = rel.rsplit('/').next().unwrap_or(rel);
        let to = join_rel(dir, file);
        self.relocate("move", rel, &to, grants, policy)
    }

    fn relocate(
        &self,
        op: &'static str,
        from: &str,
        to: &str,
        grants: &ExternalGrants,
        policy: RenamePolicy,
    ) -> StorageResult<RenameReport> {
        let index = self.reference_index(grants)?;
        if !index.sources.contains_key(from) && !index.raw_unreadable.contains_key(from) {
            // Let the plain move report the precise problem.
            self.read_document(from)?;
            return Err(StorageError::new(K::NotFound, op, from, "not a document"));
        }
        let plan = plan(&index, from, to);
        let mut report = RenameReport {
            from: from.to_owned(),
            to: to.to_owned(),
            applied: false,
            edits: plan.edits,
            unresolved: plan.unresolved,
            durable: true,
        };
        if policy == RenamePolicy::AllOrNothing && !report.unresolved.is_empty() {
            report.edits.clear();
            return Ok(report);
        }
        if from == to {
            report.applied = true;
            return Ok(report);
        }
        let record = Record {
            from: from.to_owned(),
            to: to.to_owned(),
            files: plan.files,
        };
        let dir = self.metadata_dir(op, TRANSACTIONS_DIR)?;
        let id = unique_token();
        let pending = dir.join(format!("{id}{PENDING}"));
        let durable = self.publish_new(op, from, &dir, &format!("{id}{PENDING}"), |tmp| {
            self.fs().write_new(tmp, &record.encode())
        })?;
        report.durable &= durable;

        let mut done: Vec<&FileEdit> = Vec::new();
        let result = (|| -> StorageResult<bool> {
            let mut durable = self.move_to(op, from, to)?.durable;
            for f in &record.files {
                durable &= self.save_document(&f.path, Some(&f.old), &f.new)?.durable;
                done.push(f);
            }
            Ok(durable)
        })();
        match result {
            Ok(d) => {
                report.durable &= d;
                report.applied = true;
                if self.fs().remove_file(&pending).is_err() {
                    // Finishing an already finished rename is a no-op.
                    report.durable = false;
                }
                Ok(report)
            }
            Err(e) => {
                let aborted = dir.join(format!("{id}{ABORTED}"));
                let marked = self.fs().rename(&pending, &aborted).is_ok();
                let clean = self.undo(&record, done.iter().map(|f| f.path.as_str()));
                if marked && clean {
                    let _ = self.fs().remove_file(&aborted);
                }
                Err(e)
            }
        }
    }

    /// Undo the saved edits (only where the file still holds the new
    /// bytes), then move the document back. `true` when all of it worked.
    fn undo<'a>(&self, record: &Record, saved: impl Iterator<Item = &'a str>) -> bool {
        let saved: Vec<&str> = saved.collect();
        let mut clean = true;
        for f in record.files.iter().rev() {
            if !saved.contains(&f.path.as_str()) {
                continue;
            }
            clean &= self.save_document(&f.path, Some(&f.new), &f.old).is_ok();
        }
        clean & self.move_back(record)
    }

    fn move_back(&self, record: &Record) -> bool {
        let exists = |p: &str| {
            self.fs()
                .entry(&self.root().join(p))
                .is_ok_and(|i| i.kind == EntryKind::File)
        };
        if exists(&record.from) && !exists(&record.to) {
            return true;
        }
        if exists(&record.to) && !exists(&record.from) {
            return self
                .move_to("undo rename", &record.to, &record.from)
                .is_ok();
        }
        // Both or neither: nothing safe to do.
        name::same_name(&record.from, &record.to) && exists(&record.to)
    }

    /// Finish or undo rename transactions left by a crash. Interrupted
    /// renames are finished; renames that failed while undoing are undone.
    /// A document changed on disk since is never overwritten.
    pub fn recover_reference_renames(&self) -> StorageResult<Vec<RecoveredRename>> {
        let op = "recover rename";
        let Some(dir) = self.existing_metadata_dir(TRANSACTIONS_DIR) else {
            return Ok(Vec::new());
        };
        let names = self
            .fs()
            .read_dir(&dir)
            .map_err(|e| StorageError::from_io(op, TRANSACTIONS_DIR, &e))?;
        let mut out = Vec::new();
        let mut names: Vec<String> = names
            .into_iter()
            .filter_map(|e| e.name.into_string().ok())
            .collect();
        names.sort();
        for entry in names {
            let complete = if entry.ends_with(PENDING) {
                true
            } else if entry.ends_with(ABORTED) {
                false
            } else {
                continue;
            };
            let path = dir.join(&entry);
            let bytes = self
                .fs()
                .read(&path, u64::MAX)
                .map_err(|e| StorageError::from_io(op, &entry, &e))?;
            let Some(record) = Record::decode(&bytes) else {
                return Err(StorageError::new(
                    K::Corrupt,
                    op,
                    entry,
                    "unreadable record",
                ));
            };
            let mut skipped = Vec::new();
            let ok = if complete {
                self.finish(&record, &mut skipped)
            } else {
                let mut ok = true;
                for f in record.files.iter().rev() {
                    match self.read_document(&f.path) {
                        Ok(b) if b == f.new => {
                            ok &= self.save_document(&f.path, Some(&f.new), &f.old).is_ok();
                        }
                        Ok(b) if b == f.old => {}
                        _ => skipped.push(f.path.clone()),
                    }
                }
                ok & self.move_back(&record)
            };
            if !ok {
                return Err(StorageError::new(
                    K::Io,
                    op,
                    record.from,
                    "the rename could not be finished or undone",
                ));
            }
            self.fs()
                .remove_file(&path)
                .map_err(|e| StorageError::from_io(op, &entry, &e))?;
            out.push(RecoveredRename {
                from: record.from,
                to: record.to,
                completed: complete,
                skipped,
            });
        }
        Ok(out)
    }

    fn finish(&self, record: &Record, skipped: &mut Vec<String>) -> bool {
        let exists = |p: &str| {
            self.fs()
                .entry(&self.root().join(p))
                .is_ok_and(|i| i.kind == EntryKind::File)
        };
        let mut ok = true;
        if exists(&record.from) && !exists(&record.to) {
            ok &= self
                .move_to("finish rename", &record.from, &record.to)
                .is_ok();
        }
        for f in &record.files {
            match self.read_document(&f.path) {
                Ok(b) if b == f.old => {
                    ok &= self.save_document(&f.path, Some(&f.old), &f.new).is_ok();
                }
                Ok(b) if b == f.new => {}
                _ => skipped.push(f.path.clone()),
            }
        }
        ok
    }
}
