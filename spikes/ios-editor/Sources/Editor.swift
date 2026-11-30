import MarkrightCore
import MarkrightLivePreview
import SwiftUI
import UIKit

@MainActor final class SourceTextView: UITextView {
    var focusesOnAttachment = true
    var allowsMarkdownInsertion = true
    var allowsSourceNavigation = false
    /// Called when the width changes, so media views follow it (MRK-77).
    var onWidthChange: (() -> Void)?
    private var laidOutWidth: CGFloat = 0
    override func layoutSubviews() {
        super.layoutSubviews()
        guard bounds.width != laidOutWidth else { return }
        laidOutWidth = bounds.width
        onWidthChange?()
    }
    override func didMoveToWindow() {
        super.didMoveToWindow()
        guard window != nil && focusesOnAttachment else { return }
        focusesOnAttachment = false
        becomeFirstResponder()
        scrollRangeToVisible(selectedRange)
    }

    func makeMarkdownMenu() -> UIMenu {
        guard allowsMarkdownInsertion else { return UIMenu(title: "Insert Markdown", children: []) }
        let available = window != nil && isFirstResponder && isEditable && markedTextRange == nil && selectedRanges.count == 1
        let actions = MarkdownInsertionCommand.allCases.map { command in
            let plan = available ? MarkdownInsertionPlan.make(command: command, source: text, selection: selectedRange) : nil
            return UIAction(title: command.title, attributes: plan == nil ? [.disabled] : []) { [weak self, plan] _ in
                guard let self, let plan else { return }
                self.applyMarkdownInsertion(plan)
            }
        }
        return UIMenu(title: "Insert Markdown", children: actions)
    }

    func makeTaskMarkerAction() -> UIAction {
        let available = allowsMarkdownInsertion && window != nil && isFirstResponder && isEditable &&
            markedTextRange == nil && selectedRanges.count == 1
        let plan = available ? TaskMarkerEdit.make(source: text, selection: selectedRange) : nil
        return UIAction(title: TaskMarkerEdit.title, attributes: plan == nil ? [.disabled] : []) { [weak self, plan] _ in
            guard let plan else { return }
            self?.applyMarkdownInsertion(plan)
        }
    }

    func makeSourceLineSelectionAction() -> UIAction {
        let available = allowsSourceNavigation && window != nil && isFirstResponder && isEditable &&
            markedTextRange == nil && selectedRanges.count == 1
        let plan = available ? SourceLineSelection.make(source: text, selection: selectedRange) : nil
        return UIAction(title: SourceLineSelection.title, attributes: plan == nil ? [.disabled] : []) { [weak self, plan] _ in
            guard let plan else { return }
            self?.applySourceNavigation(plan)
        }
    }

    func makeOutlineMenu() -> UIMenu {
        guard allowsSourceNavigation, window != nil, isFirstResponder, isEditable,
              markedTextRange == nil, selectedRanges.count == 1 else {
            return UIMenu(title: "Document outline", children: [UIAction(title: "Outline unavailable while editor is inactive.", attributes: [.disabled]) { _ in }])
        }
        let outline = SourceOutline.make(source: text)
        if let message = outline.message {
            return UIMenu(title: "Document outline", children: [UIAction(title: message, attributes: [.disabled]) { _ in }])
        }
        let actions = outline.headings.compactMap { heading -> UIAction? in
            guard let plan = outline.plan(for: heading, selection: selectedRange) else { return nil }
            return UIAction(title: heading.menuTitle) { [weak self, plan] _ in self?.applySourceNavigation(plan) }
        }
        return UIMenu(title: "Document outline", children: actions)
    }

    /// Selection-only: no source edit, undo step or generation change.
    @discardableResult func applySourceNavigation(_ plan: SourceNavigationPlan) -> Bool {
        guard allowsSourceNavigation, window != nil, isFirstResponder, isEditable, markedTextRange == nil,
              selectedRanges.count == 1, plan.matches(source: text, selection: selectedRange) else { return false }
        selectedRange = plan.destination
        scrollRangeToVisible(plan.destination)
        (delegate as? NativeSourceEditor.Coordinator)?.report(self)
        return selectedRange == plan.destination
    }

