# Live-preview editing validation (MRK-20, MRK-R8)

This is the first slice of MRK-R8: the shared Rust projection, the C ABI
and Swift bridge (ADR 0006 decision 3), and an attribute-only text
controller for AppKit and UIKit. It does not yet put the controller in a
shipping app.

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
| Paragraph text, emphasis, links, images | Touched lines (plus a multi-line inline construct) | Markers hidden, roles styled |
| ATX heading | Line | `#` markers hidden, heading font |
| Setext heading | Text and underline lines | Underline hidden, heading font |
| Fenced code | Whole block, fences included | Fences dimmed, body monospaced |
| Table | Whole table | Literal, monospaced (grid rendering is a follow-up) |
| Raw HTML | Whole block | Literal, monospaced |
| Include, script, data block (.mrk) | Whole directive | Literal, monospaced, no inner styling |

## Evidence (2026-11-30, Mac, Xcode 27.2, Swift 6.4.2)

| Check | Result |
| :- | :- |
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

## Open gates

- Real OS input methods (MRK-55) and VoiceOver (MRK-54) are owner gates
  under ADR 0006. The tests here use programmatic marked text and the
  accessibility API only.
- The controller is not yet wired into the Mac research app or an iOS app.
- Windows and Linux (MRK-R8 on all platforms) are not started.
- Table grid rendering, image loading and include resolution are display
  follow-ups.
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
