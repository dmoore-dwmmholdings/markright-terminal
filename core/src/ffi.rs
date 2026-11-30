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

use crate::live_preview::{ActiveKind, Mode, PreviewError, PreviewOptions, Role, live_preview};
use crate::profile::DocumentKind;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Bump on any change to the types or functions below.
pub const MRK_ABI_VERSION: u32 = 1;

pub const MRK_STATUS_OK: i32 = 0;
pub const MRK_STATUS_INVALID_ARGUMENT: i32 = 1;
pub const MRK_STATUS_TOO_LARGE: i32 = 2;
pub const MRK_STATUS_CANCELLED: i32 = 3;
pub const MRK_STATUS_INVALID_SELECTION: i32 = 4;
pub const MRK_STATUS_TOO_MANY_DECORATIONS: i32 = 5;
pub const MRK_STATUS_INTERNAL: i32 = 6;

/// One decoration in UTF-16 units. `role` uses the `MRK_ROLE_*` values;
/// `level` is the heading level for `MRK_ROLE_HEADING`, else 0.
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

/// Opaque result.
pub struct MrkPreview {
    active: MrkActive,
    decorations: Vec<MrkDecoration>,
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
        _ => b"Unknown status.\0",
    };
    s.as_ptr()
}

/// Build a live preview.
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
    let result = catch_unwind(AssertUnwindSafe(|| {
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
        let should_cancel = || match cancel {
            // SAFETY: the caller promises the callback is safe with context.
            Some(f) => unsafe { f(context) },
            None => false,
        };
        let options = PreviewOptions {
            mode,
            ..PreviewOptions::default()
        };
        let preview = live_preview(
            text,
            kind,
            (selection_start as usize, selection_end as usize),
            options,
            &should_cancel,
        )
        .map_err(|e| match e {
            PreviewError::TooLarge { .. } => MRK_STATUS_TOO_LARGE,
            PreviewError::Cancelled => MRK_STATUS_CANCELLED,
            PreviewError::InvalidSelection { .. } => MRK_STATUS_INVALID_SELECTION,
            PreviewError::TooManyDecorations { .. } => MRK_STATUS_TOO_MANY_DECORATIONS,
        })?;
        let to32 = |v: usize| u32::try_from(v).map_err(|_| MRK_STATUS_TOO_LARGE);
        let active = match preview.active {
            Some(a) => MrkActive {
                present: 1,
                kind: active_code(a.kind),
                start: to32(a.span.utf16_start)?,
                end: to32(a.span.utf16_end)?,
            },
            None => MrkActive::default(),
        };
        let mut decorations = Vec::with_capacity(preview.decorations.len());
        for d in &preview.decorations {
            let (role, level) = role_code(d.role);
            decorations.push(MrkDecoration {
                start: to32(d.span.utf16_start)?,
                end: to32(d.span.utf16_end)?,
                role,
                level,
            });
        }
        Ok(Box::new(MrkPreview {
            active,
            decorations,
        }))
    }));
    match result {
        Ok(Ok(p)) => {
            // SAFETY: checked non-null above.
            unsafe { *out = Box::into_raw(p) };
            MRK_STATUS_OK
        }
        Ok(Err(code)) => code,
        Err(_) => MRK_STATUS_INTERNAL,
    }
}

/// The active unit. Returns a zeroed value for a null result.
///
/// # Safety
/// `preview` must be null or a live result from `mrk_live_preview`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_active(preview: *const MrkPreview) -> MrkActive {
    // SAFETY: caller contract.
    unsafe { preview.as_ref() }.map_or_else(MrkActive::default, |p| p.active)
}

/// Number of decorations. 0 for a null result.
///
/// # Safety
/// `preview` must be null or a live result from `mrk_live_preview`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_count(preview: *const MrkPreview) -> usize {
    // SAFETY: caller contract.
    unsafe { preview.as_ref() }.map_or(0, |p| p.decorations.len())
}

/// Pointer to `mrk_preview_count` decorations, valid until the result is
/// freed. Null for a null or empty result.
///
/// # Safety
/// `preview` must be null or a live result from `mrk_live_preview`.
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

/// Free a result. Null is ignored.
///
/// # Safety
/// `preview` must be null or a result from `mrk_live_preview` not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mrk_preview_free(preview: *mut MrkPreview) {
    if !preview.is_null() {
        // SAFETY: caller contract; the pointer came from Box::into_raw.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(preview) })));
    }
}
