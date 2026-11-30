//! Narrow, versioned C ABI for native hosts (ADR 0006 decision 3, MRK-20).
//!
//! The matching header is `bridge/apple/include/markright_core.h`.
//!
//! Contract:
//! - The caller owns the source bytes. They are borrowed only for the call
//!   and must be valid UTF-8; invalid UTF-8 is refused, never repaired.
//! - Results are owned by the core and freed with `mrk_preview_free`, exactly
//!   once. Freeing a null pointer does nothing.
//! - Every entry point catches panics. Nothing unwinds across the ABI; an
//!   internal fault becomes `MRK_STATUS_INTERNAL`.
//! - Errors are bounded status codes with fixed messages.
//! - Cancellation: the optional callback is polled during parsing and
//!   projection. Returning true stops the call with `MRK_STATUS_CANCELLED`.
//! - Offsets are zero-based, half-open UTF-16 code units.
//! - Version 2 (MRK-69) adds sessions. A session keeps the last projection
//!   and reports the ranges a host must restyle. Each request parses once.
//! - Version 3 (MRK-70) adds the table grid, image target, include target
//!   and media block roles, and `mrk_snippet_range`. A host that does not
//!   know a role code may skip that decoration.
//! - Version 4 (MRK-77) adds preview scopes (`mrk_scope_*`): images and
//!   includes resolved and composed by the core's reference rules, with
//!   include problems as diagnostics. A scope is not used on two threads
//!   at once; its results are independent of it.

use crate::live_preview::{
    ActiveKind, Decoration, EditHint, LivePreview, Mode, PreviewError, PreviewOptions,
    PreviewSession, Restyle, Role, live_preview,
};
use crate::profile::DocumentKind;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Bump on any change to the types or functions below.
pub const MRK_ABI_VERSION: u32 = 4;

pub const MRK_STATUS_OK: i32 = 0;
pub const MRK_STATUS_INVALID_ARGUMENT: i32 = 1;
pub const MRK_STATUS_TOO_LARGE: i32 = 2;
pub const MRK_STATUS_CANCELLED: i32 = 3;
pub const MRK_STATUS_INVALID_SELECTION: i32 = 4;
pub const MRK_STATUS_TOO_MANY_DECORATIONS: i32 = 5;
pub const MRK_STATUS_INTERNAL: i32 = 6;
/// `mrk_snippet_range`: no single valid snippet has that id (ABI 3).
pub const MRK_STATUS_NOT_FOUND: i32 = 7;
/// `mrk_scope_open`/`mrk_scope_refresh`: the collection folder could not
/// be read (ABI 4).
pub const MRK_STATUS_UNAVAILABLE: i32 = 8;

/// `edit_start` value for "no edit hint".
pub const MRK_NO_EDIT: u32 = u32::MAX;

/// One decoration in UTF-16 units. `role` uses the `MRK_ROLE_*` values;
/// `level` is the heading level for `MRK_ROLE_HEADING`, the pad in columns
/// for `MRK_ROLE_TABLE_PAD`, the preview count for `MRK_ROLE_MEDIA_BLOCK`,
/// else 0.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MrkDecoration {
    pub start: u32,
    pub end: u32,
    pub role: u32,
    pub level: u32,
}

/// The active unit in UTF-16 units. `kind` uses `MRK_ACTIVE_*`; `present`
/// is 0 in source and reading modes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MrkActive {
    pub present: u32,
    pub kind: u32,
    pub start: u32,
    pub end: u32,
}

/// A half-open UTF-16 range.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MrkRange {
    pub start: u32,
    pub end: u32,
}

/// Opaque result.
pub struct MrkPreview {
    active: MrkActive,
    decorations: Vec<MrkDecoration>,
    /// Ranges to restyle. The whole source for a stateless request.
    ranges: Vec<MrkRange>,
    /// Decorations overlapping `ranges`. `None` means all decorations.
    changed: Option<Vec<MrkDecoration>>,
    full: bool,
}

/// Opaque session (ABI 2). Not thread-safe: use one session from one
/// thread at a time.
pub struct MrkSession {
    inner: PreviewSession,
}

pub type MrkCancelFn = Option<unsafe extern "C" fn(context: *mut c_void) -> bool>;

fn role_code(role: Role) -> (u32, u32) {
    match role {
        Role::Syntax => (1, 0),
        Role::Emphasis => (2, 0),
        Role::Strong => (3, 0),
        Role::Strikethrough => (4, 0),
        Role::Code => (5, 0),
        Role::Link => (6, 0),
        Role::Image => (7, 0),
        Role::Heading(l) => (8, u32::from(l)),
        Role::FenceMarker => (9, 0),
        Role::CodeBlock => (10, 0),
        Role::Table => (11, 0),
        Role::Html => (12, 0),
        Role::Directive => (13, 0),
        Role::Rule => (14, 0),
        Role::TablePipe => (15, 0),
        Role::TableHeader => (16, 0),
        Role::TableDelimiter => (17, 0),
        Role::TablePad(n) => (18, u32::from(n)),
        Role::ImageTarget => (19, 0),
        Role::IncludeTarget => (20, 0),
        Role::MediaBlock(n) => (21, u32::from(n)),
    }
}

