//! Live-preview media and includes (MRK-77).
//!
//! The native editors show images and includes next to the source. They
//! resolve every target with the same rules as the reference index
//! ([`check`]) and compose includes with [`Collection::compose`], so a
//! preview never shows a file that an export or a bundle would refuse.
//! This module adds no rules of its own except the media kinds a preview
//! draws: image extensions and a byte limit.
//!
//! A [`PreviewScope`] holds one collection's reference index. It is rebuilt
//! from the folder by [`PreviewScope::refresh`] after a save, create,
//! delete or rename, and the compositions that depend on the changed path
//! are dropped.

use std::path::Path;
use std::sync::Arc;

use super::extract::{FoundReference, ReferenceKind};
use super::include::{Composition, CompositionCache, IncludeLimits};
use super::index::{ExternalGrants, ReferenceIndex, ReferenceStatus, check};
use crate::diagnostic::Severity;
use crate::source::Span;
use crate::storage::fs::EntryKind;
use crate::storage::{Collection, RealFs, StorageResult};

/// Why a preview does not show a target. The values are the C ABI's
/// `MRK_MEDIA_*` codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum PreviewRefusal {
    /// Shown.
    None = 0,
    /// A web address. Previews never load from the network.
    Url = 1,
    /// A path outside the collection.
    External = 2,
    /// The target text is refused (hidden, leaves the collection, not a
    /// portable name, ...).
    Invalid = 3,
    Missing = 4,
    Symlink = 5,
    NotAFile = 6,
    /// Not an image the preview draws, or not a document for an include.
    Unsupported = 7,
    TooLarge = 8,
    Unreadable = 9,
    /// The heading or snippet does not exist.
    MissingFragment = 10,
    Ambiguous = 11,
    /// The include would repeat forever.
    Cycle = 12,
    /// An include limit (depth, count or bytes) was reached.
    Limit = 13,
}

/// Image files the preview draws.
pub const PREVIEW_IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "heic", "tif", "tiff", "webp", "bmp",
];

/// A loaded image, or why it is not shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewImage {
    pub refusal: PreviewRefusal,
    /// File bytes (empty when refused).
    pub data: Vec<u8>,
    /// Why it is refused, or a portability warning for a shown image.
    pub message: String,
    /// The file on disk (collection-relative), when one was found.
    pub file: Option<String>,
}

/// One `::include` directive of the previewed document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewInclude {
    /// The directive, in UTF-16 code units of the previewed text.
    pub utf16_range: (usize, usize),
    /// Included document (collection-relative), when it was found.
    pub path: String,
    pub refusal: PreviewRefusal,
    /// Worst problem of this include or anything it includes.
    pub severity: Option<Severity>,
    /// The first lines of the included text (empty when refused).
    pub excerpt: String,
    /// The problem to show beside the include (empty when none).
    pub message: String,
}

/// One include diagnostic, placed in the previewed text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewDiagnostic {
    /// In UTF-16 code units of the previewed text. For a problem inside an
    /// included document, the top-level directive that leads to it.
    pub utf16_range: (usize, usize),
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    /// The document the problem is in.
    pub path: String,
    /// The problem is in an included document, not the previewed text.
    pub nested: bool,
}

/// What a preview shows for a document's includes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewComposition {
    pub includes: Vec<PreviewInclude>,
    pub diagnostics: Vec<PreviewDiagnostic>,
}

/// One collection's reference index and composition cache, for previews.
#[derive(Debug)]
pub struct PreviewScope {
    collection: Collection,
    grants: ExternalGrants,
    index: ReferenceIndex,
    cache: CompositionCache,
}

impl PreviewScope {
    /// Open the collection at `root` and index it. Previews read no file
    /// outside the collection (there are no external grants).
    pub fn open(root: &Path) -> StorageResult<Self> {
        let collection = Collection::open(Arc::new(RealFs), root)?;
        let grants = ExternalGrants::new();
        let index = collection.reference_index(&grants)?;
        Ok(Self {
            collection,
            grants,
            index,
            cache: CompositionCache::new(),
        })
    }

    pub fn index(&self) -> &ReferenceIndex {
        &self.index
    }

    /// Rescan the folder after `changed` (a collection-relative path) was
    /// saved, created, deleted or renamed, or after any change when `None`.
    pub fn refresh(&mut self, changed: Option<&str>) -> StorageResult<()> {
        self.index = self.collection.reference_index(&self.grants)?;
        match changed {
            Some(path) => {
                self.cache.invalidate(path);
            }
            None => self.cache = CompositionCache::new(),
        }
        Ok(())
    }

    /// A preview of `document` shows something from `changed`: the same
    /// document, or one it includes directly or through other includes.
    pub fn affects(&self, document: &str, changed: &str) -> bool {
        document == changed
            || self
                .index
                .include_dependents(changed)
                .iter()
                .any(|d| d == document)
    }

