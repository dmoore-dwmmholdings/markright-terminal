import AppKit
import MarkrightCore
import MarkrightLivePreview
import SwiftUI

/// A plain source field. Attaching a newly created editor requests focus once;
/// observation-driven updates never reclaim the keyboard from naming sheets.
@MainActor final class MacSourceTextView: NSTextView {
    private var requestedInitialFocus = false
    var onTextStateChanged: (@MainActor () -> Void)?

    override var isEditable: Bool {
        didSet { requestInitialFocusIfPossible() }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        requestInitialFocusIfPossible()
    }

    private func requestInitialFocusIfPossible() {
        guard let window, isEditable, !requestedInitialFocus else { return }
        requestedInitialFocus = true
        window.makeFirstResponder(self)
    }

    override func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        super.setMarkedText(string, selectedRange: selectedRange, replacementRange: replacementRange)
        onTextStateChanged?()
    }

    override func unmarkText() {
        super.unmarkText()
        onTextStateChanged?()
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        // AppKit first resolves the contextual selection. Copy its menu so a
        // retained/cached native menu never accumulates plans from older clicks.
        let menu = (super.menu(for: event)?.copy() as? NSMenu) ?? NSMenu()
        if isEditable {
            menu.addItem(.separator())
            let item = NSMenuItem(title: "Insert Markdown", action: nil, keyEquivalent: "")
            item.submenu = makeMarkdownMenu()
            menu.addItem(item)
            menu.addItem(makeTaskMarkerItem())
            menu.addItem(makeSourceLineSelectionItem())
            let outline = NSMenuItem(title: "Document outline", action: nil, keyEquivalent: "")
            outline.submenu = makeOutlineMenu()
            menu.addItem(outline)
        }
        return menu
    }

    func makeMarkdownMenu() -> NSMenu {
        let menu = NSMenu(title: "Insert Markdown")
        menu.autoenablesItems = false
        let available = window != nil && window?.firstResponder === self && isEditable &&
            !hasMarkedText() && selectedRanges.count == 1
        for command in MarkdownInsertionCommand.allCases {
            let plan = available ? MarkdownInsertionPlan.make(command: command, source: string, selection: selectedRange()) : nil
            menu.addItem(MacMarkdownInsertionMenuItem(title: command.title, sourceView: self, plan: plan))
        }
        return menu
    }

    func makeTaskMarkerItem() -> NSMenuItem {
        let available = window != nil && window?.firstResponder === self && isEditable &&
            !hasMarkedText() && selectedRanges.count == 1
        let plan = available ? TaskMarkerEdit.make(source: string, selection: selectedRange()) : nil
        return MacMarkdownInsertionMenuItem(title: TaskMarkerEdit.title, sourceView: self, plan: plan)
    }

    func makeSourceLineSelectionItem() -> NSMenuItem {
        let available = window != nil && window?.firstResponder === self && isEditable &&
            !hasMarkedText() && selectedRanges.count == 1
        let plan = available ? SourceLineSelection.make(source: string, selection: selectedRange()) : nil
        return MacSourceNavigationMenuItem(title: SourceLineSelection.title, sourceView: self, plan: plan)
    }

    /// Literal heading labels; each item carries a selection-only plan captured
    /// against the exact source and selection, run through applySourceNavigation.
    func makeOutlineMenu() -> NSMenu {
        let menu = NSMenu(title: "Document outline")
        menu.autoenablesItems = false
        guard window != nil && window?.firstResponder === self && isEditable &&
            !hasMarkedText() && selectedRanges.count == 1 else {
            let item = NSMenuItem(title: "Outline unavailable while editor is inactive.", action: nil, keyEquivalent: "")
            item.isEnabled = false; menu.addItem(item); return menu
        }
        let outline = SourceOutline.make(source: string)
        if let message = outline.message {
            let item = NSMenuItem(title: message, action: nil, keyEquivalent: "")
            item.isEnabled = false; menu.addItem(item)
        } else {
            for heading in outline.headings {
                guard let plan = outline.plan(for: heading, selection: selectedRange()) else { continue }
                menu.addItem(MacSourceNavigationMenuItem(title: heading.menuTitle, sourceView: self, plan: plan))
            }
        }
        return menu
    }

    /// Selection-only: moves the native selection and reports it through the
    /// same coordinator as typing. No source edit, undo step or generation change.
    @discardableResult func applySourceNavigation(_ plan: SourceNavigationPlan) -> Bool {
        guard let window, window.firstResponder === self, isEditable, !hasMarkedText(),
              selectedRanges.count == 1, plan.matches(source: string, selection: selectedRange()) else { return false }
        setSelectedRange(plan.destination)
        scrollRangeToVisible(plan.destination)
        onTextStateChanged?()
        return selectedRange() == plan.destination
    }

    @discardableResult func applyMarkdownInsertion(_ plan: MarkdownInsertionPlan) -> Bool {
        guard let window, window.firstResponder === self, isEditable, !hasMarkedText(),
              selectedRanges.count == 1, plan.matches(source: string, selection: selectedRange()) else { return false }
        let expected = (plan.source as NSString).replacingCharacters(in: plan.range, with: plan.replacement)
        breakUndoCoalescing()
        let undo = undoManager
        undo?.beginUndoGrouping()
        defer { undo?.endUndoGrouping(); breakUndoCoalescing() }
        // Undo runs a group's actions in reverse order: this first action runs
        // last on undo (after the text is restored) and the closing one runs
        // last on redo, so each direction ends on its exact selection.
        let selectionToken = plan.restoresSelectionOnUndo ? undo.map { TaskSelectionUndoToken(view: self, undo: $0) } : nil
        if let undo, let selectionToken { registerSelectionUndo(undo, token: selectionToken, select: plan.originalSelection, reverse: nil) }
        insertText(plan.replacement, replacementRange: plan.range)
        guard SourceSelection.sameText(string, expected), SourceSelection.isValid(plan.selectionAfter, in: string) else {
            if let undo, let selectionToken { undo.removeAllActions(withTarget: selectionToken) }
            return false
        }
        setSelectedRange(plan.selectionAfter)
        if let undo, let selectionToken { registerSelectionUndo(undo, token: selectionToken, select: nil, reverse: plan.selectionAfter) }
        undo?.setActionName(plan.actionName)
        // Report through the same native coordinator as ordinary typing. AppKit
        // normally emits both edit and final selection notifications as well.
        onTextStateChanged?()
        return true
    }

    /// Registers a selection-only undo step that, when performed, selects
    /// `select` (if still valid) and registers its mirror for the other direction.
    /// The token is the only target, so a refused edit can drop just these steps.
    private func registerSelectionUndo(_ undo: UndoManager, token: TaskSelectionUndoToken, select: NSRange?, reverse: NSRange?) {
        // The undo manager references its target weakly; the handler retains
        // the main-actor (hence Sendable) token so later steps still run.
        undo.registerUndo(withTarget: token) { [token] _ in
            MainActor.assumeIsolated {
                guard let view = token.view, let undo = token.undo else { return }
                if let select, SourceSelection.isValid(select, in: view.string) {
                    view.setSelectedRange(select)
                    view.onTextStateChanged?()
                }
                view.registerSelectionUndo(undo, token: token, select: reverse, reverse: select)
            }
        }
    }
}