fn active_code(kind: ActiveKind) -> u32 {
    match kind {
        ActiveKind::Lines => 1,
        ActiveKind::Inline => 2,
        ActiveKind::CodeBlock => 3,
        ActiveKind::Table => 4,
        ActiveKind::Html => 5,
        ActiveKind::Heading => 6,
        ActiveKind::Directive => 7,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn mrk_abi_version() -> u32 {
    MRK_ABI_VERSION
}

/// Fixed, NUL-terminated English message for a status. Never null.
#[unsafe(no_mangle)]
pub extern "C" fn mrk_status_message(status: i32) -> *const u8 {
    let s: &'static [u8] = match status {
        MRK_STATUS_OK => b"OK.\0",
        MRK_STATUS_INVALID_ARGUMENT => b"Preview is off: the request was not valid. The source is unchanged.\0",
        MRK_STATUS_TOO_LARGE => b"Preview is off: the document is over the size limit. The source is unchanged.\0",
        MRK_STATUS_CANCELLED => b"Preview was cancelled. The source is unchanged.\0",
        MRK_STATUS_INVALID_SELECTION => b"Preview is off for the current selection. The source is unchanged.\0",
        MRK_STATUS_TOO_MANY_DECORATIONS => b"Preview is off: the document needs too many preview ranges. The source is unchanged.\0",
        MRK_STATUS_INTERNAL => b"Preview is off because of an internal error. The source is unchanged.\0",
        MRK_STATUS_NOT_FOUND => b"The named snippet was not found in the included document.\0",
        MRK_STATUS_UNAVAILABLE => b"Images and includes are not shown: the collection folder could not be read.\0",
        _ => b"Unknown status.\0",
    };
    s.as_ptr()
}

/// Checked request arguments.
struct Request<'a> {
    text: &'a str,
    kind: DocumentKind,
    options: PreviewOptions,
    selection: (usize, usize),
}

/// # Safety
/// `source` must point to `len` readable bytes, or `len` must be 0.
unsafe fn request<'a>(
    source: *const u8,
    len: usize,
    kind: u32,
    mode: u32,
    selection_start: u32,
    selection_end: u32,
) -> Result<Request<'a>, i32> {
    let bytes: &[u8] = if len == 0 {
        &[]
    } else {
        // SAFETY: the caller promises `len` readable bytes at `source`.
        unsafe { std::slice::from_raw_parts(source, len) }
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Err(MRK_STATUS_INVALID_ARGUMENT);
    };
    let kind = match kind {
        0 => DocumentKind::Markdown,
        1 => DocumentKind::Markright,
        _ => return Err(MRK_STATUS_INVALID_ARGUMENT),
    };
    let mode = match mode {
        0 => Mode::Source,
        1 => Mode::Live,
        2 => Mode::Reading,
        _ => return Err(MRK_STATUS_INVALID_ARGUMENT),
    };
    Ok(Request {
        text,
        kind,
        options: PreviewOptions {
            mode,
            ..PreviewOptions::default()
        },
        selection: (selection_start as usize, selection_end as usize),
    })
}

fn status_of(e: PreviewError) -> i32 {
    match e {
        PreviewError::TooLarge { .. } => MRK_STATUS_TOO_LARGE,
        PreviewError::Cancelled => MRK_STATUS_CANCELLED,
        PreviewError::InvalidSelection { .. } => MRK_STATUS_INVALID_SELECTION,
        PreviewError::TooManyDecorations { .. } => MRK_STATUS_TOO_MANY_DECORATIONS,
    }
}

fn to32(v: usize) -> Result<u32, i32> {
    u32::try_from(v).map_err(|_| MRK_STATUS_TOO_LARGE)
}

fn convert(list: &[Decoration]) -> Result<Vec<MrkDecoration>, i32> {
    let mut out = Vec::with_capacity(list.len());
    for d in list {
        let (role, level) = role_code(d.role);
        out.push(MrkDecoration {
            start: to32(d.span.utf16_start)?,
            end: to32(d.span.utf16_end)?,
            role,
            level,
        });
    }
    Ok(out)
}

