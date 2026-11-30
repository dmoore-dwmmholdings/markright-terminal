//! First-class file references (MRK-14, Disegno MRK-R2).
//!
//! Ordinary Markdown links, images and link definitions stay as written.
//! MarkRight file cards (`:file[...]{src="..."}`) and includes
//! (`::include{src="..."}`) are typed references. Every relative target is
//! resolved against the folder of the document that contains it, then
//! checked against the collection on disk:
//!
//! - Targets are percent-decoded (strict UTF-8), `\` is read as a folder
//!   separator, and `.`/`..` are applied. A path that leaves the collection
//!   root, names a hidden entry, or goes through a symbolic link is refused
//!   (MRK-R2.AC2).
//! - Matching is exact first. A match that needs Unicode normalization or
//!   case folding is reported as a warning, because it opens on macOS and
//!   Windows but not on byte-exact or case-sensitive volumes (MRK-R2.AC1).
//! - Absolute and `~` paths are external. They are read only when the
//!   person selected that exact file ([`ExternalGrants`]) and are left out
//!   of bundles unless asked for ([`BundleOptions`]).
//! - Managed renames and moves rewrite every indexed reference in one
//!   recoverable transaction, or change nothing and report every reference
//!   they cannot rewrite (MRK-R2.AC3).
//!
//! Live previews resolve images and includes with these same rules
//! through [`PreviewScope`] (MRK-77); the native editors keep no copy.

mod extract;
mod include;
mod index;
mod preview;
mod rename;
mod resolve;
mod static_export;

pub use extract::{DocumentFacts, FoundReference, ReferenceKind, document_facts};
pub use include::{
    Anchor, Composition, CompositionCache, IncludeDiagnostic, IncludeLimits, Inclusion,
};
pub use index::{
    BundleOptions, BundlePlan, DocumentReferences, ExternalGrants, GrantError, Reference,
    ReferenceIndex, ReferenceStatus, UnreadableDocument,
};
pub use preview::{
    PREVIEW_IMAGE_EXTENSIONS, PreviewComposition, PreviewDiagnostic, PreviewImage, PreviewInclude,
    PreviewRefusal, PreviewScope,
};
pub use rename::{RecoveredRename, ReferenceEdit, RenamePolicy, RenameReport, UnresolvedReference};
pub use resolve::{Note, ResolveError, Resolved, Target, relative_path, resolve_target};
pub use static_export::{
    ComputedContent, ComputedOutput, ComputedState, ExportNote, ExportOptions, FrozenResult,
    FrozenResults, ScriptFingerprint, StaticExport, script_fingerprints,
};
