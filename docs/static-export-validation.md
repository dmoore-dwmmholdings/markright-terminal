# Static export and bundle validation (MRK-17, Disegno MRK-R5)

Code: `core/src/storage/references/static_export.rs`,
`core/src/storage/bundle/` (`mod.rs`, `tar.rs`, `sha256.rs`).
Tests: `core/tests/static_export.rs` and unit tests in those modules.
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
  SVG; an SVG in an `<img>` cannot run script). Limits: 16 MiB per image and 64 MiB in total. Remote, external,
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
- Platform evidence (iOS sandbox file access) and a security review of the
  import path.