fn result(
    preview: &LivePreview,
    restyle: Option<&Restyle>,
    len16: usize,
) -> Result<Box<MrkPreview>, i32> {
    let active = match preview.active {
        Some(a) => MrkActive {
            present: 1,
            kind: active_code(a.kind),
            start: to32(a.span.utf16_start)?,
            end: to32(a.span.utf16_end)?,
        },
        None => MrkActive::default(),
    };
    let decorations = convert(&preview.decorations)?;
    let (ranges, changed, full) = match restyle {
        Some(r) => {
            let mut ranges = Vec::with_capacity(r.ranges.len());
            for &(a, b) in &r.ranges {
                ranges.push(MrkRange {
                    start: to32(a)?,
                    end: to32(b)?,
                });
            }
            let changed = if r.full {
                None
            } else {
                Some(convert(&r.changed)?)
            };
            (ranges, changed, r.full)
        }
        None => {
            let all = if len16 > 0 {
                vec![MrkRange {
                    start: 0,
                    end: to32(len16)?,
                }]
            } else {
                vec![]
            };
            (all, None, true)
        }
    };
    Ok(Box::new(MrkPreview {
        active,
        decorations,
        ranges,
        changed,
        full,
    }))
}

/// Run `body` without unwinding and write its result to `out`.
///
/// # Safety
/// `out` must be a valid pointer to write to.
unsafe fn deliver(
    out: *mut *mut MrkPreview,
    body: impl FnOnce() -> Result<Box<MrkPreview>, i32>,
) -> i32 {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(p)) => {
            // SAFETY: the caller checked `out` is non-null and writable.
            unsafe { *out = Box::into_raw(p) };
            MRK_STATUS_OK
        }
        Ok(Err(code)) => code,
        Err(_) => MRK_STATUS_INTERNAL,
    }
}

/// Build a live preview without a session. The result's restyle ranges
/// cover the whole source.
///
/// `kind`: 0 Markdown, 1 Markright. `mode`: 0 source, 1 live, 2 reading.
///
/// # Safety
/// `source` must point to `len` readable bytes (it may be null only when
/// `len` is 0). `out` must be a valid pointer to write to. `cancel`, when
/// set, must be safe to call with `context` from this thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_live_preview(
    source: *const u8,
    len: usize,
    kind: u32,
    mode: u32,
    selection_start: u32,
    selection_end: u32,
    cancel: MrkCancelFn,
    context: *mut c_void,
    out: *mut *mut MrkPreview,
) -> i32 {
    if out.is_null() {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: `out` is non-null and the caller promises it is writable.
    unsafe { *out = std::ptr::null_mut() };
    if source.is_null() && len != 0 {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    let should_cancel = || match cancel {
        // SAFETY: the caller promises the callback is safe with context.
        Some(f) => unsafe { f(context) },
        None => false,
    };
    // SAFETY: `out` checked above; `source` per the caller contract.
    unsafe {
        deliver(out, || {
            let r = request(source, len, kind, mode, selection_start, selection_end)?;
            let preview = live_preview(r.text, r.kind, r.selection, r.options, &should_cancel)
                .map_err(status_of)?;
            result(&preview, None, crate::live_preview::utf16_len(r.text))
        })
    }
}

/// A new session. Free it with `mrk_session_free`. Null only if the
/// allocation failed in a way that could be caught.
#[unsafe(no_mangle)]
pub extern "C" fn mrk_session_new() -> *mut MrkSession {
    catch_unwind(|| {
        Box::into_raw(Box::new(MrkSession {
            inner: PreviewSession::new(),
        }))
    })
    .unwrap_or(std::ptr::null_mut())
}

/// Forget the last projection, so the next update is a full restyle.
/// Null is ignored.
///
/// # Safety
/// `session` must be null or a live session not used on another thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_session_reset(session: *mut MrkSession) {
    // SAFETY: caller contract.
    if let Some(s) = unsafe { session.as_mut() } {
        s.inner.reset();
    }
}

/// Free a session. Null is ignored. Results it returned stay valid.
///
/// # Safety
/// `session` must be null or a session from `mrk_session_new` not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_session_free(session: *mut MrkSession) {
    if !session.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(session) })));
    }
}

