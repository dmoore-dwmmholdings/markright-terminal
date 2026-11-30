# Live-preview editing validation (MRK-20, MRK-R8)

This is the first slice of MRK-R8: the shared Rust projection, the C ABI
and Swift bridge (ADR 0006 decision 3), and an attribute-only text
controller for AppKit and UIKit. MRK-67 puts the controller in the Mac
research app editor (see "Mac app editor" below), and MRK-68 puts it in
the iOS app's whole-document editor (see "iOS app editor" below).

## Design

- The source text stays authoritative. The core returns display
  decorations only. The controller changes text attributes, never
  characters, so the caret, selection, undo stack and IME composition stay
  valid by construction.
- The active unit is every line the selection touches (half-open: a
  selection that ends at a line start does not touch that line). It grows
  to the minimum enclosing unit: fenced code, table, HTML block, setext
  heading, multi-line inline construct, or a Markright directive
  (include, script, data block).
- Syntax is hidden only after its delimiter bytes are checked. An
  incomplete construct is never hidden.
- Modes: `source` (no decorations), `live`, `reading` (no active unit).
- Offsets are UTF-16 half-open, to match `NSString`.
- The controller pauses while the view has marked text and resets typing
  attributes after each restyle, so new text is never born hidden.
- Errors fail closed: the view shows plain source and the text is not
  changed.

## One parse and incremental restyle (MRK-69, ABI 2)

- Each request parses once. The projection reuses the comrak tree that
  the extension recognizer reads (`Document::from_root`), so the parser's
  output is unchanged (CommonMark 652/652).
- Offsets are cheap on large files. `LineIndex` keeps a UTF-16 checkpoint
  every 64 bytes (none for ASCII). The recognizer and the projection find
  owned and contained ranges by binary search, not by linear scans.
- A `PreviewSession` (C: `mrk_session_*`) keeps the last result. On each
  update it finds the edit (common prefix and suffix, slid over repeated
  text), maps the old decorations into the new text, and diffs them. It
  returns the merged UTF-16 ranges to restyle and the decorations that
  overlap them. A change of kind or mode, a reset or any error gives a
  full restyle.
- The host may pass the range it saw edited (`edit_start`, `edit_end`;
  `MRK_NO_EDIT` for none). It widens the restyle where text storage reset
  attributes over more than the changed characters, for example when the
  host replaces the whole string.
- The stateless `mrk_live_preview` is kept. Its result reports one range,
  the whole source.
- Swift: `LivePreviewSession` wraps the session. `LivePreviewStyler.apply(
  _:restyle:to:)` resets each range to the base style and applies the
  changed decorations clipped to it; ties in style order keep projection
  order, so a range apply equals a full apply. The controller owns a
  session, collects edited ranges from
  `NSTextStorage.didProcessEditingNotification` (not its own attribute
  changes), and restyles only the reported ranges. Its public API is the
  same, plus `invalidate()` for a host that replaces the text storage.

Timing, release build, mean per request while typing 10 characters in the
middle of the generated fixture (`cargo run --release --example
live_preview_bench -- <KiB>`). The machine load average was 7 to 38, so
treat the numbers as rough.

| Fixture | Decorations | Before (origin/main) | After, stateless | After, session | Restyled per key |
| :- | -: | -: | -: | -: | :- |
| 64 KiB | 5,867 | 151.07 ms | 2.06 ms | 2.14 ms | 5 of 64,019 units, 0 decorations |
| 256 KiB | 23,220 | 2,442.22 ms | 8.14 ms | 8.89 ms | 5 of 255,371 units, 0 decorations |
| 1 MiB | 91,633 | not run | 34.19 ms | 37.54 ms | 5 of 1,021,579 units, 0 decorations |

Before this change, the host also restyled the whole text on each key.

## Active-block behavior (MRK-R8.AC2)

