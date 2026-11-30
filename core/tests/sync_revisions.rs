//! MRK-R18 conflict-safe revision protocol (MRK-30), transport-free.
//! AC1: two offline devices converge without last-writer-wins loss.
//! AC2: concurrent rename/edit/delete, duplicate delivery, stale devices
//! and interrupted blob uploads, against the in-memory fake remote.
//!
//! The randomized test is seeded. A failing seed writes its full trace to
//! `$MRK_SYNC_EVIDENCE_DIR` (default `$CARGO_TARGET_TMPDIR/sync-evidence`).
//! Replay one seed with `MRK_SYNC_SEED=<n>`; run more with
//! `MRK_SYNC_CASES=<n>`.

use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use markright_core::sync::revisions::{
    BlobRef, CasOutcome, Conflict, DocOutcome, DocState, GcPolicy, LocalError, MemoryRemote,
    Remote, RemoteError, RemoteFault, RemoteOp, Replica, Revision, RevisionId, SyncError,
    merge_text,
};

const DOC: &str = "0123456789abcdef0123456789abcdef";
const DOC2: &str = "fedcba9876543210fedcba9876543210";
const BASE: &str = "# Title\nalpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\n";

fn text(r: &Replica, doc: &str) -> String {
    String::from_utf8(r.content(doc).expect("live").to_vec()).unwrap()
}

fn sync(r: &mut Replica, remote: &mut MemoryRemote) {
    r.sync(remote).unwrap();
}

/// A device that created the document and one that pulled it.
fn two_devices() -> (MemoryRemote, Replica, Replica) {
    let mut remote = MemoryRemote::new();
    let mut a = Replica::new("device-a");
    let mut b = Replica::new("device-b");
    a.create(DOC, "notes/plan.md", BASE.as_bytes()).unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    assert_eq!(text(&b, DOC), BASE);
    (remote, a, b)
}

/// Sync both until neither changes, then check they agree with the remote.
fn converge(remote: &mut MemoryRemote, devices: &mut [&mut Replica]) {
    for _ in 0..3 {
        for d in devices.iter_mut() {
            d.sync(remote).unwrap();
        }
    }
    for doc in remote.reachable_docs() {
        let head = remote.peek_head(&doc).cloned();
        for d in devices.iter() {
            assert_eq!(d.tip(&doc), head.as_ref(), "{} tip of {doc}", d.device());
            assert_eq!(d.acknowledged(&doc), head.as_ref());
            assert!(d.unacknowledged(&doc).is_empty());
        }
    }
    assert_no_loss(remote, devices);
}

/// Every revision any device holds is in the remote, reachable from its
/// document's head, and its blob is verified there.
fn assert_no_loss(remote: &MemoryRemote, devices: &[&mut Replica]) {
    for d in devices {
        for rev in d.revisions() {
            let reachable = remote.reachable(&rev.document);
            assert!(
                reachable.contains(&rev.id),
                "{} revision {} not reachable from the head",
                d.device(),
                rev.id
            );
            assert_eq!(remote.peek_revision(&rev.id), Some(rev));
            if let Some(b) = rev.state.blob() {
                assert!(remote.peek_blob(b).is_some(), "blob {b} not verified");
            }
        }
    }
}

trait Docs {
    fn reachable_docs(&mut self) -> Vec<String>;
}

impl Docs for MemoryRemote {
    fn reachable_docs(&mut self) -> Vec<String> {
        loop {
            if let Ok(d) = self.documents() {
                return d;
            }
        }
    }
}

// ---------- AC1 ----------

#[test]
fn ac1_offline_edits_to_separate_lines_merge() {
    let (mut remote, mut a, mut b) = two_devices();
    a.edit(DOC, BASE.replace("alpha", "ALPHA").as_bytes())
        .unwrap();
    b.edit(DOC, BASE.replace("foxtrot", "FOXTROT").as_bytes())
        .unwrap();
    sync(&mut a, &mut remote);
    let report = b.sync(&mut remote).unwrap();
    assert_eq!(report.documents[DOC], DocOutcome::Merged { conflicts: 0 });
    converge(&mut remote, &mut [&mut a, &mut b]);
    let want = BASE.replace("alpha", "ALPHA").replace("foxtrot", "FOXTROT");
    assert_eq!(text(&a, DOC), want);
    assert_eq!(text(&b, DOC), want);
    assert!(a.conflicts(DOC).is_empty());
}

