//! MRK-R18 AC3 (MRK-76): conflict compare/resolve keeps recoverable
//! originals, and no unacknowledged revision is garbage-collected.
//! Transport-free, against the in-memory fake remote. The C ABI checks at
//! the end drive the same paths through `markright_revisions.h`.

use std::collections::HashSet;

use markright_core::sync::revisions::ffi::*;
use markright_core::sync::revisions::{
    Conflict, DocState, GcPolicy, LocalError, MemoryRemote, Remote, RemoteFault, RemoteOp, Replica,
    Resolution, RevisionId, SyncError,
};

const DOC: &str = "0123456789abcdef0123456789abcdef";
const BASE: &str = "# Title\nalpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\n";

fn text(r: &Replica, doc: &str) -> String {
    String::from_utf8(r.content(doc).expect("live").to_vec()).unwrap()
}

fn two_devices() -> (MemoryRemote, Replica, Replica) {
    let mut remote = MemoryRemote::new();
    let mut a = Replica::new("device-a");
    let mut b = Replica::new("device-b");
    a.create(DOC, "notes/plan.md", BASE.as_bytes()).unwrap();
    a.sync(&mut remote).unwrap();
    b.sync(&mut remote).unwrap();
    (remote, a, b)
}

fn converge(remote: &mut MemoryRemote, devices: &mut [&mut Replica]) {
    for _ in 0..3 {
        for d in devices.iter_mut() {
            d.sync(remote).unwrap();
        }
    }
    let head = remote.peek_head(DOC).cloned();
    for d in devices.iter() {
        assert_eq!(d.tip(DOC), head.as_ref(), "{}", d.device());
        assert!(d.unacknowledged(DOC).is_empty());
    }
}

/// A content conflict on both devices: A's edit won, B's is preserved.
fn content_conflict() -> (MemoryRemote, Replica, Replica, RevisionId, RevisionId) {
    let (mut remote, mut a, mut b) = two_devices();
    let rev_a = a
        .edit(DOC, BASE.replace("charlie", "charlie A").as_bytes())
        .unwrap();
    let rev_b = b
        .edit(DOC, BASE.replace("charlie", "charlie B").as_bytes())
        .unwrap();
    a.sync(&mut remote).unwrap();
    b.sync(&mut remote).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(a.conflicts(DOC).len(), 1);
    (remote, a, b, rev_a, rev_b)
}

/// Every revision named by `ids` is stored locally or is on the remote,
/// verified, reachable from the head.
fn assert_recoverable(remote: &MemoryRemote, r: &Replica, ids: &[&RevisionId]) {
    let reachable = remote.reachable(DOC);
    for id in ids {
        assert!(
            r.revision(id).is_some() || reachable.contains(id),
            "{id} lost"
        );
        let rev = remote.peek_revision(id).expect("on remote");
        if let Some(b) = rev.state.blob() {
            assert!(remote.peek_blob(b).is_some());
        }
    }
}

// ---------- compare ----------

#[test]
fn ac3_compare_shows_both_versions_and_the_base() {
    let (_remote, a, _b, rev_a, rev_b) = content_conflict();
    let c = a.conflicts(DOC)[0].clone();
    let cmp = a.compare(DOC, &c).unwrap();
    assert_eq!(
        cmp.current.as_deref(),
        Some(BASE.replace("charlie", "charlie A").as_bytes())
    );
    assert_eq!(
        cmp.other.as_deref(),
        Some(BASE.replace("charlie", "charlie B").as_bytes())
    );
    assert_eq!(cmp.base.as_deref(), Some(BASE.as_bytes()));
    assert_eq!(cmp.other_revision, rev_b);
    assert_eq!(Some(&cmp.current_revision), a.tip(DOC));
    assert_eq!(cmp.current_path, "notes/plan.md");
    assert_eq!(cmp.other_path, "notes/plan.md");
    assert!(matches!(c, Conflict::Content { ref kept, .. } if *kept == rev_a));
}

#[test]
fn ac3_compare_refuses_a_closed_conflict() {
    let (_remote, mut a, _b, _, _) = content_conflict();
    let c = a.conflicts(DOC)[0].clone();
    a.resolve_with(DOC, &c, Resolution::KeepCurrent).unwrap();
    assert_eq!(a.compare(DOC, &c), Err(LocalError::UnknownConflict));
    assert_eq!(
        a.resolve_with(DOC, &c, Resolution::TakeOther),
        Err(LocalError::UnknownConflict)
    );
}

