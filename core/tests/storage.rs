//! MRK-R6 local collections: lifecycle (AC1) and reconciliation (AC3).
//! Every test works in its own temporary folder with no network or account.

mod common;

use std::sync::Arc;

use common::{TempDir, snapshot, user_files};
use markright_core::DocumentKind;
use markright_core::storage::{
    Collection, ConflictKind, DocumentSession, ExternalChange, RealFs, Resolution, SessionStatus,
    SkipReason, StorageErrorKind as K, Workspace,
};

fn open(dir: &TempDir) -> Collection {
    Collection::open(Arc::new(RealFs), dir.path()).unwrap()
}

#[test]
fn create_open_and_switch_collections() {
    let home = TempDir::new("switch");
    let mut ws = Workspace::local();
    assert_eq!(
        ws.new_document(DocumentKind::Markright, b"")
            .unwrap_err()
            .kind,
        K::InvalidState,
        "no active collection"
    );

    let a_root = ws
        .create_collection(home.path(), "Notes")
        .unwrap()
        .root()
        .to_path_buf();
    assert!(a_root.is_dir());
    // An ordinary folder: no metadata until something needs it.
    assert!(!a_root.join(".markright").exists());
    let doc_a = ws.new_document(DocumentKind::Markright, b"# A\n").unwrap();
    assert_eq!(doc_a.path(), "Untitled.mrk");
    assert_eq!(
        std::fs::read(a_root.join("Untitled.mrk")).unwrap(),
        b"# A\n"
    );

    // An existing ordinary folder with documents someone else wrote.
    let b_root = home.path().join("Existing");
    std::fs::create_dir(&b_root).unwrap();
    std::fs::write(b_root.join("readme.md"), b"hello\r\n").unwrap();
    let scan = ws.open_collection(&b_root).unwrap().scan().unwrap();
    assert_eq!(scan.documents.len(), 1);
    assert_eq!(scan.documents[0].path, "readme.md");
    // New documents follow the active collection.
    let doc_b = ws.new_document(DocumentKind::Markdown, b"").unwrap();
    assert_eq!(doc_b.path(), "Untitled.md");
    assert!(b_root.join("Untitled.md").is_file());
    assert!(!a_root.join("Untitled.md").exists());

    ws.open_collection(&a_root).unwrap();
    assert_eq!(ws.active().unwrap().root(), a_root.canonicalize().unwrap());
    assert_eq!(ws.recent()[0], a_root.canonicalize().unwrap());
    assert_eq!(ws.recent().len(), 2);
    let second = ws.new_document(DocumentKind::Markright, b"").unwrap();
    assert_eq!(second.path(), "Untitled 2.mrk");

    assert_eq!(
        ws.create_collection(home.path(), "Notes").unwrap_err().kind,
        K::AlreadyExists
    );
    assert_eq!(
        ws.create_collection(home.path(), "CON").unwrap_err().kind,
        K::InvalidName
    );
}

