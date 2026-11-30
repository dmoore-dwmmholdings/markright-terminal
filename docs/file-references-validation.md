# File references validation (MRK-14, Disegno MRK-R2)

Code: `core/src/storage/references/` (resolve, extract, index, rename).
Tests: `core/tests/references.rs` and the unit tests in that module.

## What the core does

- Ordinary Markdown links, images and link definitions stay as written.
  MarkRight file cards (`:file[...]{src="..."}`) and includes
  (`::include{src="..."}`) are typed references. Links in code spans, code
  blocks and HTML are not references.
- A relative target resolves against the folder of the document that
  contains it. Targets are percent-decoded (strict UTF-8, no NUL), `\` is a
  folder separator, and `.`/`..` are applied before any file is looked at.
- `Collection::reference_index` checks every reference against one scan of
  the collection: exact match, Unicode normalization only (warning), case
  only (warning), several matches, missing file, folder, symbolic link,
  missing heading anchor or `#snippet=` id. It gives dependencies,
  backlinks, problems and a bundle plan.
- Refused before any disk access: `..` above the collection root (also
  when encoded as `%2E%2E` or `%2F`), hidden components, `//host` and
  `\\server` paths, drive-relative `C:x`, `~user`, queries.
- A path that goes through or ends at a symbolic link is never followed.
- Absolute, `C:\`, `~/` and `file:` targets are external. They are read
  only when the person selected that exact file (`ExternalGrants`); a
  folder grant covers no file. Bundles leave external files out unless
  `BundleOptions::include_external` is set.
- `rename_with_references` and `move_with_references` plan every text edit
  first. With `RenamePolicy::AllOrNothing` they change nothing and report
  every reference they cannot rewrite (target not located exactly, target
  that would leave the collection, ambiguous case match, unreadable
  document). Otherwise the plan is written to `.markright/transactions/`,
  the file is moved, and each edit is a conditional save. A failure rolls
  everything back. `recover_reference_renames` finishes a rename that a
  crash interrupted, and never overwrites a document changed since.

The rules match the Swift live-preview media scope (MRK-70,
`LivePreviewMediaScope`), except that `\` is a separator here. Follow-up:
let the Swift scope call this resolver through the C ABI instead of keeping
two copies of the rules.

## Evidence (2026-11-30)

| Check | Platform | Result |
| :- | :- | :- |
| `cargo test` (core, all suites) | macOS 26.6.2, APFS (case-insensitive), Rust 1.99.0 | pass |
| `cargo clippy --all-targets -D warnings` | same | pass |
| AC1 matrix: `ac1_text_resolution_is_normalized`, `ac1_matching_reports_normalization_and_case_differences` | same | pass |
| AC2: `ac2_traversal_hidden_and_encoded_escapes_are_refused`, `ac2_symbolic_links_are_never_followed`, `ac2_external_files_need_an_exact_grant_and_stay_out_of_bundles` | same | pass |
| AC3: rename, move, unresolved report, unreadable document, fault at every file-system step (disk full and I/O), crash recovery | same | pass |

## Not yet verified

- Windows: no run. Drive letters, UNC paths and `\` separators are tested
  as text only. NTFS case-insensitivity and reserved names are not run on
  NTFS.
- Linux: no run. On ext4, `NormalizationMismatch` and `CaseMismatch`
  references do not open; the tests check that they are reported, not how
  ext4 behaves.
- Case-sensitive APFS: not run. A collection with `Notes.md` and
  `notes.md` (reported as `Ambiguous`) cannot be created on the default
  volume, so it is untested.
- The symbolic-link test is Unix only.
- No client (Tauri, iOS bridge) uses the index yet.
