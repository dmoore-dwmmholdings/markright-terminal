import MarkrightCore
import MarkrightLivePreview
import UIKit
import XCTest
@testable import MarkrightEditorSpike

/// MRK-68: the MRK-20 live-preview controller in the whole-document
/// UITextView editor, driven by its UITextViewDelegate coordinator.
/// All sources are synthetic; no repository file is read.
@MainActor final class NativeLivePreviewEditorTests: XCTestCase {
    /// The text a reader sees: every character not marked as hidden syntax.
    private func visible(_ view: UITextView) -> String {
        let storage = view.textStorage
        var out = ""
        storage.enumerateAttribute(.markrightHiddenSyntax, in: NSRange(location: 0, length: storage.length)) { value, range, _ in
            if value == nil { out += (storage.string as NSString).substring(with: range) }
        }
        return out
    }

    private func editor(_ source: String, mode: PreviewMode = .live, kind: DocumentKind = .markdown,
                        mediaScope: LivePreviewMediaScope? = nil,
                        onChange: @escaping (String, Bool, NSRange) -> Void = { _, _, _ in })
        -> (SourceTextView, NativeSourceEditor.Coordinator) {
        let view = SourceTextView(frame: CGRect(x: 0, y: 0, width: 400, height: 400))
        view.focusesOnAttachment = false
        view.allowsMarkdownInsertion = true
        view.allowsSourceNavigation = true
        view.text = source
        view.selectedRange = NSRange(location: (source as NSString).length, length: 0)
        let coordinator = NativeSourceEditor.Coordinator(onChange: onChange)
        view.delegate = coordinator
        coordinator.attachPreview(to: view, mode: mode, kind: kind, mediaScope: mediaScope)
        return (view, coordinator)
    }

    /// MRK-77: the UITextView preview shows images and include excerpts
    /// from the Rust core, include problems beside the include, and reloads
    /// when an included file is saved. The collection is synthetic.
    func testMediaComesFromTheCoreAndRefreshesAfterAnIncludedSave() throws {
        let root = try NativeTestDirectory.parent().appendingPathComponent("mrk77-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createDirectory(at: root.appendingPathComponent("parts"), withIntermediateDirectories: true)
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let png = UIGraphicsImageRenderer(size: CGSize(width: 4, height: 3), format: format).pngData { context in
            UIColor.systemTeal.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 4, height: 3))
        }
        try png.write(to: root.appendingPathComponent("p.png"))
        try Data("Part one.\n".utf8).write(to: root.appendingPathComponent("parts/one.mrk"))
        try Data("Outer.\n\n::include{src=\"gone.mrk\"}\n".utf8).write(to: root.appendingPathComponent("parts/outer.mrk"))
        let source = "markright 0.1\n\n![a](p.png)\n\n::include{src=\"parts/one.mrk\"}\n\n"
            + "::include{src=\"parts/outer.mrk\"}\n\n::include{src=\"parts/none.mrk\"}\n\nend"
        try Data(source.utf8).write(to: root.appendingPathComponent("doc.mrk"))
        let library = LivePreviewMediaLibrary(collection: root)
        let (view, coordinator) = editor(source, kind: .markright, mediaScope: library.scope(for: "doc.mrk"))
        coordinator.textViewDidChangeSelection(view)
        guard let media = coordinator.media else { return XCTFail("No media overlay") }
        XCTAssertEqual(media.items.map(\.target), ["p.png", "parts/one.mrk", "parts/outer.mrk", "parts/none.mrk"])
        guard media.items.count == 4 else { return }
        XCTAssertEqual(media.items[0].content, .image(CGSize(width: 4, height: 3)))
        XCTAssertEqual(media.items[1].content, .include("Part one.", problem: nil))
        guard case .include(_, let problem?) = media.items[2].content else { return XCTFail("\(media.items[2])") }
        XCTAssertEqual(problem.severity, .error)
        guard case .refused(let missing) = media.items[3].content else { return XCTFail("\(media.items[3])") }
        XCTAssertEqual(missing.reason, .missing)
        XCTAssertEqual(view.text, source)

