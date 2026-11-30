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
        let found = mrk_abi_version()
        guard found == expectedABIVersion else { throw .abiMismatch(found: found) }
        guard selection.location != NSNotFound,
              selection.location >= 0, selection.length >= 0,
              selection.location <= Int(UInt32.max) - selection.length
        else { throw .invalidSelection }

        let box = CancelBox(shouldCancel)
        var text = source
        var handle: OpaquePointer?
        let status: Int32 = withExtendedLifetime(box) {
            let context = Unmanaged.passUnretained(box).toOpaque()
            let callback: MrkCancelFn? = shouldCancel == nil ? nil : { ctx in
                guard let ctx else { return false }
                return Unmanaged<CancelBox>.fromOpaque(ctx).takeUnretainedValue().check()
            }
            return text.withUTF8 { bytes in
                mrk_live_preview(
                    bytes.baseAddress, bytes.count,
                    kind.rawValue, mode.rawValue,
                    UInt32(selection.location), UInt32(selection.location + selection.length),
                    callback, context, &handle)
            }
        }
        defer { mrk_preview_free(handle) }
        guard status == MRK_STATUS_OK, let handle else { throw PreviewError(status: status) }

        let raw = mrk_preview_active(handle)
        let active: ActiveUnit? = raw.present == 0 ? nil : ActiveKind(rawValue: raw.kind).map {
            ActiveUnit(range: NSRange(location: Int(raw.start), length: Int(raw.end - raw.start)), kind: $0)
        }
        let count = mrk_preview_count(handle)
        var decorations: [PreviewDecoration] = []
        decorations.reserveCapacity(count)
        if count > 0, let base = mrk_preview_decorations(handle) {
            for item in UnsafeBufferPointer(start: base, count: count) {
                guard let role = PreviewRole(code: item.role, level: item.level), item.end >= item.start else {
                    throw .internalError
                }
                decorations.append(PreviewDecoration(
                    range: NSRange(location: Int(item.start), length: Int(item.end - item.start)), role: role))
            }
        }
        return LivePreview(mode: mode, active: active, decorations: decorations)
    }
}

private final class CancelBox {
    let body: (() -> Bool)?
    init(_ body: (() -> Bool)?) { self.body = body }
    func check() -> Bool { body?() ?? false }
}
