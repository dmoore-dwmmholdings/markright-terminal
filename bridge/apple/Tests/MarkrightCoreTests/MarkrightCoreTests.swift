import Foundation
import MarkrightCore
import XCTest

final class MarkrightCoreTests: XCTestCase {
    func testABIVersionMatches() {
        XCTAssertEqual(MarkrightCore.abiVersion, MarkrightCore.expectedABIVersion)
    }

    func testLiveModeHidesSyntaxOnInactiveLinesOnly() throws {
        let source = "a *em* b\nnext"
        let caret = NSRange(location: (source as NSString).length, length: 0)
        let preview = try MarkrightCore.livePreview(source: source, kind: .markright, mode: .live, selection: caret)
        XCTAssertEqual(preview.active?.kind, .lines)
        XCTAssertEqual(preview.active?.range, NSRange(location: 9, length: 4))
        let syntax = preview.decorations.filter { $0.role == .syntax }.map(\.range)
        XCTAssertEqual(syntax, [NSRange(location: 2, length: 1), NSRange(location: 5, length: 1)])
        XCTAssertTrue(preview.decorations.contains(PreviewDecoration(range: NSRange(location: 2, length: 4), role: .emphasis)))
    }

    func testSourceAndReadingModes() throws {
        let source = "**b**"
        let sel = NSRange(location: 0, length: 0)
        let plain = try MarkrightCore.livePreview(source: source, kind: .markdown, mode: .source, selection: sel)
        XCTAssertNil(plain.active)
        XCTAssertTrue(plain.decorations.isEmpty)
        let reading = try MarkrightCore.livePreview(source: source, kind: .markdown, mode: .reading, selection: sel)
        XCTAssertNil(reading.active)
        XCTAssertEqual(reading.decorations.filter { $0.role == .syntax }.count, 2)
    }

    func testOffsetsAreUTF16() throws {
        let source = "😀 *x*\nz"
        let ns = source as NSString
        let preview = try MarkrightCore.livePreview(
            source: source, kind: .markdown, mode: .live, selection: NSRange(location: ns.length, length: 0))
        let em = try XCTUnwrap(preview.decorations.first { $0.role == .emphasis })
        XCTAssertEqual(ns.substring(with: em.range), "*x*")
    }

    func testHeadingLevelCrossesTheBridge() throws {
        let preview = try MarkrightCore.livePreview(
            source: "### T\n\nx", kind: .markdown, mode: .live, selection: NSRange(location: 7, length: 0))
        XCTAssertTrue(preview.decorations.contains { $0.role == .heading(level: 3) })
    }

    func testInvalidSelectionIsRefused() {
        XCTAssertThrowsError(try MarkrightCore.livePreview(
            source: "abc", kind: .markdown, mode: .live, selection: NSRange(location: 9, length: 0))) { error in
            XCTAssertEqual(error as? PreviewError, .invalidSelection)
            XCTAssertTrue((error as? PreviewError)?.message.contains("source is unchanged") == true)
        }
        XCTAssertThrowsError(try MarkrightCore.livePreview(
            source: "abc", kind: .markdown, mode: .live, selection: NSRange(location: NSNotFound, length: 0)))
    }

    func testCancellationStopsTheCall() {
        let big = String(repeating: "*a* `b` [c](d)\n", count: 4000)
        var polls = 0
        XCTAssertThrowsError(try MarkrightCore.livePreview(
            source: big, kind: .markright, mode: .live, selection: NSRange(location: 0, length: 0),
            shouldCancel: { polls += 1; return true })) { error in
            XCTAssertEqual(error as? PreviewError, .cancelled)
        }
        XCTAssertGreaterThan(polls, 0)
    }

    func testEmptySource() throws {
        let preview = try MarkrightCore.livePreview(
            source: "", kind: .markright, mode: .live, selection: NSRange(location: 0, length: 0))
        XCTAssertTrue(preview.decorations.isEmpty)
    }

    /// MRK-69: a session reports only the ranges to restyle, and its
    /// preview equals the stateless one.
    func testSessionReportsChangedRanges() throws {
        let session = LivePreviewSession()
        var source = "a *em* b\nnext\n\n**c**"
        let end = NSRange(location: (source as NSString).length, length: 0)
        let first = try session.update(source: source, kind: .markright, mode: .live, selection: end)
        XCTAssertTrue(first.restyle.isFull)
        XCTAssertEqual(first.restyle.changed, first.preview.decorations)

        source.insert("x", at: source.index(source.startIndex, offsetBy: 10))
        let caret = NSRange(location: 11, length: 0)
        let next = try session.update(
            source: source, kind: .markright, mode: .live, selection: caret,
            edited: NSRange(location: 10, length: 1))
        XCTAssertFalse(next.restyle.isFull)
        XCTAssertTrue(next.restyle.ranges.contains { NSLocationInRange(10, $0) })
        XCTAssertEqual(
            next.preview,
            try MarkrightCore.livePreview(source: source, kind: .markright, mode: .live, selection: caret))
        for d in next.restyle.changed {
            XCTAssertTrue(next.restyle.ranges.contains { NSIntersectionRange($0, d.range).length > 0 })
        }

        let same = try session.update(source: source, kind: .markright, mode: .live, selection: caret)
        XCTAssertTrue(same.restyle.ranges.isEmpty)

        // An error resets the session: the next update is full.
        XCTAssertThrowsError(try session.update(
            source: source, kind: .markright, mode: .live, selection: NSRange(location: 99, length: 0)))
        XCTAssertThrowsError(try session.update(
            source: source, kind: .markright, mode: .live, selection: caret,
            edited: NSRange(location: NSNotFound, length: 0))) { error in
            XCTAssertEqual(error as? PreviewError, .invalidArgument)
        }
        XCTAssertTrue(try session.update(source: source, kind: .markright, mode: .live, selection: caret).restyle.isFull)
        session.reset()
        XCTAssertTrue(try session.update(source: source, kind: .markright, mode: .live, selection: caret).restyle.isFull)
    }

    func testTableImageAndIncludeRolesCrossTheBridge() throws {
        let source = "| a | bb |\n|---|---|\n| ccc | d |\n\n![x](p.png)\n\nend"
        let caret = NSRange(location: (source as NSString).length, length: 0)
        let preview = try MarkrightCore.livePreview(source: source, kind: .markdown, mode: .live, selection: caret)
        let roles = preview.decorations.map(\.role)
        XCTAssertTrue(roles.contains(.tablePipe))
        XCTAssertTrue(roles.contains(.tableHeader))
        XCTAssertTrue(roles.contains(.tableDelimiter))
        XCTAssertTrue(roles.contains { if case .tablePad(let n) = $0 { return n > 0 } else { return false } })
        let image = preview.decorations.filter { $0.role == .imageTarget }.map(\.range)
        XCTAssertEqual(image.map { (source as NSString).substring(with: $0) }, ["p.png"])
        XCTAssertTrue(roles.contains(.mediaBlock(count: 1)))
    }

    func testSnippetRangeIsUTF16AndNilWhenMissing() throws {
        let source = "markright 0.1\n\n:::snippet{id=\"intro\"}\nHello é😀\n:::\n"
        let range = try XCTUnwrap(MarkrightCore.snippetRange(source: source, kind: .markright, id: "intro"))
        XCTAssertEqual((source as NSString).substring(with: range), "Hello é😀\n")
        XCTAssertNil(try MarkrightCore.snippetRange(source: source, kind: .markright, id: "missing"))
    }
}