#[test]
fn ac1_overlapping_edits_keep_both_versions() {
    let (mut remote, mut a, mut b) = two_devices();
    let ours_a = BASE.replace("charlie", "charlie from A");
    let ours_b = BASE.replace("charlie", "charlie from B");
    let rev_a = a.edit(DOC, ours_a.as_bytes()).unwrap();
    let rev_b = b.edit(DOC, ours_b.as_bytes()).unwrap();
    sync(&mut a, &mut remote);
    assert_eq!(
        b.sync(&mut remote).unwrap().documents[DOC],
        DocOutcome::Merged { conflicts: 1 }
    );
    converge(&mut remote, &mut [&mut a, &mut b]);
    // The head keeps the version that won the race; the other is whole.
    assert_eq!(text(&a, DOC), ours_a);
    let conflicts = a.conflicts(DOC).to_vec();
    assert_eq!(conflicts.len(), 1);
    match &conflicts[0] {
        Conflict::Content {
            base,
            kept,
            preserved,
        } => {
            assert_eq!(kept, &rev_a);
            assert_eq!(preserved, &rev_b);
            assert_eq!(a.content_of(preserved).unwrap(), ours_b.as_bytes());
            assert_eq!(
                a.content_of(base.as_ref().unwrap()).unwrap(),
                BASE.as_bytes()
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    // Resolving keeps history: the preserved revision stays reachable.
    a.resolve(DOC, &conflicts[0]).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert!(b.conflicts(DOC).is_empty());
    assert!(remote.reachable(DOC).contains(&rev_b));
}

#[test]
fn ac1_offline_chains_of_edits_converge() {
    let (mut remote, mut a, mut b) = two_devices();
    let mut ta = BASE.to_owned();
    let mut tb = BASE.to_owned();
    for i in 0..5 {
        ta = ta.replace("# Title\n", &format!("# Title\nA{i}\n"));
        a.edit(DOC, ta.as_bytes()).unwrap();
        tb.push_str(&format!("B{i}\n"));
        b.edit(DOC, tb.as_bytes()).unwrap();
    }
    assert_eq!(a.unacknowledged(DOC).len(), 5);
    sync(&mut b, &mut remote);
    sync(&mut a, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    let t = text(&a, DOC);
    for i in 0..5 {
        assert!(
            t.contains(&format!("A{i}\n")) && t.contains(&format!("B{i}\n")),
            "{t}"
        );
    }
}

// ---------- AC2: rename / edit / delete ----------

#[test]
fn ac2_rename_and_edit_both_apply() {
    let (mut remote, mut a, mut b) = two_devices();
    a.rename(DOC, "archive/plan.md").unwrap();
    b.edit(DOC, BASE.replace("bravo", "BRAVO").as_bytes())
        .unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(a.state(DOC).unwrap().path(), "archive/plan.md");
    assert_eq!(text(&a, DOC), BASE.replace("bravo", "BRAVO"));
    assert!(a.conflicts(DOC).is_empty());
}

#[test]
fn ac2_rename_rename_is_an_explicit_conflict() {
    let (mut remote, mut a, mut b) = two_devices();
    a.rename(DOC, "a/plan.md").unwrap();
    let rb = b.rename(DOC, "b/plan.md").unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(b.state(DOC).unwrap().path(), "a/plan.md");
    assert_eq!(
        b.conflicts(DOC),
        &[Conflict::Rename {
            kept_path: "a/plan.md".into(),
            other_path: "b/plan.md".into(),
            preserved: rb,
        }]
    );
}

#[test]
fn ac2_edit_then_delete_keeps_the_edit_recoverable() {
    let (mut remote, mut a, mut b) = two_devices();
    let del = a.delete(DOC).unwrap();
    let edited = b.edit(DOC, b"rewritten\n").unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    // The delete stands (no silent resurrection), the edit is kept.
    assert!(a.state(DOC).unwrap().is_tombstone());
    assert_eq!(
        a.conflicts(DOC),
        &[Conflict::EditDelete {
            deleted_by: del,
            edited: edited.clone()
        }]
    );
    assert_eq!(a.content_of(&edited).unwrap(), b"rewritten\n");
    assert_eq!(a.edit(DOC, b"x"), Err(LocalError::Deleted));
    // Explicit restore from the preserved edit.
    a.restore(DOC, &edited).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&b, DOC), "rewritten\n");
    assert!(b.conflicts(DOC).is_empty());
}

#[test]
fn ac2_stale_edit_cannot_resurrect_a_delete() {
    let (mut remote, mut a, mut b) = two_devices();
    let edited = b.edit(DOC, b"late edit\n").unwrap();
    a.delete(DOC).unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert!(b.state(DOC).unwrap().is_tombstone());
    assert_eq!(b.conflicts(DOC)[0].preserved(), &edited);
}

#[test]
fn ac2_rename_against_delete_keeps_the_delete() {
    let (mut remote, mut a, mut b) = two_devices();
    a.delete(DOC).unwrap();
    b.rename(DOC, "moved.md").unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert!(a.state(DOC).unwrap().is_tombstone());
    assert!(a.conflicts(DOC).is_empty());
}

#[test]
fn ac2_delete_on_both_sides() {
    let (mut remote, mut a, mut b) = two_devices();
    a.delete(DOC).unwrap();
    b.delete(DOC).unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert!(b.state(DOC).unwrap().is_tombstone());
    assert!(b.conflicts(DOC).is_empty());
}

#[test]
fn ac2_assets_are_never_text_merged() {
    let mut remote = MemoryRemote::new();
    let mut a = Replica::new("device-a");
    let mut b = Replica::new("device-b");
    a.create(DOC2, "img/data.csv", b"1\n2\n3\n4\n5\n").unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    a.edit(DOC2, b"one\n2\n3\n4\n5\n").unwrap();
    b.edit(DOC2, b"1\n2\n3\n4\nfive\n").unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(a.content(DOC2).unwrap(), b"one\n2\n3\n4\n5\n");
    assert!(matches!(a.conflicts(DOC2)[0], Conflict::Content { .. }));
}

// ---------- AC2: duplicate delivery ----------

#[test]
fn ac2_lost_acknowledgements_are_idempotent() {
    let (mut remote, mut a, mut b) = two_devices();
    a.edit(DOC, b"one\n").unwrap();
    a.edit(DOC, b"two\n").unwrap();
    remote.inject(RemoteOp::PutBlob, RemoteFault::LostAck);
    remote.inject(RemoteOp::PutRevision, RemoteFault::LostAck);
    remote.inject(RemoteOp::CompareAndSwap, RemoteFault::LostAck);
    let mut errors = 0;
    while a.sync(&mut remote).is_err() {
        errors += 1;
        assert!(errors < 10);
    }
    assert!(errors >= 3, "each lost ack surfaces once: {errors}");
    assert!(remote.duplicate_revisions >= 1);
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&b, DOC), "two\n");
    assert!(b.conflicts(DOC).is_empty());
}

