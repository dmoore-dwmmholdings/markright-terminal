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
/// Files are read only through `scope`. With no scope nothing is read and
/// each item shows why. Results are cached by target; call `reload()` when
/// files may have changed.
@MainActor
public final class LivePreviewMediaOverlay {
    public let textView: NSTextView
    public var scope: LivePreviewMediaScope? { didSet { if scope != oldValue { reload() } } }
    /// Height of one item's slot. Match the styler theme's `mediaBlockHeight`.
    public var itemHeight: CGFloat

    /// One shown item, for tests and diagnostics.
    public struct Item: Equatable {
        public enum Content: Equatable {
            case image(NSSize)
            case include(String)
            case refused(LivePreviewMediaScope.Refusal)
        }
        public let target: String
        public let isInclude: Bool
        public let content: Content
        public let frame: NSRect
    }

    public private(set) var items: [Item] = []

    private enum Loaded {
        case image(NSImage)
        case include(String)
        case refused(LivePreviewMediaScope.Refusal)
    }

    private var cache: [String: Loaded] = [:]
    private var views: [String: NSView] = [:]
    private var last: LivePreview?

    public init(textView: NSTextView, scope: LivePreviewMediaScope?, itemHeight: CGFloat) {
        self.textView = textView
        self.scope = scope
        self.itemHeight = itemHeight
    }

    /// Forget loaded files and show the last preview again.
    public func reload() {
        cache.removeAll()
        for view in views.values { view.removeFromSuperview() }
        views.removeAll()
        update(last)
    }

    /// Show the media of `preview`, or none when nil. Call after each
    /// restyle (see `LivePreviewTextController.onApply`) and after the
    /// view's width changes.
    public func update(_ preview: LivePreview?) {
        last = preview
        var shown: [Item] = []
        var keep: Set<String> = []
        let text = textView.string as NSString
        if let preview, itemHeight > 0 {
            let targets = preview.decorations.filter { $0.role == .imageTarget || $0.role == .includeTarget }
            for block in preview.decorations {
                guard case .mediaBlock(let count) = block.role, NSMaxRange(block.range) <= text.length,
                      let bottom = bottom(of: block.range, in: text)
                else { continue }
                let inside = targets.filter {
                    $0.range.location >= block.range.location && NSMaxRange($0.range) <= NSMaxRange(block.range)
                }
                for (slot, target) in inside.prefix(count).enumerated() {
                    let raw = text.substring(with: target.range)
                    let isInclude = target.role == .includeTarget
                    let frame = NSRect(
                        x: textView.textContainerOrigin.x + inset,
                        y: bottom + CGFloat(slot) * itemHeight + 4,
                        width: max(0, contentWidth - 2 * inset),
                        height: max(0, itemHeight - 8))
                    let key = "\(isInclude ? "i" : "m")|\(block.range.location)|\(slot)|\(raw)"
                    let loaded = load(raw, isInclude: isInclude)
                    let view = views[key] ?? makeView(loaded, target: raw, isInclude: isInclude)
                    if views[key] == nil {
                        views[key] = view
                        textView.addSubview(view)
                    }
                    view.frame = frame
                    keep.insert(key)
                    shown.append(Item(target: raw, isInclude: isInclude, content: content(loaded), frame: frame))
                }
            }
        }
        for (key, view) in views where !keep.contains(key) {
            view.removeFromSuperview()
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

    private func content(_ loaded: Loaded) -> Item.Content {
        switch loaded {
        case .image(let image): return .image(image.size)
        case .include(let text): return .include(text)
        case .refused(let why): return .refused(why)
        }
    }

    private func load(_ target: String, isInclude: Bool) -> Loaded {
        let key = (isInclude ? "i|" : "m|") + target
        if let hit = cache[key] { return hit }
        let loaded: Loaded
        if let scope {
            if isInclude {
                switch scope.include(target) {
                case .success(let text): loaded = .include(text)
                case .failure(let why): loaded = .refused(why)
                }
            } else {
                switch scope.image(target) {
                case .success(let data):
                    loaded = NSImage(data: data).map(Loaded.image) ?? .refused(.unreadable)
                case .failure(let why): loaded = .refused(why)
                }
            }
        } else {
            loaded = .refused(.outsideCollection)
        }
        cache[key] = loaded
        return loaded
    }

    private func makeView(_ loaded: Loaded, target: String, isInclude: Bool) -> NSView {
        switch loaded {
        case .image(let image):
            let view = NSImageView(image: image)
            view.imageScaling = .scaleProportionallyDown
            view.imageAlignment = .alignLeft
            view.setAccessibilityLabel("Image \(target)")
            return view
        case .include(let excerpt):
            let label = NSTextField(wrappingLabelWithString: excerpt)
            label.font = .monospacedSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
            label.textColor = .secondaryLabelColor
            label.lineBreakMode = .byTruncatingTail
            label.setAccessibilityLabel("Included from \(target)")
            return label
        case .refused(let why):
            let what = isInclude ? "Include" : "Image"
            let label = NSTextField(labelWithString: "\(what) not shown: \(why.message)")
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = .secondaryLabelColor
            label.setAccessibilityLabel("\(what) \(target) not shown. \(why.message)")
            return label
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
