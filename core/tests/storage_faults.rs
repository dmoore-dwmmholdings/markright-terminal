//! MRK-R6.AC2 fault injection: disk full, permission loss and I/O failure
//! at every file-system step of every storage operation. The invariant is
//! the same everywhere: a failed operation leaves the user's files exactly
//! as they were, a successful one leaves them exactly as a clean run does,
//! and unsaved edits stay in the session (and, where the disk allows, in
//! the recovery journal).

mod common;

use std::sync::Arc;

use common::{TempDir, snapshot, user_files};
use markright_core::DocumentKind;
use markright_core::storage::{
    Collection, DocumentSession, Fault, FaultFs, InjectedError, Op, SessionStatus, StorageError,
    StorageErrorKind as K,
};

type Files = Vec<(String, Vec<u8>)>;

fn fault_collection(dir: &TempDir) -> (Arc<FaultFs>, Collection) {
    let fs = Arc::new(FaultFs::new());
    let c = Collection::open(fs.clone(), dir.path()).unwrap();
    (fs, c)
}

fn expected_kind(e: InjectedError) -> K {
    match e {
        InjectedError::DiskFull => K::DiskFull,
        InjectedError::PermissionDenied => K::PermissionDenied,
        InjectedError::Io => K::Io,
    }
}

fn has_staging(root: &std::path::Path) -> bool {
    snapshot(root).iter().any(|(p, _)| p.contains(".mrk-tmp-"))
}

/// Run `action` once cleanly, then once per file-system call it makes with
/// that call failing, for each injected error kind.
fn sweep<S>(
    label: &str,
    setup: impl Fn(&TempDir, &Collection) -> S,
    action: impl Fn(&Collection, &mut S) -> Result<(), StorageError>,
    check: impl Fn(&Collection, &S, &Result<(), StorageError>),
) -> usize {
    let (before, after, ops): (Files, Files, Vec<Op>) = {
        let dir = TempDir::new(label);
        let (fs, c) = fault_collection(&dir);
        let mut s = setup(&dir, &c);
        let before = user_files(dir.path());
        let start = fs.log().len();
        action(&c, &mut s).unwrap_or_else(|e| panic!("{label}: clean run failed: {e}"));
        check(&c, &s, &Ok(()));
        let ops = fs.log()[start..].iter().map(|(op, _)| *op).collect();
        (before, user_files(dir.path()), ops)
    };
    assert_ne!(before, after, "{label}: the action must change something");
    let mut runs = 0;
    for (i, op) in ops.iter().enumerate() {
        let skip = ops[..i].iter().filter(|o| *o == op).count();
        for err in [
            InjectedError::DiskFull,
            InjectedError::PermissionDenied,
            InjectedError::Io,
        ] {
            let dir = TempDir::new(label);
            let (fs, c) = fault_collection(&dir);
            let mut s = setup(&dir, &c);
            fs.inject(Fault::new(*op, err).after(skip));
            let result = action(&c, &mut s);
            fs.clear();
            let mut now = user_files(dir.path());
            if *op == Op::RemoveFile {
                // Cleanup of the staged temp failed after the publish: the
                // leftover is reported by `scan` (see below), never deleted.
                now.retain(|(p, _)| !p.contains(".mrk-tmp-"));
            }
            let at = format!("{label}: {err:?} at call {i} ({op:?})");
            match &result {
                Err(e) => {
                    assert_eq!(now, before, "{at}: failed operation changed user files");
                    if e.kind != K::NotFound && e.kind != K::Conflict {
                        assert_eq!(e.kind, expected_kind(err), "{at}: {e}");
                    }
                    assert!(!e.message().is_empty());
                }
                Ok(()) => assert_eq!(now, after, "{at}: success differs from a clean run"),
            }
            if *op != Op::RemoveFile {
                assert!(!has_staging(dir.path()), "{at}: staging file left behind");
            }
            check(&c, &s, &result);
            runs += 1;
        }
    }
    runs
}

