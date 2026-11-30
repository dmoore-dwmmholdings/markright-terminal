#if canImport(AppKit)
import AppKit
import MarkrightCore
@testable import MarkrightLivePreview
import XCTest

/// Drives a real, offscreen NSTextView through the AppKit editing paths
/// (insertText, marked text, undo, paste, moves) and checks MRK-R8:
/// the source text and selection are never changed by the preview, the
/// active unit is literal, and other lines preview.
@MainActor
final class LivePreviewTextControllerTests: XCTestCase {
    @MainActor
    private final class UndoDelegate: NSObject, NSTextViewDelegate {
        let undo: UndoManager
        override init() {
            undo = UndoManager()
            super.init()
            undo.groupsByEvent = false
        }
        func undoManager(for view: NSTextView) -> UndoManager? { undo }
    }

    private var delegate: UndoDelegate!
    private var view: NSTextView!

    override func setUp() async throws {
        delegate = UndoDelegate()
        view = NSTextView(frame: NSRect(x: 0, y: 0, width: 600, height: 400))
        view.isEditable = true
        view.isRichText = false
        view.allowsUndo = true
        view.delegate = delegate
    }

    /// One user action = one undo group (the test undo manager does not
    /// group by run-loop event).
    private func edit(_ action: () -> Void) {
        delegate.undo.beginUndoGrouping()
        action()
        delegate.undo.endUndoGrouping()
        view.breakUndoCoalescing()
    }

    private func type(_ text: String) {
        for ch in text {
            edit { view.insertText(String(ch), replacementRange: view.selectedRange()) }
        }
    }

    /// The text a reader sees: the source minus hidden syntax.
    private func visible() -> String {
        let storage = view.textStorage!
        var out = ""
        storage.enumerateAttribute(.markrightHiddenSyntax, in: NSRange(location: 0, length: storage.length)) {
            value, range, _ in
            if value == nil { out += (storage.string as NSString).substring(with: range) }
        }
        return out
    }

    private func hiddenCount(in range: NSRange) -> Int {
        var n = 0
        view.textStorage!.enumerateAttribute(.markrightHiddenSyntax, in: range) { value, sub, _ in
            if value != nil { n += sub.length }
        }
        return n
    }

    private func lineRange(containing location: Int) -> NSRange {
        (view.string as NSString).lineRange(for: NSRange(location: location, length: 0))
    }

    /// MRK-R8.AC1 on macOS: emphasis, link and image typed keystroke by
    /// keystroke keep the caret where AppKit put it and stay literal on the
    /// active line; moving off the line previews them.
    func testTypingEmphasisLinkAndImageKeepsCaretAndActiveLineLiteral() {
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        let line = "a *em* [l](u) ![i](p)"
        var expected = ""
        for ch in line {
            type(String(ch))
            expected.append(ch)
            XCTAssertEqual(view.string, expected)
            XCTAssertEqual(view.selectedRange(), NSRange(location: (expected as NSString).length, length: 0))
            XCTAssertEqual(hiddenCount(in: NSRange(location: 0, length: view.string.utf16.count)), 0, expected)
            XCTAssertNil(controller.lastError)
        }
        edit { view.insertNewline(nil) }
        type("b")
        XCTAssertEqual(view.string, line + "\nb")
        XCTAssertEqual(view.selectedRange(), NSRange(location: (view.string as NSString).length, length: 0))
        XCTAssertEqual(visible(), "a em l i\nb")
        // Emphasis is styled italic.
        let font = view.textStorage!.attribute(.font, at: 3, effectiveRange: nil) as? NSFont
        XCTAssertTrue(font?.fontDescriptor.symbolicTraits.contains(.italic) == true)
        // Typing attributes are reset, so new text is never born hidden.
        XCTAssertNil(view.typingAttributes[.markrightHiddenSyntax])
    }

    func testCaretReturnRevealsTheLineAgain() {
        view.string = "*one*\ntwo"
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        view.setSelectedRange(NSRange(location: 8, length: 0))
        XCTAssertEqual(visible(), "one\ntwo")
        view.setSelectedRange(NSRange(location: 2, length: 0))
        XCTAssertEqual(visible(), "*one*\ntwo")
        XCTAssertEqual(controller.preview?.active?.kind, .lines)
        XCTAssertEqual(view.string, "*one*\ntwo")
    }

