//! MRK-15 / Disegno MRK-R3: document and snippet inclusion.
//!
//! AC1: nested and repeated includes keep source-relative images and links,
//! and every anchor stays unique. AC2: missing snippets, cycles and depth,
//! count and size limits are local errors; the rest of the document still
//! renders. AC3: a source edit invalidates every dependent preview and
//! cached export.

mod common;

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use common::TempDir;
use markright_core::storage::{
    Collection, Composition, CompositionCache, ExternalGrants, IncludeLimits, RealFs,
};

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn compose_with(dir: &TempDir, root: &str, limits: IncludeLimits) -> Composition {
    let c = Collection::open(Arc::new(RealFs), dir.path()).unwrap();
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let text = std::fs::read_to_string(dir.path().join(root)).unwrap();
    c.compose(&index, &grants, root, &text, limits).unwrap()
}

fn compose(dir: &TempDir, root: &str) -> Composition {
    compose_with(dir, root, IncludeLimits::default())
}

fn codes(c: &Composition) -> Vec<&'static str> {
    c.diagnostics.iter().map(|d| d.diagnostic.code).collect()
}

fn ids(html: &str) -> Vec<String> {
    html.split(" id=\"")
        .skip(1)
        .map(|s| s.split('"').next().unwrap().to_owned())
        .collect()
}

#[test]
fn ac1_nested_includes_keep_source_relative_links_and_images() {
    let dir = TempDir::new("inc-relative");
    write(
        dir.path(),
        "book.mrk",
        "# Book\n\n::include{src=\"parts/ch1.mrk\"}\n\nAfter.\n",
    );
    write(
        dir.path(),
        "parts/ch1.mrk",
        "# Chapter one\n\n![Figure](img/fig.png)\n\nSee [two](ch2.mrk#start), \
         [here](#chapter-one) and [web](https://example.com/x).\n\n\
         ::include{src=\"../shared/notes.mrk#snippet=warn\"}\n",
    );
    write(dir.path(), "parts/ch2.mrk", "# Start\n");
    write(dir.path(), "parts/img/fig.png", "png");
    write(
        dir.path(),
        "shared/notes.mrk",
        "Outside.\n\n:::snippet{id=\"warn\"}\n## Careful\n\n![Icon](icons/w.png)\n:::\n",
    );
    write(dir.path(), "shared/icons/w.png", "png");
    let c = compose(&dir, "book.mrk");
    assert!(codes(&c).is_empty(), "{:?}", c.diagnostics);
    let h = &c.html;
    assert!(h.contains("src=\"parts/img/fig.png\""), "{h}");
    assert!(h.contains("href=\"parts/ch2.mrk#start\""), "{h}");
    assert!(h.contains("href=\"https://example.com/x\""), "{h}");
    assert!(h.contains("src=\"shared/icons/w.png\""), "{h}");
    assert!(!h.contains("Outside."), "only the snippet is included: {h}");
    assert!(!h.contains(":::"), "{h}");
    assert!(h.contains("After."), "{h}");
    // The same-document link follows the chapter's namespace.
    let ch = c.anchors.iter().find(|a| a.local == "chapter-one").unwrap();
    assert!(h.contains(&format!("href=\"#{}\"", ch.id)), "{h}");
    // Origins: root, chapter, snippet, with lines and nesting.
    assert_eq!(c.inclusions.len(), 3);
    assert_eq!(c.inclusions[1].path, "parts/ch1.mrk");
    assert_eq!(c.inclusions[1].parent, Some(0));
    assert_eq!(c.inclusions[2].path, "shared/notes.mrk");
    assert_eq!(c.inclusions[2].snippet.as_deref(), Some("warn"));
    assert_eq!(c.inclusions[2].parent, Some(1));
    assert_eq!(c.inclusions[2].line, 4);
    assert_eq!(c.inclusions[2].depth, 2);
    assert!(h.contains("data-mr-origin=\"parts/ch1.mrk\""), "{h}");
    assert!(
        h.contains(
            "data-mr-origin=\"shared/notes.mrk\" data-mr-snippet=\"warn\" data-mr-line=\"4\""
        ),
        "{h}"
    );
}