/// Project `source` and report what changed since the session's last
/// successful update. One parse per call.
///
/// `edit_start`/`edit_end`: the UTF-16 range of the new source whose
/// characters the host's text storage replaced since the last update, or
/// `MRK_NO_EDIT` for both. The core always finds the differing characters
/// itself; the hint only widens the restyle (for example when a host
/// replaced the whole string with similar text). On an error the session
/// resets and `*out` is null.
///
/// # Safety
/// As `mrk_live_preview`, and `session` must be a live session not used on
/// another thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_session_update(
    session: *mut MrkSession,
    source: *const u8,
    len: usize,
    kind: u32,
    mode: u32,
    selection_start: u32,
    selection_end: u32,
    edit_start: u32,
    edit_end: u32,
    cancel: MrkCancelFn,
    context: *mut c_void,
    out: *mut *mut MrkPreview,
) -> i32 {
    if out.is_null() {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: `out` is non-null and the caller promises it is writable.
    unsafe { *out = std::ptr::null_mut() };
    if session.is_null() || (source.is_null() && len != 0) {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    let hint = match (edit_start, edit_end) {
        (MRK_NO_EDIT, MRK_NO_EDIT) => None,
        (s, e) if s <= e && e != MRK_NO_EDIT => Some(EditHint {
            start: s as usize,
            end: e as usize,
        }),
        _ => return MRK_STATUS_INVALID_ARGUMENT,
    };
    let should_cancel = || match cancel {
        // SAFETY: the caller promises the callback is safe with context.
        Some(f) => unsafe { f(context) },
        None => false,
    };
    // SAFETY: checked non-null; the caller promises exclusive use.
    let session = unsafe { &mut *session };
    // SAFETY: `out` checked above; `source` per the caller contract.
    let status = unsafe {
        deliver(out, || {
            let r = request(source, len, kind, mode, selection_start, selection_end)?;
            let (preview, restyle) = session
                .inner
                .update(r.text, r.kind, r.selection, r.options, hint, &should_cancel)
                .map_err(status_of)?;
            result(&preview, Some(&restyle), 0)
        })
    };
    if status != MRK_STATUS_OK {
        // Fail closed: the host shows plain source, so the next update
        // must restyle everything.
        session.inner.reset();
    }
    status
}

/// The active unit. Returns a zeroed value for a null result.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_active(preview: *const MrkPreview) -> MrkActive {
    // SAFETY: caller contract.
    unsafe { preview.as_ref() }.map_or_else(MrkActive::default, |p| p.active)
}

/// Number of decorations. 0 for a null result.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_count(preview: *const MrkPreview) -> usize {
    // SAFETY: caller contract.
    unsafe { preview.as_ref() }.map_or(0, |p| p.decorations.len())
}

/// Pointer to `mrk_preview_count` decorations, valid until the result is
/// freed. Null for a null or empty result.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_decorations(
    preview: *const MrkPreview,
) -> *const MrkDecoration {
    // SAFETY: caller contract.
    match unsafe { preview.as_ref() } {
        Some(p) if !p.decorations.is_empty() => p.decorations.as_ptr(),
        _ => std::ptr::null(),
    }
}

/// Number of restyle ranges. 0 for a null result.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_range_count(preview: *const MrkPreview) -> usize {
    // SAFETY: caller contract.
    unsafe { preview.as_ref() }.map_or(0, |p| p.ranges.len())
}

/// Sorted, disjoint UTF-16 ranges the host must reset and restyle. Valid
/// until the result is freed. Null for a null result or no ranges.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_ranges(preview: *const MrkPreview) -> *const MrkRange {
    // SAFETY: caller contract.
    match unsafe { preview.as_ref() } {
        Some(p) if !p.ranges.is_empty() => p.ranges.as_ptr(),
        _ => std::ptr::null(),
    }
}

/// True when the ranges cover the whole source.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_is_full(preview: *const MrkPreview) -> bool {
    // SAFETY: caller contract.
    unsafe { preview.as_ref() }.is_some_and(|p| p.full)
}

/// Number of decorations that overlap the restyle ranges.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_changed_count(preview: *const MrkPreview) -> usize {
    // SAFETY: caller contract.
    unsafe { preview.as_ref() }.map_or(0, |p| p.changed.as_ref().unwrap_or(&p.decorations).len())
}

/// The decorations that overlap the restyle ranges, in projection order.
/// Apply each one clipped to the ranges. Null for a null or empty list.
///
/// # Safety
/// `preview` must be null or a live result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_changed(preview: *const MrkPreview) -> *const MrkDecoration {
    // SAFETY: caller contract.
    match unsafe { preview.as_ref() } {
        Some(p) => {
            let list = p.changed.as_ref().unwrap_or(&p.decorations);
            if list.is_empty() {
                std::ptr::null()
            } else {
                list.as_ptr()
            }
        }
        None => std::ptr::null(),
    }
}

/// Free a result. Null is ignored.
///
/// # Safety
/// `preview` must be null or a result not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_free(preview: *mut MrkPreview) {
    if !preview.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(preview) })));
    }
}

