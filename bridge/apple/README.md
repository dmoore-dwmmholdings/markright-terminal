# Apple bridge to the Markright core

A SwiftPM package that links the Rust core through its C ABI
(`include/markright_core.h`, ADR 0006 decision 3).

- `MarkrightCore`: Swift wrapper for `mrk_live_preview` (typed roles,
  typed errors, cancellation, ABI version check).
- `MarkrightLivePreview`: `LivePreviewStyler` and
  `LivePreviewTextController` for NSTextView and UITextView. They change
  attributes only. `LivePreviewMediaScope` reads images and includes
  inside one collection, and `LivePreviewMediaOverlay` shows them in an
  NSTextView (MRK-70).

Build the binary target first, then test:

```sh
./build-core-xcframework.sh          # or --host-only for macOS only
swift test -Xswiftc -warnings-as-errors
```

See `docs/live-preview-validation.md` for the toolchain note, the
evidence and the open gates.