    @discardableResult func applyMarkdownInsertion(_ plan: MarkdownInsertionPlan) -> Bool {
        guard allowsMarkdownInsertion, window != nil, isFirstResponder, isEditable, markedTextRange == nil, selectedRanges.count == 1,
              plan.matches(source: text, selection: selectedRange) else { return false }
        let expected = (plan.source as NSString).replacingCharacters(in: plan.range, with: plan.replacement)
        let undo = undoManager
        undo?.beginUndoGrouping()
        defer { undo?.endUndoGrouping() }
        // A task-marker caret plan replaces its whole row while capturing the
        // original caret separately. Other commands retain their original range.
        // Native insertion still owns text undo and text-system notifications.
        let expandedSelection = selectedRange != plan.range
        if expandedSelection { selectedRange = plan.range }
        // Undo runs a group's actions in reverse order, so this first step runs
        // after the text is restored and the closing one runs last on redo.
        let selectionToken = plan.restoresSelectionOnUndo ? undo.map { TaskSelectionUndoToken(view: self, undo: $0) } : nil
        if let undo, let selectionToken { registerSelectionUndo(undo, token: selectionToken, select: plan.originalSelection, reverse: nil) }
        insertText(plan.replacement)
        guard SourceSelection.sameText(text, expected), SourceSelection.isValid(plan.selectionAfter, in: text) else {
            if let undo, let selectionToken { undo.removeAllActions(withTarget: selectionToken) }
            // Native input can decline an edit. Restore only our own temporary
            // selection when nothing else changed; never roll back text or a
            // delegate's distinct selection/composition state.
            if expandedSelection, SourceSelection.sameText(text, plan.source), markedTextRange == nil,
               selectedRanges.count == 1, selectedRange == plan.range,
               SourceSelection.isValid(plan.originalSelection, in: text) {
                selectedRange = plan.originalSelection
                (delegate as? NativeSourceEditor.Coordinator)?.report(self)
            }
            return false
        }
        selectedRange = plan.selectionAfter
        if let undo, let selectionToken { registerSelectionUndo(undo, token: selectionToken, select: nil, reverse: plan.selectionAfter) }
        undo?.setActionName(plan.actionName)
        // UIKit programmatic input paths need not deliver every delegate event.
        // Reuse the existing reporter for exact source and the final selection.
        (delegate as? NativeSourceEditor.Coordinator)?.report(self)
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
                if let select, SourceSelection.isValid(select, in: view.text) {
                    view.selectedRange = select
                    (view.delegate as? NativeSourceEditor.Coordinator)?.report(view)
                }
                view.registerSelectionUndo(undo, token: token, select: reverse, reverse: select)
            }
        }
    }
}

struct NativeSourceEditor: UIViewRepresentable {
    let value: String
    let id: Int
    var selection = SourceSelection.beginning
    var wholeDocument = false
    /// Live-preview display mode (MRK-R8) for the whole-document editor; nil
    /// keeps the plain source field. Source shows plain monospaced source,
    /// live hides syntax outside the active unit and reading previews every
    /// line read-only. Every mode changes attributes only, never the text.
    var mode: PreviewMode? = nil
    var kind: DocumentKind = .markright
    /// Images and includes shown below their blocks, resolved by the Rust
    /// core (MRK-77). Nil reserves no space and reads nothing.
    var mediaScope: LivePreviewMediaScope? = nil
    let onChange: (String, Bool, NSRange) -> Void
    func makeCoordinator() -> Coordinator { Coordinator(onChange: onChange) }

    /// Document kind from the filename: `.md` is CommonMark/GFM, anything else Markright.
    static func kind(forFileName name: String) -> DocumentKind {
        (name as NSString).pathExtension.lowercased() == "md" ? .markdown : .markright
    }

    /// Source mode keeps a monospaced source face; live and reading use the
    /// proportional preview face with monospaced code. Sized from Dynamic Type.
    static func styler(for mode: PreviewMode, showsMedia: Bool = false) -> LivePreviewStyler {
        var theme = LivePreviewTheme(size: UIFont.preferredFont(forTextStyle: .body).pointSize)
        if mode == .source { theme.font = theme.codeFont }
        if showsMedia { theme.mediaBlockHeight = mediaItemHeight }
        return LivePreviewStyler(theme: theme)
    }

    /// Height reserved for each image or include excerpt (MRK-77).
    static let mediaItemHeight: CGFloat = 160

    var accessibilityLabel: String {
        guard wholeDocument else { return "Source for block \(id)" }
        return mode == .reading ? "Document reading view" : "Document Markdown source"
    }

