import Foundation
import MarkrightCoreFFI

/// Why a preview does not show an image or include (`MRK_MEDIA_*`, ABI 4).
/// The core decides; the message to show comes with the result.
public enum MediaRefusal: Int32, Sendable, Equatable {
    case none = 0
    case url = 1
    case external = 2
    case invalid = 3
    case missing = 4
    case symbolicLink = 5
    case notAFile = 6
    case unsupported = 7
    case tooLarge = 8
    case unreadable = 9
    case missingFragment = 10
    case ambiguous = 11
    case cycle = 12
    case limit = 13

    init(code: Int32) { self = MediaRefusal(rawValue: code) ?? .invalid }
}

/// How bad an include problem is.
public enum IncludeSeverity: Sendable, Equatable {
    case warning
    case error

    init?(code: UInt32) {
        switch code {
        case UInt32(MRK_SEVERITY_WARNING): self = .warning
        case UInt32(MRK_SEVERITY_ERROR): self = .error
        default: return nil
        }
    }
}

/// An image the core read, or why it did not.
public struct PreviewImage: Sendable, Equatable {
    public var refusal: MediaRefusal
    /// File bytes (empty when refused).
    public var data: Data
    /// The refusal reason, or a portability warning for a shown image.
    public var message: String
    /// Collection-relative path of the file, when one was found.
    public var file: String?
}

/// One top-level `::include` of a previewed document.
public struct PreviewInclude: Sendable, Equatable {
    /// The directive, as a UTF-16 range of the previewed text.
    public var range: NSRange
    public var refusal: MediaRefusal
    /// Worst problem of the include or anything it includes.
    public var severity: IncludeSeverity?
    /// The first lines of the included text (empty when refused).
    public var excerpt: String
    /// The problem to show beside the include (empty when none).
    public var message: String
    /// Collection-relative path of the included document, when found.
    public var path: String
}

/// An include problem, placed in the previewed text.
public struct PreviewIncludeDiagnostic: Sendable, Equatable {
    /// UTF-16 range in the previewed text. For a problem inside an included
    /// document, the top-level directive that leads to it.
    public var range: NSRange
    public var severity: IncludeSeverity
    public var code: String
    public var message: String
    /// The document the problem is in.
    public var path: String
    /// The problem is in an included document.
    public var nested: Bool
}

/// The includes of one previewed document.
public struct PreviewIncludes: Sendable, Equatable {
    public var includes: [PreviewInclude] = []
    public var diagnostics: [PreviewIncludeDiagnostic] = []
    public init() {}
}

/// One collection's reference index in the Rust core (ABI 4, MRK-77).
/// Images and includes are resolved and composed by the core's reference
/// rules (MRK-R2, MRK-R3); this wrapper adds none. Safe to share: calls are
/// serialized.
public final class PreviewScope: @unchecked Sendable {
    private let lock = NSLock()
    private let handle: OpaquePointer

    /// Open and index the collection folder at `root`.
    public init(collection root: URL) throws(PreviewError) {
        let found = mrk_abi_version()
        guard found == MarkrightCore.expectedABIVersion else { throw .abiMismatch(found: found) }
        var path = root.path
        var out: OpaquePointer?
        let status = path.withUTF8 { mrk_scope_open($0.baseAddress, $0.count, &out) }
        guard status == MRK_STATUS_OK, let out else { throw PreviewError(status: status) }
        handle = out
    }

    deinit { mrk_scope_free(handle) }

    /// Rescan after `changed` (collection-relative) was saved, created,
    /// deleted or renamed, or after any change when nil.
    public func refresh(changed: String? = nil) throws(PreviewError) {
        var name = changed ?? ""
        let status = lock.withLock {
            name.withUTF8 { mrk_scope_refresh(handle, $0.baseAddress, $0.count) }
        }
        guard status == MRK_STATUS_OK else { throw PreviewError(status: status) }
    }

    /// A preview of `document` shows something from `changed`.
    public func affects(document: String, changed: String) -> Bool {
        var d = document
        var c = changed
        return lock.withLock {
            d.withUTF8 { db in
                c.withUTF8 { cb in
                    mrk_scope_affects(handle, db.baseAddress, db.count, cb.baseAddress, cb.count)
                }
            }
        }
    }

