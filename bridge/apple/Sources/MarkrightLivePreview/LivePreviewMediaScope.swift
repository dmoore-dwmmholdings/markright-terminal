import Foundation
import MarkrightCore

/// One collection folder's images and includes, for live previews (MRK-77,
/// MRK-R8).
///
/// The Rust core resolves every target with the reference rules (MRK-R2)
/// and composes includes (MRK-R3) through the C ABI ([`PreviewScope`]).
/// This type keeps no rules of its own: what a preview shows is what an
/// export or a bundle would use. The preview never loads from the network
/// and never reads outside the collection.
///
/// Make one library per open collection and share it between the
/// documents' previews. Call `changed(_:)` after a document or file is
/// saved, created, deleted or renamed; previews that depend on it reload.
public final class LivePreviewMediaLibrary: @unchecked Sendable {
    /// The collection folder.
    public let collection: URL
    private let core: PreviewScope?
    /// Why the folder could not be indexed (nil when it was).
    public let unavailable: String?
    private let lock = NSLock()
    private var count = 0

    public init(collection: URL) {
        self.collection = collection
        do {
            core = try PreviewScope(collection: collection)
            unavailable = nil
        } catch {
            core = nil
            unavailable = error.message
        }
    }

    /// Changes after each `changed(_:)` call. A preview reloads when it
    /// sees a new value.
    public var generation: Int { lock.withLock { count } }

    /// Rescan after `path` (collection-relative) changed, or after any
    /// change when nil.
    public func changed(_ path: String? = nil) {
        try? core?.refresh(changed: path)
        lock.withLock { count += 1 }
        var info: [String: String] = [:]
        if let path { info[Self.changedPathKey] = path }
        NotificationCenter.default.post(name: Self.didChange, object: self, userInfo: info)
    }

    /// Posted by `changed(_:)`, with the library as the object and the
    /// changed path (when known) under `changedPathKey`.
    public static let didChange = Notification.Name("LivePreviewMediaLibrary.didChange")
    public static let changedPathKey = "path"

    /// A preview of `document` must reload after `notification`
    /// (`didChange` of this library).
    public func mustReload(_ document: String, after notification: Notification) -> Bool {
        guard notification.object as AnyObject? === self else { return false }
        guard let path = notification.userInfo?[Self.changedPathKey] as? String else { return true }
        // Any other file may be an image the preview shows.
        let ext = (path as NSString).pathExtension.lowercased()
        guard ["mrk", "md", "markdown"].contains(ext) else { return true }
        return path == document || affects(document: document, changed: path)
    }

    /// A preview of `document` shows something from `changed`: the same
    /// document or one it includes, directly or through other includes.
    public func affects(document: String, changed: String) -> Bool {
        core?.affects(document: document, changed: changed) ?? false
    }

    /// The scope of one document (`notes/today.mrk`) in this collection.
    public func scope(for document: String) -> LivePreviewMediaScope {
        LivePreviewMediaScope(library: self, document: document)
    }

    fileprivate func image(document: String, target: String, maxBytes: Int) -> PreviewImage? {
        core?.image(document: document, target: target, maxBytes: maxBytes)
    }

    fileprivate func compose(document: String, text: String, excerptLines: Int) -> PreviewIncludes? {
        core?.compose(document: document, text: text, excerptLines: excerptLines)
    }
}

/// One document in a `LivePreviewMediaLibrary`. Reads images and composes
/// includes through the core.
public struct LivePreviewMediaScope: Sendable, Equatable {
    /// Why a target is not shown. `message` is the core's short,
    /// user-facing reason.
    public struct Refusal: Error, Equatable, Sendable {
        public var reason: MediaRefusal
        public var message: String

        public init(reason: MediaRefusal, message: String) {
            self.reason = reason
            self.message = message
        }

        /// The document is not in a collection, so nothing is read.
        public static let noCollection = Refusal(
            reason: .external,
            message: "Images and includes are shown only for documents in a collection.")
    }

    public let library: LivePreviewMediaLibrary
    /// The document's path relative to the collection.
    public let document: String
    public var maxImageBytes = 16 << 20
    /// Lines of an include's excerpt.
    public var excerptLines = 12

    public init(library: LivePreviewMediaLibrary, document: String) {
        self.library = library
        self.document = document
    }

    public static func == (a: Self, b: Self) -> Bool {
        a.library === b.library && a.document == b.document
            && a.maxImageBytes == b.maxImageBytes && a.excerptLines == b.excerptLines
    }

    public var generation: Int { library.generation }

