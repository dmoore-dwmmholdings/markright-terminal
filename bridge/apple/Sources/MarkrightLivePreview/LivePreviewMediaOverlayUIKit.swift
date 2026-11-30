#if canImport(UIKit) && !canImport(AppKit)
import UIKit
import MarkrightCore

/// Shows images and include excerpts below their blocks in a UITextView
/// (MRK-77, MRK-R8). The iOS twin of the AppKit overlay.
///
/// The styler reserves `theme.mediaBlockHeight` per item under each media
/// block, and this overlay places one view per item there. The views are
/// subviews of the text view; the text storage is never changed. Files are
/// read and includes composed only by the Rust core through `scope`, so
/// include problems (missing, cycle, limits) show beside the include.
@MainActor
public final class LivePreviewMediaOverlay {
    public let textView: UITextView
    public var scope: LivePreviewMediaScope? {
        didSet { if scope != oldValue { observe(); reload() } }
    }
    /// Height of one item's slot. Match the styler theme's `mediaBlockHeight`.
    public var itemHeight: CGFloat

    /// One shown item, for tests and diagnostics.
    public struct Item: Equatable {
        public enum Content: Equatable {
            case image(CGSize)
            case include(String, problem: LivePreviewIncludeProblem?)
            case refused(LivePreviewMediaScope.Refusal)
        }
        public let target: String
        public let isInclude: Bool
        public let content: Content
        public let frame: CGRect
    }

    public private(set) var items: [Item] = []

    private let planner: LivePreviewMediaPlanner
    private var views: [String: (content: LivePreviewMediaContent, view: UIView, shown: Item.Content)] = [:]
    private var last: LivePreview?
    private var observer: NSObjectProtocol?

    public init(textView: UITextView, scope: LivePreviewMediaScope?, itemHeight: CGFloat) {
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

    /// Remove every view.
    public func detach() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        for entry in views.values { entry.view.removeFromSuperview() }
        views.removeAll()
        items = []
        last = nil
    }

    /// Show the media of `preview`, or none when nil. Call after each
    /// restyle (`LivePreviewTextController.onApply`) and after the view's
    /// width changes.
    public func update(_ preview: LivePreview?) {
        last = preview
        planner.scope = scope
        var shown: [Item] = []
        var keep: Set<String> = []
        let string = textView.text ?? ""
        let text = string as NSString
        if let preview, itemHeight > 0 {
            let inset = textView.textContainerInset
            let padding = textView.textContainer.lineFragmentPadding
            let width = textView.bounds.width - inset.left - inset.right - 2 * padding
            for slot in planner.slots(preview, text: string) {
                guard let bottom = bottom(of: slot.block, in: text) else { continue }
                let frame = CGRect(
                    x: inset.left + padding + 4,
                    y: bottom + CGFloat(slot.slot) * itemHeight + 4,
                    width: max(0, width - 8),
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

    private func label(_ text: String, style: UIFont.TextStyle, color: UIColor, lines: Int) -> UILabel {
        let label = UILabel()
        label.text = text
        label.font = .preferredFont(forTextStyle: style)
        label.adjustsFontForContentSizeCategory = true
        label.textColor = color
        label.numberOfLines = lines
        label.lineBreakMode = .byTruncatingTail
        return label
    }

    private func makeView(
        _ content: LivePreviewMediaContent, target: String, isInclude: Bool
    ) -> (view: UIView, shown: Item.Content) {
        switch content {
        case .image(let data):
            guard let image = UIImage(data: data) else {
                let why = LivePreviewMediaScope.Refusal(reason: .unreadable, message: "The image could not be decoded.")
                return makeView(.refused(why), target: target, isInclude: isInclude)
            }
            let view = UIImageView(image: image)
            view.contentMode = .scaleAspectFit
            view.isAccessibilityElement = true
            view.accessibilityLabel = "Image \(target)"
            return (view, .image(image.size))
        case .include(let excerpt, let problem):
            let body = label(excerpt, style: .footnote, color: .secondaryLabel, lines: 0)
            body.font = .monospacedSystemFont(ofSize: UIFont.preferredFont(forTextStyle: .footnote).pointSize, weight: .regular)
            body.accessibilityLabel = "Included from \(target)"
            guard let problem else { return (body, .include(excerpt, problem: nil)) }
            let note = label(
                "\(problem.severity == .error ? "Error" : "Warning"): \(problem.message)",
                style: .caption1, color: problem.severity == .error ? .systemRed : .systemOrange, lines: 2)
            note.accessibilityLabel = "Include \(target) problem. \(problem.message)"
            let stack = UIStackView(arrangedSubviews: [note, body])
            stack.axis = .vertical
            stack.alignment = .leading
            stack.spacing = 2
            return (stack, .include(excerpt, problem: problem))
        case .refused(let why):
            let what = isInclude ? "Include" : "Image"
            let view = label("\(what) not shown: \(why.message)", style: .caption1,
                             color: isInclude ? .systemRed : .secondaryLabel, lines: 2)
            view.accessibilityLabel = "\(what) \(target) not shown. \(why.message)"
            return (view, .refused(why))
        }
    }

    /// The bottom of the last line of `range`, in text view coordinates.
    private func bottom(of range: NSRange, in text: NSString) -> CGFloat? {
        let line = LivePreviewStyler.lastLine(of: range, in: text)
        let origin = textView.textContainerInset.top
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
        let layout = textView.layoutManager
        let glyphs = layout.glyphRange(forCharacterRange: line, actualCharacterRange: nil)
        layout.ensureLayout(forGlyphRange: glyphs)
        let lastGlyph = max(glyphs.location, NSMaxRange(glyphs) - 1)
        guard lastGlyph < layout.numberOfGlyphs else { return nil }
        let used = layout.lineFragmentUsedRect(forGlyphAt: lastGlyph, effectiveRange: nil)
        return used.maxY + origin
    }
}
#endif