/// NSMenuItem's target is weak. The retained item targets itself and holds only
/// a weak view reference, so an old menu cannot retain or redirect an editor.
@MainActor private final class MacMarkdownInsertionMenuItem: NSMenuItem, NSMenuItemValidation {
    private weak var sourceView: MacSourceTextView?
    private let plan: MarkdownInsertionPlan?

    init(title: String, sourceView: MacSourceTextView, plan: MarkdownInsertionPlan?) {
        self.sourceView = sourceView
        self.plan = plan
        super.init(title: title, action: #selector(insertMarkdown(_:)), keyEquivalent: "")
        target = self
        isEnabled = plan != nil
    }

    required init(coder: NSCoder) {
        plan = nil
        super.init(coder: coder)
        target = self
        action = #selector(insertMarkdown(_:))
        isEnabled = false
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        guard let plan, let sourceView, let window = sourceView.window else { return false }
        return window.firstResponder === sourceView && sourceView.isEditable && !sourceView.hasMarkedText() &&
            sourceView.selectedRanges.count == 1 && plan.matches(source: sourceView.string, selection: sourceView.selectedRange())
    }

    @objc private func insertMarkdown(_ sender: Any?) {
        guard let plan else { return }
        sourceView?.applyMarkdownInsertion(plan)
    }
}

/// The item retains its target (itself), but never the source view. Captured
/// plans are checked again by the same selection-only native execution path.
@MainActor private final class MacSourceNavigationMenuItem: NSMenuItem, NSMenuItemValidation {
    private weak var sourceView: MacSourceTextView?
    private let plan: SourceNavigationPlan?