// ---------- resolve ----------

#[test]
fn ac3_take_other_keeps_both_originals_recoverable() {
    let (mut remote, mut a, mut b, rev_a, rev_b) = content_conflict();
    let c = a.conflicts(DOC)[0].clone();
    let before = a.tip(DOC).cloned().unwrap();
    let resolved = a.resolve_with(DOC, &c, Resolution::TakeOther).unwrap();
    assert_eq!(
        a.revision(&resolved).unwrap().parent.as_ref(),
        Some(&before)
    );
    assert_eq!(text(&a, DOC), BASE.replace("charlie", "charlie B"));
    assert!(a.conflicts(DOC).is_empty());
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&b, DOC), BASE.replace("charlie", "charlie B"));
    assert!(b.conflicts(DOC).is_empty());
    // Both originals: still whole on both devices and on the remote.
    for r in [&a, &b] {
        assert_eq!(
            r.content_of(&rev_a).unwrap(),
            BASE.replace("charlie", "charlie A").as_bytes()
        );
        assert_eq!(
            r.content_of(&rev_b).unwrap(),
            BASE.replace("charlie", "charlie B").as_bytes()
        );
    }
    assert_recoverable(&remote, &a, &[&rev_a, &rev_b]);
}

#[test]
fn ac3_merged_resolution_and_keep_current() {
    let (mut remote, mut a, mut b, rev_a, rev_b) = content_conflict();
    let c = a.conflicts(DOC)[0].clone();
    let merged = BASE.replace("charlie", "charlie A and B");
    a.resolve_with(DOC, &c, Resolution::Merged(merged.clone().into_bytes()))
        .unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&b, DOC), merged);
    assert_recoverable(&remote, &b, &[&rev_a, &rev_b]);

    let (mut remote, mut a, mut b, rev_a, rev_b) = content_conflict();
    let c = b.conflicts(DOC)[0].clone();
    b.resolve_with(DOC, &c, Resolution::KeepCurrent).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&a, DOC), BASE.replace("charlie", "charlie A"));
    assert!(a.conflicts(DOC).is_empty());
    assert_recoverable(&remote, &a, &[&rev_a, &rev_b]);
}

#[test]
fn ac3_rename_conflict_take_other_path() {
    let (mut remote, mut a, mut b) = two_devices();
    a.rename(DOC, "notes/a.md").unwrap();
    b.rename(DOC, "notes/b.md").unwrap();
    a.sync(&mut remote).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    let c = a.conflicts(DOC)[0].clone();
    let cmp = a.compare(DOC, &c).unwrap();
    assert_eq!(cmp.current_path, "notes/a.md");
    assert_eq!(cmp.other_path, "notes/b.md");
    a.resolve_with(DOC, &c, Resolution::TakeOther).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(b.state(DOC).unwrap().path(), "notes/b.md");
    assert_eq!(text(&b, DOC), BASE);
}

#[test]
fn ac3_edit_delete_take_other_restores_the_edit() {
    let (mut remote, mut a, mut b) = two_devices();
    a.delete(DOC).unwrap();
    let edited = b.edit(DOC, b"kept edit\n").unwrap();
    a.sync(&mut remote).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert!(a.state(DOC).unwrap().is_tombstone());
    let c = a.conflicts(DOC)[0].clone();
    let cmp = a.compare(DOC, &c).unwrap();
    assert_eq!(cmp.current, None);
    assert_eq!(cmp.other.as_deref(), Some(&b"kept edit\n"[..]));
    assert_eq!(cmp.other_revision, edited);
    a.resolve_with(DOC, &c, Resolution::TakeOther).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&b, DOC), "kept edit\n");
    assert!(b.conflicts(DOC).is_empty());
}