#[test]
fn ac1_repeated_includes_have_unique_anchors() {
    let dir = TempDir::new("inc-anchors");
    write(
        dir.path(),
        "a.mrk",
        "# Intro\n\n::include{src=\"s.mrk#snippet=x\"}\n\n::include{src=\"s.mrk#snippet=x\"}\n\n\
         ::include{src=\"s.mrk\"}\n\n# Intro\n",
    );
    write(
        dir.path(),
        "s.mrk",
        "# Intro\n\n:::snippet{id=\"x\"}\n## Intro\n\n[self](#intro)\n:::\n",
    );
    let c = compose(&dir, "a.mrk");
    assert!(codes(&c).is_empty(), "{:?}", c.diagnostics);
    let all = ids(&c.html);
    assert_eq!(all.len(), 6, "{}", c.html);
    assert_eq!(
        all.iter().collect::<HashSet<_>>().len(),
        all.len(),
        "{all:?}"
    );
    assert_eq!(all.len(), c.anchors.len());
    // The root keeps its own ids.
    assert_eq!(all[0], "intro");
    // Each repeated include has its own namespace.
    let ns: Vec<&str> = c.inclusions[1..]
        .iter()
        .map(|i| i.namespace.as_str())
        .collect();
    assert_eq!(ns.iter().collect::<HashSet<_>>().len(), ns.len(), "{ns:?}");
}

#[test]
fn ac1_heading_offset_is_cumulative_and_overflow_is_reported() {
    let dir = TempDir::new("inc-offset");
    write(
        dir.path(),
        "a.mrk",
        "# Top\n\n::include{src=\"b.mrk\" headingOffset=\"2\"}\n",
    );
    write(
        dir.path(),
        "b.mrk",
        "# Bee\n\n::include{src=\"c.mrk\" headingOffset=\"2\"}\n",
    );
    write(dir.path(), "c.mrk", "# Sea\n\n### Deep\n");
    let c = compose(&dir, "a.mrk");
    assert!(
        c.html.contains("<h3 id=\"b-mrk--bee\">Bee</h3>"),
        "{}",
        c.html
    );
    assert!(
        c.html.contains("<h5 id=\"c-mrk--sea\">Sea</h5>"),
        "{}",
        c.html
    );
    assert!(
        c.html.contains("<h6 id=\"c-mrk--deep\">Deep</h6>"),
        "{}",
        c.html
    );
    assert_eq!(codes(&c), ["heading-level-overflow"]);
    let d = &c.diagnostics[0];
    assert_eq!(d.path, "c.mrk");
    assert_eq!(d.diagnostic.span.line, 3);
}

#[test]
fn ac2_missing_targets_and_snippets_are_local_errors() {
    let dir = TempDir::new("inc-missing");
    write(
        dir.path(),
        "a.mrk",
        "Before.\n\n::include{src=\"gone.mrk\"}\n\n::include{src=\"b.mrk#snippet=nope\"}\n\n\
         ::include{src=\"b.mrk#heading\"}\n\n::include{src=\"../outside.mrk\"}\n\n\
         ::include{src=\"b.mrk#snippet=dup\"}\n\nAfter.\n",
    );
    write(
        dir.path(),
        "b.mrk",
        "# Heading\n\n:::snippet{id=\"dup\"}\none\n:::\n\n:::snippet{id=\"dup\"}\ntwo\n:::\n",
    );
    let c = compose(&dir, "a.mrk");
    let got = codes(&c);
    assert!(got.contains(&"include-missing"), "{got:?}");
    assert!(got.contains(&"include-missing-snippet"), "{got:?}");
    assert!(got.contains(&"include-fragment"), "{got:?}");
    assert!(got.contains(&"include-invalid"), "{got:?}");
    assert!(
        got.iter().all(|c| c.starts_with("include-")) && got.len() == 5,
        "{got:?}"
    );
    assert!(
        c.html.contains("Before.") && c.html.contains("After."),
        "{}",
        c.html
    );
    assert_eq!(
        c.html.matches("class=\"mr-include-error\"").count(),
        5,
        "{}",
        c.html
    );
    // Errors point at the directive line in the including document.
    assert!(c.diagnostics.iter().all(|d| d.path == "a.mrk"));
    assert_eq!(c.diagnostics[0].diagnostic.span.line, 3);
    // A missing target is still a dependency, so creating it invalidates.
    assert_eq!(c.dependencies.get("gone.mrk"), Some(&None));
}