    init(title: String, sourceView: MacSourceTextView, plan: SourceNavigationPlan?) {
        self.sourceView = sourceView; self.plan = plan
        super.init(title: title, action: #selector(navigate(_:)), keyEquivalent: "")
        target = self
        isEnabled = plan != nil
    }
    required init(coder: NSCoder) {
        plan = nil
        super.init(coder: coder)
        isEnabled = false
    }
    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        guard let plan, let sourceView, let window = sourceView.window else { return false }
        return window.firstResponder === sourceView && sourceView.isEditable && !sourceView.hasMarkedText() &&
            sourceView.selectedRanges.count == 1 && plan.matches(source: sourceView.string, selection: sourceView.selectedRange())
    }

    @objc private func navigate(_ sender: Any?) {
        guard let plan else { return }
        sourceView?.applySourceNavigation(plan)
    }
}

struct MacSourceEditor: NSViewRepresentable {
    let value: String
    let selection: NSRange
    let isEditable: Bool
    var accessibilityLabel: String = "Document source"
    /// Display mode (MRK-R8). Source shows plain monospaced source; live hides
    /// syntax outside the active unit; reading previews everything and is
    /// read-only. Every mode changes attributes only, never the source text.
    var mode: PreviewMode = .source
    var kind: DocumentKind = .markright
    /// Where images and includes are read from (MRK-70). Nil shows none
    /// and reserves no space.
    var mediaScope: LivePreviewMediaScope? = nil
    let onChange: @MainActor (String, Bool, NSRange) -> Void

    /// Reading mode is a read-only view of the same source.
    var allowsEditing: Bool { isEditable && mode != .reading }

    func makeCoordinator() -> Coordinator { Coordinator(onChange: onChange) }

    /// Document kind from the filename: `.md` is CommonMark/GFM, anything else Markright.
    static func kind(forFileName name: String) -> DocumentKind {
        (name as NSString).pathExtension.lowercased() == "md" ? .markdown : .markright
    }

    /// Source mode keeps the monospaced source face; live and reading use the
    /// proportional preview face with monospaced code.
    static func styler(for mode: PreviewMode, showsMedia: Bool = false) -> LivePreviewStyler {
        var theme = LivePreviewTheme(size: NSFont.systemFontSize)
        if mode == .source { theme.font = theme.codeFont }
        if showsMedia { theme.mediaBlockHeight = mediaItemHeight }
        return LivePreviewStyler(theme: theme)
    }

    /// Height reserved for each image or include excerpt (MRK-70).
    static let mediaItemHeight: CGFloat = 160

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = false
        scroll.borderType = .noBorder
        let text = MacSourceTextView(frame: .zero)
        text.isRichText = false
        text.importsGraphics = false
        text.allowsUndo = true
        text.smartInsertDeleteEnabled = false
        text.isAutomaticQuoteSubstitutionEnabled = false
        text.isAutomaticDashSubstitutionEnabled = false
        text.isAutomaticTextReplacementEnabled = false
        text.isAutomaticSpellingCorrectionEnabled = false
        text.isContinuousSpellCheckingEnabled = false
        text.isGrammarCheckingEnabled = false
        text.isAutomaticLinkDetectionEnabled = false
        text.isAutomaticDataDetectionEnabled = false
        text.isAutomaticTextCompletionEnabled = false
        text.isSelectable = true
        text.isVerticallyResizable = true
        text.isHorizontallyResizable = false
        text.autoresizingMask = [.width]
        text.textContainer?.widthTracksTextView = true
        text.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
        text.textContainerInset = NSSize(width: 16, height: 16)
        text.font = .monospacedSystemFont(ofSize: NSFont.systemFontSize, weight: .regular)
        text.setAccessibilityLabel(accessibilityLabel)
        Self.apply(text, value: value, selection: selection, isEditable: allowsEditing)
        Self.restoreSelection(selection, in: text)
        text.delegate = context.coordinator
        text.onTextStateChanged = { [weak text, weak coordinator = context.coordinator] in
            if let text { coordinator?.report(text) }
        }
        scroll.documentView = text
        context.coordinator.attachPreview(to: text, mode: mode, kind: kind, mediaScope: mediaScope)
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        context.coordinator.onChange = onChange
        guard let text = scroll.documentView as? NSTextView else { return }
        text.setAccessibilityLabel(accessibilityLabel)
        context.coordinator.isApplying = true
        let replaced = Self.apply(text, value: value, selection: selection, isEditable: allowsEditing)
        context.coordinator.updatePreview(mode: mode, kind: kind, mediaScope: mediaScope, textReplaced: replaced)
        context.coordinator.isApplying = false
    }

