#if canImport(AppKit)
import AppKit
import MarkrightCore

/// Shows images and include excerpts below their blocks in an NSTextView
/// (MRK-70, MRK-R8).
///
/// The styler reserves `theme.mediaBlockHeight` per item under each media
/// block. This overlay places one view per item in that space. The text
/// storage is never changed: the views are subviews of the text view, so
/// copy, find, undo and the saved file see only the source. A block that
/// holds the caret is literal: the core reports no media block for it, and
/// its views are removed.
///
/// Files are read only through `scope`, which asks the Rust core (MRK-77):
/// images and includes follow the reference rules, and include problems
/// (missing, cycle, limits) show beside the include as local diagnostics.
/// With no scope nothing is read and each item shows why. When the scope's
/// library reports a change this document depends on, the overlay reloads.
@MainActor
public final class LivePreviewMediaOverlay {
    public let textView: NSTextView
    public var scope: LivePreviewMediaScope? {
        didSet { if scope != oldValue { observe(); reload() } }
    }
    /// Height of one item's slot. Match the styler theme's `mediaBlockHeight`.
    public var itemHeight: CGFloat

    /// One shown item, for tests and diagnostics.
    public struct Item: Equatable {
        public enum Content: Equatable {
            case image(NSSize)
            case include(String, problem: LivePreviewIncludeProblem?)
            case refused(LivePreviewMediaScope.Refusal)
        }
        public let target: String
        public let isInclude: Bool
        public let content: Content
        public let frame: NSRect
    }

    public private(set) var items: [Item] = []

    private let planner: LivePreviewMediaPlanner
    private var views: [String: (content: LivePreviewMediaContent, view: NSView, shown: Item.Content)] = [:]
    private var last: LivePreview?
    private var observer: NSObjectProtocol?

    public init(textView: NSTextView, scope: LivePreviewMediaScope?, itemHeight: CGFloat) {
        self.textView = textView
        self.scope = scope
        self.itemHeight = itemHeight
        planner = LivePreviewMediaPlanner(scope: scope)
        observe()
    }

    isolated deinit {
        if let observer { NotificationCenter.default.removeObserver(observer) }
    }

