# Static export and bundle validation (MRK-17, Disegno MRK-R5)

Code: `core/src/storage/references/static_export.rs`,
`core/src/storage/bundle/` (`mod.rs`, `tar.rs`, `sha256.rs`).
Tests: `core/tests/static_export.rs`, `core/tests/export_hardening.rs`
(MRK-79) and unit tests in those modules.
Command-line entry point: `core/examples/mrk_export.rs`.

## Static export

- `Collection::export_static(index, grants, root, root_text, frozen,
  options)` returns a `StaticExport` with flattened Markdown and one
  self-contained HTML document. It runs the MRK-15 composer
  (`compose_with`) once per format. Includes and snippets resolve with the
  MRK-14 and MRK-15 rules. There are no new resolution rules.
- Markdown: every include is replaced by the included text, inside a
  `<!-- markright-include origin="..." ... -->` and
  `<!-- /markright-include -->` comment pair. Include errors are a visible
  blockquote. Raw HTML blocks become fenced `html` code, inline raw HTML
  becomes text, and link or image targets that Comrak treats as dangerous
  (such as `javascript:`) are removed with an `unsafe-url-removed` note.
- HTML: a complete document with a Content Security Policy of
  `default-src 'none'; img-src data:; style-src 'unsafe-inline';
  base-uri 'none'; form-action 'none'`. There is no script, no remote load
  and no form. Raw HTML is not rendered. Local images resolve with the MRK-14
  `check()` and are embedded as `data:` URIs (PNG, JPEG, GIF, WebP, AVIF and
  SVG; an SVG in an `<img>` cannot run script). SVG and AVIF are written as
  raw `<img>` tags, because Comrak's safe renderer blanks those `data:` types.
  Limits: 16 MiB per image and 64 MiB in total. Remote, external,
  unresolved, unreadable or over-budget images become a visible
  `mr-missing-asset` placeholder with a note.
- The output is byte-for-byte stable for the same input. Code blocks are
  written by the exporter, so attribute order does not change between runs.

## Computed output

- Scripts never run during export. Each `markright-js` block is kept as
  inert source, followed by its frozen result.
- `script_fingerprints(document)` gives the SHA-256 of each script's fence
  and of each input's data or table content. The app stores results with
  these fingerprints in `FrozenResults`.
- Each script gets a state: `current` (the fingerprints match), `stale` (the
  script or an input changed since the result was frozen; the last result is
  kept and labeled) or `missing` (no result). The state is in
  `StaticExport::computed` and visible in both formats
  (`data-mr-state` in HTML, a labeled blockquote in Markdown).

## Bundles

- `Collection::export_bundle(index, grants, roots, frozen, options, limits,
  out)` writes a strict ustar archive:
  - `manifest.json` first: format `markright-bundle`, version 1, the roots,
    and every file with its path, role, size and SHA-256. It also lists the
    external targets that were left out and the broken references.
  - `source/<path>`: the original bytes of every root and every file they
    reference or include, transitively. Nothing is rewritten.
  - `export/<stem>.md` and `export/<stem>.html` for each root.
  - `external/<n>-<name>`: files outside the collection, only with
    `BundleOptions { include_external: true }` and a user grant.
- External files are left out by default.
- `read_bundle(input, limits)` checks everything in memory before anything is
  written:
  - only regular files; links, folders, devices and other entry types are
    refused;
  - no absolute paths or backslashes; every name passes the MRK-14 name
    rules (`name::components`: no `..`, empty, hidden or reserved names, and
    a depth limit); every path must be NFC and must use the prefix of its
    role;
  - no two paths that are the same after case folding or normalization, and
    no file that is also a folder;
  - the manifest lists exactly the files in the archive, with matching sizes
    and SHA-256 hashes;
  - every root is a bundled source document;
  - header checksums, octal fields and end-of-archive blocks are checked.
- Limits (`BundleLimits::default()`): 10,000 entries, 256 MiB per file and
  512 MiB in total. Sizes are checked before reading the data.
- `VerifiedBundle::materialize(fs, dest)` and `import_bundle` write to a
  staging folder next to `dest` and then rename it to `dest`. `dest` must not
  exist. If any write fails, the staging folder is removed. Source files go to
  their original paths. Exports and external files go to
  `.markright/export/` and `.markright/external/`.
- The imported folder is a normal collection. Every file opens in a plain
  text editor.

## Dependencies

No new crates. SHA-256 (FIPS 180-4) and the ustar reader and writer are
small, local implementations with test vectors. Base64 is local too. A tar or
hash crate would add more unsafe surface and more format features (links,
sparse files, long names) than the import needs.

## Known limits

- The Markdown export keeps remote image links and collection-relative image
  paths. Use the HTML export, or a bundle, for a fully self-contained copy.
- Namespaced heading ids exist only in the HTML. Included documents' header
  comments stay in the Markdown as inert comments.
