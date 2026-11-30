# Inclusion validation (MRK-15, Disegno MRK-R3)

Code: `core/src/storage/references/include.rs`.
Tests: `core/tests/inclusion.rs`.

## What the core does

- `Collection::compose(index, grants, root, root_text, limits)` renders a
  document with every `::include{src="..."}` replaced by the included
  document, or by one `:::snippet{id="..."}` region with `#snippet=id`. The
  root text can be unsaved editor text.
- Targets resolve with the MRK-14 rules (`Collection::reference_index`):
  relative to the document that holds the include, with the same traversal,
  hidden-name, symbolic-link, Unicode and case checks. There are no new
  resolution rules.
- Each included part is a Comrak subtree. `Composition::inclusions` records
  its source path, snippet, byte range, first line, directive span, heading
  offset, namespace and depth. The HTML wraps it in
  `<div class="mr-include" data-mr-origin="..." data-mr-snippet="..."
  data-mr-line="..." data-mr-inclusion="...">`.
- Links and images in included text keep their targets: they are rewritten
  relative to the root document's folder. A `#fragment` link inside an
  included part goes to that part's namespaced heading.
- Heading ids are `{namespace}--{slug}` for included parts and plain slugs
  for the root. Repeated includes get their own namespace. Every id in the
  output is unique (`Composition::anchors`).
- `headingOffset` adds up through nested includes. A level above 6 is shown
  as 6 with a `heading-level-overflow` warning, not clamped silently.
- Local errors replace only the include, with a visible, inert
  `<p class="mr-include-error">` and a diagnostic on the directive line:
  `include-missing`, `include-missing-snippet`, `include-duplicate-snippet`,
  `include-fragment` (a heading fragment), `include-invalid` (traversal and
  the other MRK-14 refusals), `include-cycle` (with the chain),
  `include-too-deep`, `include-too-many`, `include-too-large`,
  `include-unreadable` and `include-external`. MRK-14 portability warnings
  (normalization, case) become `include-portability` warnings and the
  include still works.
- External files are not included, even with a grant: an included file
  brings its own relative references, and a single-file grant gives no
  access to them (NFR: no recursive access).
- Output uses the baseline sanitizer options: raw HTML is escaped and
  unsafe URLs are dropped.
- Invalidation: `Composition::dependencies` lists every file read (with a
  content hash) and every target looked for and not found.
  `CompositionCache::get` returns an entry only while the root text and all
  dependencies are unchanged. `CompositionCache::invalidate(path)` drops
  every dependent preview or export. `ReferenceIndex::include_dependents`
  lists the documents a change affects, through nested includes and
  includes of missing files.

## Evidence (2026-11-30)

| Check | Platform | Result |
| :- | :- | :- |
| `cargo test` (core, all suites) | macOS 26.6.2, APFS, Rust 1.99.0 | pass |
| `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` | same | pass |
| AC1: `ac1_nested_includes_keep_source_relative_links_and_images`, `ac1_repeated_includes_have_unique_anchors`, `ac1_heading_offset_is_cumulative_and_overflow_is_reported` | same | pass |
| AC2: `ac2_missing_targets_and_snippets_are_local_errors`, `ac2_cycles_are_local_errors`, `ac2_depth_count_and_size_limits_are_local_errors`, `ac2_unsaved_root_text_is_used` | same | pass |
| AC3: `ac3_source_edits_invalidate_dependent_previews_and_exports` | same | pass |
| NFR: `nfr_external_files_are_not_included_even_when_granted`, `included_text_is_inert` | same | pass |

## Not yet verified

- The Mac live preview (MRK-70, `LivePreviewMediaScope`) does not call
  `compose` yet. That needs a C ABI export for the collection, index and
  composition, and Swift work in the editor. It is left for a follow-up so
  as not to collide with MRK-76 in `ffi.rs`.
- Windows and Linux: no run.
- Headings inside included blockquotes and lists get ids the same way;
  only top-level `::include` lines are includes (format 0.1 grammar).