    private func observe() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        guard let scope else { return }
        let library = scope.library
        let document = scope.document
        observer = NotificationCenter.default.addObserver(
            forName: LivePreviewMediaLibrary.didChange, object: library, queue: .main
        ) { [weak self] note in
            guard library.mustReload(document, after: note) else { return }
            MainActor.assumeIsolated { self?.reload() }
        }
    }

    /// Forget loaded files and show the last preview again.
    public func reload() {
        planner.scope = scope
        planner.forget()
        for entry in views.values { entry.view.removeFromSuperview() }
        views.removeAll()
        update(last)
    }

    /// Show the media of `preview`, or none when nil. Call after each
    /// restyle (see `LivePreviewTextController.onApply`) and after the
    /// view's width changes.
    public func update(_ preview: LivePreview?) {
        last = preview
        planner.scope = scope
        var shown: [Item] = []
        var keep: Set<String> = []
        let string = textView.string
        let text = string as NSString
        if let preview, itemHeight > 0 {
            for slot in planner.slots(preview, text: string) {
                guard let bottom = bottom(of: slot.block, in: text) else { continue }
                let frame = NSRect(
                    x: textView.textContainerOrigin.x + inset,
                    y: bottom + CGFloat(slot.slot) * itemHeight + 4,
                    width: max(0, contentWidth - 2 * inset),
                    height: max(0, itemHeight - 8))
                let key = "\(slot.isInclude ? "i" : "m")|\(slot.block.location)|\(slot.slot)|\(slot.target)"
                if let old = views[key], old.content != slot.content {
                    old.view.removeFromSuperview()
                    views[key] = nil
                }
                if views[key] == nil {
                    let made = makeView(slot.content, target: slot.target, isInclude: slot.isInclude)
                    views[key] = (slot.content, made.view, made.shown)
                    textView.addSubview(made.view)
                }
                guard let entry = views[key] else { continue }
                entry.view.frame = frame
                keep.insert(key)
                shown.append(Item(target: slot.target, isInclude: slot.isInclude, content: entry.shown, frame: frame))
            }
        }
        for (key, entry) in views where !keep.contains(key) {
            entry.view.removeFromSuperview()
            views[key] = nil
        }
        items = shown
    }

    private let inset: CGFloat = 4

    private var contentWidth: CGFloat {
        let container = textView.textContainer
        let width = container?.size.width ?? textView.bounds.width
        let usable = width.isFinite && width < 1e6 ? width : textView.bounds.width
        return usable - 2 * (container?.lineFragmentPadding ?? 0)
    }

    private func makeView(
        _ content: LivePreviewMediaContent, target: String, isInclude: Bool
    ) -> (view: NSView, shown: Item.Content) {
        switch content {
        case .image(let data):
            guard let image = NSImage(data: data) else {
                let why = LivePreviewMediaScope.Refusal(reason: .unreadable, message: "The image could not be decoded.")
                return makeView(.refused(why), target: target, isInclude: isInclude)
            }
            let view = NSImageView(image: image)
            view.imageScaling = .scaleProportionallyDown
            view.imageAlignment = .alignLeft
            view.setAccessibilityLabel("Image \(target)")
            return (view, .image(image.size))
        case .include(let excerpt, let problem):
            let label = NSTextField(wrappingLabelWithString: excerpt)
            label.font = .monospacedSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
            label.textColor = .secondaryLabelColor
            label.lineBreakMode = .byTruncatingTail
            label.setAccessibilityLabel("Included from \(target)")
            guard let problem else { return (label, .include(excerpt, problem: nil)) }
            let note = NSTextField(labelWithString: "\(problem.severity == .error ? "Error" : "Warning"): \(problem.message)")
            note.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            note.textColor = problem.severity == .error ? .systemRed : .systemOrange
            note.lineBreakMode = .byTruncatingTail
            note.setAccessibilityLabel("Include \(target) problem. \(problem.message)")
            let stack = NSStackView(views: [note, label])
            stack.orientation = .vertical
            stack.alignment = .leading
            stack.spacing = 2
            return (stack, .include(excerpt, problem: problem))
        case .refused(let why):
            let what = isInclude ? "Include" : "Image"
            let label = NSTextField(labelWithString: "\(what) not shown: \(why.message)")
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = isInclude ? .systemRed : .secondaryLabelColor
            label.setAccessibilityLabel("\(what) \(target) not shown. \(why.message)")
            return (label, .refused(why))
        }
    }

    /// The bottom of the last line of `range`, in text view coordinates.
    /// The reserved media space starts there.
    private func bottom(of range: NSRange, in text: NSString) -> CGFloat? {
        let line = LivePreviewStyler.lastLine(of: range, in: text)
        let origin = textView.textContainerOrigin.y
        if let layout = textView.textLayoutManager, let storage = layout.textContentManager {
            let docStart = storage.documentRange.location
            guard let start = storage.location(docStart, offsetBy: line.location),
                  let end = storage.location(start, offsetBy: line.length),
                  let textRange = NSTextRange(location: start, end: end)
            else { return nil }
            layout.ensureLayout(for: textRange)
            var maxY: CGFloat?
            layout.enumerateTextLayoutFragments(from: start, options: [.ensuresLayout]) { fragment in
                let frame = fragment.layoutFragmentFrame
                for lineFragment in fragment.textLineFragments {
                    maxY = max(maxY ?? 0, frame.origin.y + lineFragment.typographicBounds.maxY)
                }
                return false
            }
            return maxY.map { $0 + origin }
        }
        guard let layout = textView.layoutManager else { return nil }
        let glyphs = layout.glyphRange(forCharacterRange: line, actualCharacterRange: nil)
        layout.ensureLayout(forGlyphRange: glyphs)
        let lastGlyph = max(glyphs.location, NSMaxRange(glyphs) - 1)
        guard lastGlyph < layout.numberOfGlyphs else { return nil }
        let used = layout.lineFragmentUsedRect(forGlyphAt: lastGlyph, effectiveRange: nil)
        return used.maxY + origin
    }
}
#endif