- Paths over 100 bytes use the ustar prefix field. A path that does not fit
  is refused with `PathTooLong`.
- The command-line example passes no frozen results, so all computed output
  is `missing`. The app must pass its runtime's results.

## Remaining work

- Mac app wiring: export and import commands, save panels, and showing notes.
- A runtime that stores `FrozenResults` keyed by the fingerprints.
- Platform evidence (iOS sandbox file access).
- The open item in "MRK-79 security review" below: the owner decision on
  imported exports. MRK-81 fixed the other residual risks (see "MRK-81
  import hardening").

## MRK-79 security review

The review attacked the MRK-17 code as a hostile bundle author and as a
hostile document author. All tests are std only. No dependency was added.

### Findings and fixes

| # | Finding | Severity | Fix |
| :- | :- | :- | :- |
| 1 | `tar::read_all` reserved the size from the header (up to 256 MiB) before it read any data. A 1 KB archive could make the reader reserve 256 MiB per entry. | Medium (memory) | The reservation is capped at 1 MiB. The data grows only as it is read. |
| 2 | Bytes in the block padding after an entry's data were ignored. Two different archives gave the same files, and the padding could hide data. | Low | The padding must be zero, or the archive is `Corrupt`. |
| 3 | A regular file could have a link target (`linkname`). | Low | A link target on any entry is `Corrupt`. |
| 4 | When a write failed partway, the partial file stayed and the staging folder (`.mrk-tmp-*`) stayed next to `dest`. | Medium (no partial output) | `write_stage` removes the partial file, so the cleanup removes the staging folder. |
| 5 | If the rename succeeded and the final folder sync failed, the cleanup still ran against the staging path. | Low | The cleanup runs only if the rename did not succeed. `dest` is then complete. |
| 6 | The manifest could list any number of files. The listing was only bounded by the manifest size. | Low | A manifest that lists more files than `max_entries` is `TooLarge`. |
| 7 | An embedded SVG or AVIF image became `<img src="">` with no note, because Comrak's safe renderer blanks those `data:` types. | Low (not security; silent loss) | The exporter writes these as raw `<img>` tags. The URI is built from a fixed MIME type and base64. The alt text and title are escaped. |

### Evidence

- SHA-256 (`sha256.rs` unit tests): the FIPS 180-4 vectors, the NIST CAVP
  `SHA256ShortMsg` vectors, every padding boundary (55, 56, 63, 64, 119, 120
  and others), every length from 0 to 512 bytes against a hashlib reference,
  and single-bit flips.
- tar (`tar.rs` unit tests): strict octal fields (no base-256, signs, empty
  fields or `8`/`9`), no allocation from a 200 MiB size claim, link types,
  link targets and padding.
- `core/tests/export_hardening.rs`:
  - hostile paths in the `name` and `prefix` fields: traversal, absolute,
    trailing slash, `./`, hidden, `.markright`, reserved Windows names, `:`,
    `\`, control characters, NFD, a wrong role, and a depth over 32;
  - malformed headers: NUL or data after the NUL in the name, non-UTF-8 name
    or prefix, base-256 or non-octal size, GNU magic, no magic, wrong version,
    link target, bad checksum, padding data, data after the end marker, a
    lone zero block, and every non-regular type flag (including PAX `x`/`g`
    and GNU `L`/`K`);
  - every truncation of a valid bundle is refused;
  - every single-byte change of a valid bundle is refused or gives exactly the
    same files;
  - 2,000 random byte strings and 3,000 random archives (seeded xorshift, a
    hostile path alphabet, lying manifests and link entries): no panics, and
    every accepted archive writes only safe, distinct paths inside `dest`;
  - entry-count, total-size, manifest-listing and size-claim bombs;
  - a `FaultFs` fault at each folder creation, write, sync, folder sync and
    rename: the parent folder is left empty, or holds only the complete
    `dest`;
  - an existing `dest` (folder, file or dangling link) is never touched;
  - a hostile Markdown corpus (script, event handlers, `javascript:` and
    obfuscated variants, `vbscript:`, `data:text/html`, `file:`, remote and
    protocol-relative images, iframe, object, embed, meta refresh, base,
    form, style `@import` and `url()`, a fence info string with
    `"><script>`, title attribute breakouts, and an include with the same
    content). A tag and attribute scanner finds no script, no handler, no
    script URL and no network load in the HTML. The flattened Markdown
    stays inert even in a renderer that passes raw HTML.
- Every refused import leaves the parent folder of `dest` empty.

### Residual risks

MRK-81 fixed four of the five residual risks that this review found. See
"MRK-81 import hardening" below. One remains:

- Another process of the same user can change the staging folder while it is
  filled. This is a same-user race and gives no new access.

### Owner decision needed

An imported bundle's `export/*.html` and `export/*.md` are written by the
bundle author, not by this app. The import checks their names, sizes and
hashes, but not their content, and writes them to `.markright/export/`. The
same applies to `markright-js` blocks in imported sources. Options:

1. Keep them, and treat them as untrusted: the app must only show them in a
   sandbox with no script and no network.
2. Drop them on import, and make new exports from the imported sources.
3. Keep them only if they match a new export of the imported sources.

## MRK-81 import hardening

MRK-81 fixed the residual risks of the MRK-79 review. It does not change what
the import does with imported `export/*.html`, `export/*.md` or `markright-js`
blocks. That is still the owner decision above.

| # | Risk | Fix |
| :- | :- | :- |
| 1 | `dest` was checked and then the staging folder was renamed. On macOS, `rename` replaces an empty folder, so a folder created at `dest` between the check and the rename was replaced. | `storage::fs::rename_noreplace` (and `Fs::rename_noreplace`) renames only if nothing is at the destination, in one system call: `renameatx_np` with `RENAME_EXCL` on Apple platforms, `renameat2` with `RENAME_NOREPLACE` on Linux. If the file system or kernel does not support the flag, and on other platforms, it falls back to check-then-rename (documented in `fs.rs`). The import's final rename uses it, and an existing destination is `DestinationExists`. The existing `rename` callers are unchanged. |
| 2 | The name rules allowed bidirectional controls and zero-width characters, so a name could look like another name. | `name::name_problem` refuses them with `HIDDEN_CHAR_PROBLEM`: "name contains an invisible or text-direction character (a bidirectional control or a zero-width character), which can make it look like another name". ZWJ and ZWNJ are allowed only between two visible non-ASCII characters (emoji sequences, Persian and Indic text). Tag characters are allowed only in a flag sequence after U+1F3F4. Variation selectors are allowed. This is a shared rule: it applies to every collection name, so an existing file with such a name is now skipped by scans as an invalid name. |
| 3 | The manifest's `broken` and `excluded_external` strings were not checked. | Each string must be 1 to 4,096 bytes (`MAX_NOTE_BYTES`), with no control characters and no hidden characters. Each list is bounded by `max_entries`. A `broken` source must be a document in `source/`. A `broken` that is not a list of `[source, target]` pairs is refused. The same `check_manifest` runs on export, so a document whose broken or external target has such characters cannot be exported. |
| 4 | `read_bundle` held the whole bundle in memory. | `import_bundle` and the new `verify_bundle` stream. `tar::Reader` reads one header at a time and checks its limits before any data. The manifest must be the first entry; it is read (up to 8 MiB) and checked before any file. Each entry's size is compared with the listing before its data is read. The data is copied in 64 KiB blocks (`STREAM_BUFFER`) into the staging folder through the incremental `Sha256`. A hash or padding error removes the staging folder. `read_bundle` stays for callers that want the bytes in memory. |

API change: `import_bundle` returns the `BundleManifest`, not a
`VerifiedBundle`. `Fs` has two new methods: `write_new_from` and
`rename_noreplace`.

Because the import streams, a bundle with several defects reports the first
defect in stream order. For example, an unlisted entry is reported before a
total-size bomb further on.

### Evidence

- `core/tests/import_hardening.rs`:
  - `rename_noreplace` onto an empty folder, a non-empty folder, a file and a
    dangling link gives `AlreadyExists`, and both sides are unchanged;
  - a file system that creates `dest` just before the final rename: the
    import is `DestinationExists`, the racer's folder is kept and empty, and
    no staging folder is left (streaming and in-memory paths);
  - 200 rounds of a real second thread that creates `dest` and writes a file
    during the import: either the import's complete folder or the racer's
    folder with its file, never a mix or a replaced folder;
  - 16 hidden characters at the start, middle and end of names, and between
    Hebrew letters, the RLO spoof, and misplaced joiners and tags are refused;
    emoji ZWJ sequences, Persian ZWNJ, variation selectors and subdivision
    flags are allowed;
  - a bundle path with a hidden character (in a file or folder name) is
    `InvalidPath` with the clear reason;
  - `broken` and `excluded_external` strings that are empty, too long, or
    have control, C1 or hidden characters, a `broken` source that is not a
    document in `source/`, wrong shapes, and lists over the entry limit are
    refused; valid strings, including Persian text with a ZWNJ, are accepted.
- `core/tests/import_memory.rs`: a counting global allocator measures the
  peak heap while a 64 MiB bundle, generated as it is read, is verified and
  imported. Both stay under 4 MiB. The control: `read_bundle` of the same
  bundle peaks above 64 MiB.
- `sha256.rs`: incremental updates match the one-shot hash.
- The existing MRK-17 and MRK-79 tests pass unchanged, apart from the
  multi-defect cases whose first defect changed with the stream order.
- `cargo check --lib` passes for `x86_64-unknown-linux-gnu`,
  `x86_64-pc-windows-msvc` and `aarch64-apple-ios`.