#[test]
fn ac3_edit_delete_merged_and_keep_current() {
    // Merged content on a tombstone brings the document back.
    let (mut remote, mut a, mut b) = two_devices();
    a.delete(DOC).unwrap();
    let edited = b.edit(DOC, b"edit\n").unwrap();
    a.sync(&mut remote).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    let c = a.conflicts(DOC)[0].clone();
    a.resolve_with(DOC, &c, Resolution::Merged(b"merged\n".to_vec()))
        .unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert_eq!(text(&b, DOC), "merged\n");
    assert_recoverable(&remote, &b, &[&edited]);

    // Keeping the delete leaves a tombstone; the edit stays recoverable.
    let (mut remote, mut a, mut b) = two_devices();
    a.delete(DOC).unwrap();
    let edited = b.edit(DOC, b"edit\n").unwrap();
    a.sync(&mut remote).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    let c = a.conflicts(DOC)[0].clone();
    a.resolve_with(DOC, &c, Resolution::KeepCurrent).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    assert!(b.state(DOC).unwrap().is_tombstone());
    assert_eq!(b.content_of(&edited).unwrap(), b"edit\n");
}

// ---------- garbage collection ----------

const AGGRESSIVE: GcPolicy = GcPolicy { keep_history: 0 };

#[test]
fn ac3_gc_never_collects_unacknowledged_local_edits() {
    let (mut remote, mut a, _b) = two_devices();
    for i in 0..6 {
        a.edit(DOC, format!("offline {i}\n").as_bytes()).unwrap();
    }
    let pending = a.unacknowledged(DOC);
    assert_eq!(pending.len(), 6);
    let report = a.collect_garbage(&AGGRESSIVE);
    assert_eq!(report.revisions, 0, "only the acknowledged head exists");
    for id in &pending {
        assert!(a.revision(id).is_some(), "{id} collected");
        assert!(a.content_of(id).is_some(), "{id} content collected");
    }
    a.sync(&mut remote).unwrap();
    // Now acknowledged: history beyond the head may go.
    let report = a.collect_garbage(&AGGRESSIVE);
    assert!(report.revisions >= 6, "{report:?}");
    assert_eq!(text(&a, DOC), "offline 5\n");
    for id in &pending[..5] {
        assert!(a.is_pruned(id));
    }
}

#[test]
fn ac3_gc_keeps_uploads_whose_head_move_failed() {
    let (mut remote, mut a, _b) = two_devices();
    let rev = a.edit(DOC, b"uploaded, head not moved\n").unwrap();
    remote.inject(RemoteOp::CompareAndSwap, RemoteFault::Fail);
    assert!(a.sync(&mut remote).is_err());
    assert!(remote.peek_revision(&rev).is_some(), "uploaded");
    // Uploaded, so not pending upload, but the head never moved to it:
    // it is not acknowledged, and GC must keep it.
    assert!(!a.unacknowledged(DOC).contains(&rev));
    assert_ne!(a.acknowledged(DOC), Some(&rev));
    a.collect_garbage(&AGGRESSIVE);
    assert!(a.revision(&rev).is_some());
    assert_eq!(text(&a, DOC), "uploaded, head not moved\n");
    a.sync(&mut remote).unwrap();
    assert_eq!(remote.peek_head(DOC), Some(&rev));
}

#[test]
fn ac3_gc_keeps_fetched_revisions_of_an_unfinished_sync() {
    let (mut remote, mut a, mut b) = two_devices();
    let theirs = b.edit(DOC, b"from b\n").unwrap();
    b.sync(&mut remote).unwrap();
    let ours = a.edit(DOC, b"from a\n").unwrap();
    // The merge is made locally, then publishing it fails.
    remote.inject(RemoteOp::CompareAndSwap, RemoteFault::Fail);
    assert!(a.sync(&mut remote).is_err());
    a.collect_garbage(&AGGRESSIVE);
    for id in a.unacknowledged(DOC) {
        assert!(a.revision(&id).is_some());
    }
    assert!(a.revision(&ours).is_some());
    assert!(a.revision(&theirs).is_some());
    converge(&mut remote, &mut [&mut a, &mut b]);
}

