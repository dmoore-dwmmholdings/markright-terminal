//! MRK-14 / Disegno MRK-R2: first-class file references.
//!
//! AC1: normalized resolution (Unicode, percent encoding, spaces, case,
//! platform separators). AC2: no escape from the collection through
//! traversal or symbolic links; external files need an exact user-selected
//! grant and stay out of bundles by default. AC3: managed renames rewrite
//! every indexed reference in one transaction, or change nothing and report
//! every reference they cannot rewrite.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{TempDir, user_files};
use markright_core::storage::{
    BundleOptions, Collection, ExternalGrants, Fault, FaultFs, GrantError, InjectedError, Note, Op,
    RealFs, ReferenceStatus as S, RenamePolicy, ResolveError as E, StorageErrorKind as K, Target,
    resolve_target,
};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap()
}

fn open(dir: &TempDir) -> Collection {
    Collection::open(Arc::new(RealFs), dir.path()).unwrap()
}

/// `(target as written, status)` of every reference in `doc`.
fn statuses(c: &Collection, grants: &ExternalGrants, doc: &str) -> Vec<(String, S)> {
    let index = c.reference_index(grants).unwrap();
    index
        .outgoing(doc)
        .iter()
        .map(|r| (r.target.clone(), r.status.clone()))
        .collect()
}

fn collection_path(source: &str, target: &str) -> Result<String, E> {
    match resolve_target(source, target)?.target {
        Target::Collection { path, .. } => Ok(path),
        other => panic!("{target}: expected a collection path, got {other:?}"),
    }
}

// ---------------------------------------------------------------- AC1

#[test]
fn ac1_text_resolution_is_normalized() {
    let ok = |source: &str, target: &str, want: &str| {
        assert_eq!(
            collection_path(source, target).as_deref(),
            Ok(want),
            "{target}"
        );
    };
    // Relative to the containing document's folder.
    ok("notes/a.md", "b.md", "notes/b.md");
    ok("notes/a.md", "./b.md", "notes/b.md");
    ok("notes/a.md", "../top.md", "top.md");
    ok("notes/deep/a.md", "../../assets/x.png", "assets/x.png");
    ok("a.md", "sub/./x/../b.md", "sub/b.md");
    // Percent encoding and spaces.
    ok("a.md", "My%20Notes.md", "My Notes.md");
    ok("a.md", "My Notes.md", "My Notes.md");
    ok("a.md", "caf%C3%A9.md", "café.md");
    ok("a.md", "a%2Fb.md", "a/b.md");
    // Unicode is kept as written (matching handles NFC/NFD, see below).
    ok("a.md", "cafe\u{301}.md", "cafe\u{301}.md");
    // Windows separators.
    ok("notes/a.md", "sub\\b.md", "notes/sub/b.md");
    ok("notes/a.md", "..\\top.md", "top.md");
    // Fragments are split off before decoding.
    let r = resolve_target("a.md", "b.md#snippet=intro").unwrap();
    assert_eq!(
        r.target,
        Target::Collection {
            path: "b.md".into(),
            fragment: Some("snippet=intro".into())
        }
    );
    let r = resolve_target("a.md", "sub\\My%20b.md").unwrap();
    assert!(r.notes.contains(&Note::BackslashSeparator));
    assert!(r.notes.contains(&Note::PercentEncoded));

    // Everything that is not a collection path.
    assert!(matches!(
        resolve_target("a.md", "https://example.com/x.md")
            .unwrap()
            .target,
        Target::Url { .. }
    ));
    assert!(matches!(
        resolve_target("a.md", "#heading").unwrap().target,
        Target::SameDocument { .. }
    ));
    for external in [
        "/abs/x.md",
        "C:\\docs\\x.md",
        "c:/docs/x.md",
        "~/x.md",
        "file:///abs/x.md",
    ] {
        assert!(
            matches!(
                resolve_target("a.md", external).unwrap().target,
                Target::External { .. }
            ),
            "{external}"
        );
    }
    let err = |t: &str| resolve_target("a.md", t).unwrap_err();
    assert_eq!(err("\\\\server\\share\\x.md"), E::NetworkPath);
    assert_eq!(err("//server/share/x.md"), E::NetworkPath);
    assert_eq!(err("C:x.md"), E::DriveRelative);
    assert_eq!(err("~other/x.md"), E::OtherHome);
    assert_eq!(err("x.md?raw=1"), E::Query);
    assert_eq!(err("bad%FF.md"), E::BadEncoding);
    assert_eq!(err("nul%00.md"), E::BadEncoding);
    assert_eq!(err(""), E::Empty);
}