| Construct | Active unit | Inactive display |
| :- | :- | :- |
| Paragraph text, emphasis, links, images | Touched lines (plus a multi-line inline construct) | Markers hidden, roles styled; a paragraph of images shows them below it (MRK-70) |
| ATX heading | Line | `#` markers hidden, heading font |
| Setext heading | Text and underline lines | Underline hidden, heading font |
| Fenced code | Whole block, fences included | Fences dimmed, body monospaced |
| Table (GFM, and typed tables in .mrk) | Whole table | Grid: pipes line up, header bold, delimiters dimmed (MRK-70) |
| Raw HTML | Whole block | Literal, monospaced |
| Include (.mrk) | Whole directive | Literal, monospaced; a short excerpt of the included file shows below it (MRK-70) |
| Script, data block (.mrk) | Whole directive | Literal, monospaced, no inner styling |

## Evidence (2026-11-30, Mac, Xcode 27.2, Swift 6.4.2)

| Check | Result |
| :- | :- |
| MRK-70 re-run: `cargo test` (all suites; 17 live-preview, 11 media, 9 session tests incl. randomized media edits), `swift test` (11 bridge, 19 live-preview incl. 7 media), iOS simulator `build-for-testing` | Pass |
| `cargo test` (core, all suites; 17 live-preview tests incl. C ABI round trip and header check; 8 session tests: incremental equals full over typed, ambiguous, replaced and 1,200 random edits, plus the ABI 2 round trip and header) | Pass |
| `cargo clippy --all-targets` | Pass, no warnings |
| XCFramework build (macOS arm64+x86_64, iOS arm64, iOS simulator arm64) | Pass |
| `swift test` with warnings as errors: 9 bridge tests, 12 NSTextView tests (incl. incremental equals full restyle) | Pass |
| iOS simulator `build-for-testing`, warnings as errors | Pass |
| iOS simulator run (dedicated device by UDID, deleted after): 8 bridge tests, 3 UITextView tests | Pass (MRK-20 slice; not re-run for MRK-69, build-for-testing only) |

The NSTextView tests drive a real offscreen view through AppKit paths:
`insertText` keystroke by keystroke for emphasis, links and images (AC1);
undo and redo; programmatic marked text; multiline selection; paste
through a private pasteboard; `moveDown`, `moveToEndOfDocument` and
selection-extending moves; source and reading modes; and the
accessibility value and selected range.

## Mac app editor (MRK-67)

The native collection workspace in `spikes/macos-editor` now hosts the
controller in its `NSTextView` source editor.

- A segmented **Editor mode** control in the toolbar selects Source, Live
  or Reading. Live is the default. The control is disabled while text is
  composing, while a dialog is open and while the workspace is busy.
- Source mode uses the monospaced source face and no decorations. Live
  hides syntax outside the active unit. Reading previews every line and
  makes the view read-only but selectable.
- The document kind comes from the filename: `.md` is Markdown, any other
  extension is Markright.
- Mode changes and restyles change attributes only. They do not create a
  source revision, schedule a save or write to disk. Open and save keep
  using the workspace's existing `CollectionStore` path, so MRK-18's
  `core/src/storage` is not linked into the app.
- A programmatic source replacement (open, restore) posts no text-change
  notification, so the editor restyles it explicitly. Ordinary typing and
  selection changes restyle through the controller's own observers.
- The companion side panel from MRK-46 is still available. Its toolbar
  toggle is now named **Preview panel**.

Build: the Xcode project (`project.yml`) adds the bridge as a local Swift
package. The native check runner compiles the two bridge modules with
`swiftc` and links the core's macOS slice. Both need the XCFramework, so
run `bridge/apple/build-core-xcframework.sh --host-only` first.

| Check (2026-11-30, Mac, arm64) | Result |
| :- | :- |
| `run-native-collection-checks.py`: all 22 groups, warnings as errors | Pass |
| New group: hosted live editor (keystroke emphasis without caret jumps, active line revealed, source/live/reading switching through SwiftUI, programmatic restyle, undo/redo, marked-text pause) | Pass |
| New group: workspace live editor (default live, `.md` kind, exact typed bytes saved, mode switches make no revision or write) | Pass |
| `xcodegen` + `xcodebuild` Debug app build with the bridge package, warnings as errors, private DerivedData | Pass (re-run for MRK-70) |
| New group (MRK-70): workspace media (collection image shown below its block, web image refused without a fetch, active block literal, source and file unchanged) | Pass |

