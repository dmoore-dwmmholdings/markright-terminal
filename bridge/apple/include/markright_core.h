/*
 * Markright core C ABI (ADR 0006 decision 3, MRK-20).
 * Rust side: core/src/ffi.rs. A core test checks the constants below.
 *
 * - Source bytes are borrowed for the call only and must be UTF-8.
 * - A result is owned by the core; free it once with mrk_preview_free.
 * - No call unwinds across the ABI. Errors are the status codes below.
 * - Offsets are zero-based, half-open UTF-16 code units.
 * - ABI 2 (MRK-69): sessions report the ranges to restyle. One parse per
 *   request.
 * - ABI 3 (MRK-70): table grid, image target, include target and media
 *   block roles, and mrk_snippet_range. Skip a role code you do not know.
 * - ABI 4 (MRK-77): preview scopes. Images and includes are resolved and
 *   composed by the core's reference rules; include problems are
 *   diagnostics. A scope is used from one thread at a time.
 */
#ifndef MARKRIGHT_CORE_H
#define MARKRIGHT_CORE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define MRK_ABI_VERSION 4

#define MRK_STATUS_OK 0
#define MRK_STATUS_INVALID_ARGUMENT 1
#define MRK_STATUS_TOO_LARGE 2
#define MRK_STATUS_CANCELLED 3
#define MRK_STATUS_INVALID_SELECTION 4
#define MRK_STATUS_TOO_MANY_DECORATIONS 5
#define MRK_STATUS_INTERNAL 6
#define MRK_STATUS_NOT_FOUND 7
#define MRK_STATUS_UNAVAILABLE 8

#define MRK_NO_EDIT UINT32_MAX

#define MRK_KIND_MARKDOWN 0
#define MRK_KIND_MARKRIGHT 1

#define MRK_MODE_SOURCE 0
#define MRK_MODE_LIVE 1
#define MRK_MODE_READING 2

#define MRK_ROLE_SYNTAX 1
#define MRK_ROLE_EMPHASIS 2
#define MRK_ROLE_STRONG 3
#define MRK_ROLE_STRIKETHROUGH 4
#define MRK_ROLE_CODE 5
#define MRK_ROLE_LINK 6
#define MRK_ROLE_IMAGE 7
#define MRK_ROLE_HEADING 8
#define MRK_ROLE_FENCE_MARKER 9
#define MRK_ROLE_CODE_BLOCK 10
#define MRK_ROLE_TABLE 11
#define MRK_ROLE_HTML 12
#define MRK_ROLE_DIRECTIVE 13
#define MRK_ROLE_RULE 14
#define MRK_ROLE_TABLE_PIPE 15
#define MRK_ROLE_TABLE_HEADER 16
#define MRK_ROLE_TABLE_DELIMITER 17
#define MRK_ROLE_TABLE_PAD 18
#define MRK_ROLE_IMAGE_TARGET 19
#define MRK_ROLE_INCLUDE_TARGET 20
#define MRK_ROLE_MEDIA_BLOCK 21

#define MRK_ACTIVE_LINES 1
#define MRK_ACTIVE_INLINE 2
#define MRK_ACTIVE_CODE_BLOCK 3
#define MRK_ACTIVE_TABLE 4
#define MRK_ACTIVE_HTML 5
#define MRK_ACTIVE_HEADING 6
#define MRK_ACTIVE_DIRECTIVE 7

typedef struct MrkDecoration {
    uint32_t start;
    uint32_t end;
    uint32_t role;
    uint32_t level;
} MrkDecoration;

typedef struct MrkActive {
    uint32_t present;
    uint32_t kind;
    uint32_t start;
    uint32_t end;
} MrkActive;

typedef struct MrkRange {
    uint32_t start;
    uint32_t end;
} MrkRange;

typedef struct MrkPreview MrkPreview;
typedef struct MrkSession MrkSession;

typedef bool (*MrkCancelFn)(void *context);

uint32_t mrk_abi_version(void);
const char *mrk_status_message(int32_t status);

int32_t mrk_live_preview(const uint8_t *source, size_t len, uint32_t kind, uint32_t mode,
                         uint32_t selection_start, uint32_t selection_end,
                         MrkCancelFn cancel, void *context, MrkPreview **out);

MrkActive mrk_preview_active(const MrkPreview *preview);
size_t mrk_preview_count(const MrkPreview *preview);
const MrkDecoration *mrk_preview_decorations(const MrkPreview *preview);
void mrk_preview_free(MrkPreview *preview);

/* Restyle ranges. A stateless result covers the whole source. */
size_t mrk_preview_range_count(const MrkPreview *preview);
const MrkRange *mrk_preview_ranges(const MrkPreview *preview);
bool mrk_preview_is_full(const MrkPreview *preview);
size_t mrk_preview_changed_count(const MrkPreview *preview);
const MrkDecoration *mrk_preview_changed(const MrkPreview *preview);