#[test]
fn ac1_matching_reports_normalization_and_case_differences() {
    let dir = TempDir::new("refs-ac1");
    let root = dir.path();
    write(root, "café.md", "# Café\n");
    write(root, "Notes.md", "# Notes\n\n## Second part\n");
    write(root, "My File.md", "x\n");
    write(root, "sub/b.md", "b\n");
    write(
        root,
        "index.md",
        concat!(
            "[nfc](café.md)\n",
            "[nfd](cafe\u{301}.md)\n",
            "[enc](caf%C3%A9.md)\n",
            "[case](notes.md)\n",
            "[exact](Notes.md#second-part)\n",
            "[space](<My File.md>)\n",
            "[pct](My%20File.md)\n",
            "[win](sub\\b.md)\n",
            "[missing](nope.md)\n",
            "[frag](Notes.md#nothing)\n",
            "[web](https://example.com)\n",
        ),
    );
    let c = open(&dir);
    let got = statuses(&c, &ExternalGrants::new(), "index.md");
    let status = |t: &str| got.iter().find(|(x, _)| x == t).unwrap().1.clone();
    assert_eq!(status("café.md"), S::Resolved);
    // macOS opens an NFD spelling of an NFC name; Linux (ext4) does not.
    assert_eq!(status("cafe\u{301}.md"), S::NormalizationMismatch);
    assert_eq!(status("caf%C3%A9.md"), S::Resolved);
    // Opens on case-insensitive volumes only.
    assert_eq!(status("notes.md"), S::CaseMismatch);
    assert_eq!(status("Notes.md#second-part"), S::Resolved);
    assert_eq!(status("My File.md"), S::Resolved);
    assert_eq!(status("My%20File.md"), S::Resolved);
    assert_eq!(status("sub\\b.md"), S::Resolved);
    assert_eq!(status("nope.md"), S::Missing);
    assert_eq!(
        status("Notes.md#nothing"),
        S::MissingFragment("nothing".into())
    );
    assert_eq!(status("https://example.com"), S::Url);
    assert!(S::CaseMismatch.is_warning() && !S::CaseMismatch.is_error());
    assert!(S::Missing.is_error());

    let index = c.reference_index(&ExternalGrants::new()).unwrap();
    let file_of = |t: &str| {
        index
            .outgoing("index.md")
            .iter()
            .find(|r| r.target == t)
            .unwrap()
            .file
            .clone()
    };
    assert_eq!(file_of("cafe\u{301}.md").as_deref(), Some("café.md"));
    assert_eq!(file_of("notes.md").as_deref(), Some("Notes.md"));
}

// ---------------------------------------------------------------- AC2

#[test]
fn ac2_traversal_hidden_and_encoded_escapes_are_refused() {
    let dir = TempDir::new("refs-ac2");
    let root = dir.path();
    write(
        root,
        "sub/a.md",
        concat!(
            "[up](../../outside.md)\n",
            "[up2](x/../../../outside.md)\n",
            "[enc](%2E%2E/%2E%2E/outside.md)\n",
            "[encsep](..%2F..%2Foutside.md)\n",
            // `\.` is a Markdown escape, so Windows separators before a
            // dot are written doubled.
            "[win](..\\\\..\\\\outside.md)\n",
            "[hidden](../.markright/manifest)\n",
            "[dot](.secret/x.md)\n",
        ),
    );
    let c = open(&dir);
    let got = statuses(&c, &ExternalGrants::new(), "sub/a.md");
    let want = [
        S::Invalid(E::OutsideCollection),
        S::Invalid(E::OutsideCollection),
        S::Invalid(E::OutsideCollection),
        S::Invalid(E::OutsideCollection),
        S::Invalid(E::OutsideCollection),
        S::Invalid(E::Hidden),
        S::Invalid(E::Hidden),
    ];
    assert_eq!(got.into_iter().map(|(_, s)| s).collect::<Vec<_>>(), want);
}