## Tables, images and includes (MRK-70, ABI 3)

The core adds display roles. The text is never changed: the grid and the
media are attributes and overlay views only, so copy, find, undo and the
saved file see the source.

- Tables. `TablePipe`, `TableHeader` and `TableDelimiter` style the
  cells. `TablePad(n)` sits after a cell's last character and asks for
  `n` extra columns, so every pipe of a column lines up. Mac and iOS add
  the pad as `.kern` of `n` monospaced space widths. GFM tables, tables
  without outer pipes, escaped `\|` and valid typed tables (`.mrk`) are
  covered; an invalid typed table stays literal. The active table shows
  no grid. Table syntax follows what is merged; profile versioning is
  unchanged while decision MRK-16 is open.
- Images and includes. `ImageTarget` and `IncludeTarget` mark the path
  as written. `MediaBlock(n)` marks a whole inactive block with `n`
  shown items (at most 8). Reference-style and escaped destinations get
  no target. A block that holds the caret is literal and has no
  `MediaBlock`.
- `mrk_snippet_range` (C) and `MarkrightCore.snippetRange` (Swift) find a
  unique `snippet` by id, in UTF-16, for include excerpts.
- `LivePreviewMediaScope` reads files for the preview. Since MRK-77 it
  has no rules of its own: the Rust core resolves and reads every target
  (see ABI 4 below).
- `LivePreviewMediaOverlay` (AppKit) puts an image view, an excerpt or a
  short refusal reason in the space the styler reserves below each media
  block (`Theme.mediaBlockHeight`, 0 by default, so iOS is unchanged).
- The Mac app passes a scope for the open document's collection. Known
  limit: `CollectionStore` refuses a collection folder that holds a
  non-document file, so an image must be added after the document is
  open. This is a store follow-up, not a display change.


## Rust resolver and composer in the preview (MRK-77, ABI 4)

The preview now uses the same reference rules (MRK-R2) and include
composition (MRK-R3) as export. The Swift rules that MRK-70 added to
`LivePreviewMediaScope` are deleted.

- C ABI 4 (additive, ADR 0006): `mrk_scope_open`, `mrk_scope_refresh`,
  `mrk_scope_affects`, `mrk_scope_image` with `mrk_media_*`, and
  `mrk_scope_compose` with `mrk_composition_*`. New status
  `MRK_STATUS_UNAVAILABLE`. ABI 1 to 3 calls are unchanged.
- `PreviewScope` (core, `storage/references/preview.rs`) indexes one
  collection. Images go through the reference resolver: URLs, paths that
  leave the collection, symbolic links, hidden names, other file types and
  files over the size limit are refused with a reason and a short message.
  Includes are composed by the core with the editor's unsaved text.
- Include errors (missing target, cycle, depth and size limits, missing
  snippet) show as a local diagnostic beside the include: a red "Error"
  or orange "Warning" line above the excerpt. A problem in a nested
  include shows beside the top-level include that leads to it.
- `LivePreviewMediaLibrary` holds one core scope per collection. Call
  `changed(path)` after a save; it rescans and posts `didChange`, and
  each preview that shows that file (the document, an image, or any
  document it includes directly or through other includes) reloads.
- Mac (`MacCollectionWorkspace`) and iOS (`CollectionLibrary`) keep one
  library per collection and call `changed` from the save path. iOS now
  has the media overlay (`LivePreviewMediaOverlayUIKit.swift`).

| Check (2026-11-30) | Result |
| :- | :- |
| `cargo test` (all suites, incl. 7 new `preview_media` tests and the ABI 4 header and round trip), `cargo clippy --all-targets`, `cargo fmt --check` | Pass |
| XCFramework build (all slices) | Pass |
| `swift test`, warnings as errors (12 media tests: core rules, collection images, unavailable collection, excerpts and snippets, include errors as diagnostics, overlay, nested problems, saving an included file refreshes dependents) | Pass |
| Mac native collection checks (25 groups, incl. workspace media) and Debug app build | Pass |
| iOS simulator unit bundle, 252 tests, incl. core media and refresh after an included save (dedicated device by UDID, deleted after) | Pass |