    /// Reading mode is a read-only, still selectable view of the same source.
    static func allowsEditing(_ mode: PreviewMode?) -> Bool { mode != .reading }
    func makeUIView(context: Context) -> UITextView {
        let view = SourceTextView()
        view.allowsMarkdownInsertion = wholeDocument
        view.allowsSourceNavigation = wholeDocument
        view.font = UIFont.preferredFont(forTextStyle: .body)
        view.adjustsFontForContentSizeCategory = true
        view.backgroundColor = .secondarySystemBackground
        view.isScrollEnabled = wholeDocument
        // Raw source must not be rewritten by prose-oriented keyboard services.
        view.smartQuotesType = .no
        view.smartDashesType = .no
        view.smartInsertDeleteType = .no
        view.autocorrectionType = .no
        view.autocapitalizationType = .none
        view.spellCheckingType = .no
        view.accessibilityIdentifier = wholeDocument ? "document-source-editor" : "source-editor-\(id)"
        view.accessibilityLabel = accessibilityLabel
        view.text = value
        Self.restoreSelection(selection, in: view)
        view.isEditable = Self.allowsEditing(mode)
        view.delegate = context.coordinator
        if let mode { context.coordinator.attachPreview(to: view, mode: mode, kind: kind, mediaScope: mediaScope) }
        return view
    }
    func updateUIView(_ view: UITextView, context: Context) {
        context.coordinator.onChange = onChange
        (view as? SourceTextView)?.allowsMarkdownInsertion = wholeDocument
        (view as? SourceTextView)?.allowsSourceNavigation = wholeDocument
        if view.accessibilityLabel != accessibilityLabel { view.accessibilityLabel = accessibilityLabel }
        if view.markedTextRange == nil, view.isEditable != Self.allowsEditing(mode) { view.isEditable = Self.allowsEditing(mode) }
        let replaced = Self.apply(value, selection: selection, to: view)
        if let mode {
            context.coordinator.updatePreview(mode: mode, kind: kind, mediaScope: mediaScope, textReplaced: replaced)
        }
    }
    /// Returns true when the view's source was replaced.
    @discardableResult
    static func apply(_ value: String, selection: NSRange, to view: UITextView) -> Bool {
        // Avoid selection resets and marked-text replacement during SwiftUI updates.
        guard view.markedTextRange == nil && !SourceSelection.sameText(view.text, value) else { return false }
        let delegate = view.delegate
        view.delegate = nil
        view.text = value
        Self.restoreSelection(selection, in: view)
        view.delegate = delegate
        return true
    }
    static func restoreSelection(_ range: NSRange, in view: UITextView) {
        view.selectedRange = SourceSelection.isValid(range, in: view.text) ? range : SourceSelection.beginning
    }
    static func dismantleUIView(_ view: UITextView, coordinator: Coordinator) {
        coordinator.finishComposition(view)
        coordinator.detachMedia()
        coordinator.preview = nil
        (view as? SourceTextView)?.focusesOnAttachment = false
        view.delegate = nil
    }
    @MainActor final class Coordinator: NSObject, UITextViewDelegate {
        var onChange: (String, Bool, NSRange) -> Void
        /// Restyles the whole-document view after each text or selection
        /// change (MRK-R8). UIKit has no notifications for this, so the
        /// delegate drives it; the controller pauses while text is marked.
        var preview: LivePreviewTextController?
        init(onChange: @escaping (String, Bool, NSRange) -> Void) { self.onChange = onChange }
        /// Places images and include excerpts below their blocks (MRK-77).
        var media: LivePreviewMediaOverlay?
        private var mediaScope: LivePreviewMediaScope?
        func attachPreview(to view: UITextView, mode: PreviewMode, kind: DocumentKind, mediaScope: LivePreviewMediaScope?) {
            self.mediaScope = mediaScope
            preview = LivePreviewTextController(
                textView: view, kind: kind, mode: mode,
                styler: NativeSourceEditor.styler(for: mode, showsMedia: mediaScope != nil))
            setMedia(mediaScope, view: view)
        }
        /// A programmatic `text` replacement reaches no delegate method, so
        /// restyle here; a mode, kind or media change restyles once.
        func updatePreview(mode: PreviewMode, kind: DocumentKind, mediaScope: LivePreviewMediaScope?, textReplaced: Bool) {
            guard let preview else { return }
            let mediaChanged = (mediaScope != nil) != (self.mediaScope != nil)
            if mediaScope != self.mediaScope {
                self.mediaScope = mediaScope
                setMedia(mediaScope, view: preview.textView)
            }
            if preview.mode != mode || preview.kind != kind || mediaChanged {
                preview.kind = kind
                preview.styler = NativeSourceEditor.styler(for: mode, showsMedia: mediaScope != nil)
                preview.mode = mode
            } else if textReplaced {
                preview.restyle()
            }
        }
        private func setMedia(_ scope: LivePreviewMediaScope?, view: UITextView) {
            guard let scope else { return detachMedia() }
            if let media {
                media.scope = scope
                return
            }
            let overlay = LivePreviewMediaOverlay(textView: view, scope: scope, itemHeight: NativeSourceEditor.mediaItemHeight)
            media = overlay
            preview?.onApply = { [weak overlay] in overlay?.update($0) }
            (view as? SourceTextView)?.onWidthChange = { [weak self] in self?.media?.update(self?.preview?.preview) }
            overlay.update(preview?.preview)
        }
        func detachMedia() {
            (preview?.textView as? SourceTextView)?.onWidthChange = nil
            preview?.onApply = nil
            media?.detach()
            media = nil
        }