/// The UTF-16 range of the body of the snippet `id` in `source` (ABI 3).
/// Hosts use it to show an `#snippet=` include. `MRK_STATUS_NOT_FOUND`
/// when the document has no snippet with that id, or more than one.
///
/// # Safety
/// `source` must point to `len` readable bytes (or `len` is 0), `id` to
/// `id_len` readable bytes, and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_snippet_range(
    source: *const u8,
    len: usize,
    kind: u32,
    id: *const u8,
    id_len: usize,
    out: *mut MrkRange,
) -> i32 {
    if out.is_null() || (source.is_null() && len != 0) || id.is_null() || id_len == 0 {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    let run = || -> Result<MrkRange, i32> {
        // SAFETY: the caller promises `len` readable bytes at `source`.
        let bytes = if len == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(source, len) }
        };
        // SAFETY: the caller promises `id_len` readable bytes at `id`.
        let id = unsafe { std::slice::from_raw_parts(id, id_len) };
        let text = std::str::from_utf8(bytes).map_err(|_| MRK_STATUS_INVALID_ARGUMENT)?;
        let id = std::str::from_utf8(id).map_err(|_| MRK_STATUS_INVALID_ARGUMENT)?;
        let kind = match kind {
            0 => DocumentKind::Markdown,
            1 => DocumentKind::Markright,
            _ => return Err(MRK_STATUS_INVALID_ARGUMENT),
        };
        let doc = crate::document::Document::parse(text, kind).map_err(|_| MRK_STATUS_TOO_LARGE)?;
        let mut found = doc.extensions().iter().filter_map(|e| match &e.kind {
            crate::document::ExtensionKind::Snippet { id: i, content } if i == id => Some(*content),
            _ => None,
        });
        let (Some((s, e)), None) = (found.next(), found.next()) else {
            return Err(MRK_STATUS_NOT_FOUND);
        };
        let u = |b: usize| crate::source::utf16_offset(text, b).ok_or(MRK_STATUS_INTERNAL);
        Ok(MrkRange {
            start: to32(u(s)?)?,
            end: to32(u(e)?)?,
        })
    };
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(Ok(r)) => {
            // SAFETY: `out` is non-null and the caller promises it is writable.
            unsafe { *out = r };
            MRK_STATUS_OK
        }
        Ok(Err(status)) => status,
        Err(_) => MRK_STATUS_INTERNAL,
    }
}

// ---------------------------------------------------------------------------
// Version 4 (MRK-77): preview scopes.

use crate::Severity;
use crate::storage::{PreviewComposition, PreviewImage, PreviewRefusal, PreviewScope};

/// `MRK_MEDIA_*`: why a preview does not show an image or include.
pub const MRK_MEDIA_NONE: i32 = PreviewRefusal::None as i32;
pub const MRK_MEDIA_URL: i32 = PreviewRefusal::Url as i32;
pub const MRK_MEDIA_EXTERNAL: i32 = PreviewRefusal::External as i32;
pub const MRK_MEDIA_INVALID: i32 = PreviewRefusal::Invalid as i32;
pub const MRK_MEDIA_MISSING: i32 = PreviewRefusal::Missing as i32;
pub const MRK_MEDIA_SYMLINK: i32 = PreviewRefusal::Symlink as i32;
pub const MRK_MEDIA_NOT_A_FILE: i32 = PreviewRefusal::NotAFile as i32;
pub const MRK_MEDIA_UNSUPPORTED: i32 = PreviewRefusal::Unsupported as i32;
pub const MRK_MEDIA_TOO_LARGE: i32 = PreviewRefusal::TooLarge as i32;
pub const MRK_MEDIA_UNREADABLE: i32 = PreviewRefusal::Unreadable as i32;
pub const MRK_MEDIA_MISSING_FRAGMENT: i32 = PreviewRefusal::MissingFragment as i32;
pub const MRK_MEDIA_AMBIGUOUS: i32 = PreviewRefusal::Ambiguous as i32;
pub const MRK_MEDIA_CYCLE: i32 = PreviewRefusal::Cycle as i32;
pub const MRK_MEDIA_LIMIT: i32 = PreviewRefusal::Limit as i32;

/// `MRK_SEVERITY_*`.
pub const MRK_SEVERITY_NONE: u32 = 0;
pub const MRK_SEVERITY_WARNING: u32 = 1;
pub const MRK_SEVERITY_ERROR: u32 = 2;

/// `mrk_media_part` parts.
pub const MRK_MEDIA_PART_DATA: u32 = 0;
pub const MRK_MEDIA_PART_MESSAGE: u32 = 1;
pub const MRK_MEDIA_PART_FILE: u32 = 2;

/// `mrk_composition_include_part` parts.
pub const MRK_INCLUDE_PART_EXCERPT: u32 = 0;
pub const MRK_INCLUDE_PART_MESSAGE: u32 = 1;
pub const MRK_INCLUDE_PART_PATH: u32 = 2;

/// `mrk_composition_diagnostic_part` parts.
pub const MRK_DIAGNOSTIC_PART_MESSAGE: u32 = 0;
pub const MRK_DIAGNOSTIC_PART_CODE: u32 = 1;
pub const MRK_DIAGNOSTIC_PART_PATH: u32 = 2;

