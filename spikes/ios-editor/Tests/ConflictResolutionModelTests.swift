import MarkrightCore
import SwiftUI
import UIKit
import XCTest
@testable import MarkrightEditorSpike

// MRK-78 (MRK-R18 AC3): the iOS compare/resolve view over the shared model.
// Synthetic documents and the core's in-memory remote; no files, no network.

@MainActor final class ConflictResolutionModelTests: XCTestCase {
    private let doc = "fedcba9876543210fedcba9876543210"
    private let base = "# Plan\nalpha\nbravo\ncharlie\n"
    private var mine: String { base.replacingOccurrences(of: "charlie", with: "charlie phone") }
    private var theirs: String { base.replacingOccurrences(of: "charlie", with: "charlie mac") }

    private func text(_ s: String) -> Data { Data(s.utf8) }

    /// Two devices that edited the same line offline, then synced.
    private func makeConflict() throws -> (RevisionMemoryRemote, RevisionReplica, RevisionReplica) {
        let remote = RevisionMemoryRemote()
        let phone = try RevisionReplica(device: "phone")
        let mac = try RevisionReplica(device: "mac")
        try phone.create(doc, path: "notes/plan.md", content: text(base))
        try phone.sync(with: remote)
        try mac.sync(with: remote)
        try phone.edit(doc, content: text(mine))
        try mac.edit(doc, content: text(theirs))
        for _ in 0..<2 {
            try phone.sync(with: remote)
            try mac.sync(with: remote)
        }
        return (remote, phone, mac)
    }

    private func host(_ model: ConflictResolutionModel, size: DynamicTypeSize, width: CGFloat) -> UIHostingController<some View> {
        let controller = UIHostingController(rootView: NavigationStack {
            ConflictResolveView(model: model)
        }.environment(\.dynamicTypeSize, size))
        controller.view.frame = CGRect(x: 0, y: 0, width: width, height: 800)
        controller.view.layoutIfNeeded()
        return controller
    }

    func testCompareShowsBothVersionsAndBase() throws {
        let (remote, phone, _) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        XCTAssertEqual(model.comparisons.count, 1)
        let shown = try XCTUnwrap(model.selected)
        XCTAssertEqual(shown.kind, .content)
        XCTAssertEqual(shown.current, text(mine))
        XCTAssertEqual(shown.other, text(theirs))
        XCTAssertEqual(shown.base, text(base))
        XCTAssertEqual(model.originals.map(\.revision), [shown.currentRevision, shown.otherRevision])
        XCTAssertNil(model.message)
    }

    func testUseOtherKeepsBothOriginalsRecoverable() throws {
        let (remote, phone, _) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        let shown = try XCTUnwrap(model.selected)
        model.useOther()
        XCTAssertTrue(model.comparisons.isEmpty)
        XCTAssertNil(model.message)
        XCTAssertEqual(try phone.content(doc), text(theirs))
        XCTAssertEqual(try phone.revisionContent(shown.currentRevision), text(mine))
        XCTAssertEqual(try phone.revisionContent(shown.otherRevision), text(theirs))
        XCTAssertEqual(model.originals.count, 2)
    }

    func testKeepCurrentResolves() throws {
        let (remote, phone, _) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        model.keepCurrent()
        XCTAssertTrue(model.comparisons.isEmpty)
        XCTAssertEqual(try phone.content(doc), text(mine))
    }

    func testStaleResolutionIsRefusedAndChangesNothing() throws {
        let (remote, phone, _) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        XCTAssertEqual(model.comparisons.count, 1)
        // Resolved elsewhere (another window) after the view compared it.
        try phone.resolve(model.comparisons[0], with: .keepCurrent)
        let before = try phone.content(doc)
        model.useOther()
        XCTAssertEqual(model.message?.contains("changed since it was shown"), true)
        XCTAssertEqual(try phone.content(doc), before)
        XCTAssertEqual(before, text(mine))
    }