#[test]
fn ac2_cycles_are_local_errors() {
    let dir = TempDir::new("inc-cycle");
    write(
        dir.path(),
        "a.mrk",
        "A.\n\n::include{src=\"b.mrk\"}\n\nEnd A.\n",
    );
    write(
        dir.path(),
        "b.mrk",
        "B.\n\n::include{src=\"a.mrk\"}\n\nEnd B.\n",
    );
    write(
        dir.path(),
        "self.mrk",
        "S.\n\n::include{src=\"self.mrk\"}\n",
    );
    let c = compose(&dir, "a.mrk");
    assert_eq!(codes(&c), ["include-cycle"]);
    assert!(
        c.diagnostics[0]
            .diagnostic
            .message
            .contains("a.mrk includes b.mrk includes a.mrk")
    );
    assert_eq!(c.diagnostics[0].path, "b.mrk");
    for t in ["A.", "B.", "End A.", "End B."] {
        assert!(c.html.contains(t), "{t}: {}", c.html);
    }
    let s = compose(&dir, "self.mrk");
    assert_eq!(codes(&s), ["include-cycle"]);
    // A snippet of the same document is not a cycle.
    write(
        dir.path(),
        "own.mrk",
        "::include{src=\"#snippet=x\"}\n\n:::snippet{id=\"x\"}\nShared.\n:::\n",
    );
    let o = compose(&dir, "own.mrk");
    assert!(codes(&o).is_empty(), "{:?}", o.diagnostics);
    assert_eq!(o.html.matches("Shared.").count(), 2, "{}", o.html);
}

#[test]
fn ac2_unsaved_root_text_is_used() {
    let dir = TempDir::new("inc-unsaved");
    write(dir.path(), "own.mrk", "Saved.\n");
    let c = Collection::open(Arc::new(RealFs), dir.path()).unwrap();
    let grants = ExternalGrants::new();
    let index = c.reference_index(&grants).unwrap();
    let text = "::include{src=\"own.mrk#snippet=x\"}\n\n:::snippet{id=\"x\"}\nDraft.\n:::\n";
    let comp = c
        .compose(&index, &grants, "own.mrk", text, IncludeLimits::default())
        .unwrap();
    assert!(codes(&comp).is_empty(), "{:?}", comp.diagnostics);
    assert_eq!(comp.html.matches("Draft.").count(), 2, "{}", comp.html);
}

#[test]
fn ac2_depth_count_and_size_limits_are_local_errors() {
    let dir = TempDir::new("inc-limits");
    write(
        dir.path(),
        "a.mrk",
        "A.\n\n::include{src=\"b.mrk\"}\n\nEnd.\n",
    );
    write(dir.path(), "b.mrk", "B.\n\n::include{src=\"c.mrk\"}\n");
    write(dir.path(), "c.mrk", "C.\n");
    let deep = IncludeLimits {
        max_depth: 1,
        ..IncludeLimits::default()
    };
    let c = compose_with(&dir, "a.mrk", deep);
    assert_eq!(codes(&c), ["include-too-deep"]);
    assert!(c.html.contains("B.") && !c.html.contains("C.") && c.html.contains("End."));

    let many = IncludeLimits {
        max_includes: 1,
        ..IncludeLimits::default()
    };
    let c = compose_with(&dir, "a.mrk", many);
    assert_eq!(codes(&c), ["include-too-many"]);
    assert!(c.html.contains("B.") && !c.html.contains("C."));

    let small = IncludeLimits {
        max_bytes: 29,
        ..IncludeLimits::default()
    };
    let c = compose_with(&dir, "a.mrk", small);
    assert_eq!(codes(&c), ["include-too-large"]);
    assert!(c.html.contains("B.") && !c.html.contains("C."));
}

#[test]
fn nfr_external_files_are_not_included_even_when_granted() {
    let dir = TempDir::new("inc-external");
    let outside = TempDir::new("inc-external-src");
    write(outside.path(), "x.mrk", "Secret.\n");
    let file = outside.path().join("x.mrk").canonicalize().unwrap();
    write(
        dir.path(),
        "a.mrk",
        &format!("::include{{src=\"{}\"}}\n\nStill here.\n", file.display()),
    );
    let c = Collection::open(Arc::new(RealFs), dir.path()).unwrap();
    let mut grants = ExternalGrants::new();
    grants.grant_user_selected(file).unwrap();
    let index = c.reference_index(&grants).unwrap();
    let text = std::fs::read_to_string(dir.path().join("a.mrk")).unwrap();
    let comp = c
        .compose(&index, &grants, "a.mrk", &text, IncludeLimits::default())
        .unwrap();
    assert_eq!(codes(&comp), ["include-external"]);
    assert!(!comp.html.contains("Secret."));
    assert!(comp.html.contains("Still here."));
}