#[test]
fn create_rename_move_delete_and_restore_documents() {
    let dir = TempDir::new("lifecycle");
    let c = open(&dir);
    let source = "---\nmarkright: 0.1\n---\n# Plan\r\nmixed\rendings \u{301}\n";
    let mut s = DocumentSession::create(
        &c,
        "",
        Some("Plan"),
        DocumentKind::Markright,
        source.as_bytes(),
    )
    .unwrap();
    assert_eq!(s.path(), "Plan.mrk");

    s.edit(&c, format!("{source}more\n")).unwrap();
    assert_eq!(s.status(), &SessionStatus::Unsaved);
    s.save(&c).unwrap();
    assert_eq!(s.status(), &SessionStatus::Saved);
    assert_eq!(
        std::fs::read(dir.path().join("Plan.mrk")).unwrap(),
        format!("{source}more\n").as_bytes()
    );

    // Rename, including a case-only rename.
    s.rename(&c, "Roadmap.mrk").unwrap();
    assert_eq!(s.path(), "Roadmap.mrk");
    s.rename(&c, "roadmap.mrk").unwrap();
    assert_eq!(c.scan().unwrap().documents[0].path, "roadmap.mrk");

    // Move into a folder and back.
    c.create_folder("Archive").unwrap();
    s.move_to(&c, "Archive").unwrap();
    assert_eq!(s.path(), "Archive/roadmap.mrk");
    assert!(!dir.path().join("roadmap.mrk").exists());
    s.edit(&c, b"moved edit".to_vec()).unwrap();
    s.save(&c).unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("Archive/roadmap.mrk")).unwrap(),
        b"moved edit"
    );

    // Collisions are refused case-insensitively, never replaced.
    c.create_document("", Some("Other"), DocumentKind::Markright, b"other")
        .unwrap();
    assert_eq!(
        c.rename_document("Archive/roadmap.mrk", "x.txt")
            .unwrap_err()
            .kind,
        K::InvalidName
    );
    assert_eq!(
        c.move_document("Other.mrk", "Missing").unwrap_err().kind,
        K::NotFound
    );
    c.create_document("Archive", Some("OTHER"), DocumentKind::Markright, b"second")
        .unwrap();
    assert_eq!(
        c.move_document("Other.mrk", "Archive").unwrap_err().kind,
        K::AlreadyExists
    );
    assert_eq!(
        std::fs::read(dir.path().join("Archive/OTHER.mrk")).unwrap(),
        b"second"
    );
    assert_eq!(
        std::fs::read(dir.path().join("Other.mrk")).unwrap(),
        b"other"
    );

    // Delete to the trash, then restore.
    let entry = c.delete_document("Archive/roadmap.mrk").unwrap().value;
    assert!(!dir.path().join("Archive/roadmap.mrk").exists());
    assert_eq!(c.trash().unwrap(), vec![entry.clone()]);
    assert!(
        c.scan()
            .unwrap()
            .documents
            .iter()
            .all(|d| d.path != "Archive/roadmap.mrk")
    );
    std::fs::remove_dir_all(dir.path().join("Archive")).unwrap();
    let restored = c.restore(&entry.id, None).unwrap().value;
    assert_eq!(restored, "Archive/roadmap.mrk");
    assert_eq!(
        std::fs::read(dir.path().join(&restored)).unwrap(),
        b"moved edit"
    );
    assert!(c.trash().unwrap().is_empty());

    // Restoring onto an occupied name is refused; another name works.
    let e2 = c.delete_document("Other.mrk").unwrap().value;
    std::fs::write(dir.path().join("other.mrk"), b"new file").unwrap();
    assert_eq!(c.restore(&e2.id, None).unwrap_err().kind, K::AlreadyExists);
    assert_eq!(
        std::fs::read(dir.path().join("other.mrk")).unwrap(),
        b"new file"
    );
    assert_eq!(
        c.restore(&e2.id, Some("Other (restored).mrk"))
            .unwrap()
            .value,
        "Other (restored).mrk"
    );
    assert_eq!(
        std::fs::read(dir.path().join("Other (restored).mrk")).unwrap(),
        b"other"
    );
    assert_eq!(c.restore("../x", None).unwrap_err().kind, K::InvalidName);
}

#[test]
fn attach_asset_copies_into_the_collection() {
    let dir = TempDir::new("assets");
    let outside = TempDir::new("assets-src");
    let c = open(&dir);
    let png: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
    let src = outside.path().join("photo.png");
    std::fs::write(&src, &png).unwrap();

    let rel = c.attach_asset(&src, None).unwrap().value;
    assert_eq!(rel, "assets/photo.png");
    assert_eq!(std::fs::read(dir.path().join(&rel)).unwrap(), png);
    assert_eq!(std::fs::read(&src).unwrap(), png, "source untouched");
    // A second attach never replaces the first.
    assert_eq!(
        c.attach_asset(&src, None).unwrap().value,
        "assets/photo 2.png"
    );
    assert_eq!(
        c.attach_asset(&src, Some("Cover.PNG")).unwrap().value,
        "assets/Cover.PNG"
    );
    assert_eq!(
        c.attach_asset(&src, Some("cover.png")).unwrap().value,
        "assets/cover 2.png"
    );
    assert_eq!(
        c.attach_asset(&outside.path().join("missing.png"), None)
            .unwrap_err()
            .kind,
        K::NotFound
    );
    assert_eq!(
        c.attach_asset(&src, Some("a/b.png")).unwrap_err().kind,
        K::InvalidName
    );

    let scan = c.scan().unwrap();
    assert_eq!(scan.assets.len(), 4);
    assert!(scan.staging.is_empty());
    // A document links the asset by relative path.
    let doc = format!("![Photo]({rel})\n");
    c.create_document("", Some("Album"), DocumentKind::Markdown, doc.as_bytes())
        .unwrap();
    assert!(
        c.read_document("Album.md")
            .unwrap()
            .ends_with(b"(assets/photo.png)\n")
    );
}