#[test]
fn ac3_gc_keeps_the_originals_of_an_open_conflict() {
    let (mut remote, mut a, mut b, rev_a, rev_b) = content_conflict();
    let c = a.conflicts(DOC)[0].clone();
    let Conflict::Content { base, .. } = &c else {
        panic!()
    };
    let base = base.clone().unwrap();
    // Push the conflict deep into acknowledged history.
    for i in 0..5 {
        a.edit(
            DOC,
            format!("{}{i}\n", BASE.replace("charlie", "charlie A")).as_bytes(),
        )
        .unwrap();
        converge(&mut remote, &mut [&mut a, &mut b]);
    }
    assert_eq!(a.conflicts(DOC).len(), 1, "edits keep the conflict open");
    for r in [&mut a, &mut b] {
        r.collect_garbage(&AGGRESSIVE);
        for id in [&rev_a, &rev_b, &base] {
            assert!(r.content_of(id).is_some(), "{id} collected while open");
        }
        let cmp = r.compare(DOC, &c).unwrap();
        assert!(cmp.other.is_some() && cmp.base.is_some());
    }
    // Resolved and acknowledged: now the originals may be collected, and
    // they stay recoverable from the remote.
    a.resolve_with(DOC, &c, Resolution::KeepCurrent).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    a.collect_garbage(&AGGRESSIVE);
    assert!(a.is_pruned(&rev_b));
    assert_eq!(a.content_of(&rev_b), None);
    a.recover(&mut remote, &rev_b).unwrap();
    assert_eq!(
        a.content_of(&rev_b).unwrap(),
        BASE.replace("charlie", "charlie B").as_bytes()
    );
    assert!(!a.is_pruned(&rev_b));
}

#[test]
fn ac3_gc_keeps_history_by_policy() {
    let (mut remote, mut a, _b) = two_devices();
    let mut ids = Vec::new();
    for i in 0..10 {
        ids.push(a.edit(DOC, format!("v{i}\n").as_bytes()).unwrap());
        a.sync(&mut remote).unwrap();
    }
    a.collect_garbage(&GcPolicy { keep_history: 3 });
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(a.revision(id).is_some(), i >= 6, "v{i}");
    }
}

#[test]
fn ac3_sync_after_gc_still_merges_and_refuses_rollback() {
    let (mut remote, mut a, mut b) = two_devices();
    let mut old = Vec::new();
    for i in 0..4 {
        old.push(a.edit(DOC, format!("{BASE}tail {i}\n").as_bytes()).unwrap());
        converge(&mut remote, &mut [&mut a, &mut b]);
    }
    for r in [&mut a, &mut b] {
        assert!(r.collect_garbage(&AGGRESSIVE).revisions > 0);
    }
    // Offline edits on both sides after GC still three-way merge.
    let cur = text(&a, DOC);
    a.edit(DOC, cur.replace("alpha", "alpha A").as_bytes())
        .unwrap();
    b.edit(DOC, cur.replace("foxtrot", "foxtrot B").as_bytes())
        .unwrap();
    a.sync(&mut remote).unwrap();
    converge(&mut remote, &mut [&mut a, &mut b]);
    let t = text(&a, DOC);
    assert!(t.contains("alpha A") && t.contains("foxtrot B"), "{t}");
    assert!(a.conflicts(DOC).is_empty());
    // A rollback to a collected revision is still refused.
    remote.force_head(DOC, Some(old[0].clone()));
    assert!(matches!(
        a.sync(&mut remote),
        Err(SyncError::RollbackOrDivergence { .. })
    ));
}

#[test]
fn ac3_recover_verifies_and_refuses_unknown_revisions() {
    let (mut remote, mut a, _b) = two_devices();
    let first = a.tip(DOC).cloned().unwrap();
    a.edit(DOC, b"next\n").unwrap();
    a.sync(&mut remote).unwrap();
    a.collect_garbage(&AGGRESSIVE);
    assert!(a.is_pruned(&first));
    // Recovering something never stored here is refused.
    let mut stranger = Replica::new("stranger");
    let other = stranger.create(DOC, "x.md", b"x").unwrap();
    assert!(matches!(
        a.recover(&mut remote, &other),
        Err(SyncError::Corrupt { .. })
    ));
    // A transient failure leaves it pruned; a retry recovers it.
    remote.inject(RemoteOp::Read, RemoteFault::Fail);
    assert!(a.recover(&mut remote, &first).is_err());
    assert!(a.is_pruned(&first));
    a.recover(&mut remote, &first).unwrap();
    assert_eq!(a.content_of(&first).unwrap(), BASE.as_bytes());
    assert!(matches!(
        a.revision(&first).unwrap().state,
        DocState::Live { .. }
    ));
    let _ = remote.documents();
}