#[cfg(unix)]
#[test]
fn ac2_symbolic_links_are_never_followed() {
    let outside = TempDir::new("refs-outside");
    write(outside.path(), "secret.md", "secret\n");
    let dir = TempDir::new("refs-links");
    let root = dir.path();
    std::os::unix::fs::symlink(outside.path(), root.join("linked")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.md"), root.join("file.md")).unwrap();
    write(root, "real.md", "real\n");
    write(
        root,
        "a.md",
        "[dir](linked/secret.md)\n[file](file.md)\n[real](real.md)\n![img](LINKED/x.png)\n",
    );
    let c = open(&dir);
    let got: Vec<S> = statuses(&c, &ExternalGrants::new(), "a.md")
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(got, [S::Symlink, S::Symlink, S::Resolved, S::Symlink]);
    let plan = c
        .reference_index(&ExternalGrants::new())
        .unwrap()
        .bundle_plan(&["a.md"], BundleOptions::default());
    assert_eq!(plan.files, ["a.md", "real.md"]);
    assert_eq!(plan.broken.len(), 3);
}

#[test]
fn ac2_external_files_need_an_exact_grant_and_stay_out_of_bundles() {
    let outside = TempDir::new("refs-ext");
    write(outside.path(), "ext.md", "external\n");
    write(outside.path(), "other.md", "other\n");
    let ext = outside.path().join("ext.md");
    let other = outside.path().join("other.md");
    let dir = TempDir::new("refs-ext-col");
    let root = dir.path();
    write(root, "b.md", "b\n");
    write(
        root,
        "a.md",
        &format!(
            "[ext](<{}>)\n[other](<{}>)\n[b](b.md)\n",
            ext.display(),
            other.display()
        ),
    );
    let c = open(&dir);

    let none = ExternalGrants::new();
    let got: Vec<S> = statuses(&c, &none, "a.md")
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(
        got,
        [S::ExternalNotGranted, S::ExternalNotGranted, S::Resolved]
    );

    // A folder grant never covers the files in it.
    let mut folder = ExternalGrants::new();
    folder
        .grant_user_selected(outside.path().to_path_buf())
        .unwrap();
    let got: Vec<S> = statuses(&c, &folder, "a.md")
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(got[0], S::ExternalNotGranted);

    let mut grants = ExternalGrants::new();
    assert_eq!(
        grants.grant_user_selected("relative.md".into()),
        Err(GrantError::NotAbsolute)
    );
    assert_eq!(
        grants.grant_user_selected(outside.path().join("../x.md")),
        Err(GrantError::Traversal)
    );
    grants.grant_user_selected(ext.clone()).unwrap();
    let got: Vec<S> = statuses(&c, &grants, "a.md")
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(
        got,
        [S::ExternalGranted, S::ExternalNotGranted, S::Resolved]
    );

    let index = c.reference_index(&grants).unwrap();
    let plan = index.bundle_plan(&["a.md"], BundleOptions::default());
    assert_eq!(plan.files, ["a.md", "b.md"]);
    assert!(
        plan.external.is_empty(),
        "external files are excluded by default"
    );
    assert_eq!(plan.excluded_external.len(), 2);
    let plan = index.bundle_plan(
        &["a.md"],
        BundleOptions {
            include_external: true,
        },
    );
    assert_eq!(plan.external, std::slice::from_ref(&ext));

    // A grant whose file was replaced by a folder is unavailable.
    std::fs::remove_file(&ext).unwrap();
    std::fs::create_dir(&ext).unwrap();
    let got: Vec<S> = statuses(&c, &grants, "a.md")
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(got[0], S::ExternalUnavailable);
}

#[test]
fn dependencies_backlinks_and_typed_references() {
    let dir = TempDir::new("refs-deps");
    let root = dir.path();
    write(root, "assets/pic.png", "png");
    write(
        root,
        "parts/intro.mrk",
        ":::snippet{id=\"intro\"}\nHello\n:::\n\n# Intro\n",
    );
    write(
        root,
        "main.mrk",
        concat!(
            "# Main\n\n",
            ":file[Picture]{src=\"assets/pic.png\" display=\"card\"}\n\n",
            "::include{src=\"parts/intro.mrk#snippet=intro\"}\n\n",
            "::include{src=\"assets/pic.png\"}\n\n",
            "[back](#main)\n",
        ),
    );
    write(
        root,
        "readme.md",
        "See [main](main.mrk) and ![p](assets/pic.png).\n",
    );
    let c = open(&dir);
    let index = c.reference_index(&ExternalGrants::new()).unwrap();
    let main: Vec<S> = index
        .outgoing("main.mrk")
        .iter()
        .map(|r| r.status.clone())
        .collect();
    assert_eq!(
        main,
        [S::Resolved, S::Resolved, S::NotADocument, S::Resolved]
    );
    assert_eq!(
        index.dependencies("main.mrk"),
        ["assets/pic.png", "parts/intro.mrk"]
    );
    let back: Vec<&str> = index
        .backlinks("assets/pic.png")
        .into_iter()
        .map(|(d, _)| d)
        .collect();
    assert_eq!(back, ["main.mrk", "main.mrk", "readme.md"]);
    assert_eq!(index.problems().len(), 1);
    let plan = index.bundle_plan(&["readme.md"], BundleOptions::default());
    assert_eq!(
        plan.files,
        ["assets/pic.png", "main.mrk", "parts/intro.mrk", "readme.md"]
    );
}

// ---------------------------------------------------------------- AC3

fn rename_fixture(root: &Path) {
    write(
        root,
        "notes/target.md",
        "# Target\n\n## Part two\n\n[self](target.md#part-two) [up](../top.md)\n",
    );
    write(root, "top.md", "# Top\n");
    write(root, "assets/pic.png", "png");
    write(
        root,
        "index.md",
        concat!(
            "[a](notes/target.md) [b](<notes/target.md#part-two>) ![i](assets/pic.png)\n",
            "[ref][t]\n\n",
            "[t]: notes/target.md \"Title\"\n",
            "`[code](notes/target.md)`\n",
        ),
    );
    write(
        root,
        "notes/card.mrk",
        concat!(
            ":file[T]{src=\"./target.md\" display=\"inline\"}\n\n",
            "::include{src=\"target.md#part-two\"}\n\n",
            "[web](https://example.com/notes/target.md)\n",
        ),
    );
}

#[test]
fn ac3_rename_rewrites_every_reference() {
    let dir = TempDir::new("refs-rename");
    let root = dir.path();
    rename_fixture(root);
    let c = open(&dir);
    let report = c
        .rename_with_references(
            "notes/target.md",
            "Renamed Target.md",
            &ExternalGrants::new(),
            RenamePolicy::AllOrNothing,
        )
        .unwrap();
    assert!(report.applied && report.unresolved.is_empty(), "{report:?}");
    assert_eq!(report.to, "notes/Renamed Target.md");
    assert!(!root.join("notes/target.md").exists());
    assert_eq!(
        read(root, "index.md"),
        concat!(
            "[a](notes/Renamed%20Target.md) [b](<notes/Renamed Target.md#part-two>) ![i](assets/pic.png)\n",
            "[ref][t]\n\n",
            "[t]: notes/Renamed%20Target.md \"Title\"\n",
            "`[code](notes/target.md)`\n",
        )
    );
    assert_eq!(
        read(root, "notes/card.mrk"),
        concat!(
            ":file[T]{src=\"./Renamed Target.md\" display=\"inline\"}\n\n",
            "::include{src=\"Renamed Target.md#part-two\"}\n\n",
            "[web](https://example.com/notes/target.md)\n",
        )
    );
    assert_eq!(
        read(root, "notes/Renamed Target.md"),
        "# Target\n\n## Part two\n\n[self](Renamed%20Target.md#part-two) [up](../top.md)\n"
    );
    assert_eq!(report.edits.len(), 6);
    // Nothing is left broken and no transaction record is left behind.
    let index = c.reference_index(&ExternalGrants::new()).unwrap();
    assert!(index.problems().is_empty(), "{:?}", index.problems());
    assert!(c.recover_reference_renames().unwrap().is_empty());
}

#[test]
fn ac3_move_rewrites_the_moved_documents_own_references() {
    let dir = TempDir::new("refs-move");
    let root = dir.path();
    rename_fixture(root);
    std::fs::create_dir_all(root.join("archive/2026")).unwrap();
    let c = open(&dir);
    let report = c
        .move_with_references(
            "notes/target.md",
            "archive/2026",
            &ExternalGrants::new(),
            RenamePolicy::AllOrNothing,
        )
        .unwrap();
    assert!(report.applied, "{report:?}");
    assert_eq!(
        read(root, "archive/2026/target.md"),
        "# Target\n\n## Part two\n\n[self](target.md#part-two) [up](../../top.md)\n"
    );
    assert!(read(root, "notes/card.mrk").contains("src=\"../archive/2026/target.md#part-two\""));
    assert!(read(root, "notes/card.mrk").contains("src=\"../archive/2026/target.md\""));
    let index = c.reference_index(&ExternalGrants::new()).unwrap();
    assert!(index.problems().is_empty(), "{:?}", index.problems());
}

#[test]
fn ac3_unresolved_references_block_the_rename_and_are_all_reported() {
    let dir = TempDir::new("refs-unresolved");
    let root = dir.path();
    rename_fixture(root);
    // Becomes unwritable when the document moves up a folder.
    write(
        root,
        "notes/deep/doc.md",
        "[a](../../top.md) [b](../../../escape.md) [c](https://x.test)\n",
    );
    write(root, "notes/link.md", "[d](deep/doc.md)\n");
    let c = open(&dir);
    let before = user_files(root);
    let report = c
        .move_with_references(
            "notes/deep/doc.md",
            "",
            &ExternalGrants::new(),
            RenamePolicy::AllOrNothing,
        )
        .unwrap();
    assert!(!report.applied);
    assert_eq!(report.unresolved.len(), 1, "{report:?}");
    assert_eq!(report.unresolved[0].target, "../../../escape.md");
    assert!(report.unresolved[0].span.is_some());
    assert_eq!(user_files(root), before, "nothing may change");

    let report = c
        .move_with_references(
            "notes/deep/doc.md",
            "",
            &ExternalGrants::new(),
            RenamePolicy::AllowUnresolved,
        )
        .unwrap();
    assert!(report.applied);
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(
        read(root, "doc.md"),
        "[a](top.md) [b](../../../escape.md) [c](https://x.test)\n"
    );
    assert_eq!(read(root, "notes/link.md"), "[d](../doc.md)\n");
}

#[test]
fn ac3_unreadable_documents_are_reported() {
    let dir = TempDir::new("refs-unreadable");
    let root = dir.path();
    rename_fixture(root);
    std::fs::write(root.join("broken.md"), b"[x](top.md) \xff\xfe\n").unwrap();
    let c = open(&dir);
    let before = user_files(root);
    let report = c
        .rename_with_references(
            "top.md",
            "Top2.md",
            &ExternalGrants::new(),
            RenamePolicy::AllOrNothing,
        )
        .unwrap();
    assert!(!report.applied);
    assert_eq!(report.unresolved.len(), 1);
    assert_eq!(report.unresolved[0].document, "broken.md");
    assert!(report.unresolved[0].span.is_none());
    assert_eq!(user_files(root), before);
}

#[test]
fn ac3_a_failure_at_any_step_changes_nothing() {
    let rename = |c: &Collection| {
        c.rename_with_references(
            "notes/target.md",
            "moved.md",
            &ExternalGrants::new(),
            RenamePolicy::AllOrNothing,
        )
    };
    let (before, after, ops) = {
        let dir = TempDir::new("refs-sweep");
        rename_fixture(dir.path());
        let fs = Arc::new(FaultFs::new());
        let c = Collection::open(fs.clone(), dir.path()).unwrap();
        let before = user_files(dir.path());
        let start = fs.log().len();
        assert!(rename(&c).unwrap().applied);
        let ops: Vec<Op> = fs.log()[start..].iter().map(|(op, _)| *op).collect();
        (before, user_files(dir.path()), ops)
    };
    assert_ne!(before, after);
    let mut failures = 0;
    for (i, op) in ops.iter().enumerate() {
        let skip = ops[..i].iter().filter(|o| *o == op).count();
        for err in [InjectedError::DiskFull, InjectedError::Io] {
            let dir = TempDir::new("refs-sweep");
            rename_fixture(dir.path());
            let fs = Arc::new(FaultFs::new());
            let c = Collection::open(fs.clone(), dir.path()).unwrap();
            fs.inject(Fault::new(*op, err).after(skip));
            let result = rename(&c);
            fs.clear();
            let mut now = user_files(dir.path());
            now.retain(|(p, _)| !p.contains(".mrk-tmp-"));
            let at = format!("{err:?} at call {i} ({op:?})");
            match result {
                Err(e) => {
                    failures += 1;
                    assert_eq!(now, before, "{at}: {e}");
                    assert!(
                        c.recover_reference_renames().unwrap().is_empty(),
                        "{at}: record left behind"
                    );
                }
                // A document that could not be read is reported and blocks
                // the rename.
                Ok(r) if !r.applied => {
                    assert!(!r.unresolved.is_empty(), "{at}");
                    assert_eq!(now, before, "{at}");
                }
                Ok(_) => assert_eq!(now, after, "{at}"),
            }
        }
    }
    assert!(failures > 0);
}

#[test]
fn ac3_an_interrupted_rename_is_finished_by_recovery() {
    let (after, _) = {
        let dir = TempDir::new("refs-crash-clean");
        rename_fixture(dir.path());
        let c = open(&dir);
        c.rename_with_references(
            "notes/target.md",
            "moved.md",
            &ExternalGrants::new(),
            RenamePolicy::AllOrNothing,
        )
        .unwrap();
        (user_files(dir.path()), ())
    };
    let dir = TempDir::new("refs-crash");
    rename_fixture(dir.path());
    let before = user_files(dir.path());
    let fs = Arc::new(FaultFs::new());
    let c = Collection::open(fs.clone(), dir.path()).unwrap();
    // Every replace fails from the first edit on, so neither the edits nor
    // the "aborted" mark can be written: the state a crash leaves.
    fs.inject(Fault::new(Op::Rename, InjectedError::Io).always());
    let err = c
        .rename_with_references(
            "notes/target.md",
            "moved.md",
            &ExternalGrants::new(),
            RenamePolicy::AllOrNothing,
        )
        .unwrap_err();
    assert_eq!(err.kind, K::Io);
    fs.clear();
    let mut now = user_files(dir.path());
    now.retain(|(p, _)| !p.contains(".mrk-tmp-"));
    assert_eq!(now, before, "the move is undone at once");
    let recovered = c.recover_reference_renames().unwrap();
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].completed);
    assert!(recovered[0].skipped.is_empty());
    let mut now = user_files(dir.path());
    now.retain(|(p, _)| !p.contains(".mrk-tmp-"));
    assert_eq!(now, after, "recovery finishes the rename");
    assert!(c.recover_reference_renames().unwrap().is_empty());
}