#[test]
fn metadata_is_optional_and_the_index_is_rebuildable() {
    let dir = TempDir::new("index");
    let c = open(&dir);
    c.create_document("", Some("One"), DocumentKind::Markdown, b"1")
        .unwrap();
    c.create_folder("Sub").unwrap();
    c.create_document("Sub", Some("Two"), DocumentKind::Markright, b"22")
        .unwrap();
    assert!(c.load_index().is_none());
    let built = c.rebuild_index().unwrap().value;
    assert_eq!(built.entries.len(), 2);
    assert_eq!(c.load_index().unwrap(), built);
    let before = user_files(dir.path());

    // Damaged index: ignored, rebuilt, documents untouched.
    std::fs::write(dir.path().join(".markright/cache/index"), b"garbage").unwrap();
    assert!(c.load_index().is_none());
    assert_eq!(c.rebuild_index().unwrap().value, built);

    // Whole metadata folder lost: still a working collection.
    std::fs::remove_dir_all(dir.path().join(".markright")).unwrap();
    let c = open(&dir);
    assert_eq!(user_files(dir.path()), before);
    assert_eq!(c.scan().unwrap().documents.len(), 2);
    assert_eq!(c.rebuild_index().unwrap().value, built);
}

#[test]
fn names_and_paths_are_validated_not_rewritten() {
    let dir = TempDir::new("names");
    let c = open(&dir);
    for bad in [
        "../x.md",
        "/abs.md",
        "a//b.md",
        ".hidden.md",
        "nul.md",
        "a:b.md",
        "trail.md ",
        "x.md.",
        "tab\t.md",
    ] {
        assert_eq!(
            c.read_document(bad).unwrap_err().kind,
            K::InvalidName,
            "{bad}"
        );
        assert_eq!(
            c.save_document(bad, None, b"x").unwrap_err().kind,
            K::InvalidName,
            "{bad}"
        );
    }
    assert_eq!(
        c.save_document("notes.txt", None, b"x").unwrap_err().kind,
        K::InvalidName
    );
    let long = format!("{}.md", "a".repeat(253));
    assert_eq!(
        c.save_document(&long, None, b"x").unwrap_err().kind,
        K::InvalidName
    );
    // Unicode names are kept exactly.
    let nfd = "Cafe\u{301}.md";
    c.save_document(nfd, None, b"x").unwrap();
    assert_eq!(c.scan().unwrap().documents[0].path, nfd);
}

#[cfg(unix)]
#[test]
fn symlinks_and_hidden_entries_are_not_followed() {
    let dir = TempDir::new("links");
    let outside = TempDir::new("links-outside");
    std::fs::write(outside.path().join("secret.md"), b"outside").unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("linked")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.md"),
        dir.path().join("alias.md"),
    )
    .unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/x.md"), b"hidden").unwrap();
    let c = open(&dir);
    let scan = c.scan().unwrap();
    assert!(scan.documents.is_empty());
    let reasons: Vec<_> = scan
        .skipped
        .iter()
        .map(|s| (s.path.as_str(), s.reason))
        .collect();
    assert_eq!(
        reasons,
        vec![
            (".git", SkipReason::Hidden),
            ("alias.md", SkipReason::Symlink),
            ("linked", SkipReason::Symlink)
        ]
    );
    assert_eq!(c.read_document("alias.md").unwrap_err().kind, K::Symlink);
    assert_eq!(
        c.save_document("alias.md", Some(b"outside"), b"x")
            .unwrap_err()
            .kind,
        K::Symlink
    );
    assert_eq!(
        c.read_document("linked/secret.md").unwrap_err().kind,
        K::Symlink
    );
    assert_eq!(
        c.save_document("linked/new.md", None, b"x")
            .unwrap_err()
            .kind,
        K::Symlink
    );
    assert_eq!(
        std::fs::read(outside.path().join("secret.md")).unwrap(),
        b"outside"
    );
    assert!(!outside.path().join("new.md").exists());
}