        func finishComposition(_ textView: UITextView) {
            // Native teardown commits visible marked text before the view disappears.
            textView.unmarkText()
            preview?.textDidChange()
            onChange(textView.text, false, textView.selectedRange)
        }
        func textViewDidEndEditing(_ textView: UITextView) { finishComposition(textView) }
        /// Restyle, then report. Attribute changes never alter the reported
        /// text, so a restyle makes no source revision.
        func report(_ textView: UITextView) {
            preview?.textDidChange()
            onChange(textView.text, textView.markedTextRange != nil, textView.selectedRange)
        }
        func textViewDidChange(_ textView: UITextView) { report(textView) }
        func textViewDidChangeSelection(_ textView: UITextView) {
            report(textView)
        }
        func textView(_ textView: UITextView, editMenuForTextIn range: NSRange,
                      suggestedActions: [UIMenuElement]) -> UIMenu? {
            // On iOS 26 UIKit falls back to this method with a union range when
            // the newer multi-range delegate method is absent. Refuse both a
            // multi-selection and any range differing from the real selection.
            guard let source = textView as? SourceTextView else { return nil }
            guard source.allowsMarkdownInsertion else { return UIMenu(children: suggestedActions) }
            guard source.selectedRanges.count == 1,
                  range == source.selectedRange else { return nil }
            return UIMenu(children: suggestedActions + [source.makeMarkdownMenu(), source.makeTaskMarkerAction(), source.makeSourceLineSelectionAction(), source.makeOutlineMenu()])
        }
    }
}