        try Data("Part one, edited.\n".utf8).write(to: root.appendingPathComponent("parts/one.mrk"))
        library.changed("parts/one.mrk")
        let deadline = Date().addingTimeInterval(2)
        while media.items[1].content != .include("Part one, edited.", problem: nil), Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        }
        XCTAssertEqual(media.items[1].content, .include("Part one, edited.", problem: nil))
        XCTAssertEqual(view.text, source)
        coordinator.detachMedia()
        XCTAssertNil(coordinator.media)
    }

    func testKindComesFromTheFileNameAndSourceModeIsMonospaced() {
        XCTAssertEqual(NativeSourceEditor.kind(forFileName: "Notes.md"), .markdown)
        XCTAssertEqual(NativeSourceEditor.kind(forFileName: "Notes.MD"), .markdown)
        XCTAssertEqual(NativeSourceEditor.kind(forFileName: "Notes.mrk"), .markright)
        XCTAssertEqual(NativeSourceEditor.kind(forFileName: "Markright spike"), .markright)
        XCTAssertTrue(NativeSourceEditor.styler(for: .source).theme.font.fontDescriptor.symbolicTraits.contains(.traitMonoSpace))
        XCTAssertFalse(NativeSourceEditor.styler(for: .live).theme.font.fontDescriptor.symbolicTraits.contains(.traitMonoSpace))
        XCTAssertTrue(NativeSourceEditor.allowsEditing(.source))
        XCTAssertTrue(NativeSourceEditor.allowsEditing(.live))
        XCTAssertTrue(NativeSourceEditor.allowsEditing(nil))
        XCTAssertFalse(NativeSourceEditor.allowsEditing(.reading))
        XCTAssertEqual(NativeSourceEditor(value: "", id: -1, wholeDocument: true, mode: .reading) { _, _, _ in }.accessibilityLabel,
                       "Document reading view")
        XCTAssertEqual(NativeSourceEditor(value: "", id: -1, wholeDocument: true, mode: .live) { _, _, _ in }.accessibilityLabel,
                       "Document Markdown source")
    }

    /// AC1: keystroke-by-keystroke emphasis, link and image through the
    /// delegate, with the caret never moved and the active line revealed.
    func testDelegateTypingKeepsTheCaretAndRevealsOnlyTheActiveLine() {
        var reported: [String] = []
        let (view, coordinator) = editor("") { value, _, _ in reported.append(value) }
        for ch in "*a* [l](u) ![i](p)" {
            view.insertText(String(ch))
            coordinator.textViewDidChange(view)
            XCTAssertEqual(view.selectedRange, NSRange(location: (view.text as NSString).length, length: 0))
            XCTAssertEqual(visible(view), view.text, "The line being typed stays source")
            XCTAssertEqual(reported.last, view.text, "The delegate reports the exact source")
        }
        view.insertText("\nb")
        coordinator.textViewDidChange(view)
        XCTAssertEqual(view.text, "*a* [l](u) ![i](p)\nb")
        XCTAssertEqual(visible(view), "a l i\nb")
        view.selectedRange = NSRange(location: 1, length: 0)
        coordinator.textViewDidChangeSelection(view)
        XCTAssertEqual(visible(view), "*a* [l](u) ![i](p)\nb")
        XCTAssertEqual(view.selectedRange, NSRange(location: 1, length: 0))
        XCTAssertNil(coordinator.preview?.lastError)
    }

    /// Mode switches change attributes only: no source revision, no new
    /// text and no caret move, through the same EditorModel the app uses.
    func testModeSwitchesMakeNoSourceRevision() throws {
        let model = EditorModel(source: "*a*\n*b*\n")
        model.showSource()
        let generation = model.editingGeneration
        let source = model.documentSource
        let (view, coordinator) = editor(source) { value, composing, selection in
            model.updateDocumentSource(value, composing: composing, generation: generation, selection: selection)
        }
        let revision = model.sourceRevision
        let caret = view.selectedRange
        coordinator.updatePreview(mode: .reading, kind: .markdown, mediaScope: nil, textReplaced: false)
        XCTAssertEqual(visible(view), "a\nb\n")
        coordinator.updatePreview(mode: .source, kind: .markdown, mediaScope: nil, textReplaced: false)
        XCTAssertEqual(visible(view), source)
        let font = try XCTUnwrap(view.textStorage.attribute(.font, at: 0, effectiveRange: nil) as? UIFont)
        XCTAssertTrue(font.fontDescriptor.symbolicTraits.contains(.traitMonoSpace))
        coordinator.updatePreview(mode: .live, kind: .markdown, mediaScope: nil, textReplaced: false)
        XCTAssertEqual(visible(view), "a\nb\n", "The caret is on the empty last line")
        coordinator.textViewDidChangeSelection(view)
        XCTAssertEqual(Array(view.text.utf8), Array(source.utf8))
        XCTAssertEqual(Array(model.documentSource.utf8), Array(source.utf8))
        XCTAssertEqual(model.sourceRevision, revision)
        XCTAssertEqual(view.selectedRange, caret)
    }

    /// A SwiftUI-driven replacement bypasses the delegate, so the editor
    /// restyles it explicitly; an equal source is not replaced.
    func testProgrammaticReplacementRestyles() {
        let (view, coordinator) = editor("")
        XCTAssertTrue(NativeSourceEditor.apply("*x*\n*y*", selection: NSRange(location: 0, length: 0), to: view))
        coordinator.updatePreview(mode: .live, kind: .markdown, mediaScope: nil, textReplaced: true)
        XCTAssertEqual(visible(view), "*x*\ny")
        XCTAssertFalse(NativeSourceEditor.apply("*x*\n*y*", selection: NSRange(location: 0, length: 0), to: view))
        XCTAssertTrue(view.delegate === coordinator)
    }

    /// Marked text pauses restyling; committing the composition resumes it
    /// and reports the committed, non-composing source.
    func testMarkedTextPausesRestylingThroughTheDelegate() throws {
        var composingStates: [Bool] = []
        let (view, coordinator) = editor("*a*\n") { _, composing, _ in composingStates.append(composing) }
        let preview = try XCTUnwrap(coordinator.preview)
        let count = preview.restyleCount
        view.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0))
        coordinator.textViewDidChange(view)
        XCTAssertEqual(preview.restyleCount, count)
        XCTAssertEqual(composingStates.last, true)
        coordinator.finishComposition(view)
        XCTAssertGreaterThan(preview.restyleCount, count)
        XCTAssertEqual(composingStates.last, false)
        XCTAssertEqual(visible(view), "a\nか")
    }

    /// The native insertion path's undo and redo restore exact bytes, and
    /// the preview follows each step.
    func testAttachedInsertionUndoRedoKeepsThePreviewInStep() throws {
        let foregroundScenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .filter { $0.activationState == .foregroundActive }
        let scene = try XCTUnwrap(foregroundScenes.count == 1 ? foregroundScenes.first : nil,
                                  "Exactly one foreground synthetic test scene is required before creating a fixture window")
        let oldKey = scene.windows.first { $0.isKeyWindow }
        let window = UIWindow(windowScene: scene)
        let controller = UIViewController()
        window.rootViewController = controller
        let source = "*a*\nword\n"
        let (view, coordinator) = editor(source)
        controller.view.addSubview(view)
        defer {
            let ownedKey = window.isKeyWindow
            view.resignFirstResponder()
            window.isHidden = true
            window.rootViewController = nil
            if ownedKey { oldKey?.makeKey() }
        }
        window.makeKeyAndVisible()
        controller.view.layoutIfNeeded()
        XCTAssertTrue(view.becomeFirstResponder())
        let undo = try XCTUnwrap(view.undoManager)
        undo.removeAllActions()
        view.selectedRange = NSRange(location: 4, length: 4)
        coordinator.textViewDidChangeSelection(view)
        let plan = try XCTUnwrap(MarkdownInsertionPlan.make(command: .bold, source: view.text, selection: view.selectedRange))
        XCTAssertTrue(view.applyMarkdownInsertion(plan))
        let bolded = view.text ?? ""
        XCTAssertNotEqual(bolded, source)
        XCTAssertEqual(visible(view).hasPrefix("a\n"), true, "The inactive first line stays previewed")
        for _ in 0..<2 {
            undo.undo()
            coordinator.textViewDidChange(view)
            XCTAssertEqual(Array(view.text.utf8), Array(source.utf8))
            XCTAssertEqual(view.textStorage.length, (source as NSString).length)
            undo.redo()
            coordinator.textViewDidChange(view)
            XCTAssertEqual(Array(view.text.utf8), Array(bolded.utf8))
        }
        XCTAssertNil(coordinator.preview?.lastError)
    }

    /// Reading mode is read-only: source commands are refused.
    func testReadingModeRefusesSourceCommands() throws {
        let (view, coordinator) = editor("word", mode: .reading)
        view.isEditable = NativeSourceEditor.allowsEditing(.reading)
        view.selectedRange = NSRange(location: 0, length: 4)
        let plan = try XCTUnwrap(MarkdownInsertionPlan.make(command: .bold, source: view.text, selection: view.selectedRange))
        XCTAssertFalse(view.applyMarkdownInsertion(plan))
        XCTAssertEqual(view.text, "word")
        XCTAssertEqual(coordinator.preview?.mode, .reading)
    }
}