// ---------- C ABI ----------

struct Handle(*mut MrkReplica);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { mrk_replica_free(self.0) }
    }
}

fn s(v: &str) -> (*const u8, usize) {
    (v.as_ptr(), v.len())
}

unsafe fn abi_content(r: *mut MrkReplica) -> Vec<u8> {
    let mut out = std::ptr::null_mut();
    let (d, dl) = s(DOC);
    assert_eq!(
        unsafe { mrk_replica_content(r, d, dl, &mut out) },
        MRK_REV_OK
    );
    let v = unsafe { std::slice::from_raw_parts(mrk_bytes_data(out), mrk_bytes_len(out)) }.to_vec();
    unsafe { mrk_bytes_free(out) };
    v
}

unsafe fn part(c: *const MrkComparison, p: u32) -> Option<Vec<u8>> {
    let mut data = std::ptr::null();
    let mut len = 0;
    if unsafe { mrk_comparison_part(c, p, &mut data, &mut len) } {
        Some(unsafe { std::slice::from_raw_parts(data, len) }.to_vec())
    } else {
        None
    }
}

#[test]
fn ac3_c_abi_compare_resolve_and_gc() {
    unsafe {
        assert_eq!(mrk_rev_abi_version(), MRK_REV_ABI_VERSION);
        let remote = mrk_memory_remote_new();
        let (da, dal) = s("device-a");
        let (db, dbl) = s("device-b");
        let a = Handle(mrk_replica_new(da, dal));
        let b = Handle(mrk_replica_new(db, dbl));
        assert!(mrk_replica_new(std::ptr::null(), 0).is_null());
        let (d, dl) = s(DOC);
        let (p, pl) = s("notes/plan.md");
        let (c, cl) = s(BASE);
        assert_eq!(mrk_replica_create(a.0, d, dl, p, pl, c, cl), MRK_REV_OK);
        assert_eq!(
            mrk_replica_create(a.0, d, dl, p, pl, c, cl),
            MRK_REV_ALREADY_EXISTS
        );
        assert_eq!(mrk_replica_sync(a.0, remote), MRK_REV_OK);
        assert_eq!(mrk_replica_sync(b.0, remote), MRK_REV_OK);
        let ta = BASE.replace("charlie", "charlie A");
        let tb = BASE.replace("charlie", "charlie B");
        assert_eq!(
            mrk_replica_edit(a.0, d, dl, ta.as_ptr(), ta.len()),
            MRK_REV_OK
        );
        assert_eq!(
            mrk_replica_edit(b.0, d, dl, tb.as_ptr(), tb.len()),
            MRK_REV_OK
        );
        assert_eq!(mrk_replica_unacknowledged_count(b.0, d, dl), 1);
        // GC through the ABI never takes the unacknowledged edit.
        let mut rep = MrkGcReport::default();
        assert_eq!(mrk_replica_collect_garbage(b.0, 0, &mut rep), MRK_REV_OK);
        assert_eq!(mrk_replica_unacknowledged_count(b.0, d, dl), 1);
        assert_eq!(abi_content(b.0), tb.as_bytes());
        assert_eq!(mrk_replica_sync(a.0, remote), MRK_REV_OK);
        assert_eq!(mrk_replica_sync(b.0, remote), MRK_REV_OK);
        assert_eq!(mrk_replica_sync(a.0, remote), MRK_REV_OK);
        assert_eq!(mrk_replica_conflict_count(a.0, d, dl), 1);
        assert!(!mrk_replica_is_deleted(a.0, d, dl));

        let mut cmp = std::ptr::null_mut();
        assert_eq!(
            mrk_replica_compare(a.0, d, dl, 1, &mut cmp),
            MRK_REV_UNKNOWN_CONFLICT
        );
        assert!(cmp.is_null());
        assert_eq!(mrk_replica_compare(a.0, d, dl, 0, &mut cmp), MRK_REV_OK);
        assert_eq!(mrk_comparison_kind(cmp), MRK_CONFLICT_CONTENT);
        assert_eq!(part(cmp, MRK_PART_CURRENT).unwrap(), ta.as_bytes());
        assert_eq!(part(cmp, MRK_PART_OTHER).unwrap(), tb.as_bytes());
        assert_eq!(part(cmp, MRK_PART_BASE).unwrap(), BASE.as_bytes());
        assert_eq!(part(cmp, MRK_PART_OTHER_PATH).unwrap(), b"notes/plan.md");
        assert_eq!(part(cmp, 99), None);
        let other = part(cmp, MRK_PART_OTHER_REVISION).unwrap();
        let current = part(cmp, MRK_PART_CURRENT_REVISION).unwrap();
        assert_eq!(current.len(), 32);
        mrk_comparison_free(cmp);

        // A stale expected revision changes nothing.
        let stale = "00000000000000000000000000000000";
        assert_eq!(
            mrk_replica_resolve(
                a.0,
                d,
                dl,
                0,
                stale.as_ptr(),
                stale.len(),
                MRK_RESOLVE_TAKE_OTHER,
                std::ptr::null(),
                0
            ),
            MRK_REV_UNKNOWN_CONFLICT
        );
        assert_eq!(
            mrk_replica_resolve(
                a.0,
                d,
                dl,
                0,
                other.as_ptr(),
                other.len(),
                9,
                std::ptr::null(),
                0
            ),
            MRK_REV_INVALID_ARGUMENT
        );
        let merged = BASE.replace("charlie", "charlie A+B");
        assert_eq!(
            mrk_replica_resolve(
                a.0,
                d,
                dl,
                0,
                other.as_ptr(),
                other.len(),
                MRK_RESOLVE_MERGED,
                merged.as_ptr(),
                merged.len()
            ),
            MRK_REV_OK
        );
        assert_eq!(mrk_replica_conflict_count(a.0, d, dl), 0);
        assert_eq!(abi_content(a.0), merged.as_bytes());
        // The other original is still readable after the resolution.
        let mut orig = std::ptr::null_mut();
        assert_eq!(
            mrk_replica_revision_content(a.0, other.as_ptr(), other.len(), &mut orig),
            MRK_REV_OK
        );
        assert_eq!(
            std::slice::from_raw_parts(mrk_bytes_data(orig), mrk_bytes_len(orig)),
            tb.as_bytes()
        );
        mrk_bytes_free(orig);
        for _ in 0..2 {
            assert_eq!(mrk_replica_sync(a.0, remote), MRK_REV_OK);
            assert_eq!(mrk_replica_sync(b.0, remote), MRK_REV_OK);
        }
        assert_eq!(abi_content(b.0), merged.as_bytes());
        // Acknowledged now: GC may collect the original; recover brings it back.
        assert_eq!(mrk_replica_collect_garbage(a.0, 0, &mut rep), MRK_REV_OK);
        assert!(rep.revisions > 0);
        let mut gone = std::ptr::null_mut();
        assert_eq!(
            mrk_replica_revision_content(a.0, other.as_ptr(), other.len(), &mut gone),
            MRK_REV_NOT_RECOVERABLE
        );
        assert!(gone.is_null());
        assert_eq!(
            mrk_replica_recover(a.0, remote, other.as_ptr(), other.len()),
            MRK_REV_OK
        );
        assert_eq!(
            mrk_replica_revision_content(a.0, other.as_ptr(), other.len(), &mut gone),
            MRK_REV_OK
        );
        mrk_bytes_free(gone);
        // Invalid UTF-8 and null handles are refused, never repaired.
        let bad = [0xffu8, 0xfe];
        assert_eq!(
            mrk_replica_edit(a.0, bad.as_ptr(), bad.len(), c, cl),
            MRK_REV_INVALID_ARGUMENT
        );
        assert_eq!(
            mrk_replica_edit(std::ptr::null_mut(), d, dl, c, cl),
            MRK_REV_INVALID_ARGUMENT
        );
        assert_eq!(mrk_replica_conflict_count(std::ptr::null(), d, dl), 0);
        assert!(
            !std::ffi::CStr::from_ptr(mrk_rev_status_message(MRK_REV_DIVERGED))
                .to_bytes()
                .is_empty()
        );
        mrk_bytes_free(std::ptr::null_mut());
        mrk_comparison_free(std::ptr::null_mut());
        mrk_memory_remote_free(remote);
    }
}

