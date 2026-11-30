import XCTest

// MRK-78 (MRK-R18 AC3): the iOS compare/resolve view, driven through
// VoiceOver-visible labels on the `--conflict-demo` synthetic conflict.

@MainActor final class ConflictResolveWorkflowTests: XCTestCase {
    private func launch(extra: [String] = []) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["--conflict-demo"] + extra
        app.launch()
        return app
    }

    private func labelled(_ app: XCUIApplication, _ label: String) -> XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", label)).firstMatch
    }

    func testCompareResolveAndRestore() throws {
        let app = launch()
        XCTAssertTrue(app.descendants(matching: .any)["conflict-current"].waitForExistence(timeout: 10), "Your version column is missing")
        XCTAssertTrue(app.descendants(matching: .any)["conflict-other"].exists, "Other version column is missing")
        XCTAssertTrue(app.descendants(matching: .any)["conflict-before"].exists, "Before column is missing")
        XCTAssertTrue(labelled(app, "Changed line: charlie phone").exists, "Your changed line is not labelled")
        app.swipeUp()
        XCTAssertTrue(labelled(app, "Changed line: charlie mac").waitForExistence(timeout: 5), "Other changed line is not labelled")

        let useOther = app.buttons["conflict-use-other"]
        XCTAssertTrue(useOther.waitForExistence(timeout: 5))
        XCTAssertEqual(useOther.label, "Use Other Version")
        useOther.tap()
        XCTAssertTrue(app.staticTexts["No conflicts"].waitForExistence(timeout: 5), "Resolution did not close the conflict")

        let restoreMine = app.buttons["conflict-restore-current"]
        XCTAssertTrue(restoreMine.waitForExistence(timeout: 5), "Your original is not recoverable")
        XCTAssertEqual(restoreMine.label, "Restore your version as a new edit")
        XCTAssertTrue(app.buttons["conflict-restore-other"].exists, "The other original is not recoverable")
        restoreMine.tap()
        XCTAssertFalse(app.descendants(matching: .any)["conflict-message"].waitForExistence(timeout: 2),
                       "Restore reported an error")
    }

    func testLargestAccessibilityTextSizeKeepsActionsReachable() throws {
        let app = launch(extra: ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"])
        XCTAssertTrue(app.descendants(matching: .any)["conflict-current"].waitForExistence(timeout: 10))
        let keep = app.buttons["conflict-keep-current"]
        for _ in 0..<12 where !(keep.exists && keep.isHittable) { app.swipeUp() }
        XCTAssertTrue(keep.isHittable, "Keep Your Version is not reachable at the largest text size")
        let merge = app.buttons["conflict-merge"]
        XCTAssertTrue(merge.exists)
        if !merge.isHittable { app.swipeUp() }
        merge.tap()
        let save = app.buttons["conflict-save-merged"]
        for _ in 0..<12 where !(save.exists && save.isHittable) { app.swipeUp() }
        XCTAssertTrue(save.isHittable, "Save Merged Version is not reachable at the largest text size")
        save.tap()
        XCTAssertTrue(app.staticTexts["No conflicts"].waitForExistence(timeout: 5) || {
            for _ in 0..<12 { app.swipeDown() }
            return app.staticTexts["No conflicts"].exists
        }(), "Merged resolution did not close the conflict")
    }
}