    static func dismantleNSView(_ scroll: NSScrollView, coordinator: Coordinator) {
        guard let text = scroll.documentView as? NSTextView else { return }
        coordinator.finishComposition(text)
        coordinator.detachMedia()
        coordinator.preview = nil
        (text as? MacSourceTextView)?.onTextStateChanged = nil
        text.delegate = nil
    }

    static func restoreSelection(_ selection: NSRange, in text: NSTextView) {
        let range = SourceSelection.isValid(selection, in: text.string) ? selection : SourceSelection.beginning
        text.setSelectedRange(range)
    }

    /// Returns true when the view's source was replaced.
    @discardableResult
    static func apply(_ text: NSTextView, value: String, selection: NSRange, isEditable: Bool) -> Bool {
        // Even a canonically equivalent String can contain different source
        // bytes. Never replace marked text or reset a live equal-byte caret.
        guard !text.hasMarkedText() else { return false }
        if text.isEditable != isEditable { text.isEditable = isEditable }
        guard !SourceSelection.sameText(text.string, value) else { return false }
        text.string = value
        restoreSelection(selection, in: text)
        return true
    }

    @MainActor final class Coordinator: NSObject, NSTextViewDelegate {
        var onChange: @MainActor (String, Bool, NSRange) -> Void
        var isApplying = false
        /// Restyles the view after each text or selection change (MRK-R8).
        var preview: LivePreviewTextController?

        init(onChange: @escaping @MainActor (String, Bool, NSRange) -> Void) { self.onChange = onChange }

        /// Places images and include excerpts below their blocks (MRK-70).
        var media: LivePreviewMediaOverlay?
        private var mediaScope: LivePreviewMediaScope?
        private var frameObserver: NSObjectProtocol?

        func attachPreview(to text: NSTextView, mode: PreviewMode, kind: DocumentKind, mediaScope: LivePreviewMediaScope?) {
            self.mediaScope = mediaScope
            preview = LivePreviewTextController(
                textView: text, kind: kind, mode: mode,
                styler: MacSourceEditor.styler(for: mode, showsMedia: mediaScope != nil))
            setMedia(mediaScope, text: text)
        }

        /// A programmatic `string` replacement posts no change notification,
        /// so restyle here; a mode, kind or media change restyles once.
        func updatePreview(mode: PreviewMode, kind: DocumentKind, mediaScope: LivePreviewMediaScope?, textReplaced: Bool) {
            guard let preview else { return }
            let mediaChanged = (mediaScope != nil) != (self.mediaScope != nil)
            if mediaScope != self.mediaScope {
                self.mediaScope = mediaScope
                setMedia(mediaScope, text: preview.textView)
            }
            if preview.mode != mode || preview.kind != kind || mediaChanged {
                preview.kind = kind
                preview.styler = MacSourceEditor.styler(for: mode, showsMedia: mediaScope != nil)
                preview.mode = mode
            } else if textReplaced {
                preview.restyle()
            }
        }

        private func setMedia(_ scope: LivePreviewMediaScope?, text: NSTextView) {
            guard let scope else {
                detachMedia()
                return
            }
            if let media {
                media.scope = scope
                return
            }
            let overlay = LivePreviewMediaOverlay(textView: text, scope: scope, itemHeight: MacSourceEditor.mediaItemHeight)
            media = overlay
            preview?.onApply = { [weak overlay] in overlay?.update($0) }
            text.postsFrameChangedNotifications = true
            frameObserver = NotificationCenter.default.addObserver(
                forName: NSView.frameDidChangeNotification, object: text, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.media?.update(self?.preview?.preview) }
            }
            overlay.update(preview?.preview)
        }

        func detachMedia() {
            if let frameObserver { NotificationCenter.default.removeObserver(frameObserver) }
            frameObserver = nil
            preview?.onApply = nil
            media?.update(nil)
            media = nil
        }

        func textDidChange(_ notification: Notification) {
            if let text = notification.object as? NSTextView { report(text) }
        }

        func textViewDidChangeSelection(_ notification: Notification) {
            if let text = notification.object as? NSTextView { report(text) }
        }

        func report(_ text: NSTextView) {
            guard !isApplying else { return }
            onChange(text.string, text.hasMarkedText(), text.selectedRange())
        }

        func finishComposition(_ text: NSTextView) {
            if text.hasMarkedText() { text.unmarkText() }
            report(text)
        }
    }
}

/// Weak holder for selection-only undo steps; it never retains the editor.
@MainActor private final class TaskSelectionUndoToken {
    weak var view: MacSourceTextView?
    weak var undo: UndoManager?
    init(view: MacSourceTextView, undo: UndoManager) { self.view = view; self.undo = undo }
}