#[test]
fn ac3_c_header_matches_the_core() {
    let header = include_str!("../../bridge/apple/include/markright_revisions.h");
    let consts: &[(&str, i64)] = &[
        ("MRK_REV_ABI_VERSION", MRK_REV_ABI_VERSION as i64),
        ("MRK_REV_OK", MRK_REV_OK as i64),
        ("MRK_REV_INVALID_ARGUMENT", MRK_REV_INVALID_ARGUMENT as i64),
        ("MRK_REV_UNKNOWN_DOCUMENT", MRK_REV_UNKNOWN_DOCUMENT as i64),
        ("MRK_REV_UNKNOWN_CONFLICT", MRK_REV_UNKNOWN_CONFLICT as i64),
        ("MRK_REV_DELETED", MRK_REV_DELETED as i64),
        ("MRK_REV_NOT_RECOVERABLE", MRK_REV_NOT_RECOVERABLE as i64),
        ("MRK_REV_ALREADY_EXISTS", MRK_REV_ALREADY_EXISTS as i64),
        (
            "MRK_REV_REMOTE_UNAVAILABLE",
            MRK_REV_REMOTE_UNAVAILABLE as i64,
        ),
        ("MRK_REV_DIVERGED", MRK_REV_DIVERGED as i64),
        ("MRK_REV_CORRUPT", MRK_REV_CORRUPT as i64),
        ("MRK_REV_INTERNAL", MRK_REV_INTERNAL as i64),
        ("MRK_REV_NOT_DELETED", MRK_REV_NOT_DELETED as i64),
        ("MRK_CONFLICT_CONTENT", MRK_CONFLICT_CONTENT as i64),
        ("MRK_CONFLICT_RENAME", MRK_CONFLICT_RENAME as i64),
        ("MRK_CONFLICT_EDIT_DELETE", MRK_CONFLICT_EDIT_DELETE as i64),
        ("MRK_RESOLVE_KEEP_CURRENT", MRK_RESOLVE_KEEP_CURRENT as i64),
        ("MRK_RESOLVE_TAKE_OTHER", MRK_RESOLVE_TAKE_OTHER as i64),
        ("MRK_RESOLVE_MERGED", MRK_RESOLVE_MERGED as i64),
        ("MRK_PART_CURRENT", MRK_PART_CURRENT as i64),
        ("MRK_PART_OTHER", MRK_PART_OTHER as i64),
        ("MRK_PART_BASE", MRK_PART_BASE as i64),
        ("MRK_PART_CURRENT_PATH", MRK_PART_CURRENT_PATH as i64),
        ("MRK_PART_OTHER_PATH", MRK_PART_OTHER_PATH as i64),
        ("MRK_PART_OTHER_REVISION", MRK_PART_OTHER_REVISION as i64),
        (
            "MRK_PART_CURRENT_REVISION",
            MRK_PART_CURRENT_REVISION as i64,
        ),
    ];
    let mut seen = HashSet::new();
    for (name, value) in consts {
        let line = format!("#define {name} {value}\n");
        assert!(header.contains(&line), "header lacks `{}`", line.trim());
        assert!(seen.insert(*name));
    }
    for f in [
        "mrk_rev_abi_version",
        "mrk_rev_status_message",
        "mrk_replica_new",
        "mrk_replica_free",
        "mrk_memory_remote_new",
        "mrk_memory_remote_free",
        "mrk_replica_create",
        "mrk_replica_edit",
        "mrk_replica_delete",
        "mrk_replica_rename",
        "mrk_replica_sync",
        "mrk_replica_conflict_count",
        "mrk_replica_unacknowledged_count",
        "mrk_replica_is_deleted",
        "mrk_replica_content",
        "mrk_replica_revision_content",
        "mrk_bytes_data",
        "mrk_bytes_len",
        "mrk_bytes_free",
        "mrk_replica_compare",
        "mrk_comparison_kind",
        "mrk_comparison_part",
        "mrk_comparison_free",
        "mrk_replica_resolve",
        "mrk_replica_collect_garbage",
        "mrk_replica_recover",
    ] {
        assert!(header.contains(&format!("{f}(")), "header lacks {f}");
    }
}