/// One collection's reference index, for previews.
pub struct MrkScope {
    inner: PreviewScope,
}

/// A loaded image or a refusal.
pub struct MrkMedia {
    inner: PreviewImage,
}

/// The includes and include diagnostics of one document.
pub struct MrkComposition {
    inner: PreviewComposition,
    includes: Vec<MrkIncludeItem>,
    diagnostics: Vec<MrkIncludeDiagnostic>,
}

/// One top-level `::include` directive in UTF-16 units of the previewed
/// text. `refusal` is `MRK_MEDIA_NONE` when it is shown; `severity` is the
/// worst problem of the include or anything it includes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MrkIncludeItem {
    pub start: u32,
    pub end: u32,
    pub refusal: i32,
    pub severity: u32,
}

/// One include problem in UTF-16 units of the previewed text. `nested` is
/// 1 when the problem is in an included document; the range is then the
/// top-level directive that leads to it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MrkIncludeDiagnostic {
    pub start: u32,
    pub end: u32,
    pub severity: u32,
    pub nested: u32,
}

fn guarded<F: FnOnce() -> Result<(), i32>>(f: F) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => MRK_STATUS_OK,
        Ok(Err(status)) => status,
        Err(_) => MRK_STATUS_INTERNAL,
    }
}

/// # Safety
/// `ptr` must point to `len` readable bytes, or `len` must be 0.
unsafe fn utf8<'a>(ptr: *const u8, len: usize) -> Result<&'a str, i32> {
    if len == 0 {
        return Ok("");
    }
    if ptr.is_null() {
        return Err(MRK_STATUS_INVALID_ARGUMENT);
    }
    // SAFETY: caller contract.
    let b = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(b).map_err(|_| MRK_STATUS_INVALID_ARGUMENT)
}

/// # Safety
/// `data` and `len` must be writable.
unsafe fn give(data: *mut *const u8, len: *mut usize, s: Option<&[u8]>) -> bool {
    let (p, n) = match s {
        Some(s) => (s.as_ptr(), s.len()),
        None => (std::ptr::null(), 0),
    };
    // SAFETY: caller contract.
    unsafe {
        *data = p;
        *len = n;
    }
    s.is_some()
}

fn severity(s: Option<Severity>) -> u32 {
    match s {
        None => MRK_SEVERITY_NONE,
        Some(Severity::Warning) => MRK_SEVERITY_WARNING,
        Some(Severity::Error) => MRK_SEVERITY_ERROR,
    }
}

/// Open and index the collection folder at `root` (a UTF-8 path). Free the
/// scope with `mrk_scope_free`. `MRK_STATUS_UNAVAILABLE` when the folder
/// cannot be read; `*out` is then null.
///
/// # Safety
/// `root` must point to `len` readable bytes and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_scope_open(
    root: *const u8,
    len: usize,
    out: *mut *mut MrkScope,
) -> i32 {
    if out.is_null() {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: checked above.
    unsafe { *out = std::ptr::null_mut() };
    guarded(|| {
        // SAFETY: caller contract.
        let root = unsafe { utf8(root, len) }?;
        if root.is_empty() {
            return Err(MRK_STATUS_INVALID_ARGUMENT);
        }
        let inner =
            PreviewScope::open(std::path::Path::new(root)).map_err(|_| MRK_STATUS_UNAVAILABLE)?;
        // SAFETY: checked above.
        unsafe { *out = Box::into_raw(Box::new(MrkScope { inner })) };
        Ok(())
    })
}

/// Free a scope. Null is ignored. Results it returned stay valid.
///
/// # Safety
/// `scope` must be null or a scope from `mrk_scope_open` not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_scope_free(scope: *mut MrkScope) {
    if !scope.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(scope) })));
    }
}

/// Rescan the folder after the collection-relative path `changed` was
/// saved, created, deleted or renamed (`len` 0: after any change), and
/// drop the cached compositions that depend on it. On
/// `MRK_STATUS_UNAVAILABLE` the scope keeps its previous index.
///
/// # Safety
/// `scope` must be a live scope not used on another thread; `changed` must
/// point to `len` readable bytes, or `len` must be 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_scope_refresh(
    scope: *mut MrkScope,
    changed: *const u8,
    len: usize,
) -> i32 {
    guarded(|| {
        // SAFETY: caller contract.
        let s = unsafe { scope.as_mut() }.ok_or(MRK_STATUS_INVALID_ARGUMENT)?;
        // SAFETY: caller contract.
        let changed = unsafe { utf8(changed, len) }?;
        let changed = (!changed.is_empty()).then_some(changed);
        s.inner.refresh(changed).map_err(|_| MRK_STATUS_UNAVAILABLE)
    })
}

