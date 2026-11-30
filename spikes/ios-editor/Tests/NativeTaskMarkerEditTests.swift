import XCTest
import UIKit
@testable import MarkrightEditorSpike

/// Compiled UIKit refusals only until a separately coordinated runtime run.
@MainActor final class NativeTaskMarkerEditTests: XCTestCase {
    func testTaskMarkerCaretPlanRefusesDetachedAndBlockScope() throws {
        let source = "\u{FEFF}- [ ] Cafe\u{301} 😀\r\n"
        let selection = NSRange(location: 9, length: 0)
        let plan = try XCTUnwrap(TaskMarkerEdit.make(source: source, selection: selection))
        XCTAssertNotEqual(plan.range, selection)
        for scope in [true, false] {
            let view = SourceTextView()
            view.focusesOnAttachment = false
            view.allowsMarkdownInsertion = scope
            view.text = source
            view.selectedRange = selection
            XCTAssertFalse(view.applyMarkdownInsertion(plan))
            XCTAssertTrue(SourceSelection.sameText(view.text, source))
            XCTAssertEqual(view.selectedRange, selection)
            XCTAssertEqual(view.makeTaskMarkerAction().title, TaskMarkerEdit.title)
            XCTAssertTrue(view.makeTaskMarkerAction().attributes.contains(.disabled))
        }
    }
}

/// Simulates a native refusal. On iOS 26.5 a programmatic `insertText` does not
/// consult `shouldChangeTextIn` (probed on the simulator, plain UITextView too),
/// so the fixture refuses at the first point UIKit does tell the delegate: it
/// reverts the text in `textViewDidChange` and leaves the selection it wants.
/// `shouldChangeTextIn` still refuses, for input paths that do ask.
@MainActor private final class RejectTaskInputDelegate: NSObject, UITextViewDelegate {
    let sourceToRestore: String
    let wholeRowSelection: NSRange
    var selectionOnRefusal: NSRange?
    var consultedChanges = 0
    var selectedRangeOnRefusal: NSRange?
    init(source: String, wholeRowSelection: NSRange) {
        sourceToRestore = source
        self.wholeRowSelection = wholeRowSelection
    }
    func textView(_ textView: UITextView, shouldChangeTextIn range: NSRange, replacementText text: String) -> Bool { false }
    func textViewDidChange(_ textView: UITextView) {
        consultedChanges += 1
        textView.text = sourceToRestore
        textView.selectedRange = selectionOnRefusal ?? wholeRowSelection
        selectedRangeOnRefusal = textView.selectedRange
    }
}