    func testRestyleNeverChangesTextOrSelection() {
        view.string = "# H\n\n*a* **b** `c` ~~d~~ [e](f) ![g](h)\n\n```\ncode\n```\n\n| x | y |\n| - | - |\n| 1 | 2 |\n"
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        let ns = view.string as NSString
        for location in stride(from: 0, through: ns.length, by: 1) {
            view.setSelectedRange(NSRange(location: location, length: 0))
            let before = view.string
            controller.restyle()
            XCTAssertEqual(view.string, before)
            XCTAssertEqual(view.selectedRange(), NSRange(location: location, length: 0))
            XCTAssertEqual(hiddenCount(in: lineRange(containing: min(location, ns.length - 1))), 0, "at \(location)")
            XCTAssertNil(controller.lastError)
        }
    }

    func testUndoRedoRestoresTextAndAttributesAddNoUndoSteps() {
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        type("*x*")
        edit { view.insertNewline(nil) }
        XCTAssertEqual(visible(), "x\n")
        let undo = delegate.undo
        undo.undo()  // newline
        XCTAssertEqual(view.string, "*x*")
        XCTAssertEqual(visible(), "*x*")
        undo.undo(); undo.undo(); undo.undo()
        XCTAssertEqual(view.string, "")
        // Only the typed characters were undo steps; restyling added none.
        XCTAssertFalse(undo.canUndo)
        undo.redo(); undo.redo(); undo.redo()
        XCTAssertEqual(view.string, "*x*")
        XCTAssertNil(controller.lastError)
    }

