//! Markright shared core (ADR 0006, MRK-13 / MRK-R1).
//!
//! The core owns format profile 0.1 dispatch, the one production parser
//! (Comrak, pinned `=0.59.0`), Markright 0.1 extension recognition with
//! source-local diagnostics, lossless source import/export and a sanitized,
//! inert HTML export.
//!
//! Invariants:
//! - The source text is authoritative. The core never rewrites, normalizes or
//!   truncates it. Export of source returns the imported bytes unchanged.
//! - `.md` is always ordinary CommonMark 0.31.2 plus GFM 0.29. It cannot opt
//!   into Markright extensions. `.mrk` opts in (profile 0.1).
//! - Raw HTML is escaped and shown as text. It is never passed through.
//! - Anything that is not interpreted keeps its source and, when it looks like
//!   an extension, gets a readable diagnostic.

mod data;
mod diagnostic;
mod document;
mod export;
pub mod ffi;
pub mod live_preview;
mod profile;
mod source;
pub mod storage;
pub mod sync;

pub use data::{
    Cell, Column, ColumnType, DataBlock, DataError, DataErrorKind, DataLimits, DataLookupError,
    DataValue, JsonNumber, JsonValue, MAX_SAFE_INTEGER, Table,
};
pub use diagnostic::{Diagnostic, Severity};
pub use document::{Document, Extension, ExtensionKind, ParseError, ParseOptions};
pub use export::{HtmlExport, ImportError, export_html, export_source, import_bytes};
pub use live_preview::{
    ActiveKind, ActiveUnit, Decoration, EditHint, LivePreview, Mode, PreviewError, PreviewOptions,
    PreviewSession, Restyle, Role, live_preview,
};
pub use profile::{DocumentKind, Profile, detect_profile};
pub use source::{LineIndex, Span};

/// Markright format profile implemented by this core.
pub const FORMAT_VERSION: &str = "0.1";
/// Pinned CommonMark specification version of the conformance corpus.
pub const COMMONMARK_VERSION: &str = "0.31.2";
/// Pinned GFM specification version of the conformance corpus.
pub const GFM_VERSION: &str = "0.29";
/// Exact production parser pin (ADR 0006).
pub const COMRAK_VERSION: &str = "0.59.0";

/// Comrak options for the Markright baseline: CommonMark plus the GFM
/// table, task list, strikethrough and extended autolink extensions.
///
/// Rendering is safe: raw HTML is escaped (`render.escape`) and dangerous
/// URLs are removed (`render.unsafe = false`). Fence info strings are kept.
pub fn baseline_options() -> comrak::Options<'static> {
    let mut options = comrak::Options::default();
    options.extension.table = true;
    options.extension.tasklist = true;
    options.extension.strikethrough = true;
    options.extension.autolink = true;
    options.render.r#unsafe = false;
    options.render.escape = true;
    // Keep the whole fence info string (for example `id="x"`) in the export
    // as `data-meta`, so export does not drop it.
    options.render.full_info_string = true;
    options
}

#[cfg(test)]
mod tests {
    #[test]
    fn parser_pin_matches_the_adr() {
        assert_eq!(comrak::version(), super::COMRAK_VERSION);
    }
}