    /// The image `target` as written in `document`, read only when it is an
    /// image file inside the collection and at most `max_bytes` long.
    pub fn image(&self, document: &str, target: &str, max_bytes: u64) -> PreviewImage {
        let refused = |refusal, message: String| PreviewImage {
            refusal,
            data: Vec::new(),
            message,
            file: None,
        };
        let Some(lookup) = self.index.lookup.as_deref() else {
            return refused(PreviewRefusal::Missing, ReferenceStatus::Missing.message());
        };
        let found = FoundReference {
            kind: ReferenceKind::Image,
            target: target.to_owned(),
            span: Span {
                line: 1,
                start: 0,
                end: 0,
                utf16_start: 0,
                utf16_end: 0,
            },
            dest: None,
            angle: false,
        };
        let r = check(
            document,
            &found,
            &lookup.disk,
            &lookup.facts,
            &self.grants,
            &self.collection,
        );
        let warning = if r.status.is_warning() {
            r.status.message()
        } else {
            String::new()
        };
        let refusal = match &r.status {
            ReferenceStatus::Resolved
            | ReferenceStatus::NormalizationMismatch
            | ReferenceStatus::CaseMismatch => PreviewRefusal::None,
            ReferenceStatus::Url => PreviewRefusal::Url,
            ReferenceStatus::ExternalGranted
            | ReferenceStatus::ExternalNotGranted
            | ReferenceStatus::ExternalUnavailable => PreviewRefusal::External,
            ReferenceStatus::Invalid(_) => PreviewRefusal::Invalid,
            ReferenceStatus::Missing => PreviewRefusal::Missing,
            ReferenceStatus::Symlink => PreviewRefusal::Symlink,
            ReferenceStatus::NotAFile => PreviewRefusal::NotAFile,
            ReferenceStatus::NotADocument => PreviewRefusal::Unsupported,
            ReferenceStatus::MissingFragment(_) => PreviewRefusal::MissingFragment,
            ReferenceStatus::Ambiguous(_) => PreviewRefusal::Ambiguous,
        };
        if refusal != PreviewRefusal::None {
            let message = match r.status {
                ReferenceStatus::Url => "Images from the web are not loaded.".to_owned(),
                ReferenceStatus::ExternalGranted
                | ReferenceStatus::ExternalNotGranted
                | ReferenceStatus::ExternalUnavailable => {
                    "Files outside the collection are not shown.".to_owned()
                }
                s => s.message(),
            };
            return refused(refusal, message);
        }
        let Some(file) = r.file else {
            return refused(PreviewRefusal::Missing, ReferenceStatus::Missing.message());
        };
        let ext = file
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !PREVIEW_IMAGE_EXTENSIONS.contains(&ext.as_str()) {
            return refused(
                PreviewRefusal::Unsupported,
                "The preview shows only image files.".into(),
            );
        }
        // The index was built earlier: check again that every folder on the
        // way is still a folder, not a link put in its place.
        let root = self.collection.root();
        let parts: Vec<&str> = file.split('/').collect();
        let mut at = root.to_path_buf();
        for part in &parts[..parts.len() - 1] {
            at.push(part);
            match self.collection.fs().entry(&at) {
                Ok(info) if info.kind == EntryKind::Dir => {}
                Ok(info) if info.kind == EntryKind::Symlink => {
                    return refused(PreviewRefusal::Symlink, ReferenceStatus::Symlink.message());
                }
                _ => return refused(PreviewRefusal::Missing, ReferenceStatus::Missing.message()),
            }
        }
        at.push(parts[parts.len() - 1]);
        match self.collection.fs().entry(&at) {
            Ok(info) if info.kind == EntryKind::File => {}
            Ok(info) if info.kind == EntryKind::Symlink => {
                return refused(PreviewRefusal::Symlink, ReferenceStatus::Symlink.message());
            }
            Ok(info) if info.kind == EntryKind::Dir => {
                return refused(
                    PreviewRefusal::NotAFile,
                    ReferenceStatus::NotAFile.message(),
                );
            }
            _ => return refused(PreviewRefusal::Missing, ReferenceStatus::Missing.message()),
        }
        match self.collection.fs().read(&at, max_bytes) {
            Ok(data) => PreviewImage {
                refusal: PreviewRefusal::None,
                data,
                message: warning,
                file: Some(file),
            },
            Err(e) if e.kind() == std::io::ErrorKind::FileTooLarge => refused(
                PreviewRefusal::TooLarge,
                "The image is too large to preview.".into(),
            ),
            Err(_) => refused(
                PreviewRefusal::Unreadable,
                "The file could not be read.".into(),
            ),
        }
    }