#[test]
fn ac2_duplicate_revision_delivery_and_immutability() {
    let (mut remote, mut a, _b) = two_devices();
    let tip = a.tip(DOC).unwrap().clone();
    let rev = a.revision(&tip).unwrap().clone();
    // Same record again: accepted, nothing changes.
    remote.put_revision(&rev).unwrap();
    remote.put_revision(&rev).unwrap();
    assert_eq!(
        remote.compare_and_swap(DOC, None, &tip).unwrap(),
        CasOutcome::AlreadyAtHead
    );
    // Same ID, other data: rejected.
    let mut forged = rev.clone();
    forged.state = DocState::Tombstone {
        path: "x.md".into(),
    };
    assert!(matches!(
        remote.put_revision(&forged),
        Err(RemoteError::Rejected(_))
    ));
    // A stale compare-and-swap loses instead of overwriting.
    let next = a.edit(DOC, b"new\n").unwrap();
    let next_rev = a.revision(&next).unwrap().clone();
    remote
        .put_blob(next_rev.state.blob().unwrap(), b"new\n")
        .unwrap();
    remote.put_revision(&next_rev).unwrap();
    assert_eq!(
        remote.compare_and_swap(DOC, None, &next).unwrap(),
        CasOutcome::Conflict {
            current: Some(tip.clone())
        }
    );
    // A CAS whose revision is not a child of the expected head is refused.
    let orphan = Revision::new(DOC, None, vec![], "x", 1, rev.state.clone(), vec![]);
    remote.put_revision(&orphan).unwrap();
    assert!(
        remote
            .compare_and_swap(DOC, Some(&tip), &orphan.id)
            .is_err()
    );
}

