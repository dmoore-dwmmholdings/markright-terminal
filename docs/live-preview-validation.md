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
| `cargo test` (core, all suites; 17 live-preview tests incl. C ABI round trip and header check) | Pass |
| `cargo clippy --all-targets` | Pass, no warnings |
| XCFramework build (macOS arm64+x86_64, iOS arm64, iOS simulator arm64) | Pass |
| `swift test` with warnings as errors: 8 bridge tests, 11 NSTextView tests | Pass |
| iOS simulator `build-for-testing`, warnings as errors | Pass |
| iOS simulator run (dedicated device by UDID, deleted after): 8 bridge tests, 3 UITextView tests | Pass |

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
- Each request parses twice (comrak, then the extension recognizer). Large
  documents need incremental restyle and one parse.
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
