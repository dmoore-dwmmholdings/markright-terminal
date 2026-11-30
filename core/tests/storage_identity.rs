//! MRK-R7 cross-platform identity and file safety (MRK-19).
//! AC1: collisions, reserved names, normalization, duplicate IDs.
//! AC2: symbolic links and hidden folders are not followed or tracked.
//! AC3: lost or unreadable metadata rebuilds without touching sources.
//! Every test works in its own temporary folder with no network or account.

mod common;

use std::sync::Arc;

use common::{TempDir, user_files};
use markright_core::DocumentKind;
use markright_core::storage::{
    Collection, EntryClass, Fault, FaultFs, InjectedError, ManifestSource, Op, PathEventKind,
    RealFs, SkipReason, StorageErrorKind as K, derived_id, find_collisions, name, valid_id,
};

fn open(dir: &TempDir) -> Collection {
    Collection::open(Arc::new(RealFs), dir.path()).unwrap()
}

fn write(dir: &TempDir, rel: &str, bytes: &[u8]) {
    let p = dir.path().join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

fn id_of(c: &Collection, path: &str) -> String {
    c.load_manifest()
        .unwrap()
        .by_path(path)
        .unwrap_or_else(|| panic!("{path} not in manifest"))
        .id
        .clone()
}

// ---- Stable identity --------------------------------------------------

#[test]
fn ids_survive_rename_move_delete_and_restore_in_the_app() {
    let dir = TempDir::new("id-app");
    let c = open(&dir);
    write(&dir, "Plan.md", b"# Plan\n");
    write(&dir, "assets/logo.png", b"\x89PNG");
    let r = c.sync_manifest().unwrap().value;
    assert_eq!(r.source, ManifestSource::Missing);
    assert_eq!(r.manifest.entries.len(), 2);
    let doc = id_of(&c, "Plan.md");
    let logo = id_of(&c, "assets/logo.png");
    assert!(valid_id(&doc) && valid_id(&logo) && doc != logo);
    assert_eq!(r.manifest.by_id(&logo).unwrap().class, EntryClass::Asset);

    c.create_folder("Work").unwrap();
    c.rename_document("Plan.md", "Roadmap.md").unwrap();
    c.move_document("Roadmap.md", "Work").unwrap();
    assert_eq!(id_of(&c, "Work/Roadmap.md"), doc);
    let trashed = c.delete_document("Work/Roadmap.md").unwrap().value;
    assert!(c.load_manifest().unwrap().by_id(&doc).is_none());
    c.restore(&trashed.id, None).unwrap();
    assert_eq!(id_of(&c, "Work/Roadmap.md"), doc);

    // Path events only; no content revision moved.
    let m = c.sync_manifest().unwrap().value.manifest;
    let kinds: Vec<_> = m
        .events
        .iter()
        .filter(|e| e.id == doc)
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            PathEventKind::Added,
            PathEventKind::Renamed,
            PathEventKind::Renamed,
            PathEventKind::Deleted,
            PathEventKind::Restored
        ]
    );
    assert_eq!(m.by_id(&doc).unwrap().revision, 1);
}

#[test]
fn content_revisions_are_separate_from_path_events() {
    let dir = TempDir::new("id-rev");
    let c = open(&dir);
    write(&dir, "a.md", b"one\n");
    let first = c.sync_manifest().unwrap().value;
    let id = id_of(&c, "a.md");
    let events_before = first.manifest.events.len();

    write(&dir, "a.md", b"two\n");
    let r = c.sync_manifest().unwrap().value;
    assert_eq!(r.revised, vec![id.clone()]);
    assert!(r.new_events.is_empty(), "an edit is not a path event");
    assert_eq!(r.manifest.events.len(), events_before);
    assert_eq!(r.manifest.by_id(&id).unwrap().revision, 2);

    // Unchanged files do not rewrite the manifest or advance anything.
    let again = c.sync_manifest().unwrap().value;
    assert!(again.revised.is_empty() && again.new_events.is_empty());
}

