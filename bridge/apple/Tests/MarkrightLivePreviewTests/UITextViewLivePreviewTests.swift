#if canImport(UIKit) && !canImport(AppKit)
import MarkrightCore
@testable import MarkrightLivePreview
import UIKit
import XCTest

/// iOS: the controller on a real UITextView. The host calls
/// `textDidChange()` and `selectionDidChange()` from its delegate.
@MainActor
final class UITextViewLivePreviewTests: XCTestCase {
    private func visible(_ view: UITextView) -> String {
        let storage = view.textStorage
        var out = ""
        storage.enumerateAttribute(.markrightHiddenSyntax, in: NSRange(location: 0, length: storage.length)) {
            value, range, _ in
            if value == nil { out += (storage.string as NSString).substring(with: range) }
        }
        return out
    }

    func testTypingAndCaretMovesOnUITextView() {
        let view = UITextView(frame: CGRect(x: 0, y: 0, width: 400, height: 400))
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        for ch in "*a* [l](u) ![i](p)" {
            view.insertText(String(ch))
            controller.textDidChange()
            XCTAssertEqual(view.selectedRange, NSRange(location: view.text.utf16.count, length: 0))
            XCTAssertEqual(visible(view), view.text)
        }
        view.insertText("\nb")
        controller.textDidChange()
        XCTAssertEqual(view.text, "*a* [l](u) ![i](p)\nb")
        XCTAssertEqual(visible(view), "a l i\nb")
        view.selectedRange = NSRange(location: 1, length: 0)
        controller.selectionDidChange()
        XCTAssertEqual(visible(view), "*a* [l](u) ![i](p)\nb")
        XCTAssertEqual(view.selectedRange, NSRange(location: 1, length: 0))
        XCTAssertNil(controller.lastError)
    }

    func testMarkedTextPausesRestylingOnUITextView() {
        let view = UITextView(frame: CGRect(x: 0, y: 0, width: 400, height: 400))
        view.text = "*a*\n"
        view.selectedRange = NSRange(location: 4, length: 0)
        let controller = LivePreviewTextController(textView: view, kind: .markdown)
        let count = controller.restyleCount
        view.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0))
        controller.textDidChange()
        XCTAssertEqual(controller.restyleCount, count)
        view.unmarkText()
        controller.textDidChange()
        XCTAssertGreaterThan(controller.restyleCount, count)
        XCTAssertEqual(visible(view), "a\nか")
    }

    func testModesOnUITextView() {
        let view = UITextView(frame: CGRect(x: 0, y: 0, width: 400, height: 400))
        view.text = "*a*\n*b*"
        view.selectedRange = NSRange(location: 0, length: 0)
        let controller = LivePreviewTextController(textView: view, kind: .markdown, mode: .reading)
        XCTAssertEqual(visible(view), "a\nb")
        controller.mode = .source
        XCTAssertEqual(visible(view), "*a*\n*b*")
        XCTAssertEqual(view.text, "*a*\n*b*")
    }
}
#endif
