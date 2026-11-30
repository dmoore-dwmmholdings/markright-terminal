import Foundation
import MarkrightCoreFFI

/// Swift view of the core's live-preview projection (MRK-R8).
///
/// Offsets are UTF-16 code units, so they line up with `NSString` and
/// `NSRange`. The source text stays authoritative: a preview only says
/// how to display ranges, never how to change them.
public enum DocumentKind: UInt32, Sendable {
    case markdown = 0
    case markright = 1
}

public enum PreviewMode: UInt32, Sendable, CaseIterable {
    case source = 0
    case live = 1
    case reading = 2
}

public enum PreviewRole: Equatable, Hashable, Sendable {
    case syntax
    case emphasis
    case strong
    case strikethrough
    case code
    case link
    case image
    case heading(level: Int)
    case fenceMarker
    case codeBlock
    case table
    case html
    case directive
    case rule
    // ABI 3 (MRK-70).
    /// A table cell separator.
    case tablePipe
    /// The header row of a table.
    case tableHeader
    /// The delimiter row (`| --- |`) of a table.
    case tableDelimiter
    /// One character after which `columns` monospaced spaces of padding
    /// align the next pipe. The text is not changed.
    case tablePad(columns: Int)
    /// The verified destination of an inline image, as written.
    case imageTarget
    /// The verified `src` of a Markright include, as written.
    case includeTarget
    /// A block that shows `count` images or includes below its last line.
    case mediaBlock(count: Int)

    init?(code: UInt32, level: UInt32) {
        switch code {
        case UInt32(MRK_ROLE_SYNTAX): self = .syntax
        case UInt32(MRK_ROLE_EMPHASIS): self = .emphasis
        case UInt32(MRK_ROLE_STRONG): self = .strong
        case UInt32(MRK_ROLE_STRIKETHROUGH): self = .strikethrough
        case UInt32(MRK_ROLE_CODE): self = .code
        case UInt32(MRK_ROLE_LINK): self = .link
        case UInt32(MRK_ROLE_IMAGE): self = .image
        case UInt32(MRK_ROLE_HEADING): self = .heading(level: Int(level))
        case UInt32(MRK_ROLE_FENCE_MARKER): self = .fenceMarker
        case UInt32(MRK_ROLE_CODE_BLOCK): self = .codeBlock
        case UInt32(MRK_ROLE_TABLE): self = .table
        case UInt32(MRK_ROLE_HTML): self = .html
        case UInt32(MRK_ROLE_DIRECTIVE): self = .directive
        case UInt32(MRK_ROLE_RULE): self = .rule
        case UInt32(MRK_ROLE_TABLE_PIPE): self = .tablePipe
        case UInt32(MRK_ROLE_TABLE_HEADER): self = .tableHeader
        case UInt32(MRK_ROLE_TABLE_DELIMITER): self = .tableDelimiter
        case UInt32(MRK_ROLE_TABLE_PAD): self = .tablePad(columns: Int(level))
        case UInt32(MRK_ROLE_IMAGE_TARGET): self = .imageTarget
        case UInt32(MRK_ROLE_INCLUDE_TARGET): self = .includeTarget
        case UInt32(MRK_ROLE_MEDIA_BLOCK): self = .mediaBlock(count: Int(level))
        default: return nil
        }
    }
}

public enum ActiveKind: UInt32, Sendable {
    case lines = 1
    case inline = 2
    case codeBlock = 3
    case table = 4
    case html = 5
    case heading = 6
    case directive = 7
}

public struct PreviewDecoration: Equatable, Sendable {
    public let range: NSRange
    public let role: PreviewRole

    public init(range: NSRange, role: PreviewRole) {
        self.range = range
        self.role = role
    }
}

public struct ActiveUnit: Equatable, Sendable {
    public let range: NSRange
    public let kind: ActiveKind

    public init(range: NSRange, kind: ActiveKind) {
        self.range = range
        self.kind = kind
    }
}

public struct LivePreview: Equatable, Sendable {
    public let mode: PreviewMode
    /// The unit shown as literal source. Nil in source and reading modes.
    public let active: ActiveUnit?
    public let decorations: [PreviewDecoration]

    public init(mode: PreviewMode, active: ActiveUnit?, decorations: [PreviewDecoration]) {
        self.mode = mode
        self.active = active
        self.decorations = decorations
    }
}

public enum PreviewError: Error, Equatable, Sendable {
    case invalidArgument
    case tooLarge
    case cancelled
    case invalidSelection
    case tooManyDecorations
    case internalError
    /// The collection folder could not be read (ABI 4).
    case unavailable
    case unknown(Int32)
    case abiMismatch(found: UInt32)

