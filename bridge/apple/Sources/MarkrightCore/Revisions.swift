import Foundation
import MarkrightCoreFFI

// Swift view of the revision protocol's conflict and GC calls (MRK-30,
// MRK-76; MRK-R18 AC3). C side: include/markright_revisions.h.
//
// A resolution is a new revision, so both originals of a conflict stay
// recoverable. Garbage collection never removes an unacknowledged
// revision; `recover` fetches a collected one back from the remote.

public enum RevisionError: Error, Equatable, Sendable {
    case invalidArgument
    case unknownDocument
    /// The conflict is closed or changed since it was compared.
    case unknownConflict
    case deleted
    /// The revision is not stored locally; `recover` may fetch it.
    case notRecoverable
    case alreadyExists
    case remoteUnavailable
    case diverged
    case corrupt
    case notDeleted
    case internalError
    case unknown(Int32)
    case abiMismatch(found: UInt32)

    init(status: Int32) {
        switch status {
        case MRK_REV_INVALID_ARGUMENT: self = .invalidArgument
        case MRK_REV_UNKNOWN_DOCUMENT: self = .unknownDocument
        case MRK_REV_UNKNOWN_CONFLICT: self = .unknownConflict
        case MRK_REV_DELETED: self = .deleted
        case MRK_REV_NOT_RECOVERABLE: self = .notRecoverable
        case MRK_REV_ALREADY_EXISTS: self = .alreadyExists
        case MRK_REV_REMOTE_UNAVAILABLE: self = .remoteUnavailable
        case MRK_REV_DIVERGED: self = .diverged
        case MRK_REV_CORRUPT: self = .corrupt
        case MRK_REV_NOT_DELETED: self = .notDeleted
        case MRK_REV_INTERNAL: self = .internalError
        default: self = .unknown(status)
        }
    }

    /// The core's fixed, user-facing message for this error.
    public var message: String {
        switch self {
        case .abiMismatch:
            return "Sync is off: the core library does not match this app. Your documents are unchanged."
        default:
            return String(cString: mrk_rev_status_message(statusCode))
        }
    }

    var statusCode: Int32 {
        switch self {
        case .invalidArgument: return MRK_REV_INVALID_ARGUMENT
        case .unknownDocument: return MRK_REV_UNKNOWN_DOCUMENT
        case .unknownConflict: return MRK_REV_UNKNOWN_CONFLICT
        case .deleted: return MRK_REV_DELETED
        case .notRecoverable: return MRK_REV_NOT_RECOVERABLE
        case .alreadyExists: return MRK_REV_ALREADY_EXISTS
        case .remoteUnavailable: return MRK_REV_REMOTE_UNAVAILABLE
        case .diverged: return MRK_REV_DIVERGED
        case .corrupt: return MRK_REV_CORRUPT
        case .notDeleted: return MRK_REV_NOT_DELETED
        case .internalError, .abiMismatch: return MRK_REV_INTERNAL
        case .unknown(let s): return s
        }
    }
}

public enum ConflictKind: Equatable, Sendable {
    /// Both sides edited the text.
    case content
    /// Both sides renamed the document.
    case rename
    /// One side deleted the document while the other edited it.
    case editDelete
}

/// How to close one conflict.
public enum ConflictResolution: Equatable, Sendable {
    case keepCurrent
    /// The other text, the other path, or the edit a delete raced with.
    case takeOther
    /// Content the person composed from both versions.
    case merged(Data)
}

/// What a compare view shows for one open conflict. Content is nil for a
/// deleted side, or for a revision collected locally (see `recover`).
public struct ConflictComparison: Equatable, Sendable {
    public var document: String
    public var index: Int
    public var kind: ConflictKind
    public var current: Data?
    /// The local revision `current` was read from. It stays recoverable
    /// after any resolution.
    public var currentRevision: String
    public var currentPath: String
    public var other: Data?
    public var otherPath: String
    /// The other version's revision id. It stays recoverable after any
    /// resolution.
    public var otherRevision: String
    /// Common ancestor content, for a three-way compare (content conflicts).
    public var base: Data?