#[test]
fn external_change_without_local_edits_reloads() {
    let dir = TempDir::new("reload");
    let c = open(&dir);
    let mut s =
        DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markdown, b"v1").unwrap();
    assert_eq!(s.check_external(&c).unwrap(), ExternalChange::Unchanged);
    std::fs::write(dir.path().join("Doc.md"), b"v2 from another editor").unwrap();
    assert_eq!(s.check_external(&c).unwrap(), ExternalChange::Reloaded);
    assert_eq!(s.text(), b"v2 from another editor");
    s.edit(&c, b"v3".to_vec()).unwrap();
    s.save(&c).unwrap();
    assert_eq!(std::fs::read(dir.path().join("Doc.md")).unwrap(), b"v3");
}

#[test]
fn external_change_with_local_edits_never_overwrites() {
    let dir = TempDir::new("conflict");
    let c = open(&dir);
    let path = dir.path().join("Doc.md");
    let mut s =
        DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markdown, b"base").unwrap();
    s.edit(&c, b"local edit".to_vec()).unwrap();
    std::fs::write(&path, b"external edit").unwrap();

    // Save detects the divergence itself, even without a prior check.
    assert_eq!(s.save(&c).unwrap_err().kind, K::Conflict);
    assert_eq!(
        s.status(),
        &SessionStatus::Conflict(ConflictKind::ChangedOnDisk)
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"external edit");
    assert_eq!(s.text(), b"local edit");
    // Still refused while unresolved; the journal holds the local text.
    assert_eq!(s.save(&c).unwrap_err().kind, K::Conflict);
    assert_eq!(
        c.journal_entry("Doc.md").unwrap().unwrap().text,
        b"local edit"
    );

    let copy = s.resolve(&c, Resolution::KeepBoth).unwrap().unwrap();
    assert_eq!(copy, "Doc (conflicted copy).md");
    assert_eq!(
        std::fs::read(dir.path().join(&copy)).unwrap(),
        b"local edit"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"external edit");
    assert_eq!(s.text(), b"external edit");
    assert_eq!(s.status(), &SessionStatus::Saved);
    assert!(c.journal_entry("Doc.md").unwrap().is_none());
}

#[test]
fn conflict_resolutions_are_explicit() {
    let dir = TempDir::new("resolve");
    let c = open(&dir);
    let path = dir.path().join("Doc.md");
    let mut s =
        DocumentSession::create(&c, "", Some("Doc"), DocumentKind::Markdown, b"base").unwrap();
    assert_eq!(
        s.resolve(&c, Resolution::UseLocal).unwrap_err().kind,
        K::InvalidState
    );

    s.edit(&c, b"mine".to_vec()).unwrap();
    std::fs::write(&path, b"theirs").unwrap();
    assert_eq!(
        s.check_external(&c).unwrap(),
        ExternalChange::Conflict(ConflictKind::ChangedOnDisk)
    );
    s.resolve(&c, Resolution::UseLocal).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"mine");

    s.edit(&c, b"mine 2".to_vec()).unwrap();
    std::fs::write(&path, b"theirs 2").unwrap();
    s.check_external(&c).unwrap();
    s.resolve(&c, Resolution::UseDisk).unwrap();
    assert_eq!(s.text(), b"theirs 2");
    assert_eq!(std::fs::read(&path).unwrap(), b"theirs 2");

    // Deleted outside the app while edited: keep both recreates it.
    s.edit(&c, b"mine 3".to_vec()).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        s.check_external(&c).unwrap(),
        ExternalChange::Conflict(ConflictKind::DeletedOnDisk)
    );
    assert_eq!(
        s.resolve(&c, Resolution::UseDisk).unwrap_err().kind,
        K::InvalidState
    );
    s.resolve(&c, Resolution::KeepBoth).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"mine 3");

    // Both sides reached the same text: no conflict.
    s.edit(&c, b"same".to_vec()).unwrap();
    std::fs::write(&path, b"same").unwrap();
    assert_eq!(s.check_external(&c).unwrap(), ExternalChange::Unchanged);
    assert_eq!(s.status(), &SessionStatus::Saved);
}