    init(status: Int32) {
        switch status {
        case MRK_STATUS_INVALID_ARGUMENT: self = .invalidArgument
        case MRK_STATUS_TOO_LARGE: self = .tooLarge
        case MRK_STATUS_CANCELLED: self = .cancelled
        case MRK_STATUS_INVALID_SELECTION: self = .invalidSelection
        case MRK_STATUS_TOO_MANY_DECORATIONS: self = .tooManyDecorations
        case MRK_STATUS_INTERNAL: self = .internalError
        case MRK_STATUS_UNAVAILABLE: self = .unavailable
        default: self = .unknown(status)
        }
    }

    /// The core's fixed, user-facing message for this error.
    public var message: String {
        switch self {
        case .abiMismatch: return "Preview is off: the core library does not match this app. The source is unchanged."
        default: return String(cString: mrk_status_message(statusCode))
        }
    }

    var statusCode: Int32 {
        switch self {
        case .invalidArgument: return MRK_STATUS_INVALID_ARGUMENT
        case .tooLarge: return MRK_STATUS_TOO_LARGE
        case .cancelled: return MRK_STATUS_CANCELLED
        case .invalidSelection: return MRK_STATUS_INVALID_SELECTION
        case .tooManyDecorations: return MRK_STATUS_TOO_MANY_DECORATIONS
        case .internalError: return MRK_STATUS_INTERNAL
        case .unavailable: return MRK_STATUS_UNAVAILABLE
        case .unknown(let s): return s
        case .abiMismatch: return MRK_STATUS_INTERNAL
        }
    }
}

public enum MarkrightCore {
    /// The ABI version the linked core reports.
    public static var abiVersion: UInt32 { mrk_abi_version() }

    /// The ABI version this wrapper was written against.
    public static let expectedABIVersion = UInt32(MRK_ABI_VERSION)

    /// Project `source` for display. `selection` is a UTF-16 range.
    /// `shouldCancel` is polled during the call; return true to stop.
    public static func livePreview(
        source: String,
        kind: DocumentKind,
        mode: PreviewMode,
        selection: NSRange,
        shouldCancel: (() -> Bool)? = nil
    ) throws(PreviewError) -> LivePreview {
        try call(source: source, mode: mode, selection: selection, shouldCancel: shouldCancel) {
            bytes, sel, callback, context, handle in
            mrk_live_preview(
                bytes.baseAddress, bytes.count, kind.rawValue, mode.rawValue,
                sel.0, sel.1, callback, context, &handle)
        }.preview
    }

    /// The UTF-16 content range of the one snippet named `id` in `source`
    /// (ABI 3, MRK-70). Returns nil when there is no such snippet, or more
    /// than one. The core reads only `source`.
    public static func snippetRange(source: String, kind: DocumentKind, id: String) throws(PreviewError) -> NSRange? {
        let found = mrk_abi_version()
        guard found == expectedABIVersion else { throw .abiMismatch(found: found) }
        var text = source
        var name = id
        var out = MrkRange(start: 0, end: 0)
        let status = text.withUTF8 { bytes in
            name.withUTF8 { idBytes in
                mrk_snippet_range(bytes.baseAddress, bytes.count, kind.rawValue, idBytes.baseAddress, idBytes.count, &out)
            }
        }
        if status == MRK_STATUS_NOT_FOUND { return nil }
        guard status == MRK_STATUS_OK else { throw PreviewError(status: status) }
        guard out.end >= out.start else { throw .internalError }
        return NSRange(location: Int(out.start), length: Int(out.end - out.start))
    }

    /// Checks the ABI and the selection, runs `body` with the source bytes
    /// and a cancel callback, and reads the result.
    static func call(
        source: String,
        mode: PreviewMode,
        selection: NSRange,
        shouldCancel: (() -> Bool)?,
        _ body: (
            UnsafeBufferPointer<UInt8>, (UInt32, UInt32), MrkCancelFn?, UnsafeMutableRawPointer,
            inout OpaquePointer?
        ) -> Int32
    ) throws(PreviewError) -> (preview: LivePreview, restyle: PreviewRestyle) {
        let found = mrk_abi_version()
        guard found == expectedABIVersion else { throw .abiMismatch(found: found) }
        guard let sel = units(selection) else { throw .invalidSelection }

        let box = CancelBox(shouldCancel)
        var text = source
        var handle: OpaquePointer?
        let status: Int32 = withExtendedLifetime(box) {
            let context = Unmanaged.passUnretained(box).toOpaque()
            let callback: MrkCancelFn? = shouldCancel == nil ? nil : { ctx in
                guard let ctx else { return false }
                return Unmanaged<CancelBox>.fromOpaque(ctx).takeUnretainedValue().check()
            }
            return text.withUTF8 { bytes in body(bytes, sel, callback, context, &handle) }
        }
        defer { mrk_preview_free(handle) }
        guard status == MRK_STATUS_OK, let handle else { throw PreviewError(status: status) }

        let raw = mrk_preview_active(handle)
        let active: ActiveUnit? = raw.present == 0 ? nil : ActiveKind(rawValue: raw.kind).map {
            ActiveUnit(range: NSRange(location: Int(raw.start), length: Int(raw.end - raw.start)), kind: $0)
        }
        let decorations = try read(mrk_preview_decorations(handle), count: mrk_preview_count(handle))
        let preview = LivePreview(mode: mode, active: active, decorations: decorations)
        let full = mrk_preview_is_full(handle)
        var ranges: [NSRange] = []
        let rangeCount = mrk_preview_range_count(handle)
        if rangeCount > 0, let base = mrk_preview_ranges(handle) {
            for r in UnsafeBufferPointer(start: base, count: rangeCount) {
                guard r.end >= r.start else { throw .internalError }
                ranges.append(NSRange(location: Int(r.start), length: Int(r.end - r.start)))
            }
        }
        let changed = full
            ? decorations : try read(mrk_preview_changed(handle), count: mrk_preview_changed_count(handle))
        return (preview, PreviewRestyle(ranges: ranges, changed: changed, isFull: full))
    }