    public init(
        document: String, index: Int, kind: ConflictKind,
        current: Data?, currentRevision: String, currentPath: String,
        other: Data?, otherPath: String, otherRevision: String, base: Data?
    ) {
        self.document = document
        self.index = index
        self.kind = kind
        self.current = current
        self.currentRevision = currentRevision
        self.currentPath = currentPath
        self.other = other
        self.otherPath = otherPath
        self.otherRevision = otherRevision
        self.base = base
    }
}

/// What one garbage collection removed.
public struct RevisionGCReport: Equatable, Sendable {
    public var revisions: UInt64
    public var blobs: UInt64
    public var bytes: UInt64
}

private func withText<T>(_ s: String, _ body: (UnsafePointer<UInt8>?, Int) -> T) -> T {
    var s = s
    return s.withUTF8 { body($0.baseAddress, $0.count) }
}

private func withData<T>(_ d: Data, _ body: (UnsafePointer<UInt8>?, Int) -> T) -> T {
    d.withUnsafeBytes { body($0.bindMemory(to: UInt8.self).baseAddress, $0.count) }
}

private func check(_ status: Int32) throws(RevisionError) {
    guard status == MRK_REV_OK else { throw RevisionError(status: status) }
}

private func takeBytes(_ b: OpaquePointer?) -> Data? {
    guard let b else { return nil }
    defer { mrk_bytes_free(b) }
    let len = mrk_bytes_len(b)
    guard len > 0, let p = mrk_bytes_data(b) else { return Data() }
    return Data(bytes: p, count: len)
}

/// The core's in-memory remote, for tests and previews.
public final class RevisionMemoryRemote {
    let handle: OpaquePointer

    public init() { handle = mrk_memory_remote_new() }

    deinit { mrk_memory_remote_free(handle) }
}

/// One device's revision store.
public final class RevisionReplica {
    /// The revisions ABI version the linked core reports.
    public static var abiVersion: UInt32 { mrk_rev_abi_version() }
    /// The revisions ABI version this wrapper was written against.
    public static let expectedABIVersion = UInt32(MRK_REV_ABI_VERSION)

    private let handle: OpaquePointer

    public init(device: String) throws(RevisionError) {
        let found = Self.abiVersion
        guard found == Self.expectedABIVersion else { throw .abiMismatch(found: found) }
        guard let h = withText(device, { mrk_replica_new($0, $1) }) else { throw .invalidArgument }
        handle = h
    }

    deinit { mrk_replica_free(handle) }

    public func create(_ document: String, path: String, content: Data) throws(RevisionError) {
        try check(withText(document) { d, dl in
            withText(path) { p, pl in
                withData(content) { c, cl in mrk_replica_create(handle, d, dl, p, pl, c, cl) }
            }
        })
    }

    public func edit(_ document: String, content: Data) throws(RevisionError) {
        try check(withText(document) { d, dl in
            withData(content) { c, cl in mrk_replica_edit(handle, d, dl, c, cl) }
        })
    }

    public func delete(_ document: String) throws(RevisionError) {
        try check(withText(document) { mrk_replica_delete(handle, $0, $1) })
    }

    public func rename(_ document: String, to path: String) throws(RevisionError) {
        try check(withText(document) { d, dl in
            withText(path) { p, pl in mrk_replica_rename(handle, d, dl, p, pl) }
        })
    }

    public func sync(with remote: RevisionMemoryRemote) throws(RevisionError) {
        try check(mrk_replica_sync(handle, remote.handle))
    }

    public func conflictCount(_ document: String) -> Int {
        withText(document) { mrk_replica_conflict_count(handle, $0, $1) }
    }

    public func unacknowledgedCount(_ document: String) -> Int {
        withText(document) { mrk_replica_unacknowledged_count(handle, $0, $1) }
    }

    public func isDeleted(_ document: String) -> Bool {
        withText(document) { mrk_replica_is_deleted(handle, $0, $1) }
    }

    /// Current content, or nil when the document is deleted.
    public func content(_ document: String) throws(RevisionError) -> Data? {
        var out: OpaquePointer?
        let status = withText(document) { mrk_replica_content(handle, $0, $1, &out) }
        if status == MRK_REV_DELETED { return nil }
        try check(status)
        return takeBytes(out)
    }