#[test]
fn save_survives_a_failure_at_every_step() {
    let runs = sweep(
        "save",
        |_, c| {
            let mut s =
                DocumentSession::create(c, "", Some("Doc"), DocumentKind::Markright, b"original\n")
                    .unwrap();
            s.edit(c, b"edited \xe2\x9c\x93\n".to_vec()).unwrap();
            s
        },
        |c, s| s.save(c),
        |c, s, r| {
            assert_eq!(
                s.text(),
                b"edited \xe2\x9c\x93\n",
                "edits kept in the session"
            );
            match r {
                Ok(()) => assert_eq!(s.status(), &SessionStatus::Saved),
                Err(e) => {
                    assert_eq!(s.status(), &SessionStatus::SaveFailed(e.clone()));
                    let j = c.journal_entry("Doc.mrk").unwrap().expect("journal kept");
                    assert_eq!(j.text, s.text());
                    assert_eq!(j.baseline.as_deref(), Some(&b"original\n"[..]));
                }
            }
        },
    );
    assert!(runs >= 15, "{runs}");
}

#[test]
fn create_document_survives_a_failure_at_every_step() {
    sweep(
        "create",
        |_, _| (),
        |c, _| {
            c.create_document("", None, DocumentKind::Markright, b"new")
                .map(|_| ())
        },
        |_, _, _| {},
    );
}

#[test]
fn rename_and_move_survive_a_failure_at_every_step() {
    sweep(
        "rename",
        |_, c| {
            c.create_document("", Some("A"), DocumentKind::Markdown, b"a")
                .unwrap();
        },
        |c, _| c.rename_document("A.md", "B.md").map(|_| ()),
        |_, _, _| {},
    );
    sweep(
        "move",
        |_, c| {
            c.create_folder("F").unwrap();
            c.create_document("", Some("A"), DocumentKind::Markdown, b"a")
                .unwrap();
        },
        |c, _| c.move_document("A.md", "F").map(|_| ()),
        |_, _, _| {},
    );
}

#[test]
fn delete_and_restore_survive_a_failure_at_every_step() {
    sweep(
        "delete",
        |_, c| {
            c.create_document("", Some("A"), DocumentKind::Markdown, b"keep me")
                .unwrap();
        },
        |c, _| c.delete_document("A.md").map(|_| ()),
        |c, _, r| {
            let trash = c.trash().unwrap();
            match r {
                Ok(()) => assert_eq!(trash.len(), 1),
                Err(_) => assert!(trash.is_empty(), "failed delete left a trash entry"),
            }
        },
    );
    sweep(
        "restore",
        |_, c| {
            c.create_document("", Some("A"), DocumentKind::Markdown, b"keep me")
                .unwrap();
            c.delete_document("A.md").unwrap().value.id
        },
        |c, id| c.restore(id, None).map(|_| ()),
        |c, id, r| {
            if r.is_err() {
                // Still in the trash, and a later restore works.
                assert_eq!(c.trash().unwrap()[0].id, *id);
                c.restore(id, None).unwrap();
                assert_eq!(c.read_document("A.md").unwrap(), b"keep me");
            }
        },
    );
}

#[test]
fn attach_asset_survives_a_failure_at_every_step() {
    let outside = TempDir::new("asset-src");
    let src = outside.path().join("img.png");
    std::fs::write(&src, vec![7u8; 50_000]).unwrap();
    sweep(
        "attach",
        |_, _| (),
        |c, _| c.attach_asset(&src, None).map(|_| ()),
        |_, _, _| {},
    );
    assert_eq!(std::fs::read(&src).unwrap(), vec![7u8; 50_000]);
}

#[test]
fn journal_write_survives_a_failure_at_every_step() {
    sweep(
        "journal",
        |_, c| DocumentSession::create(c, "", Some("J"), DocumentKind::Markright, b"base").unwrap(),
        |c, s| {
            s.edit(c, b"typed".to_vec())?;
            // The journal is metadata; the visible change is the saved file.
            s.save(c)
        },
        |c, s, r| {
            assert_eq!(s.text(), b"typed");
            if r.is_err() {
                assert!(
                    s.journal_error().is_some()
                        || matches!(s.status(), SessionStatus::SaveFailed(_))
                );
                assert_eq!(c.read_document("J.mrk").unwrap(), b"base");
            }
        },
    );
}