    /// The image `target` as written in `document`.
    public func image(document: String, target: String, maxBytes: Int) -> PreviewImage {
        var d = document
        var t = target
        var out: OpaquePointer?
        let status = lock.withLock {
            d.withUTF8 { db in
                t.withUTF8 { tb in
                    mrk_scope_image(handle, db.baseAddress, db.count, tb.baseAddress, tb.count,
                                    UInt64(max(0, maxBytes)), &out)
                }
            }
        }
        guard status == MRK_STATUS_OK, let out else {
            return PreviewImage(refusal: .unreadable, data: Data(),
                                message: PreviewError(status: status).message, file: nil)
        }
        defer { mrk_media_free(out) }
        func part(_ p: Int32) -> Data? {
            var data: UnsafePointer<UInt8>?
            var len = 0
            guard mrk_media_part(out, UInt32(p), &data, &len) else { return nil }
            guard let data, len > 0 else { return Data() }
            return Data(bytes: data, count: len)
        }
        return PreviewImage(
            refusal: MediaRefusal(code: mrk_media_refusal(out)),
            data: part(MRK_MEDIA_PART_DATA) ?? Data(),
            message: part(MRK_MEDIA_PART_MESSAGE).map { String(decoding: $0, as: UTF8.self) } ?? "",
            file: part(MRK_MEDIA_PART_FILE).map { String(decoding: $0, as: UTF8.self) })
    }

    /// The includes of `document` with `text` (the editor's text, which may
    /// be unsaved). Empty when the core cannot compose it.
    public func compose(document: String, text: String, excerptLines: Int) -> PreviewIncludes {
        var d = document
        var t = text
        var out: OpaquePointer?
        let status = lock.withLock {
            d.withUTF8 { db in
                t.withUTF8 { tb in
                    mrk_scope_compose(handle, db.baseAddress, db.count, tb.baseAddress, tb.count,
                                      UInt32(clamping: max(0, excerptLines)), &out)
                }
            }
        }
        guard status == MRK_STATUS_OK, let out else { return PreviewIncludes() }
        defer { mrk_composition_free(out) }
        func string(_ get: (UnsafeMutablePointer<UnsafePointer<UInt8>?>, UnsafeMutablePointer<Int>) -> Bool) -> String {
            var data: UnsafePointer<UInt8>?
            var len = 0
            guard get(&data, &len), let data, len > 0 else { return "" }
            return String(decoding: UnsafeBufferPointer(start: data, count: len), as: UTF8.self)
        }
        func range(_ start: UInt32, _ end: UInt32) -> NSRange {
            NSRange(location: Int(start), length: Int(max(start, end) - start))
        }
        var result = PreviewIncludes()
        for i in 0..<mrk_composition_include_count(out) {
            let item = mrk_composition_include(out, i)
            result.includes.append(PreviewInclude(
                range: range(item.start, item.end),
                refusal: MediaRefusal(code: item.refusal),
                severity: IncludeSeverity(code: item.severity),
                excerpt: string { mrk_composition_include_part(out, i, UInt32(MRK_INCLUDE_PART_EXCERPT), $0, $1) },
                message: string { mrk_composition_include_part(out, i, UInt32(MRK_INCLUDE_PART_MESSAGE), $0, $1) },
                path: string { mrk_composition_include_part(out, i, UInt32(MRK_INCLUDE_PART_PATH), $0, $1) }))
        }
        for i in 0..<mrk_composition_diagnostic_count(out) {
            let d = mrk_composition_diagnostic(out, i)
            result.diagnostics.append(PreviewIncludeDiagnostic(
                range: range(d.start, d.end),
                severity: IncludeSeverity(code: d.severity) ?? .error,
                code: string { mrk_composition_diagnostic_part(out, i, UInt32(MRK_DIAGNOSTIC_PART_CODE), $0, $1) },
                message: string { mrk_composition_diagnostic_part(out, i, UInt32(MRK_DIAGNOSTIC_PART_MESSAGE), $0, $1) },
                path: string { mrk_composition_diagnostic_part(out, i, UInt32(MRK_DIAGNOSTIC_PART_PATH), $0, $1) },
                nested: d.nested != 0))
        }
        return result
    }
}