    /// A UTF-16 range as the core's half-open `UInt32` bounds.
    static func units(_ range: NSRange) -> (UInt32, UInt32)? {
        guard range.location != NSNotFound, range.location >= 0, range.length >= 0,
              range.location <= Int(UInt32.max) - range.length
        else { return nil }
        return (UInt32(range.location), UInt32(range.location + range.length))
    }

    private static func read(
        _ base: UnsafePointer<MrkDecoration>?, count: Int
    ) throws(PreviewError) -> [PreviewDecoration] {
        var out: [PreviewDecoration] = []
        guard count > 0, let base else { return out }
        out.reserveCapacity(count)
        for item in UnsafeBufferPointer(start: base, count: count) {
            guard let role = PreviewRole(code: item.role, level: item.level), item.end >= item.start else {
                throw .internalError
            }
            out.append(PreviewDecoration(
                range: NSRange(location: Int(item.start), length: Int(item.end - item.start)), role: role))
        }
        return out
    }
}

/// What a host must restyle after a session update (ABI 2, MRK-69).
///
/// Attributes outside `ranges` are still right: they moved with their
/// characters. For each range, reset it to the base style and apply the
/// `changed` decorations clipped to it. `changed` holds every decoration
/// that overlaps a range, in projection order.
public struct PreviewRestyle: Equatable, Sendable {
    public let ranges: [NSRange]
    public let changed: [PreviewDecoration]
    /// True when `ranges` is the whole source: apply the full preview.
    public let isFull: Bool

    public init(ranges: [NSRange], changed: [PreviewDecoration], isFull: Bool) {
        self.ranges = ranges
        self.changed = changed
        self.isFull = isFull
    }
}

/// One live-preview session per text view (ABI 2, MRK-69). It keeps the
/// last result, so each update parses once and reports only the ranges
/// whose display changed. Use it from one thread. After an error the
/// session resets, and the next update is full.
public final class LivePreviewSession {
    private let handle: OpaquePointer?

    public init() { handle = mrk_session_new() }

    deinit { mrk_session_free(handle) }

    /// Forget the last result. The next update is full.
    public func reset() { mrk_session_reset(handle) }

    /// Project `source` and report what changed since the last update.
    /// `edited` is the range the host saw change since then, in UTF-16
    /// units of `source` (for example `NSTextStorage.editedRange`); it
    /// widens the restyle where the host reset attributes. Pass nil when
    /// unknown.
    public func update(
        source: String,
        kind: DocumentKind,
        mode: PreviewMode,
        selection: NSRange,
        edited: NSRange? = nil,
        shouldCancel: (() -> Bool)? = nil
    ) throws(PreviewError) -> (preview: LivePreview, restyle: PreviewRestyle) {
        guard let handle else { throw .internalError }
        // `MRK_NO_EDIT` (UInt32.max) in both bounds means no hint.
        var edit = (UInt32.max, UInt32.max)
        do throws(PreviewError) {
            if let edited {
                guard let units = MarkrightCore.units(edited), units.1 < UInt32.max else {
                    throw PreviewError.invalidArgument
                }
                edit = units
            }
            return try MarkrightCore.call(
                source: source, mode: mode, selection: selection, shouldCancel: shouldCancel
            ) { bytes, sel, callback, context, out in
                mrk_session_update(
                    handle, bytes.baseAddress, bytes.count, kind.rawValue, mode.rawValue,
                    sel.0, sel.1, edit.0, edit.1, callback, context, &out)
            }
        } catch {
            // The host falls back to a full restyle, so the next update
            // must be full too. The core resets on its own errors.
            reset()
            throw error
        }
    }
}

private final class CancelBox {
    let body: (() -> Bool)?
    init(_ body: (() -> Bool)?) { self.body = body }
    func check() -> Bool { body?() ?? false }
}