#[test]
fn persistent_disk_full_keeps_edits_in_memory_with_an_explicit_error() {
    let dir = TempDir::new("full");
    let (fs, c) = fault_collection(&dir);
    let mut s =
        DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markdown, b"v1").unwrap();
    fs.inject(Fault::new(Op::Write, InjectedError::DiskFull).always());
    let e = s.edit(&c, b"v2".to_vec()).unwrap_err();
    assert_eq!(e.kind, K::DiskFull);
    assert_eq!(s.journal_error().unwrap().kind, K::DiskFull);
    assert!(
        s.journal_error()
            .unwrap()
            .message()
            .contains("disk is full")
    );
    assert_eq!(s.status(), &SessionStatus::Unsaved);
    let e = s.save(&c).unwrap_err();
    assert_eq!(e.kind, K::DiskFull);
    assert_eq!(s.status(), &SessionStatus::SaveFailed(e));
    assert_eq!(s.text(), b"v2");
    assert_eq!(std::fs::read(dir.path().join("Doc.md")).unwrap(), b"v1");
    assert!(!has_staging(dir.path()));

    // Space is back: retry succeeds and the error state clears.
    fs.clear();
    s.save(&c).unwrap();
    assert_eq!(s.status(), &SessionStatus::Saved);
    assert!(s.journal_error().is_none());
    assert_eq!(std::fs::read(dir.path().join("Doc.md")).unwrap(), b"v2");
}

#[test]
fn failed_directory_flush_after_commit_is_a_visible_warning() {
    let dir = TempDir::new("syncdir");
    let (fs, c) = fault_collection(&dir);
    let mut s =
        DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markdown, b"v1").unwrap();
    s.edit(&c, b"v2".to_vec()).unwrap();
    fs.inject(Fault::new(Op::SyncDir, InjectedError::Io).on_path(&dir.path().to_string_lossy()));
    s.save(&c).unwrap();
    assert!(s.durability_warning());
    assert_eq!(std::fs::read(dir.path().join("Doc.md")).unwrap(), b"v2");
}

#[test]
fn a_crash_left_staging_file_is_reported_not_deleted() {
    let dir = TempDir::new("staging");
    let (fs, c) = fault_collection(&dir);
    c.create_document("", Some("Doc"), DocumentKind::Markdown, b"v1")
        .unwrap();
    // Stop between the staged write and its cleanup: a leftover temp name.
    fs.inject(Fault::new(Op::RemoveFile, InjectedError::Io).on_path(".mrk-tmp-"));
    c.create_document("", Some("Two"), DocumentKind::Markdown, b"v2")
        .unwrap();
    let scan = c.scan().unwrap();
    assert_eq!(scan.staging.len(), 1);
    assert_eq!(scan.documents.len(), 2);
    let again = c.scan().unwrap();
    assert_eq!(again.staging, scan.staging);
}