    func testRestoreFetchesCollectedOriginalFromRemote() throws {
        let (remote, phone, mac) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        let shown = try XCTUnwrap(model.selected)
        model.useOther()
        for _ in 0..<2 {
            try phone.sync(with: remote)
            try mac.sync(with: remote)
        }
        let report = try phone.collectGarbage(keepHistory: 0)
        XCTAssertGreaterThan(report.revisions, 0)
        XCTAssertNil(try phone.revisionContent(shown.currentRevision))
        let original = try XCTUnwrap(model.originals.first { $0.side == .current })
        model.restore(original)
        XCTAssertNil(model.message)
        XCTAssertEqual(try phone.content(doc), text(mine))
    }

    func testRestoreOfflineReportsThatTheVersionIsMissing() throws {
        let (remote, phone, mac) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: nil)
        let shown = try XCTUnwrap(model.selected)
        model.useOther()
        for _ in 0..<2 {
            try phone.sync(with: remote)
            try mac.sync(with: remote)
        }
        try phone.collectGarbage(keepHistory: 0)
        XCTAssertNil(try phone.revisionContent(shown.currentRevision))
        let original = try XCTUnwrap(model.originals.first { $0.side == .current })
        model.restore(original)
        XCTAssertEqual(model.message, "That version is not on this device. Connect to sync to restore it.")
        XCTAssertEqual(try phone.content(doc), text(theirs))
    }

    func testMergeSavesComposedVersion() throws {
        let (remote, phone, _) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        model.beginMerge()
        XCTAssertEqual(model.mergedDraft, mine)
        let merged = base.replacingOccurrences(of: "charlie", with: "charlie phone and mac")
        model.mergedDraft = merged
        model.saveMerged()
        XCTAssertTrue(model.comparisons.isEmpty)
        XCTAssertNil(model.mergedDraft)
        XCTAssertEqual(try phone.content(doc), text(merged))
        XCTAssertEqual(model.originals.count, 2)
    }

    func testEditDeleteConflictShowsDeletedSide() throws {
        let remote = RevisionMemoryRemote()
        let phone = try RevisionReplica(device: "phone")
        let mac = try RevisionReplica(device: "mac")
        try phone.create(doc, path: "notes/plan.md", content: text(base))
        try phone.sync(with: remote)
        try mac.sync(with: remote)
        try phone.edit(doc, content: text(mine))
        try mac.delete(doc)
        for _ in 0..<2 {
            try phone.sync(with: remote)
            try mac.sync(with: remote)
        }
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        let shown = try XCTUnwrap(model.selected)
        XCTAssertEqual(shown.kind, .editDelete)
        XCTAssertTrue(shown.current == nil || shown.other == nil, "One side should be the delete")
        _ = host(model, size: .large, width: 390)
        model.keepCurrent()
        XCTAssertTrue(model.comparisons.isEmpty)
        XCTAssertEqual(model.originals.count, 2)
    }

    /// The view lays out at a phone width with the largest accessibility
    /// text size, and at a regular width with default text.
    func testViewLaysOutAtAccessibilityTextSizes() throws {
        let (remote, phone, _) = try makeConflict()
        let model = ConflictResolutionModel(replica: phone, document: doc, remote: remote)
        for (size, width) in [(DynamicTypeSize.large, 820.0), (.accessibility5, 390.0)] {
            let controller = host(model, size: size, width: width)
            let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene, "No window scene")
            let window = UIWindow(windowScene: scene)
            window.frame = controller.view.frame
            window.rootViewController = controller
            window.isHidden = false
            defer { window.isHidden = true; window.rootViewController = nil }
            controller.view.setNeedsLayout()
            controller.view.layoutIfNeeded()
            let scroll = try XCTUnwrap(firstScrollView(in: controller.view), "No scroll view at \(size)")
            scroll.layoutIfNeeded()
            XCTAssertLessThanOrEqual(scroll.contentSize.width, width + 0.5, "Compare view is wider than the screen at \(size)")
            XCTAssertGreaterThan(scroll.contentSize.height, 200, "Compare view did not lay out at \(size)")
        }
    }

    private func firstScrollView(in view: UIView) -> UIScrollView? {
        if let scroll = view as? UIScrollView { return scroll }
        for sub in view.subviews { if let found = firstScrollView(in: sub) { return found } }
        return nil
    }
}