    /// IME: while text is marked (composing), restyling pauses so the
    /// composition's attributes and range are left to the input method.
    func testMarkedTextPausesRestyling() {
        view.string = "*a*\n"
        view.setSelectedRange(NSRange(location: 4, length: 0))
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        let count = controller.restyleCount
        delegate.undo.beginUndoGrouping()
        view.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0), replacementRange: view.selectedRange())
        XCTAssertTrue(view.hasMarkedText())
        XCTAssertEqual(controller.restyleCount, count)
        view.insertText("漢", replacementRange: view.markedRange())
        delegate.undo.endUndoGrouping()
        XCTAssertFalse(view.hasMarkedText())
        XCTAssertGreaterThan(controller.restyleCount, count)
        XCTAssertEqual(view.string, "*a*\n漢")
        XCTAssertEqual(visible(), "a\n漢")
    }

    func testMultilineSelectionRevealsEveryTouchedLine() {
        view.string = "*a*\n*b*\n*c*"
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        view.setSelectedRange(NSRange(location: 1, length: 5))
        XCTAssertEqual(visible(), "*a*\n*b*\nc")
        // Half-open: ending at the start of line 3 does not touch it.
        view.setSelectedRange(NSRange(location: 0, length: 8))
        XCTAssertEqual(visible(), "*a*\n*b*\nc")
        XCTAssertEqual(view.selectedRange(), NSRange(location: 0, length: 8))
        XCTAssertNil(controller.lastError)
    }

    func testPasteFromAPrivatePasteboard() {
        view.string = "top\n"
        view.setSelectedRange(NSRange(location: 4, length: 0))
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        let board = NSPasteboard(name: NSPasteboard.Name("mrk20-test-\(UUID().uuidString)"))
        defer { board.releaseGlobally() }
        board.clearContents()
        board.setString("*p1*\n**p2**\nend", forType: .string)
        var pasted = false
        edit { pasted = view.readSelection(from: board, type: .string) }
        XCTAssertTrue(pasted)
        XCTAssertEqual(view.string, "top\n*p1*\n**p2**\nend")
        XCTAssertEqual(view.selectedRange(), NSRange(location: (view.string as NSString).length, length: 0))
        XCTAssertEqual(visible(), "top\np1\np2\nend")
        XCTAssertNil(controller.lastError)
    }

    func testKeyboardNavigationMovesTheActiveLine() {
        view.string = "*a*\n*b*\n*c*"
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        view.setSelectedRange(NSRange(location: 0, length: 0))
        XCTAssertEqual(visible(), "*a*\nb\nc")
        view.moveDown(nil)
        XCTAssertEqual(visible(), "a\n*b*\nc")
        view.moveToEndOfDocument(nil)
        XCTAssertEqual(visible(), "a\nb\n*c*")
        view.moveToBeginningOfDocument(nil)
        view.moveDownAndModifySelection(nil)
        // Half-open: a selection ending at the start of line 2 does not touch it.
        XCTAssertEqual(visible(), "*a*\nb\nc")
        view.moveRightAndModifySelection(nil)
        XCTAssertEqual(visible(), "*a*\n*b*\nc")
        XCTAssertEqual(controller.preview?.active?.kind, .lines)
    }

    func testFencedCodeRevealsTheWholeBlock() {
        view.string = "x\n```\none\ntwo\n```\n*y*"
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        view.setSelectedRange(NSRange(location: 7, length: 0))
        XCTAssertEqual(controller.preview?.active?.kind, .codeBlock)
        XCTAssertEqual(hiddenCount(in: NSRange(location: 2, length: 16)), 0)
        XCTAssertEqual(visible(), "x\n```\none\ntwo\n```\ny")
    }

    func testSourceAndReadingModes() {
        view.string = "*a*\n*b*"
        let controller = LivePreviewTextController(textView: view, kind: .markdown, mode: .source)
        view.setSelectedRange(NSRange(location: 0, length: 0))
        XCTAssertEqual(visible(), "*a*\n*b*")
        controller.mode = .reading
        XCTAssertEqual(visible(), "a\nb")
        controller.mode = .live
        XCTAssertEqual(visible(), "*a*\nb")
        XCTAssertEqual(view.string, "*a*\n*b*")
    }

    /// Accessibility reads the source text, not a rendered copy, so
    /// assistive tech positions stay in step with the caret. (VoiceOver
    /// itself is owner gate MRK-54.)
    func testAccessibilityValueIsTheSource() {
        view.string = "*a*\nb"
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        view.setSelectedRange(NSRange(location: 5, length: 0))
        XCTAssertEqual(view.accessibilityValue(), "*a*\nb")
        XCTAssertEqual(view.accessibilitySelectedTextRange(), NSRange(location: 5, length: 0))
        XCTAssertNil(controller.lastError)
    }

    /// MRK-69: after typing, deleting, pasting, undo, caret moves and a
    /// whole-string replace, the incrementally restyled storage has the
    /// same attributes as a full restyle of the same text.
    func testIncrementalRestyleMatchesAFullRestyle() {
        view.string = "# Title\n\nSome *em* and **strong** `code`.\n\n- [x] item\n\n```\nfenced\n```\n\n| a | b |\n| - | - |\n| 1 | 2 |\n"
        let controller = LivePreviewTextController(textView: view, kind: .markright)
        func check(_ step: String) {
            let copy = NSMutableAttributedString(string: view.string)
            let full = try! MarkrightCore.livePreview(
                source: view.string, kind: .markright, mode: controller.mode, selection: view.selectedRange())
            controller.styler.apply(full, to: copy)
            let storage = view.textStorage!
            var at = 0
            while at < storage.length {
                var a = NSRange(), b = NSRange()
                let mine = storage.attributes(at: at, effectiveRange: &a)
                let want = copy.attributes(at: at, effectiveRange: &b)
                XCTAssertEqual(NSDictionary(dictionary: mine), NSDictionary(dictionary: want), "\(step) at \(at)")
                if NSDictionary(dictionary: mine) != NSDictionary(dictionary: want) { return }
                at = min(NSMaxRange(a), NSMaxRange(b))
            }
        }
        check("initial")
        view.setSelectedRange(NSRange(location: 15, length: 0))
        type(" more *x* text")
        check("typed")
        for _ in 0..<4 { edit { view.deleteBackward(nil) } }
        check("deleted")
        view.setSelectedRange(NSRange(location: 0, length: 0))
        check("moved")
        edit { view.insertText("**b** ", replacementRange: NSRange(location: 9, length: 0)) }
        check("inserted")
        delegate.undo.undo()
        check("undone")
        view.setSelectedRange(NSRange(location: (view.string as NSString).length, length: 0))
        check("moved to end")
        view.string = view.string.replacingOccurrences(of: "Title", with: "Name")
        controller.textDidChange()
        check("replaced")
        let count = controller.restyleCount
        controller.invalidate()
        XCTAssertEqual(controller.restyleCount, count + 1)
        check("invalidated")
    }
}
#endif