#[test]
fn included_text_is_inert() {
    let dir = TempDir::new("inc-inert");
    write(dir.path(), "a.mrk", "::include{src=\"b.mrk\"}\n");
    write(
        dir.path(),
        "b.mrk",
        "<script>alert(1)</script>\n\n[x](javascript:alert(1))\n",
    );
    write(dir.path(), "q\"<.mrk", "Odd.\n");
    let c = compose(&dir, "a.mrk");
    assert!(!c.html.contains("<script>"), "{}", c.html);
    assert!(!c.html.contains("javascript:"), "{}", c.html);
}

#[test]
fn ac3_source_edits_invalidate_dependent_previews_and_exports() {
    let dir = TempDir::new("inc-invalidate");
    write(
        dir.path(),
        "a.mrk",
        "::include{src=\"b.mrk\"}\n\n::include{src=\"new.mrk\"}\n",
    );
    write(dir.path(), "b.mrk", "::include{src=\"c.mrk#snippet=s\"}\n");
    write(dir.path(), "c.mrk", ":::snippet{id=\"s\"}\nOld.\n:::\n");
    write(dir.path(), "solo.mrk", "Alone.\n");
    let grants = ExternalGrants::new();
    let col = Collection::open(Arc::new(RealFs), dir.path()).unwrap();
    let index = col.reference_index(&grants).unwrap();
    let text = |p: &str| std::fs::read_to_string(dir.path().join(p)).unwrap();
    let mut cache = CompositionCache::new();
    for root in ["a.mrk", "b.mrk", "solo.mrk"] {
        let comp = col
            .compose(&index, &grants, root, &text(root), IncludeLimits::default())
            .unwrap();
        cache.insert(comp);
    }
    assert!(
        cache
            .get("a.mrk", &text("a.mrk"), &index)
            .unwrap()
            .html
            .contains("Old.")
    );

    // Open documents that a change to c.mrk or to the missing new.mrk affects.
    assert_eq!(index.include_dependents("c.mrk"), ["a.mrk", "b.mrk"]);
    assert_eq!(index.include_dependents("new.mrk"), ["a.mrk"]);
    assert!(index.include_dependents("solo.mrk").is_empty());

    // An edit of the snippet's file: dependents are stale and are dropped.
    write(dir.path(), "c.mrk", ":::snippet{id=\"s\"}\nNew.\n:::\n");
    let index = col.reference_index(&grants).unwrap();
    assert!(cache.get("a.mrk", &text("a.mrk"), &index).is_none());
    assert!(cache.get("b.mrk", &text("b.mrk"), &index).is_none());
    assert!(cache.get("solo.mrk", &text("solo.mrk"), &index).is_some());
    assert_eq!(cache.invalidate("c.mrk"), ["a.mrk", "b.mrk"]);
    assert_eq!(cache.len(), 1);
    let fresh = col
        .compose(
            &index,
            &grants,
            "a.mrk",
            &text("a.mrk"),
            IncludeLimits::default(),
        )
        .unwrap();
    assert!(fresh.html.contains("New.") && !fresh.html.contains("Old."));

    // Creating a missing include target makes the composition stale too.
    cache.insert(fresh);
    write(dir.path(), "new.mrk", "Created.\n");
    let index = col.reference_index(&grants).unwrap();
    assert!(cache.get("a.mrk", &text("a.mrk"), &index).is_none());
    assert_eq!(cache.invalidate("new.mrk"), ["a.mrk"]);

    // An unsaved edit of the root itself is stale for its own entry.
    let comp = col
        .compose(
            &index,
            &grants,
            "solo.mrk",
            "Alone.\n",
            IncludeLimits::default(),
        )
        .unwrap();
    assert!(comp.is_current(&index, "Alone.\n"));
    assert!(!comp.is_current(&index, "Alone, edited.\n"));
}