// ---------- AC2: stale devices ----------

#[test]
fn ac2_stale_device_catches_up_and_merges() {
    let (mut remote, mut a, mut b) = two_devices();
    let mut t = BASE.to_owned();
    for i in 0..8 {
        t.push_str(&format!("a{i}\n"));
        a.edit(DOC, t.as_bytes()).unwrap();
        sync(&mut a, &mut remote);
    }
    a.rename(DOC, "notes/renamed.md").unwrap();
    sync(&mut a, &mut remote);
    // b was offline for all of it and edits its old copy.
    b.edit(DOC, BASE.replace("# Title", "# New title").as_bytes())
        .unwrap();
    sync(&mut b, &mut remote);
    converge(&mut remote, &mut [&mut a, &mut b]);
    let got = text(&a, DOC);
    assert!(
        got.starts_with("# New title\n") && got.ends_with("a7\n"),
        "{got}"
    );
    assert_eq!(a.state(DOC).unwrap().path(), "notes/renamed.md");
}

#[test]
fn ac2_rollback_of_the_remote_head_is_refused() {
    let (mut remote, mut a, mut b) = two_devices();
    let first = a.tip(DOC).unwrap().clone();
    a.edit(DOC, b"second\n").unwrap();
    sync(&mut a, &mut remote);
    sync(&mut b, &mut remote);
    // The server replays the old head.
    remote.force_head(DOC, Some(first.clone()));
    b.edit(DOC, b"third\n").unwrap();
    let before = b.tip(DOC).cloned();
    match b.sync(&mut remote) {
        Err(SyncError::RollbackOrDivergence { remote_head, .. }) => {
            assert_eq!(remote_head, Some(first))
        }
        other => panic!("expected rollback error, got {other:?}"),
    }
    assert_eq!(b.tip(DOC).cloned(), before);
    assert_eq!(text(&b, DOC), "third\n");
    // A vanished head is also a rollback.
    remote.force_head(DOC, None);
    assert!(matches!(
        b.sync(&mut remote),
        Err(SyncError::RollbackOrDivergence { .. })
    ));
}

#[test]
fn ac2_tampered_revision_is_refused() {
    let (mut remote, mut a, mut b) = two_devices();
    let id = a.edit(DOC, b"real\n").unwrap();
    sync(&mut a, &mut remote);
    let mut bad = remote.peek_revision(&id).unwrap().clone();
    bad.state = DocState::Tombstone {
        path: "gone.md".into(),
    };
    remote.force_revision(bad);
    assert!(matches!(
        b.sync(&mut remote),
        Err(SyncError::Corrupt { .. })
    ));
    assert_eq!(text(&b, DOC), BASE);
}

// ---------- AC2: interrupted blob uploads ----------

#[test]
fn ac2_interrupted_blob_upload_never_becomes_a_head() {
    let (mut remote, mut a, mut b) = two_devices();
    let big = "x".repeat(10_000) + "\n";
    let id = a.edit(DOC, big.as_bytes()).unwrap();
    let blob = a.revision(&id).unwrap().state.blob().unwrap().clone();
    remote.inject(RemoteOp::PutBlob, RemoteFault::Interrupt);
    assert_eq!(
        a.sync(&mut remote),
        Err(SyncError::Remote(RemoteError::Unavailable))
    );
    assert!(remote.is_staged_only(&blob));
    assert!(remote.peek_revision(&id).is_none());
    assert_ne!(remote.peek_head(DOC), Some(&id));
    // A partial blob cannot be finalized under the full digest.
    assert!(remote.put_blob(&blob, &big.as_bytes()[..5000]).is_err());
    // Other devices still see the old head and keep working.
    sync(&mut b, &mut remote);
    assert_eq!(text(&b, DOC), BASE);
    // Retry resumes and publishes.
    sync(&mut a, &mut remote);
    assert_eq!(remote.peek_head(DOC), Some(&id));
    assert!(!remote.is_staged_only(&blob));
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&b, DOC), big);
}