/* Sessions (ABI 2). One session per text view, used from one thread. */
MrkSession *mrk_session_new(void);
void mrk_session_reset(MrkSession *session);
void mrk_session_free(MrkSession *session);
int32_t mrk_session_update(MrkSession *session, const uint8_t *source, size_t len,
                           uint32_t kind, uint32_t mode,
                           uint32_t selection_start, uint32_t selection_end,
                           uint32_t edit_start, uint32_t edit_end,
                           MrkCancelFn cancel, void *context, MrkPreview **out);

/* Snippet body range (ABI 3), for showing an #snippet= include. */
int32_t mrk_snippet_range(const uint8_t *source, size_t len, uint32_t kind,
                          const uint8_t *id, size_t id_len, MrkRange *out);

/* Preview scopes (ABI 4). Paths are UTF-8 and collection-relative, except
 * the root of mrk_scope_open. Byte parts returned by mrk_media_part and the
 * mrk_composition_*_part calls are owned by their result. */
#define MRK_MEDIA_NONE 0
#define MRK_MEDIA_URL 1
#define MRK_MEDIA_EXTERNAL 2
#define MRK_MEDIA_INVALID 3
#define MRK_MEDIA_MISSING 4
#define MRK_MEDIA_SYMLINK 5
#define MRK_MEDIA_NOT_A_FILE 6
#define MRK_MEDIA_UNSUPPORTED 7
#define MRK_MEDIA_TOO_LARGE 8
#define MRK_MEDIA_UNREADABLE 9
#define MRK_MEDIA_MISSING_FRAGMENT 10
#define MRK_MEDIA_AMBIGUOUS 11
#define MRK_MEDIA_CYCLE 12
#define MRK_MEDIA_LIMIT 13

#define MRK_SEVERITY_NONE 0
#define MRK_SEVERITY_WARNING 1
#define MRK_SEVERITY_ERROR 2

#define MRK_MEDIA_PART_DATA 0
#define MRK_MEDIA_PART_MESSAGE 1
#define MRK_MEDIA_PART_FILE 2

#define MRK_INCLUDE_PART_EXCERPT 0
#define MRK_INCLUDE_PART_MESSAGE 1
#define MRK_INCLUDE_PART_PATH 2

#define MRK_DIAGNOSTIC_PART_MESSAGE 0
#define MRK_DIAGNOSTIC_PART_CODE 1
#define MRK_DIAGNOSTIC_PART_PATH 2

typedef struct MrkScope MrkScope;
typedef struct MrkMedia MrkMedia;
typedef struct MrkComposition MrkComposition;

/* A top-level ::include directive, UTF-16 units of the previewed text. */
typedef struct {
    uint32_t start;
    uint32_t end;
    int32_t refusal;   /* MRK_MEDIA_* */
    uint32_t severity; /* MRK_SEVERITY_*: worst problem, nested included */
} MrkIncludeItem;

/* An include problem. nested = 1: in an included document; the range is
 * then the top-level directive that leads to it. */
typedef struct {
    uint32_t start;
    uint32_t end;
    uint32_t severity;
    uint32_t nested;
} MrkIncludeDiagnostic;

int32_t mrk_scope_open(const uint8_t *root, size_t len, MrkScope **out);
void mrk_scope_free(MrkScope *scope);
int32_t mrk_scope_refresh(MrkScope *scope, const uint8_t *changed, size_t len);
bool mrk_scope_affects(const MrkScope *scope, const uint8_t *document, size_t document_len,
                       const uint8_t *changed, size_t changed_len);

int32_t mrk_scope_image(const MrkScope *scope, const uint8_t *document, size_t document_len,
                        const uint8_t *target, size_t target_len, uint64_t max_bytes,
                        MrkMedia **out);
int32_t mrk_media_refusal(const MrkMedia *media);
bool mrk_media_part(const MrkMedia *media, uint32_t part, const uint8_t **data, size_t *len);
void mrk_media_free(MrkMedia *media);

int32_t mrk_scope_compose(MrkScope *scope, const uint8_t *document, size_t document_len,
                          const uint8_t *text, size_t text_len, uint32_t excerpt_lines,
                          MrkComposition **out);
size_t mrk_composition_include_count(const MrkComposition *c);
MrkIncludeItem mrk_composition_include(const MrkComposition *c, size_t i);
bool mrk_composition_include_part(const MrkComposition *c, size_t i, uint32_t part,
                                  const uint8_t **data, size_t *len);
size_t mrk_composition_diagnostic_count(const MrkComposition *c);
MrkIncludeDiagnostic mrk_composition_diagnostic(const MrkComposition *c, size_t i);
bool mrk_composition_diagnostic_part(const MrkComposition *c, size_t i, uint32_t part,
                                     const uint8_t **data, size_t *len);
void mrk_composition_free(MrkComposition *c);

#endif