    /// The includes of `document` (collection-relative) with `text` (the
    /// editor's text, which may be unsaved): an excerpt of at most
    /// `excerpt_lines` lines per top-level include, and every include
    /// problem as a diagnostic in `text`.
    pub fn compose(
        &mut self,
        document: &str,
        text: &str,
        excerpt_lines: usize,
    ) -> PreviewComposition {
        let composition = match self.cache.get(document, text, &self.index) {
            Some(c) => c.clone(),
            None => match self.collection.compose(
                &self.index,
                &self.grants,
                document,
                text,
                IncludeLimits::default(),
            ) {
                Ok(c) => {
                    self.cache.insert(c.clone());
                    c
                }
                // The editor reports a document over the parse limit.
                Err(_) => return PreviewComposition::default(),
            },
        };
        self.preview(&composition, text, excerpt_lines)
    }

    fn preview(&self, c: &Composition, text: &str, excerpt_lines: usize) -> PreviewComposition {
        let utf16 = |span: &Span| (span.utf16_start, span.utf16_end);
        // The top-level inclusion that leads to inclusion `i`.
        let top = |mut i: usize| -> Option<usize> {
            loop {
                match c.inclusions.get(i)?.parent {
                    Some(0) => return Some(i),
                    Some(p) => i = p,
                    None => return None,
                }
            }
        };
        let mut out = PreviewComposition::default();
        for inc in &c.inclusions {
            if inc.parent != Some(0) {
                continue;
            }
            let Some(d) = inc.directive else { continue };
            let source = if inc.path == c.root {
                Some(text)
            } else {
                self.index
                    .sources
                    .get(&inc.path)
                    .and_then(|b| std::str::from_utf8(b).ok())
            };
            let body = source
                .and_then(|s| s.get(inc.range.0..inc.range.1))
                .unwrap_or("");
            out.includes.push(PreviewInclude {
                utf16_range: utf16(&d),
                path: inc.path.clone(),
                refusal: PreviewRefusal::None,
                severity: None,
                excerpt: excerpt(body, excerpt_lines),
                message: String::new(),
            });
        }
        for d in &c.diagnostics {
            let nested = d.inclusion != 0;
            let range = if nested {
                match top(d.inclusion).and_then(|t| c.inclusions[t].directive) {
                    Some(s) => utf16(&s),
                    None => continue,
                }
            } else {
                // Root-level problems that are not about an include (a
                // heading pushed past level 6) stay with the parser's
                // diagnostics.
                if !d.diagnostic.code.starts_with("include-") {
                    continue;
                }
                utf16(&d.diagnostic.span)
            };
            let message = if nested {
                format!("In {}: {}", d.path, d.diagnostic.message)
            } else {
                d.diagnostic.message.clone()
            };
            out.diagnostics.push(PreviewDiagnostic {
                utf16_range: range,
                severity: d.diagnostic.severity,
                code: d.diagnostic.code,
                message: message.clone(),
                path: d.path.clone(),
                nested,
            });
            match out.includes.iter_mut().find(|x| x.utf16_range == range) {
                Some(item) => {
                    if worse(d.diagnostic.severity, item.severity) {
                        item.severity = Some(d.diagnostic.severity);
                        item.message = message;
                    }
                }
                None if !nested && d.diagnostic.severity == Severity::Error => {
                    out.includes.push(PreviewInclude {
                        utf16_range: range,
                        path: String::new(),
                        refusal: refusal_for(d.diagnostic.code),
                        severity: Some(Severity::Error),
                        excerpt: String::new(),
                        message,
                    });
                }
                None => {}
            }
        }
        out.includes.sort_by_key(|x| x.utf16_range);
        out
    }
}

/// `a` is worse than `b`.
fn worse(a: Severity, b: Option<Severity>) -> bool {
    match b {
        None => true,
        Some(Severity::Warning) => a == Severity::Error,
        Some(Severity::Error) => false,
    }
}

fn refusal_for(code: &str) -> PreviewRefusal {
    match code {
        "include-missing" => PreviewRefusal::Missing,
        "include-fragment" | "include-missing-snippet" | "include-duplicate-snippet" => {
            PreviewRefusal::MissingFragment
        }
        "include-external" => PreviewRefusal::External,
        "include-cycle" => PreviewRefusal::Cycle,
        "include-too-deep" | "include-too-many" | "include-too-large" => PreviewRefusal::Limit,
        "include-unreadable" => PreviewRefusal::Unreadable,
        _ => PreviewRefusal::Invalid,
    }
}

/// The first `lines` lines of `text`, then `…` when there are more.
/// Trailing empty lines are not counted.
fn excerpt(text: &str, lines: usize) -> String {
    let mut all: Vec<&str> = text.split('\n').collect();
    while all.last().is_some_and(|l| l.is_empty()) {
        all.pop();
    }
    if all.len() <= lines {
        return all.join("\n");
    }
    let mut out = all[..lines].join("\n");
    out.push_str("\n…");
    out
}