/// A preview of `document` shows something from `changed` (both
/// collection-relative): the same document, or one it includes directly or
/// through other includes. False on any invalid argument.
///
/// # Safety
/// `scope` must be null or a live scope not used on another thread; each
/// string must point to its length in readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_scope_affects(
    scope: *const MrkScope,
    document: *const u8,
    document_len: usize,
    changed: *const u8,
    changed_len: usize,
) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: caller contract.
        let s = unsafe { scope.as_ref() }?;
        // SAFETY: caller contract.
        let d = unsafe { utf8(document, document_len) }.ok()?;
        // SAFETY: caller contract.
        let c = unsafe { utf8(changed, changed_len) }.ok()?;
        Some(s.inner.affects(d, c))
    }))
    .ok()
    .flatten()
    .unwrap_or(false)
}

/// The image `target` as written in `document` (collection-relative), read
/// only when it is an image file inside the collection of at most
/// `max_bytes`. A refusal is a result, not an error: `*out` is set and
/// `mrk_media_refusal` says why.
///
/// # Safety
/// `scope` must be a live scope not used on another thread; each string
/// must point to its length in readable bytes; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_scope_image(
    scope: *const MrkScope,
    document: *const u8,
    document_len: usize,
    target: *const u8,
    target_len: usize,
    max_bytes: u64,
    out: *mut *mut MrkMedia,
) -> i32 {
    if out.is_null() {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: checked above.
    unsafe { *out = std::ptr::null_mut() };
    guarded(|| {
        // SAFETY: caller contract.
        let s = unsafe { scope.as_ref() }.ok_or(MRK_STATUS_INVALID_ARGUMENT)?;
        // SAFETY: caller contract.
        let d = unsafe { utf8(document, document_len) }?;
        // SAFETY: caller contract.
        let t = unsafe { utf8(target, target_len) }?;
        let inner = s.inner.image(d, t, max_bytes);
        // SAFETY: checked above.
        unsafe { *out = Box::into_raw(Box::new(MrkMedia { inner })) };
        Ok(())
    })
}

/// `MRK_MEDIA_*`. `MRK_MEDIA_INVALID` for null.
///
/// # Safety
/// `media` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_media_refusal(media: *const MrkMedia) -> i32 {
    // SAFETY: caller contract.
    unsafe { media.as_ref() }.map_or(MRK_MEDIA_INVALID, |m| m.inner.refusal as i32)
}

/// A part (`MRK_MEDIA_PART_*`) as bytes owned by `media`: the file data, a
/// UTF-8 message (the refusal reason, or a portability warning for a shown
/// image; may be empty) or the UTF-8 collection path of the file. False
/// (and null, 0) for an unknown part or a path that was not found.
///
/// # Safety
/// `media` must be null or live; `data` and `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_media_part(
    media: *const MrkMedia,
    part: u32,
    data: *mut *const u8,
    len: *mut usize,
) -> bool {
    if data.is_null() || len.is_null() {
        return false;
    }
    // SAFETY: caller contract.
    let m = unsafe { media.as_ref() };
    let s = m.and_then(|m| match part {
        MRK_MEDIA_PART_DATA => Some(m.inner.data.as_slice()),
        MRK_MEDIA_PART_MESSAGE => Some(m.inner.message.as_bytes()),
        MRK_MEDIA_PART_FILE => m.inner.file.as_deref().map(str::as_bytes),
        _ => None,
    });
    // SAFETY: checked above.
    unsafe { give(data, len, s) }
}

/// Free media. Null is ignored.
///
/// # Safety
/// `media` must be null or media not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_media_free(media: *mut MrkMedia) {
    if !media.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(media) })));
    }
}