#[test]
fn ac2_head_cannot_name_an_unverified_blob() {
    let (mut remote, mut a, _b) = two_devices();
    let head = a.tip(DOC).unwrap().clone();
    let id = a.edit(DOC, b"never uploaded\n").unwrap();
    let rev = a.revision(&id).unwrap().clone();
    remote.put_revision(&rev).unwrap();
    assert_eq!(
        remote.compare_and_swap(DOC, Some(&head), &id),
        Err(RemoteError::Rejected("blob not verified"))
    );
    let wrong = BlobRef::of(b"other");
    assert!(remote.put_blob(&wrong, b"never uploaded\n").is_err());
}

#[test]
fn text_merge_is_exposed() {
    assert!(matches!(
        merge_text(b"a\nb\nc\n", b"A\nb\nc\n", b"a\nb\nC\n"),
        markright_core::sync::revisions::TextMerge::Clean(_)
    ));
}

// ---------- randomized ----------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[derive(Default)]
struct Stats {
    merges: usize,
    conflicts: usize,
    faults: u64,
    cas_conflicts: u64,
}

const DOCS: [&str; 2] = [DOC, DOC2];

fn restore_source(r: &Replica, doc: &str) -> Option<RevisionId> {
    if let Some(Conflict::EditDelete { edited, .. }) = r
        .conflicts(doc)
        .iter()
        .find(|c| matches!(c, Conflict::EditDelete { .. }))
    {
        return Some(edited.clone());
    }
    let mut cur = r.tip(doc).cloned();
    while let Some(id) = cur {
        let rev = r.revision(&id)?;
        if !rev.state.is_tombstone() {
            return Some(id);
        }
        cur = rev.parent.clone();
    }
    None
}

/// Replace, remove or insert one line. Returns the new text, whether `tag`
/// was written, and the line removed, if any.
fn random_edit(rng: &mut Rng, current: &str, tag: &str) -> (String, bool, Option<String>) {
    let mut lines: Vec<String> = current.lines().map(|l| format!("{l}\n")).collect();
    let i = rng.below(lines.len() + 1);
    let (written, removed) = match rng.below(3) {
        0 if i < lines.len() => (
            true,
            Some(std::mem::replace(&mut lines[i], format!("{tag}\n"))),
        ),
        1 if i < lines.len() && lines.len() > 2 => (false, Some(lines.remove(i))),
        _ => {
            lines.insert(i, format!("{tag}\n"));
            (true, None)
        }
    };
    (
        lines.concat(),
        written,
        removed.map(|l| l.trim_end().to_owned()),
    )
}