#[test]
fn renames_outside_the_app_keep_ids_by_content() {
    let dir = TempDir::new("id-ext");
    let c = open(&dir);
    write(&dir, "a.md", b"alpha\n");
    write(&dir, "b.md", b"beta\n");
    c.sync_manifest().unwrap();
    let a = id_of(&c, "a.md");
    let b = id_of(&c, "b.md");

    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::rename(dir.path().join("a.md"), dir.path().join("sub/A2.md")).unwrap();
    std::fs::remove_file(dir.path().join("b.md")).unwrap();
    let r = c.sync_manifest().unwrap().value;
    assert_eq!(id_of(&c, "sub/A2.md"), a);
    let gone: Vec<_> = r
        .new_events
        .iter()
        .map(|e| (e.kind, e.id.as_str()))
        .collect();
    assert!(gone.contains(&(PathEventKind::Renamed, a.as_str())));
    assert!(gone.contains(&(PathEventKind::Deleted, b.as_str())));
    assert_eq!(r.manifest.tombstones.len(), 1);

    // The same bytes coming back get the old ID back.
    write(&dir, "b again.md", b"beta\n");
    let r = c.sync_manifest().unwrap().value;
    assert_eq!(id_of(&c, "b again.md"), b);
    assert_eq!(r.new_events[0].kind, PathEventKind::Restored);
    assert!(r.manifest.tombstones.is_empty());
}

#[test]
fn identical_copies_get_distinct_ids() {
    let dir = TempDir::new("id-copies");
    let c = open(&dir);
    write(&dir, "a.md", b"same\n");
    c.sync_manifest().unwrap();
    let a = id_of(&c, "a.md");
    std::fs::copy(dir.path().join("a.md"), dir.path().join("copy.md")).unwrap();
    c.sync_manifest().unwrap();
    assert_eq!(id_of(&c, "a.md"), a, "the original keeps its ID");
    assert_ne!(id_of(&c, "copy.md"), a);
}

// ---- AC1: collisions, reserved names, normalization, duplicate IDs ----

#[test]
fn fold_key_matches_case_and_normalization_insensitive_volumes() {
    let nfc = "Caf\u{e9}.md";
    let nfd = "Cafe\u{301}.md";
    assert_ne!(nfc, nfd);
    assert!(name::same_name(nfc, nfd));
    assert!(name::same_name("CAF\u{c9}.MD", nfd));
    assert!(name::same_name("Stra\u{df}e.md", "STRA\u{df}E.md"));
    assert!(!name::same_name("a.md", "b.md"));
    assert_eq!(name::fold_key(nfd), name::fold_key(nfc));
}

#[test]
fn collisions_are_reported_deterministically() {
    let paths = [
        "b/Readme.md",
        "b/README.md",
        "Cafe\u{301}.md",
        "caf\u{e9}.md",
        "x.md",
    ];
    let want = find_collisions(paths);
    let mut rev = paths;
    rev.reverse();
    assert_eq!(find_collisions(rev), want, "order does not matter");
    assert_eq!(want.len(), 2);
    assert_eq!(want[0].paths, ["b/README.md", "b/Readme.md"]);
    assert_eq!(want[1].paths, ["Cafe\u{301}.md", "caf\u{e9}.md"]);
}

