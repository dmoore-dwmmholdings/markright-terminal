import XCTest

/// MRK-68: Source / Live / Reading on the whole-document editor. The fixture
/// is the app's built-in synthetic sample; no repository file is read.
@MainActor final class LivePreviewEditorUITests: XCTestCase {
    func testEditorModesKeepSourceAndReadingIsReadOnly() {
        let app = XCUIApplication(); app.launchArguments = ["--editor-fixture"]; app.launch()
        let sourceButton = app.buttons["show-document-source"]
        XCTAssertTrue(sourceButton.waitForExistence(timeout: 10)); sourceButton.tap()
        let editor = app.textViews["document-source-editor"]
        XCTAssertTrue(editor.waitForExistence(timeout: 5))
        let picker = app.segmentedControls["editor-mode-picker"]
        XCTAssertTrue(picker.waitForExistence(timeout: 5))
        XCTAssertTrue(picker.buttons["Live"].isSelected, "Live is the default")
        let original = editor.value as? String ?? ""
        XCTAssertTrue(original.contains("Native **preview** example"), "Hidden syntax stays in the source value")
        editor.tap(); editor.typeText(" *typed*")
        let typed = editor.value as? String ?? ""
        XCTAssertEqual(typed.replacingOccurrences(of: " *typed*", with: ""), original)
        picker.buttons["Reading"].tap()
        XCTAssertTrue(picker.buttons["Reading"].isSelected)
        XCTAssertEqual(editor.label, "Document reading view")
        XCTAssertEqual(editor.value as? String, typed, "Reading changes attributes only")
        picker.buttons["Source"].tap()
        XCTAssertEqual(editor.label, "Document Markdown source")
        XCTAssertEqual(editor.value as? String, typed)
        picker.buttons["Live"].tap()
        app.buttons["finish-editing"].tap()
        XCTAssertTrue(app.buttons["preview-0"].waitForExistence(timeout: 5))
        sourceButton.tap()
        XCTAssertEqual(app.textViews["document-source-editor"].value as? String, typed)
    }
}