    /// Content of any stored revision, or nil when it is not stored locally
    /// (collected: `recover` fetches it back).
    public func revisionContent(_ revision: String) throws(RevisionError) -> Data? {
        var out: OpaquePointer?
        let status = withText(revision) { mrk_replica_revision_content(handle, $0, $1, &out) }
        if status == MRK_REV_NOT_RECOVERABLE { return nil }
        try check(status)
        return takeBytes(out)
    }

    public func compare(_ document: String, conflict index: Int) throws(RevisionError) -> ConflictComparison {
        var out: OpaquePointer?
        try check(withText(document) { mrk_replica_compare(handle, $0, $1, index, &out) })
        guard let c = out else { throw .internalError }
        defer { mrk_comparison_free(c) }
        func part(_ p: Int32) -> Data? {
            var data: UnsafePointer<UInt8>?
            var len = 0
            guard mrk_comparison_part(c, UInt32(p), &data, &len) else { return nil }
            guard len > 0, let data else { return Data() }
            return Data(bytes: data, count: len)
        }
        func text(_ p: Int32) -> String {
            part(p).map { String(decoding: $0, as: UTF8.self) } ?? ""
        }
        let kind: ConflictKind
        switch mrk_comparison_kind(c) {
        case UInt32(MRK_CONFLICT_CONTENT): kind = .content
        case UInt32(MRK_CONFLICT_RENAME): kind = .rename
        case UInt32(MRK_CONFLICT_EDIT_DELETE): kind = .editDelete
        default: throw .internalError
        }
        return ConflictComparison(
            document: document, index: index, kind: kind,
            current: part(MRK_PART_CURRENT), currentRevision: text(MRK_PART_CURRENT_REVISION), currentPath: text(MRK_PART_CURRENT_PATH),
            other: part(MRK_PART_OTHER), otherPath: text(MRK_PART_OTHER_PATH),
            otherRevision: text(MRK_PART_OTHER_REVISION), base: part(MRK_PART_BASE)
        )
    }

    /// Every open conflict of `document`, ready for a compare view.
    public func comparisons(_ document: String) throws(RevisionError) -> [ConflictComparison] {
        var out: [ConflictComparison] = []
        for i in 0..<conflictCount(document) {
            out.append(try compare(document, conflict: i))
        }
        return out
    }

    /// Close the conflict that `comparison` showed. Refused with
    /// `.unknownConflict` when that conflict changed since the compare, so
    /// a stale view never resolves the wrong versions.
    public func resolve(_ comparison: ConflictComparison, with resolution: ConflictResolution) throws(RevisionError) {
        let (choice, merged): (Int32, Data) =
            switch resolution {
            case .keepCurrent: (MRK_RESOLVE_KEEP_CURRENT, Data())
            case .takeOther: (MRK_RESOLVE_TAKE_OTHER, Data())
            case .merged(let d): (MRK_RESOLVE_MERGED, d)
            }
        try check(withText(comparison.document) { d, dl in
            withText(comparison.otherRevision) { o, ol in
                withData(merged) { m, ml in
                    mrk_replica_resolve(handle, d, dl, comparison.index, o, ol, UInt32(choice), m, ml)
                }
            }
        })
    }

    /// Remove acknowledged history beyond `keepHistory` revisions. Never
    /// removes an unacknowledged revision or a version of an open conflict.
    @discardableResult
    public func collectGarbage(keepHistory: UInt32 = 8) throws(RevisionError) -> RevisionGCReport {
        var r = MrkGcReport()
        try check(mrk_replica_collect_garbage(handle, keepHistory, &r))
        return RevisionGCReport(revisions: r.revisions, blobs: r.blobs, bytes: r.bytes)
    }

    /// Fetch a collected revision back from `remote`, verified.
    public func recover(_ revision: String, from remote: RevisionMemoryRemote) throws(RevisionError) {
        try check(withText(revision) { mrk_replica_recover(handle, remote.handle, $0, $1) })
    }
}