    /// The bytes of the image at `target`, as written in the source.
    public func image(_ target: String) -> Result<Data, Refusal> {
        guard let got = library.image(document: document, target: target, maxBytes: maxImageBytes) else {
            return .failure(unavailable)
        }
        guard got.refusal == .none else {
            return .failure(Refusal(reason: got.refusal, message: got.message))
        }
        return .success(got.data)
    }

    /// The includes of this document with `text` (the editor's text, which
    /// may be unsaved): excerpts and every include problem.
    public func includes(in text: String) -> PreviewIncludes {
        library.compose(document: document, text: text, excerptLines: excerptLines) ?? PreviewIncludes()
    }

    var unavailable: Refusal {
        Refusal(reason: .unreadable, message: library.unavailable ?? "The collection could not be read.")
    }
}

/// What one media slot shows. Shared by the AppKit and UIKit overlays.
public enum LivePreviewMediaContent: Equatable, Sendable {
    case image(Data)
    /// An include excerpt, with the worst problem of the include or
    /// anything it includes (nil when there is none).
    case include(String, problem: LivePreviewIncludeProblem?)
    case refused(LivePreviewMediaScope.Refusal)
}

/// An include problem shown as a local diagnostic beside the include.
public struct LivePreviewIncludeProblem: Equatable, Sendable {
    public var severity: IncludeSeverity
    public var message: String
}

/// One slot under a media block.
public struct LivePreviewMediaSlot: Equatable, Sendable {
    public var block: NSRange
    public var slot: Int
    /// The target as written.
    public var target: String
    public var isInclude: Bool
    public var content: LivePreviewMediaContent
}

/// Finds what each media block shows. Images are cached by target until
/// the library changes; includes are composed by the core, which caches
/// them until a dependency changes.
public final class LivePreviewMediaPlanner {
    public var scope: LivePreviewMediaScope? {
        didSet { if scope != oldValue { forget() } }
    }
    private var images: [String: LivePreviewMediaContent] = [:]
    private var composed: (text: String, generation: Int, includes: PreviewIncludes)?
    private var seen: Int?

    public init(scope: LivePreviewMediaScope?) {
        self.scope = scope
        seen = scope?.generation
    }

    /// Drop cached results.
    public func forget() {
        images.removeAll()
        composed = nil
        seen = scope?.generation
    }

    /// The library changed since the last call (the caller should redraw).
    public var isStale: Bool { scope.map { $0.generation != seen } ?? false }

    /// The slots of `preview` over `text`.
    public func slots(_ preview: LivePreview, text: String) -> [LivePreviewMediaSlot] {
        if isStale { forget() }
        let ns = text as NSString
        let targets = preview.decorations.filter { $0.role == .imageTarget || $0.role == .includeTarget }
        var out: [LivePreviewMediaSlot] = []
        for block in preview.decorations {
            guard case .mediaBlock(let count) = block.role, NSMaxRange(block.range) <= ns.length else { continue }
            let inside = targets.filter {
                $0.range.location >= block.range.location && NSMaxRange($0.range) <= NSMaxRange(block.range)
            }
            for (slot, target) in inside.prefix(count).enumerated() {
                let raw = ns.substring(with: target.range)
                let isInclude = target.role == .includeTarget
                let content = isInclude ? include(at: target.range, text: text) : image(raw)
                out.append(LivePreviewMediaSlot(
                    block: block.range, slot: slot, target: raw, isInclude: isInclude, content: content))
            }
        }
        return out
    }

    private func image(_ target: String) -> LivePreviewMediaContent {
        if let hit = images[target] { return hit }
        let content: LivePreviewMediaContent
        switch scope?.image(target) {
        case .success(let data): content = .image(data)
        case .failure(let why): content = .refused(why)
        case nil: content = .refused(.noCollection)
        }
        images[target] = content
        return content
    }

    private func include(at range: NSRange, text: String) -> LivePreviewMediaContent {
        guard let scope else { return .refused(.noCollection) }
        let generation = scope.generation
        let includes: PreviewIncludes
        if let c = composed, c.generation == generation, c.text == text {
            includes = c.includes
        } else {
            includes = scope.includes(in: text)
            composed = (text, generation, includes)
        }
        guard let item = includes.includes.first(where: {
            range.location >= $0.range.location && range.location < NSMaxRange($0.range)
        }) else {
            if scope.library.unavailable != nil { return .refused(scope.unavailable) }
            return .refused(.init(reason: .missing, message: "The include was not found."))
        }
        guard item.refusal == .none else {
            return .refused(.init(reason: item.refusal, message: item.message))
        }
        let problem = item.severity.map { LivePreviewIncludeProblem(severity: $0, message: item.message) }
        return .include(item.excerpt, problem: problem)
    }
}