#[cfg(unix)]
mod real_permissions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn set_mode(p: &std::path::Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Root ignores permission bits; skip in that case.
    fn permissions_enforced(dir: &std::path::Path) -> bool {
        let probe = dir.join("probe");
        std::fs::create_dir(&probe).unwrap();
        set_mode(&probe, 0o555);
        let enforced = std::fs::write(probe.join("x"), b"x").is_err();
        set_mode(&probe, 0o755);
        let _ = std::fs::remove_file(probe.join("x"));
        std::fs::remove_dir(&probe).unwrap();
        enforced
    }

    #[test]
    fn losing_write_permission_on_the_folder_loses_nothing() {
        let dir = TempDir::new("perm-dir");
        if !permissions_enforced(dir.path()) {
            eprintln!("skipped: permissions not enforced for this user");
            return;
        }
        let c = Collection::open(Arc::new(markright_core::storage::RealFs), dir.path()).unwrap();
        let mut s =
            DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markdown, b"v1").unwrap();
        let before = snapshot(dir.path());
        set_mode(dir.path(), 0o555);
        let je = s.edit(&c, b"v2".to_vec()).unwrap_err();
        assert_eq!(je.kind, K::PermissionDenied);
        let e = s.save(&c).unwrap_err();
        assert_eq!(e.kind, K::PermissionDenied);
        assert_eq!(s.status(), &SessionStatus::SaveFailed(e.clone()));
        assert!(e.message().contains("permission"));
        assert_eq!(
            c.delete_document("Doc.md").unwrap_err().kind,
            K::PermissionDenied
        );
        assert_eq!(
            c.rename_document("Doc.md", "New.md").unwrap_err().kind,
            K::PermissionDenied
        );
        assert_eq!(
            c.create_document("", None, DocumentKind::Markdown, b"x")
                .unwrap_err()
                .kind,
            K::PermissionDenied
        );
        set_mode(dir.path(), 0o755);
        assert_eq!(snapshot(dir.path()), before);
        assert_eq!(s.text(), b"v2");
        s.save(&c).unwrap();
        assert_eq!(std::fs::read(dir.path().join("Doc.md")).unwrap(), b"v2");
    }

    #[test]
    fn a_read_only_file_is_not_replaced() {
        let dir = TempDir::new("perm-file");
        let c = Collection::open(Arc::new(markright_core::storage::RealFs), dir.path()).unwrap();
        let mut s =
            DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markdown, b"v1").unwrap();
        set_mode(&dir.path().join("Doc.md"), 0o444);
        s.edit(&c, b"v2".to_vec()).unwrap();
        assert_eq!(s.save(&c).unwrap_err().kind, K::PermissionDenied);
        assert_eq!(std::fs::read(dir.path().join("Doc.md")).unwrap(), b"v1");
        assert_eq!(c.journal_entry("Doc.md").unwrap().unwrap().text, b"v2");
        set_mode(&dir.path().join("Doc.md"), 0o644);
        s.save(&c).unwrap();
        // The replaced file keeps the original's permissions.
        let mode = std::fs::metadata(dir.path().join("Doc.md"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    #[test]
    fn an_unreadable_folder_is_an_explicit_error() {
        let dir = TempDir::new("perm-read");
        if !permissions_enforced(dir.path()) {
            return;
        }
        let c = Collection::open(Arc::new(markright_core::storage::RealFs), dir.path()).unwrap();
        c.create_folder("Locked").unwrap();
        c.create_document("Locked", Some("In"), DocumentKind::Markdown, b"x")
            .unwrap();
        set_mode(&dir.path().join("Locked"), 0o000);
        let scan_err = c.scan().unwrap_err();
        let read_err = c.read_document("Locked/In.md").unwrap_err();
        set_mode(&dir.path().join("Locked"), 0o755);
        assert_eq!(scan_err.kind, K::PermissionDenied);
        assert_eq!(read_err.kind, K::PermissionDenied);
        assert_eq!(c.read_document("Locked/In.md").unwrap(), b"x");
    }
}

/// Real ENOSPC on a small volume. On macOS:
/// `hdiutil create -size 8m -fs HFS+ -volname MRKFULL -o "$TMPDIR/full.dmg"`,
/// `hdiutil attach "$TMPDIR/full.dmg" -mountpoint "$TMPDIR/full" -nobrowse`,
/// then `MARKRIGHT_FULL_VOLUME="$TMPDIR/full" cargo test --test storage_faults
/// real_disk_full -- --ignored`, and `hdiutil detach "$TMPDIR/full"`.
#[test]
#[ignore]
fn real_disk_full_on_a_small_volume() {
    let Some(volume) = std::env::var_os("MARKRIGHT_FULL_VOLUME") else {
        eprintln!("skipped: MARKRIGHT_FULL_VOLUME is not set");
        return;
    };
    let base = TempDir::under(std::path::Path::new(&volume), "enospc");
    let c = Collection::open(Arc::new(markright_core::storage::RealFs), base.path()).unwrap();
    let original = b"# Original\n".repeat(100);
    let mut s =
        DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markright, &original).unwrap();

    // Fill the volume.
    let filler = base.path().join("filler.bin");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&filler).unwrap();
        let chunk = vec![0u8; 64 * 1024];
        loop {
            if f.write_all(&chunk).is_err() {
                break;
            }
        }
        let _ = f.sync_all();
        let mut small = vec![0u8; 512];
        while !small.is_empty() {
            if f.write_all(&small).is_err() || f.sync_all().is_err() {
                small.truncate(small.len() / 2);
            }
        }
    }
    let big = b"# Edited and much longer\n".repeat(20_000);
    let _ = s.edit(&c, big.clone());
    let e = s.save(&c).unwrap_err();
    eprintln!("real disk-full save error: {e}");
    assert_eq!(e.kind, K::DiskFull);
    assert_eq!(s.status(), &SessionStatus::SaveFailed(e));
    assert_eq!(
        std::fs::read(base.path().join("Doc.mrk")).unwrap(),
        original
    );
    assert_eq!(s.text(), big.as_slice());
    assert!(!has_staging(base.path()));

    std::fs::remove_file(&filler).unwrap();
    s.save(&c).unwrap();
    assert_eq!(std::fs::read(base.path().join("Doc.mrk")).unwrap(), big);
}