extension NativeTaskMarkerEditTests {
    func testAttachedNativeRefusalRestoresOnlyTheExpandedCaretSelection() throws {
        let foregroundScenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .filter { $0.activationState == .foregroundActive }
        let scene = try XCTUnwrap(foregroundScenes.count == 1 ? foregroundScenes.first : nil,
                                 "Exactly one foreground synthetic test scene is required before creating a fixture window")
        let oldKey = scene.windows.first { $0.isKeyWindow }
        let window = UIWindow(windowScene: scene)
        let controller = UIViewController()
        window.rootViewController = controller
        let view = SourceTextView(frame: CGRect(x: 0, y: 0, width: 320, height: 220))
        view.focusesOnAttachment = false
        controller.view.addSubview(view)
        let source = "\u{FEFF}- [ ] Cafe\u{301} 😀\r\n"
        let caret = NSRange(location: 9, length: 0)
        view.text = source
        view.selectedRange = caret
        let plan = try XCTUnwrap(TaskMarkerEdit.make(source: source, selection: caret))
        let refusal = RejectTaskInputDelegate(source: source, wholeRowSelection: plan.range)
        view.delegate = refusal
        defer {
            let ownedKey = window.isKeyWindow
            view.resignFirstResponder()
            view.delegate = nil
            window.isHidden = true
            window.rootViewController = nil
            if ownedKey { oldKey?.makeKey() }
        }
        window.makeKeyAndVisible()
        controller.view.layoutIfNeeded()
        XCTAssertTrue(view.becomeFirstResponder(), "Refusal positive control requires attached input focus")
        XCTAssertTrue(view.isFirstResponder && view.window === window)
        XCTAssertTrue(view.makeTaskMarkerAction().attributes.isEmpty, "Fresh attached task action must be available")
        XCTAssertFalse(view.applyMarkdownInsertion(plan))
        XCTAssertEqual(refusal.consultedChanges, 1, "The refusing delegate must observe the attempted edit")
        XCTAssertTrue(SourceSelection.sameText(view.text, source))
        XCTAssertEqual(view.selectedRange, caret, "Refused task edit must not leave its temporary whole-row selection")
        XCTAssertTrue(view.isFirstResponder)
        XCTAssertNil(view.markedTextRange)

        // A delegate may decline while deliberately moving the caret. The
        // command must not replace that distinct state with its old caret.
        let distinct = NSRange(location: 1, length: 0)
        refusal.selectionOnRefusal = distinct
        XCTAssertFalse(view.applyMarkdownInsertion(plan))
        XCTAssertEqual(refusal.consultedChanges, 2)
        XCTAssertEqual(refusal.selectedRangeOnRefusal, distinct, "Delegate caret positive control failed")
        XCTAssertEqual(view.selectedRange, distinct)
        XCTAssertTrue(SourceSelection.sameText(view.text, source))
        XCTAssertTrue(view.isFirstResponder)
        XCTAssertNil(view.markedTextRange)
        // The simulated refusal leaves UIKit's own text step (the edit was applied,
        // then reverted), so canUndo cannot be false here. A success names its undo
        // action with the plan's name; a refusal must not.
        XCTAssertNotEqual(view.undoManager?.undoActionName, plan.actionName, "A refused task edit must not leave a named undo step")
    }

    func testAttachedTaskUndoRedoRestoresExactBytesAndCaret() throws {
        let foregroundScenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .filter { $0.activationState == .foregroundActive }
        let scene = try XCTUnwrap(foregroundScenes.count == 1 ? foregroundScenes.first : nil,
                                 "Exactly one foreground synthetic test scene is required before creating a fixture window")
        let oldKey = scene.windows.first { $0.isKeyWindow }
        let window = UIWindow(windowScene: scene)
        let controller = UIViewController()
        window.rootViewController = controller
        let view = SourceTextView(frame: CGRect(x: 0, y: 0, width: 320, height: 220))
        view.focusesOnAttachment = false
        controller.view.addSubview(view)
        let source = "\u{FEFF}- [ ] Cafe\u{301} 😀\r\n* [X] two\r"
        let checked = "\u{FEFF}- [x] Cafe\u{301} 😀\r\n* [X] two\r"
        let caret = NSRange(location: 9, length: 0)
        view.text = source
        view.selectedRange = caret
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
        let plan = try XCTUnwrap(TaskMarkerEdit.make(source: source, selection: caret))
        XCTAssertTrue(view.applyMarkdownInsertion(plan))
        XCTAssertEqual(Array(view.text.utf8), Array(checked.utf8))
        XCTAssertEqual(view.selectedRange, caret)
        XCTAssertEqual(undo.undoActionName, TaskMarkerEdit.title)
        for _ in 0..<2 {
            undo.undo()
            XCTAssertEqual(Array(view.text.utf8), Array(source.utf8), "Undo must restore exact source bytes")
            XCTAssertEqual(view.selectedRange, caret, "Undo must restore the original caret")
            undo.redo()
            XCTAssertEqual(Array(view.text.utf8), Array(checked.utf8))
            XCTAssertEqual(view.selectedRange, caret)
        }
        XCTAssertTrue(view.isFirstResponder)
    }
}