fn lines_of(bytes: Option<&[u8]>) -> Vec<String> {
    bytes
        .map(|b| {
            String::from_utf8_lossy(b)
                .lines()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn run_seed(seed: u64, trace: &mut Vec<String>, stats: &mut Stats) {
    let mut rng = Rng(seed);
    let mut remote = MemoryRemote::new();
    let mut devices: Vec<Replica> = (0..3).map(|i| Replica::new(&format!("dev{i}"))).collect();
    let initial: String = (0..12).map(|i| format!("line {i}\n")).collect();
    devices[0]
        .create(DOC, "notes/a.md", initial.as_bytes())
        .unwrap();
    devices[1]
        .create(DOC2, "notes/b.mrk", initial.as_bytes())
        .unwrap();
    remote.random_faults(Some((seed ^ 0x5eed, 6)));
    // No last-writer-wins loss: every line an edit wrote must survive in the
    // final head or in a preserved conflict version, unless a device that
    // had seen it removed it or deleted the document.
    let mut written: Vec<(&str, String)> = Vec::new();
    let mut killed: std::collections::HashSet<(&str, String)> = Default::default();
    let mut n = 0;
    for step in 0..80 {
        let d = rng.below(devices.len());
        let doc = DOCS[rng.below(2)];
        let r = &mut devices[d];
        let op = rng.below(100);
        n += 1;
        let tag = format!("d{d}-s{step}-{n}");
        let line = if op < 40 {
            match r
                .content(doc)
                .map(|c| String::from_utf8(c.to_vec()).unwrap())
            {
                Some(cur) => {
                    let (next, wrote, removed) = random_edit(&mut rng, &cur, &tag);
                    if wrote {
                        written.push((doc, tag.clone()));
                    }
                    if let Some(l) = &removed {
                        killed.insert((doc, l.clone()));
                    }
                    format!(
                        "edit wrote={wrote} removed={removed:?} -> {:?}",
                        r.edit(doc, next.as_bytes())
                    )
                }
                None => "edit skipped (absent or deleted)".into(),
            }
        } else if op < 50 {
            match r.state(doc) {
                Some(DocState::Live { .. }) => {
                    format!("rename -> {:?}", r.rename(doc, &format!("p/{tag}.md")))
                }
                _ => "rename skipped".into(),
            }
        } else if op < 55 {
            match r.state(doc) {
                Some(DocState::Live { .. }) => {
                    for l in lines_of(r.content(doc)) {
                        killed.insert((doc, l));
                    }
                    format!("delete -> {:?}", r.delete(doc))
                }
                _ => "delete skipped".into(),
            }
        } else if op < 60 {
            match (r.state(doc), restore_source(r, doc)) {
                (Some(DocState::Tombstone { .. }), Some(src)) => {
                    format!("restore {src} -> {:?}", r.restore(doc, &src))
                }
                _ => "restore skipped".into(),
            }
        } else if op < 63 {
            // MRK-R18 AC3: GC at any point never takes a revision the
            // remote has not acknowledged, nor the current content.
            let pending: Vec<_> = DOCS.iter().flat_map(|d| r.unacknowledged(d)).collect();
            // Acknowledged: ancestors of each acknowledged head, walked on
            // the remote's own graph (independent of the replica's GC).
            let mut acked = std::collections::HashSet::new();
            let mut stack: Vec<RevisionId> = DOCS
                .iter()
                .filter_map(|d| r.acknowledged(d).cloned())
                .collect();
            while let Some(id) = stack.pop() {
                if let Some(v) = remote.peek_revision(&id)
                    && acked.insert(id.clone())
                {
                    stack.extend(v.parents().cloned());
                }
            }
            let unacked: Vec<_> = r
                .revisions()
                .map(|v| v.id.clone())
                .filter(|id| !acked.contains(id))
                .collect();
            let before: Vec<_> = DOCS
                .iter()
                .map(|d| r.content(d).map(<[u8]>::to_vec))
                .collect();
            let rep = r.collect_garbage(&GcPolicy {
                keep_history: rng.below(3),
            });
            for id in pending.iter().chain(&unacked) {
                assert!(r.revision(id).is_some(), "seed {seed}: GC took {id}");
            }
            let after: Vec<_> = DOCS
                .iter()
                .map(|d| r.content(d).map(<[u8]>::to_vec))
                .collect();
            assert_eq!(before, after, "seed {seed}: GC changed content");
            format!("gc -> {rep:?}")
        } else {
            match r.sync(&mut remote) {
                Ok(rep) => {
                    for o in rep.documents.values() {
                        if let DocOutcome::Merged { conflicts } = o {
                            stats.merges += 1;
                            stats.conflicts += conflicts;
                        }
                    }
                    format!("sync -> {:?}", rep.documents)
                }
                Err(
                    e @ (SyncError::Remote(RemoteError::Unavailable)
                    | SyncError::TooManyRaces { .. }),
                ) => {
                    format!("sync -> transient {e:?}")
                }
                Err(e) => {
                    trace.push(format!("step {step} dev{d}: sync -> FATAL {e:?}"));
                    panic!("seed {seed}: fatal sync error {e:?}");
                }
            }
        };
        trace.push(format!("step {step} dev{d} {doc:.8}: {line}"));
    }
    stats.faults += remote.faults;
    remote.random_faults(None);
    trace.push("quiesce: faults off, every device syncs 3 rounds".into());
    for round in 0..3 {
        for (i, r) in devices.iter_mut().enumerate() {
            let rep = r
                .sync(&mut remote)
                .unwrap_or_else(|e| panic!("seed {seed}: quiesce round {round} dev{i}: {e:?}"));
            for o in rep.documents.values() {
                if let DocOutcome::Merged { conflicts } = o {
                    stats.merges += 1;
                    stats.conflicts += conflicts;
                }
            }
            trace.push(format!("quiesce {round} dev{i}: {:?}", rep.documents));
        }
    }
    stats.cas_conflicts += remote.cas_conflicts;
    for doc in DOCS {
        let head = remote.peek_head(doc).cloned();
        assert!(head.is_some(), "seed {seed}: {doc} never published");
        let want = devices[0].state(doc).cloned();
        for r in &devices {
            assert_eq!(
                r.tip(doc),
                head.as_ref(),
                "seed {seed}: {} diverged on {doc}",
                r.device()
            );
            assert_eq!(r.state(doc).cloned(), want, "seed {seed}");
            assert_eq!(r.content(doc), devices[0].content(doc), "seed {seed}");
            assert!(r.unacknowledged(doc).is_empty(), "seed {seed}");
        }
        let r0 = &devices[0];
        let mut found: std::collections::HashSet<String> =
            lines_of(r0.content(doc)).into_iter().collect();
        for c in r0.conflicts(doc) {
            let p = remote
                .peek_revision(c.preserved())
                .expect("preserved revision on remote");
            if let Some(b) = p.state.blob() {
                assert!(
                    remote.peek_blob(b).is_some(),
                    "seed {seed}: preserved blob missing"
                );
            }
            found.extend(lines_of(r0.content_of(c.preserved())));
        }
        for (d, tag) in &written {
            if *d == doc && !killed.contains(&(doc, tag.clone())) {
                assert!(
                    found.contains(tag),
                    "seed {seed}: line {tag} of {doc} was lost (not in head or any open conflict)"
                );
            }
        }
    }
    let refs: Vec<&mut Replica> = devices.iter_mut().collect();
    assert_no_loss(&remote, &refs);
}

fn evidence_dir() -> PathBuf {
    std::env::var_os("MRK_SYNC_EVIDENCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sync-evidence"))
}

#[test]
fn ac1_ac2_randomized_devices_converge_without_loss() {
    let seeds: Vec<u64> = match std::env::var("MRK_SYNC_SEED") {
        Ok(s) => vec![s.parse().expect("MRK_SYNC_SEED is a number")],
        Err(_) => {
            let cases = std::env::var("MRK_SYNC_CASES")
                .ok()
                .and_then(|c| c.parse().ok())
                .unwrap_or(200u64);
            (0..cases).collect()
        }
    };
    let dir = evidence_dir();
    let mut stats = Stats::default();
    let mut failures = Vec::new();
    for &seed in &seeds {
        let mut trace = Vec::new();
        let result = catch_unwind(AssertUnwindSafe(|| run_seed(seed, &mut trace, &mut stats)));
        if let Err(e) = result {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("seed-{seed}.log"));
            let mut body = format!(
                "MRK-30 randomized sync failure\nseed: {seed}\npanic: {msg}\nreplay: MRK_SYNC_SEED={seed} cargo test --test sync_revisions\n\n"
            );
            for l in &trace {
                let _ = writeln!(body, "{l}");
            }
            std::fs::write(&path, body).unwrap();
            failures.push(format!("seed {seed}: {msg} (trace: {})", path.display()));
        }
    }
    let summary = format!(
        "seeds {} failed {} merges {} new-conflicts {} injected-faults {} cas-races {}",
        seeds.len(),
        failures.len(),
        stats.merges,
        stats.conflicts,
        stats.faults,
        stats.cas_conflicts
    );
    eprintln!("{summary}");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("last-run.txt"), format!("{summary}\n"));
    assert!(failures.is_empty(), "{summary}\n{}", failures.join("\n"));
    if seeds.len() > 50 {
        assert!(
            stats.merges > 0 && stats.conflicts > 0 && stats.faults > 0,
            "{summary}"
        );
    }
}