#[test]
fn colliding_files_on_this_volume_keep_separate_ids() {
    // Case-sensitive volumes (ext4, case-sensitive APFS) hold both names:
    // both are tracked under their own IDs and reported. Insensitive
    // volumes (APFS default, NTFS) refuse the second name.
    let dir = TempDir::new("collide");
    let c = open(&dir);
    write(&dir, "Note.md", b"upper\n");
    let second = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.path().join("note.md"));
    let sensitive = second.is_ok();
    let r = c.sync_manifest().unwrap().value;
    match second {
        Ok(_) => {
            assert_eq!(r.collisions.len(), 1);
            assert_eq!(r.collisions[0].paths, ["Note.md", "note.md"]);
            assert_ne!(id_of(&c, "Note.md"), id_of(&c, "note.md"));
        }
        Err(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
            assert!(r.collisions.is_empty());
            assert_eq!(
                std::fs::read(dir.path().join("Note.md")).unwrap(),
                b"upper\n"
            );
        }
    }
    // The app itself never creates a colliding name, on any volume.
    let renamed = c.rename_document("Note.md", "NOTE.md");
    if sensitive {
        assert_eq!(
            renamed.unwrap_err().kind,
            K::AlreadyExists,
            "note.md is taken"
        );
    } else {
        assert_eq!(
            renamed.unwrap().value,
            "NOTE.md",
            "case-only rename of one file"
        );
    }
    let made = c
        .create_document("", Some("note"), DocumentKind::Markdown, b"")
        .unwrap()
        .value;
    assert_eq!(made, "note 2.md");
}

#[test]
fn normalization_variants_are_one_name_for_the_app() {
    let dir = TempDir::new("nfc");
    let c = open(&dir);
    let nfc = c
        .create_document("", Some("Caf\u{e9}"), DocumentKind::Markdown, b"x")
        .unwrap()
        .value;
    let made = c
        .create_document("", Some("Cafe\u{301}"), DocumentKind::Markdown, b"y")
        .unwrap()
        .value;
    assert_eq!(made, "Cafe\u{301} 2.md", "numbered, never overwrites");
    write(&dir, "other.md", b"z");
    assert_eq!(
        c.rename_document("other.md", "CAFE\u{301}.md")
            .unwrap_err()
            .kind,
        K::AlreadyExists
    );
    assert_eq!(std::fs::read(dir.path().join(&nfc)).unwrap(), b"x");
}

#[test]
fn manifest_paths_re_encoded_by_another_platform_keep_ids() {
    // A manifest written where the name was NFD, opened where it is NFC.
    let dir = TempDir::new("nfc-manifest");
    let c = open(&dir);
    write(&dir, "x.md", b"1");
    c.sync_manifest().unwrap();
    let id = id_of(&c, "x.md");
    let nfd = "Cafe\u{301}.md";
    let manifest = dir.path().join(".markright/manifest");
    let text = std::fs::read_to_string(&manifest)
        .unwrap()
        .replace("\tx.md", &format!("\t{nfd}"));
    std::fs::write(&manifest, text).unwrap();
    std::fs::remove_file(dir.path().join("x.md")).unwrap();
    // Different bytes too, so only the normalization match can apply.
    write(&dir, "Caf\u{e9}.md", b"2");
    let actual = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .find(|n| n.ends_with(".md"))
        .unwrap();
    let r = c.sync_manifest().unwrap().value;
    let e = r.manifest.by_id(&id).expect("same ID after re-encoding");
    assert_eq!(e.path, actual);
    assert_eq!(e.revision, 2);
}

#[test]
fn reserved_windows_names_are_refused_and_not_tracked() {
    for bad in [
        "CON",
        "con.md",
        "Aux.tar.gz",
        "nul .md",
        "COM1.md",
        "lpt9",
        "CONIN$.md",
        "conout$",
        "COM\u{b9}.md",
        "LPT\u{b3}",
        "name.",
        "name ",
        "a:b.md",
        "a|b.md",
    ] {
        assert!(name::name_problem(bad).is_some(), "{bad:?} must be refused");
    }
    for ok in [
        "CONSOLE.md",
        "com10.md",
        "LPT.md",
        "nullable.md",
        "Caf\u{e9}.md",
    ] {
        assert_eq!(name::name_problem(ok), None, "{ok:?} is portable");
    }

    let dir = TempDir::new("reserved");
    let c = open(&dir);
    assert_eq!(
        c.create_document("", Some("CON"), DocumentKind::Markdown, b"")
            .unwrap_err()
            .kind,
        K::InvalidName
    );
    write(&dir, "ok.md", b"fine");
    assert_eq!(
        c.rename_document("ok.md", "nul.md").unwrap_err().kind,
        K::InvalidName
    );
    // Made by another tool on macOS/Linux: left alone, reported, untracked.
    write(&dir, "CON.md", b"from elsewhere");
    let r = c.sync_manifest().unwrap().value;
    assert!(r.manifest.by_path("CON.md").is_none());
    assert!(
        r.not_tracked
            .iter()
            .any(|s| s.path == "CON.md" && s.reason == SkipReason::InvalidName)
    );
    assert_eq!(
        std::fs::read(dir.path().join("CON.md")).unwrap(),
        b"from elsewhere"
    );
}

