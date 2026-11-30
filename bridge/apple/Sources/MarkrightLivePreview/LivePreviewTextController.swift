import Foundation
import MarkrightCore

#if canImport(AppKit)
import AppKit
public typealias PlatformTextView = NSTextView
#elseif canImport(UIKit)
import UIKit
public typealias PlatformTextView = UITextView
#endif

/// Keeps a text view's display in step with the caret (MRK-R8).
///
/// The controller restyles after each text or selection change. It only
/// changes attributes in the text storage, so the string, the selection,
/// the undo stack and any IME composition are left as they are. While the
/// view has marked (composing) text, restyling pauses and resumes on the
/// next change after the composition ends.
///
/// On macOS it observes the view's notifications. On iOS, call
/// `textDidChange()` and `selectionDidChange()` from the view's delegate.
@MainActor
public final class LivePreviewTextController: NSObject {
    public let textView: PlatformTextView
    public var kind: DocumentKind
    public var mode: PreviewMode { didSet { restyle() } }
    public var styler: LivePreviewStyler { didSet { restyle() } }

    /// The last applied preview, or nil after an error.
    public private(set) var preview: LivePreview?
    /// The last error. The text is shown as plain source when set.
    public private(set) var lastError: PreviewError?
    /// Count of restyles applied. Tests and diagnostics use it.
    public private(set) var restyleCount = 0

    private var isApplying = false

    public init(
        textView: PlatformTextView,
        kind: DocumentKind = .markright,
        mode: PreviewMode = .live,
        styler: LivePreviewStyler = LivePreviewStyler()
    ) {
        self.textView = textView
        self.kind = kind
        self.mode = mode
        self.styler = styler
        super.init()
        #if canImport(AppKit)
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(textChanged(_:)), name: NSText.didChangeNotification, object: textView)
        center.addObserver(
            self, selector: #selector(selectionChanged(_:)),
            name: NSTextView.didChangeSelectionNotification, object: textView)
        #endif
        restyle()
    }

    #if canImport(AppKit)
    @objc private func textChanged(_ note: Notification) { textDidChange() }
    @objc private func selectionChanged(_ note: Notification) { selectionDidChange() }
    #endif

    public func textDidChange() { restyle() }
    public func selectionDidChange() { restyle() }

    private var hasMarkedText: Bool {
        #if canImport(AppKit)
        return textView.hasMarkedText()
        #else
        return textView.markedTextRange != nil
        #endif
    }

    private var storage: NSTextStorage? { textView.textStorage }

    private var selection: NSRange {
        get {
            #if canImport(AppKit)
            return textView.selectedRange()
            #else
            return textView.selectedRange
            #endif
        }
        set {
            #if canImport(AppKit)
            textView.setSelectedRange(newValue)
            #else
            textView.selectedRange = newValue
            #endif
        }
    }

    /// Recompute and apply the preview now.
    public func restyle() {
        guard !isApplying, !hasMarkedText, let storage else { return }
        isApplying = true
        defer { isApplying = false }

        let source = storage.string
        let selection = self.selection
        let result: LivePreview
        do {
            result = try MarkrightCore.livePreview(source: source, kind: kind, mode: mode, selection: selection)
            lastError = nil
        } catch {
            // Fail closed to plain source; the text is never changed.
            lastError = error
            result = LivePreview(mode: .source, active: nil, decorations: [])
        }
        preview = lastError == nil ? result : nil

        storage.beginEditing()
        styler.apply(result, to: storage)
        storage.endEditing()
        restyleCount += 1

        textView.typingAttributes = styler.theme.baseAttributes
        if self.selection != selection {
            self.selection = selection
        }
    }
}