#[test]
fn two_sessions_cannot_overwrite_each_other() {
    let dir = TempDir::new("two");
    let c = open(&dir);
    c.create_document("", Some("Shared"), DocumentKind::Markdown, b"0")
        .unwrap();
    let mut a = DocumentSession::open(&c, "Shared.md").unwrap();
    let mut b = DocumentSession::open(&c, "Shared.md").unwrap();
    a.edit(&c, b"a".to_vec()).unwrap();
    b.edit(&c, b"b".to_vec()).unwrap();
    a.save(&c).unwrap();
    assert_eq!(b.save(&c).unwrap_err().kind, K::Conflict);
    assert_eq!(std::fs::read(dir.path().join("Shared.md")).unwrap(), b"a");
}

#[test]
fn recovery_journal_restores_unsaved_edits_after_a_crash() {
    let dir = TempDir::new("recover");
    {
        let c = open(&dir);
        let mut s =
            DocumentSession::create(&c, "", Some("Draft"), DocumentKind::Markright, b"saved")
                .unwrap();
        s.edit(&c, b"unsaved \xff bytes".to_vec()).unwrap();
        // Simulated crash: the session is dropped without saving.
    }
    let c = open(&dir);
    assert_eq!(
        std::fs::read(dir.path().join("Draft.mrk")).unwrap(),
        b"saved"
    );
    let found = c.recoveries().unwrap();
    assert!(found.damaged.is_empty());
    assert_eq!(found.entries.len(), 1);
    let mut s = DocumentSession::recover(&c, found.entries[0].clone()).unwrap();
    assert_eq!(s.status(), &SessionStatus::Unsaved);
    assert_eq!(s.text(), b"unsaved \xff bytes");
    s.save(&c).unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("Draft.mrk")).unwrap(),
        b"unsaved \xff bytes"
    );
    assert!(c.recoveries().unwrap().entries.is_empty());

    // Recovery after the file also changed outside the app is a conflict.
    let mut s = DocumentSession::open(&c, "Draft.mrk").unwrap();
    s.edit(&c, b"journaled".to_vec()).unwrap();
    drop(s);
    std::fs::write(dir.path().join("Draft.mrk"), b"external").unwrap();
    let entry = c.recoveries().unwrap().entries.remove(0);
    let s = DocumentSession::recover(&c, entry).unwrap();
    assert_eq!(
        s.status(),
        &SessionStatus::Conflict(ConflictKind::ChangedOnDisk)
    );
    assert_eq!(
        std::fs::read(dir.path().join("Draft.mrk")).unwrap(),
        b"external"
    );

    // A damaged record is reported and left in place.
    let jdir = dir.path().join(".markright/journal");
    let name = std::fs::read_dir(&jdir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let mut bytes = std::fs::read(jdir.join(&name)).unwrap();
    bytes.truncate(bytes.len() - 3);
    std::fs::write(jdir.join(&name), &bytes).unwrap();
    let r = c.recoveries().unwrap();
    assert!(r.entries.is_empty());
    assert_eq!(r.damaged, vec![name.to_string_lossy().into_owned()]);
    assert!(jdir.join(&name).exists());
}

#[test]
fn journal_follows_rename_and_move() {
    let dir = TempDir::new("journal-move");
    let c = open(&dir);
    let mut s = DocumentSession::create(&c, "", Some("A"), DocumentKind::Markdown, b"x").unwrap();
    s.edit(&c, b"pending".to_vec()).unwrap();
    s.rename(&c, "B.md").unwrap();
    c.create_folder("F").unwrap();
    s.move_to(&c, "F").unwrap();
    let r = c.recoveries().unwrap();
    assert_eq!(r.entries.len(), 1);
    assert_eq!(r.entries[0].path, "F/B.md");
    assert_eq!(r.entries[0].text, b"pending");
}

#[test]
fn opening_a_collection_changes_nothing() {
    let dir = TempDir::new("readonly-open");
    std::fs::write(dir.path().join("a.md"), b"a").unwrap();
    std::fs::write(dir.path().join("b.bin"), [0u8, 1, 2]).unwrap();
    let before = snapshot(dir.path());
    let c = open(&dir);
    let scan = c.scan().unwrap();
    assert_eq!(scan.documents.len(), 1);
    assert_eq!(scan.assets.len(), 1);
    let _ = DocumentSession::open(&c, "a.md").unwrap();
    assert_eq!(snapshot(dir.path()), before);
    assert!(!dir.path().join(".markright").exists());
}