#[test]
fn duplicate_and_malformed_ids_resolve_the_same_way_everywhere() {
    let make = |tag: &str| {
        let dir = TempDir::new(tag);
        write(&dir, "b.md", b"bee");
        write(&dir, "a.md", b"ay");
        write(&dir, "c.md", b"sea");
        let dup = "0123456789abcdef0123456789abcdef";
        let text = format!(
            "MRKMANIFEST1\nnext\t0\n\
             E\td\t{dup}\t1\t3\t\tb.md\n\
             E\td\t{dup}\t1\t2\t\ta.md\n\
             E\td\tNOT-AN-ID\t1\t3\t\tc.md\n"
        );
        write(&dir, ".markright/manifest", text.as_bytes());
        dir
    };
    let one = make("dup-1");
    let two = make("dup-2");
    let r1 = open(&one).sync_manifest().unwrap().value.manifest;
    let r2 = open(&two).sync_manifest().unwrap().value.manifest;
    let ids = |m: &markright_core::storage::Manifest| {
        ["a.md", "b.md", "c.md"].map(|p| m.by_path(p).unwrap().id.clone())
    };
    assert_eq!(ids(&r1), ids(&r2), "deterministic on every device");
    let [a, b, c] = ids(&r1);
    let dup = "0123456789abcdef0123456789abcdef";
    assert_eq!(a, dup, "the first path keeps the ID");
    assert_eq!(b, derived_id(dup, "b.md"));
    assert_eq!(c, derived_id("NOT-AN-ID", "c.md"));
    let reassigned: Vec<_> = r1
        .events
        .iter()
        .filter(|e| e.kind == PathEventKind::Reassigned)
        .map(|e| (e.previous_id.clone().unwrap(), e.id.clone()))
        .collect();
    assert_eq!(
        reassigned,
        [
            (dup.to_owned(), b.clone()),
            ("NOT-AN-ID".to_owned(), c.clone())
        ]
    );
    // Documents are untouched.
    assert_eq!(std::fs::read(one.path().join("b.md")).unwrap(), b"bee");
}

// ---- AC2: symbolic links and hidden folders ---------------------------

#[cfg(unix)]
#[test]
fn links_and_hidden_folders_are_not_followed_or_tracked() {
    use std::os::unix::fs::symlink;
    let outside = TempDir::new("outside");
    write(&outside, "secret.md", b"outside the collection");
    write(&outside, "deep/more.md", b"also outside");
    let dir = TempDir::new("links");
    let c = open(&dir);
    write(&dir, "real.md", b"in");
    write(&dir, ".obsidian/workspace.md", b"hidden folder");
    write(&dir, ".git/HEAD", b"ref");
    write(&dir, "notes/.drafts/x.md", b"nested hidden");
    write(&dir, ".hidden.md", b"hidden file");
    symlink(
        outside.path().join("secret.md"),
        dir.path().join("alias.md"),
    )
    .unwrap();
    symlink(outside.path().join("deep"), dir.path().join("linked")).unwrap();
    symlink(outside.path(), dir.path().join("notes/up")).unwrap();
    let before = common::snapshot(outside.path());

    let r = c.sync_manifest().unwrap().value;
    let tracked: Vec<_> = r.manifest.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(tracked, ["real.md"], "only real, visible files are tracked");
    let skipped: Vec<_> = r
        .not_tracked
        .iter()
        .map(|s| (s.path.as_str(), s.reason))
        .collect();
    for want in [
        (".git", SkipReason::Hidden),
        (".hidden.md", SkipReason::Hidden),
        (".obsidian", SkipReason::Hidden),
        ("alias.md", SkipReason::Symlink),
        ("linked", SkipReason::Symlink),
        ("notes/.drafts", SkipReason::Hidden),
        ("notes/up", SkipReason::Symlink),
    ] {
        assert!(skipped.contains(&want), "{want:?} in {skipped:?}");
    }
    c.rebuild_index().unwrap();
    assert_eq!(
        common::snapshot(outside.path()),
        before,
        "targets untouched"
    );

    // Attaching a link is refused; the real file is attached by copy.
    assert_eq!(
        c.attach_asset(&dir.path().join("alias.md"), Some("a.txt"))
            .unwrap_err()
            .kind,
        K::Symlink
    );
    // Operations through a linked folder are refused.
    assert_eq!(
        c.read_document("linked/more.md").unwrap_err().kind,
        K::Symlink
    );
}

