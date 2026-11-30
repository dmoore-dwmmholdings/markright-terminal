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
///
/// Each restyle parses once and, after the first, restyles only the ranges
/// whose display changed (MRK-69). The controller watches the text
/// storage's edits to know what the host changed. If the host replaces the
/// view's text storage, or changes attributes in a way the storage does not
/// report, call `invalidate()`.
@MainActor
public final class LivePreviewTextController: NSObject {
    public let textView: PlatformTextView
    public var kind: DocumentKind
    public var mode: PreviewMode { didSet { restyle() } }
    public var styler: LivePreviewStyler { didSet { invalidate() } }

    /// The last applied preview, or nil after an error.
    public private(set) var preview: LivePreview?
    /// The last error. The text is shown as plain source when set.
    public private(set) var lastError: PreviewError?
    /// Count of restyles applied. Tests and diagnostics use it.
    public private(set) var restyleCount = 0
    /// Called after each restyle with the applied preview (nil after an
    /// error). Hosts use it to place media views (MRK-70).
    public var onApply: (@MainActor (LivePreview?) -> Void)?

    private var isApplying = false
    private let session = LivePreviewSession()
    /// The hull of host edits since the last restyle, in current UTF-16
    /// units. Our own attribute changes are not counted.
    private var pendingEdit: NSRange?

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
        if let storage {
            NotificationCenter.default.addObserver(
                self, selector: #selector(storageEdited(_:)),
                name: NSTextStorage.didProcessEditingNotification, object: storage)
        }
        restyle()
    }

    @objc private func storageEdited(_ note: Notification) {
        guard !isApplying, let storage = note.object as? NSTextStorage else { return }
        let edited = storage.editedRange
        guard edited.location != NSNotFound else { return }
        let delta = storage.changeInLength
        // Move the earlier pending range into the new coordinates, then
        // take the hull with this edit.
        let oldEnd = NSMaxRange(edited) - delta
        func moved(_ x: Int) -> Int {
            x <= edited.location ? x : x >= oldEnd ? x + delta : NSMaxRange(edited)
        }
        if let pending = pendingEdit {
            let start = min(moved(pending.location), edited.location)
            let end = max(moved(NSMaxRange(pending)), NSMaxRange(edited))
            pendingEdit = NSRange(location: start, length: end - start)
        } else {
            pendingEdit = edited
        }
    }

    /// Forget what is on screen and restyle the whole text.
    public func invalidate() {
        session.reset()
        pendingEdit = nil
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
        let edited = pendingEdit
        pendingEdit = nil
        let result: LivePreview
        let restyle: PreviewRestyle
        do {
            (result, restyle) = try session.update(
                source: source, kind: kind, mode: mode, selection: selection, edited: edited)
            lastError = nil
        } catch {
            // Fail closed to plain source; the text is never changed. The
            // session has reset, so the next success restyles everything.
            lastError = error
            result = LivePreview(mode: .source, active: nil, decorations: [])
            restyle = PreviewRestyle(ranges: [], changed: [], isFull: true)
        }
        preview = lastError == nil ? result : nil

        if restyle.isFull || !restyle.ranges.isEmpty {
            storage.beginEditing()
            styler.apply(result, restyle: restyle, to: storage)
            storage.endEditing()
        }
        restyleCount += 1

        textView.typingAttributes = styler.theme.baseAttributes
        if self.selection != selection {
            self.selection = selection
        }
        onApply?(preview)
    }
}