/// Compose `document` (collection-relative) from `text` (the editor's text,
/// which may be unsaved) with the core's include rules: one item per
/// top-level include with an excerpt of at most `excerpt_lines` lines, and
/// every include problem (missing, cycle, limits, ...) as a diagnostic.
/// Compositions are cached in the scope until a dependency changes.
///
/// # Safety
/// `scope` must be a live scope not used on another thread; each string
/// must point to its length in readable bytes; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_scope_compose(
    scope: *mut MrkScope,
    document: *const u8,
    document_len: usize,
    text: *const u8,
    text_len: usize,
    excerpt_lines: u32,
    out: *mut *mut MrkComposition,
) -> i32 {
    if out.is_null() {
        return MRK_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: checked above.
    unsafe { *out = std::ptr::null_mut() };
    guarded(|| {
        // SAFETY: caller contract.
        let s = unsafe { scope.as_mut() }.ok_or(MRK_STATUS_INVALID_ARGUMENT)?;
        // SAFETY: caller contract.
        let d = unsafe { utf8(document, document_len) }?;
        // SAFETY: caller contract.
        let t = unsafe { utf8(text, text_len) }?;
        if d.is_empty() {
            return Err(MRK_STATUS_INVALID_ARGUMENT);
        }
        let inner = s.inner.compose(d, t, excerpt_lines as usize);
        let includes = inner
            .includes
            .iter()
            .map(|i| {
                Ok(MrkIncludeItem {
                    start: to32(i.utf16_range.0)?,
                    end: to32(i.utf16_range.1)?,
                    refusal: i.refusal as i32,
                    severity: severity(i.severity),
                })
            })
            .collect::<Result<_, i32>>()?;
        let diagnostics = inner
            .diagnostics
            .iter()
            .map(|d| {
                Ok(MrkIncludeDiagnostic {
                    start: to32(d.utf16_range.0)?,
                    end: to32(d.utf16_range.1)?,
                    severity: severity(Some(d.severity)),
                    nested: u32::from(d.nested),
                })
            })
            .collect::<Result<_, i32>>()?;
        let c = MrkComposition {
            inner,
            includes,
            diagnostics,
        };
        // SAFETY: checked above.
        unsafe { *out = Box::into_raw(Box::new(c)) };
        Ok(())
    })
}

/// Number of include items. 0 for null.
///
/// # Safety
/// `c` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_composition_include_count(c: *const MrkComposition) -> usize {
    // SAFETY: caller contract.
    unsafe { c.as_ref() }.map_or(0, |c| c.includes.len())
}

/// Include item `i`, in order of position. All zero when out of range.
///
/// # Safety
/// `c` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_composition_include(
    c: *const MrkComposition,
    i: usize,
) -> MrkIncludeItem {
    // SAFETY: caller contract.
    unsafe { c.as_ref() }
        .and_then(|c| c.includes.get(i).copied())
        .unwrap_or_default()
}

/// A UTF-8 part (`MRK_INCLUDE_PART_*`) of include item `i`, owned by `c`.
/// False (and null, 0) when out of range.
///
/// # Safety
/// `c` must be null or live; `data` and `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_composition_include_part(
    c: *const MrkComposition,
    i: usize,
    part: u32,
    data: *mut *const u8,
    len: *mut usize,
) -> bool {
    if data.is_null() || len.is_null() {
        return false;
    }
    // SAFETY: caller contract.
    let item = unsafe { c.as_ref() }.and_then(|c| c.inner.includes.get(i));
    let s = item.and_then(|x| match part {
        MRK_INCLUDE_PART_EXCERPT => Some(x.excerpt.as_bytes()),
        MRK_INCLUDE_PART_MESSAGE => Some(x.message.as_bytes()),
        MRK_INCLUDE_PART_PATH => Some(x.path.as_bytes()),
        _ => None,
    });
    // SAFETY: checked above.
    unsafe { give(data, len, s) }
}

/// Number of include diagnostics. 0 for null.
///
/// # Safety
/// `c` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_composition_diagnostic_count(c: *const MrkComposition) -> usize {
    // SAFETY: caller contract.
    unsafe { c.as_ref() }.map_or(0, |c| c.diagnostics.len())
}

/// Include diagnostic `i`. All zero when out of range.
///
/// # Safety
/// `c` must be null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_composition_diagnostic(
    c: *const MrkComposition,
    i: usize,
) -> MrkIncludeDiagnostic {
    // SAFETY: caller contract.
    unsafe { c.as_ref() }
        .and_then(|c| c.diagnostics.get(i).copied())
        .unwrap_or_default()
}

/// A UTF-8 part (`MRK_DIAGNOSTIC_PART_*`) of diagnostic `i`, owned by `c`.
/// False (and null, 0) when out of range.
///
/// # Safety
/// `c` must be null or live; `data` and `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_composition_diagnostic_part(
    c: *const MrkComposition,
    i: usize,
    part: u32,
    data: *mut *const u8,
    len: *mut usize,
) -> bool {
    if data.is_null() || len.is_null() {
        return false;
    }
    // SAFETY: caller contract.
    let d = unsafe { c.as_ref() }.and_then(|c| c.inner.diagnostics.get(i));
    let s = d.and_then(|x| match part {
        MRK_DIAGNOSTIC_PART_MESSAGE => Some(x.message.as_bytes()),
        MRK_DIAGNOSTIC_PART_CODE => Some(x.code.as_bytes()),
        MRK_DIAGNOSTIC_PART_PATH => Some(x.path.as_bytes()),
        _ => None,
    });
    // SAFETY: checked above.
    unsafe { give(data, len, s) }
}

/// Free a composition. Null is ignored.
///
/// # Safety
/// `c` must be null or a composition not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_composition_free(c: *mut MrkComposition) {
    if !c.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(c) })));
    }
}