@main struct EditorSpikeApp: App {
    private let store = CollectionStore(root: CollectionLibrary.rootURL)
    var body: some Scene {
        WindowGroup {
            Group {
                if ProcessInfo.processInfo.arguments.contains("--editor-fixture") { EditorScreen() }
                else if ProcessInfo.processInfo.arguments.contains("--conflict-demo") { ConflictDemoScreen() }
                else { CollectionLibrary(store: store) }
            }.preferredColorScheme(ProcessInfo.processInfo.arguments.contains("--dark-mode") ? .dark : nil)
        }
    }
}
struct EditorScreen: View {
    @State private var model: EditorModel
    @State private var showsSourcePreview = false
    /// Whole-document editor display mode (MRK-R8). Live is the default.
    @State private var editorMode: PreviewMode = .live
    private let title: String
    /// Images and includes of a document in a collection (MRK-77); nil
    /// shows none.
    private let mediaScope: LivePreviewMediaScope?
    private let onEdit: (() -> Void)?
    init(model: EditorModel? = nil, title: String = "Markright spike", mediaScope: LivePreviewMediaScope? = nil,
         onEdit: (() -> Void)? = nil) {
        _model = State(initialValue: model ?? EditorModel(source: EditorModel.launchSource))
        self.title = title
        self.mediaScope = mediaScope
        self.onEdit = onEdit
    }
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    private var actionLayout: AnyLayout {
        dynamicTypeSize > .large ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
    }
    private func readingText(_ block: SourceBlock) -> Text {
        if block.atomic { return Text(block.source) }
        let preview = EditorModel.previewText(block.source.isEmpty ? " " : block.source)
        if preview.runs.contains(where: { !($0.inlinePresentationIntent?.isEmpty ?? true) }) { return Text(preview) }
        return Text(String(preview.characters))
    }
    @ViewBuilder private var actionButtons: some View {
        if !model.readingMode {
            if !model.sourceMode {
                Button("Source") { model.showSource() }
                    .accessibilityIdentifier("show-document-source")
                    .accessibilityHint("Edit the complete Markdown document")
                    .disabled(model.composing)
            }
            Button("Done editing") { model.finish() }
                .accessibilityIdentifier("finish-editing").disabled(model.composing)
        }
        Button(model.readingMode ? "Exit reading" : "Read") { model.setReadingMode(!model.readingMode) }
            .id(model.readingMode)
            .accessibilityLabel(model.readingMode ? "Exit reading" : "Reading mode")
            .accessibilityIdentifier("toggle-reading-mode")
            .accessibilityValue(model.readingMode ? "On" : "Off")
            .disabled(model.composing)
    }
    var body: some View {
        NavigationStack {
            ScrollView {
                if model.sourceMode || model.retainsReadingRows {
                    VStack(alignment: .leading, spacing: 12) { documentRows }.padding()
                } else {
                    LazyVStack(alignment: .leading, spacing: 12) { documentRows }.padding()
                }
            }
            .navigationTitle(title)
            .safeAreaInset(edge: .bottom) {
                actionLayout { actionButtons }
                .font(.body).buttonStyle(.borderedProminent).controlSize(.large)
                .fixedSize(horizontal: false, vertical: true)
                .tint(Color(red: 0.35, green: 0.25, blue: 0.05))
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
                .background(Color(uiColor: .systemBackground))
            }
        }
        .onChange(of: model.sourceRevision) { onEdit?() }
        .onChange(of: model.composing) { _, composing in if !composing { onEdit?() } }
    }
    @ViewBuilder private var documentRows: some View {
        Text("Interaction prototype. Not a complete Markdown editor.").font(.caption).foregroundStyle(.primary)
        if model.sourceMode {
            Picker("Editor mode", selection: $editorMode) {
                Text("Source").tag(PreviewMode.source)
                Text("Live").tag(PreviewMode.live)
                Text("Reading").tag(PreviewMode.reading)
            }
            .pickerStyle(.segmented)
            .frame(minHeight: 44)
            .accessibilityIdentifier("editor-mode-picker")
            .accessibilityHint("Source shows plain source. Live hides syntax outside the lines you edit. Reading is read-only.")
            .disabled(model.composing)
            Toggle("Preview panel", isOn: $showsSourcePreview)
                .font(.body).frame(minHeight: 44)
                .accessibilityIdentifier("live-preview-toggle")
                .disabled(model.composing)
            let generation = model.editingGeneration
            NativeSourceEditor(value: model.documentSource, id: -1, selection: model.documentSelection, wholeDocument: true,
                               mode: editorMode, kind: NativeSourceEditor.kind(forFileName: title),
                               mediaScope: mediaScope) { value, composing, selection in
                model.updateDocumentSource(value, composing: composing, generation: generation, selection: selection)
            }.id(generation).frame(height: 500)
            if showsSourcePreview {
                SourcePreviewPanel(source: model.documentSource, selection: model.documentSelection, composing: model.composing)
                    .frame(height: 240)
            }
        } else {
            ForEach(model.blocks) { block in
                if model.readingMode {
                    readingText(block)
                        .font(block.atomic ? .system(.body, design: .monospaced) : .body)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityIdentifier("reading-\(block.id)")
                } else if model.active == block.id {
                    let generation = model.editingGeneration
                    NativeSourceEditor(value: block.source, id: block.id, selection: model.selection(for: block.id)) { value, composing, selection in
                        model.updateBlockFromEditor(block.id, value, composing: composing, generation: generation, selection: selection)
                    }.id(generation).frame(minHeight: block.atomic ? 150 : 64)
                } else {
                    Button { model.activate(block.id) } label: {
                        Group {
                            if block.atomic { Text(block.source).font(.system(.body, design: .monospaced)) }
                            else { Text(EditorModel.previewText(block.source)) }
                        }.frame(maxWidth: .infinity, minHeight: 44, alignment: .leading).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("preview-\(block.id)")
                    .accessibilityLabel(block.source.isEmpty ? "Empty line" : block.source)
                    .accessibilityHint("Double tap to edit source")
                }
            }
        }
    }
}

/// Weak holder for selection-only undo steps; it never retains the editor.
@MainActor private final class TaskSelectionUndoToken {
    weak var view: SourceTextView?
    weak var undo: UndoManager?
    init(view: SourceTextView, undo: UndoManager) { self.view = view; self.undo = undo }
}