## iOS app editor (MRK-68)

The iOS research app in `spikes/ios-editor` hosts the controller in its
whole-document `UITextView` editor (the **Source** screen).

- A segmented **Editor mode** control above the editor selects Source,
  Live or Reading. Live is the default. The control is disabled while
  text is composing.
- Source mode uses the monospaced source face. Live hides syntax outside
  the active unit. Reading previews every line and makes the view
  read-only but selectable; its accessibility label is "Document reading
  view". The face is sized from the Dynamic Type body size when the
  editor opens.
- UIKit has no text-change notifications for this, so the editor's
  `UITextViewDelegate` coordinator drives the controller: every change or
  selection report restyles first, then reports the exact source. The
  controller pauses while text is marked; committing the composition
  restyles.
- The document kind comes from the filename, as on the Mac.
- Mode changes and restyles change attributes only. They make no source
  revision and schedule no save. Open and save keep the existing
  `CollectionStore` path. A SwiftUI-driven text replacement reaches no
  delegate method, so the editor restyles it explicitly.
- The per-block editors and the block reading view are unchanged. The
  MRK-46 companion panel toggle is now named **Preview panel**.

Build: `project.yml` adds the bridge as a local Swift package. Build the
full XCFramework (not `--host-only`) first. The simulator slice is arm64
only, so pass `ARCHS=arm64`.

| Check (2026-11-30, iOS 26.5 simulator, dedicated device by UDID, deleted after) | Result |
| :- | :- |
| `xcodebuild build-for-testing`, warnings as errors, private DerivedData | Pass |
| New unit class `NativeLivePreviewEditorTests` (7): delegate typing of emphasis, link and image without caret jumps, active line revealed, mode switches with no source revision, programmatic replacement, marked-text pause and commit, attached insertion undo/redo, reading refuses source commands | Pass |
| Full unit bundle: 248 tests | 238 pass; 10 assertion failures in the pre-existing `NativeTaskMarkerEditTests.testAttachedNativeRefusalRestoresOnlyTheExpandedCaretSelection`, which fails the same way on `origin/main` without this change |
| New UI test `LivePreviewEditorUITests` (Live default, typing, Reading keeps bytes and label, Source, exact bytes after Done editing) and the 12 `EditorInteractionTests`, including the accessibility audits | Pass (13) |
| `swift test --package-path spikes`, warnings as errors (shared Mac corpus) | Pass |

## Open gates

- Real OS input methods (MRK-55) and VoiceOver (MRK-54) are owner gates
  under ADR 0006. The tests here use programmatic marked text and the
  accessibility API only.
- The controller is in the Mac research app (MRK-67) and the iOS
  research app (MRK-68). The Mac checks are offscreen and programmatic,
  and the iOS checks run on a simulator only; an attended run with a real
  keyboard, IME and VoiceOver, and a physical iOS device, is still open.
- Windows and Linux (MRK-R8 on all platforms) are not started.
- Tables, images and includes display on Mac (MRK-70) and iOS
  (MRK-77), resolved and composed by the Rust core.
- A collection folder with images in it cannot be opened by the
  research store yet (see MRK-70 above).
- MRK-R8 stays open until these gates close.

## Reproduce

The bridge needs a Rust toolchain with the Apple targets. If the first
`cargo` on PATH has only the host standard library, point `CARGO` and
`RUSTC` at a rustup toolchain:

```sh
TC=$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin
export CARGO=$TC/cargo RUSTC=$TC/rustc CARGO_TARGET_DIR=$TMPDIR/mrk-target
bridge/apple/build-core-xcframework.sh
swift test --package-path bridge/apple -Xswiftc -warnings-as-errors
cd bridge/apple && xcodebuild -scheme MarkrightCoreBridge-Package \
  -destination 'generic/platform=iOS Simulator' ARCHS=arm64 build-for-testing
```

The iOS simulator slice is arm64 only, so pass `ARCHS=arm64`.
