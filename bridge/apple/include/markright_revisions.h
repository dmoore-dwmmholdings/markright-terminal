/*
 * Markright revision protocol C ABI (MRK-30, MRK-76; MRK-R18 AC3).
 * Rust side: core/src/sync/revisions/ffi.rs. A core test checks the
 * constants and function names below. Versioned apart from
 * markright_core.h, so the two can change independently.
 *
 * - Every byte or string argument is a (pointer, length) pair, borrowed for
 *   the call only. Documents, paths and revision ids must be UTF-8.
 * - Owned results (MrkBytes, MrkComparison) are freed once with their
 *   _free function. Free functions accept NULL.
 * - No call unwinds across the ABI. Errors are the status codes below.
 * - A resolution is a new revision: both originals of a conflict stay
 *   recoverable. Garbage collection never removes an unacknowledged
 *   revision; mrk_replica_recover fetches a collected one back.
 */
#ifndef MARKRIGHT_REVISIONS_H
#define MARKRIGHT_REVISIONS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define MRK_REV_ABI_VERSION 1

#define MRK_REV_OK 0
#define MRK_REV_INVALID_ARGUMENT 1
#define MRK_REV_UNKNOWN_DOCUMENT 2
#define MRK_REV_UNKNOWN_CONFLICT 3
#define MRK_REV_DELETED 4
#define MRK_REV_NOT_RECOVERABLE 5
#define MRK_REV_ALREADY_EXISTS 6
#define MRK_REV_REMOTE_UNAVAILABLE 7
#define MRK_REV_DIVERGED 8
#define MRK_REV_CORRUPT 9
#define MRK_REV_INTERNAL 10
#define MRK_REV_NOT_DELETED 11

#define MRK_CONFLICT_CONTENT 1
#define MRK_CONFLICT_RENAME 2
#define MRK_CONFLICT_EDIT_DELETE 3

#define MRK_RESOLVE_KEEP_CURRENT 0
#define MRK_RESOLVE_TAKE_OTHER 1
#define MRK_RESOLVE_MERGED 2

#define MRK_PART_CURRENT 0
#define MRK_PART_OTHER 1
#define MRK_PART_BASE 2
#define MRK_PART_CURRENT_PATH 3
#define MRK_PART_OTHER_PATH 4
#define MRK_PART_OTHER_REVISION 5
#define MRK_PART_CURRENT_REVISION 6

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MrkReplica MrkReplica;
typedef struct MrkMemoryRemote MrkMemoryRemote;
typedef struct MrkBytes MrkBytes;
typedef struct MrkComparison MrkComparison;

typedef struct MrkGcReport {
    uint64_t revisions;
    uint64_t blobs;
    uint64_t bytes;
} MrkGcReport;

uint32_t mrk_rev_abi_version(void);
/* Static, never freed. */
const char *mrk_rev_status_message(int32_t status);

/* NULL on invalid arguments. */
MrkReplica *mrk_replica_new(const uint8_t *device, size_t device_len);
void mrk_replica_free(MrkReplica *replica);
MrkMemoryRemote *mrk_memory_remote_new(void);
void mrk_memory_remote_free(MrkMemoryRemote *remote);

int32_t mrk_replica_create(MrkReplica *replica,
                           const uint8_t *document, size_t document_len,
                           const uint8_t *path, size_t path_len,
                           const uint8_t *content, size_t content_len);
int32_t mrk_replica_edit(MrkReplica *replica,
                         const uint8_t *document, size_t document_len,
                         const uint8_t *content, size_t content_len);
int32_t mrk_replica_delete(MrkReplica *replica,
                           const uint8_t *document, size_t document_len);
int32_t mrk_replica_rename(MrkReplica *replica,
                           const uint8_t *document, size_t document_len,
                           const uint8_t *path, size_t path_len);
int32_t mrk_replica_sync(MrkReplica *replica, MrkMemoryRemote *remote);

/* 0 / false for an unknown document or invalid arguments. */
size_t mrk_replica_conflict_count(const MrkReplica *replica,
                                  const uint8_t *document, size_t document_len);
size_t mrk_replica_unacknowledged_count(const MrkReplica *replica,
                                        const uint8_t *document, size_t document_len);
bool mrk_replica_is_deleted(const MrkReplica *replica,
                            const uint8_t *document, size_t document_len);

int32_t mrk_replica_content(const MrkReplica *replica,
                            const uint8_t *document, size_t document_len,
                            MrkBytes **out);
/* MRK_REV_NOT_RECOVERABLE when the revision is not stored locally. */
int32_t mrk_replica_revision_content(const MrkReplica *replica,
                                     const uint8_t *revision, size_t revision_len,
                                     MrkBytes **out);
const uint8_t *mrk_bytes_data(const MrkBytes *bytes);
size_t mrk_bytes_len(const MrkBytes *bytes);
void mrk_bytes_free(MrkBytes *bytes);

/* Conflict `index` is in the order mrk_replica_conflict_count counts. */
int32_t mrk_replica_compare(const MrkReplica *replica,
                            const uint8_t *document, size_t document_len,
                            size_t index, MrkComparison **out);
uint32_t mrk_comparison_kind(const MrkComparison *comparison);
/* false when the part is absent (a deleted side, a collected revision). The
 * bytes live until mrk_comparison_free. */
bool mrk_comparison_part(const MrkComparison *comparison, uint32_t part,
                         const uint8_t **data, size_t *len);
void mrk_comparison_free(MrkComparison *comparison);

/* Refused with MRK_REV_UNKNOWN_CONFLICT unless conflict `index` still
 * preserves `expected_other` (MRK_PART_OTHER_REVISION of the compare). */
int32_t mrk_replica_resolve(MrkReplica *replica,
                            const uint8_t *document, size_t document_len,
                            size_t index,
                            const uint8_t *expected_other, size_t expected_other_len,
                            uint32_t choice,
                            const uint8_t *merged, size_t merged_len);
int32_t mrk_replica_collect_garbage(MrkReplica *replica, uint32_t keep_history,
                                    MrkGcReport *out);
int32_t mrk_replica_recover(MrkReplica *replica, MrkMemoryRemote *remote,
                            const uint8_t *revision, size_t revision_len);

#ifdef __cplusplus
}
#endif

#endif /* MARKRIGHT_REVISIONS_H */