// ---- AC3: metadata loss -----------------------------------------------

#[test]
fn lost_metadata_rebuilds_without_touching_documents() {
    let dir = TempDir::new("lost");
    let c = open(&dir);
    write(&dir, "a.md", b"# A\n");
    write(&dir, "sub/b.mrk", b"format: markright/0.1\n");
    write(&dir, "assets/pic.bin", &[0u8, 1, 2, 255]);
    c.sync_manifest().unwrap();
    let index = c.rebuild_index().unwrap().value;
    let sources = user_files(dir.path());

    std::fs::remove_dir_all(dir.path().join(".markright")).unwrap();
    assert!(c.load_manifest().is_none() && c.load_index().is_none());
    let r = c.sync_manifest().unwrap().value;
    assert_eq!(r.source, ManifestSource::Missing);
    let paths: Vec<_> = r.manifest.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["a.md", "assets/pic.bin", "sub/b.mrk"]);
    assert!(r.manifest.entries.iter().all(|e| e.revision == 1));
    assert_eq!(c.rebuild_index().unwrap().value, index);
    assert_eq!(user_files(dir.path()), sources, "documents unchanged");
}

#[test]
fn unreadable_manifest_is_kept_aside_and_rebuilt() {
    let dir = TempDir::new("corrupt");
    let c = open(&dir);
    write(&dir, "a.md", b"keep me\n");
    write(
        &dir,
        ".markright/manifest",
        b"MRKMANIFEST1\nnext\tgarbage\n\xff",
    );
    let sources = user_files(dir.path());
    let r = c.sync_manifest().unwrap().value;
    let ManifestSource::Corrupt { preserved_as } = &r.source else {
        panic!("expected corrupt, got {:?}", r.source)
    };
    assert_eq!(
        std::fs::read(dir.path().join(preserved_as)).unwrap(),
        b"MRKMANIFEST1\nnext\tgarbage\n\xff"
    );
    assert_eq!(r.manifest.entries.len(), 1);
    assert!(c.load_manifest().is_some());
    assert_eq!(user_files(dir.path()), sources);
}

#[test]
fn failed_manifest_write_leaves_documents_and_old_manifest() {
    let dir = TempDir::new("fault");
    write(&dir, "a.md", b"one");
    let c = open(&dir);
    c.sync_manifest().unwrap();
    write(&dir, "b.md", b"two");
    let with_b = common::snapshot(dir.path());
    for err in [InjectedError::DiskFull, InjectedError::PermissionDenied] {
        let fs = Arc::new(FaultFs::new());
        let fc = Collection::open(fs.clone(), dir.path()).unwrap();
        fs.inject(Fault::new(Op::Write, err).always());
        let e = fc.sync_manifest().unwrap_err();
        assert!(matches!(e.kind, K::DiskFull | K::PermissionDenied), "{e}");
        fs.clear();
        let now: Vec<_> = common::snapshot(dir.path())
            .into_iter()
            .filter(|(p, _)| !p.contains(".mrk-tmp-"))
            .collect();
        assert_eq!(now, with_b, "nothing changed by a failed sync");
    }
}
