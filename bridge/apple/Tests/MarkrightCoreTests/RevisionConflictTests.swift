import Foundation
import MarkrightCore
import XCTest

// MRK-R18 AC3 through the Swift bridge (MRK-76).
final class RevisionConflictTests: XCTestCase {
    let doc = "0123456789abcdef0123456789abcdef"
    let base = "# Plan\nalpha\nbravo\ncharlie\n"

    private func conflicted() throws -> (RevisionMemoryRemote, RevisionReplica, RevisionReplica) {
        let remote = RevisionMemoryRemote()
        let a = try RevisionReplica(device: "mac")
        let b = try RevisionReplica(device: "phone")
        try a.create(doc, path: "notes/plan.md", content: Data(base.utf8))
        try a.sync(with: remote)
        try b.sync(with: remote)
        try a.edit(doc, content: Data(base.replacingOccurrences(of: "charlie", with: "charlie mac").utf8))
        try b.edit(doc, content: Data(base.replacingOccurrences(of: "charlie", with: "charlie phone").utf8))
        for _ in 0..<2 {
            try a.sync(with: remote)
            try b.sync(with: remote)
        }
        return (remote, a, b)
    }

    func testABIVersionMatches() {
        XCTAssertEqual(RevisionReplica.abiVersion, RevisionReplica.expectedABIVersion)
    }

    func testCompareShowsBothVersionsAndBase() throws {
        let (_, a, _) = try conflicted()
        let all = try a.comparisons(doc)
        XCTAssertEqual(all.count, 1)
        let c = all[0]
        XCTAssertEqual(c.kind, .content)
        XCTAssertEqual(c.current, Data(base.replacingOccurrences(of: "charlie", with: "charlie mac").utf8))
        XCTAssertEqual(c.other, Data(base.replacingOccurrences(of: "charlie", with: "charlie phone").utf8))
        XCTAssertEqual(c.base, Data(base.utf8))
        XCTAssertEqual(c.otherPath, "notes/plan.md")
        XCTAssertFalse(c.otherRevision.isEmpty)
        XCTAssertNotEqual(c.currentRevision, c.otherRevision)
        XCTAssertEqual(try a.revisionContent(c.currentRevision), c.current)
    }

    func testResolveKeepsBothOriginalsAndRefusesStaleCompare() throws {
        let (remote, a, b) = try conflicted()
        let c = try a.compare(doc, conflict: 0)
        var stale = c
        stale.otherRevision = String(repeating: "0", count: 32)
        XCTAssertThrowsError(try a.resolve(stale, with: .takeOther)) {
            XCTAssertEqual($0 as? RevisionError, .unknownConflict)
        }
        let merged = Data(base.replacingOccurrences(of: "charlie", with: "charlie mac and phone").utf8)
        try a.resolve(c, with: .merged(merged))
        XCTAssertEqual(a.conflictCount(doc), 0)
        XCTAssertEqual(try a.content(doc), merged)
        // The other original is still there after the resolution.
        XCTAssertEqual(try a.revisionContent(c.otherRevision), c.other)
        for _ in 0..<2 {
            try a.sync(with: remote)
            try b.sync(with: remote)
        }
        XCTAssertEqual(try b.content(doc), merged)
        XCTAssertEqual(b.conflictCount(doc), 0)
        // Resolving the same compare again is refused.
        XCTAssertThrowsError(try a.resolve(c, with: .keepCurrent))
    }

    func testGCNeverTakesUnacknowledgedEditsAndRecoverWorks() throws {
        let remote = RevisionMemoryRemote()
        let a = try RevisionReplica(device: "mac")
        try a.create(doc, path: "a.md", content: Data("v0\n".utf8))
        try a.sync(with: remote)
        for i in 1...4 { try a.edit(doc, content: Data("v\(i)\n".utf8)) }
        XCTAssertEqual(a.unacknowledgedCount(doc), 4)
        try a.collectGarbage(keepHistory: 0)
        XCTAssertEqual(a.unacknowledgedCount(doc), 4)
        XCTAssertEqual(try a.content(doc), Data("v4\n".utf8))

        let (remote2, m, p) = try conflicted()
        let c = try m.compare(doc, conflict: 0)
        // Open conflict: GC keeps both versions.
        try m.collectGarbage(keepHistory: 0)
        XCTAssertEqual(try m.compare(doc, conflict: 0), c)
        try m.resolve(c, with: .keepCurrent)
        for _ in 0..<2 {
            try m.sync(with: remote2)
            try p.sync(with: remote2)
        }
        let report = try m.collectGarbage(keepHistory: 0)
        XCTAssertGreaterThan(report.revisions, 0)
        XCTAssertNil(try m.revisionContent(c.otherRevision))
        try m.recover(c.otherRevision, from: remote2)
        XCTAssertEqual(try m.revisionContent(c.otherRevision), c.other)
        _ = remote
    }

    func testDeleteEditConflictTakeOtherRestores() throws {
        let remote = RevisionMemoryRemote()
        let a = try RevisionReplica(device: "mac")
        let b = try RevisionReplica(device: "phone")
        try a.create(doc, path: "a.md", content: Data("x\n".utf8))
        try a.sync(with: remote)
        try b.sync(with: remote)
        try a.delete(doc)
        try b.edit(doc, content: Data("kept\n".utf8))
        for _ in 0..<2 {
            try a.sync(with: remote)
            try b.sync(with: remote)
        }
        XCTAssertTrue(a.isDeleted(doc))
        XCTAssertNil(try a.content(doc))
        let c = try a.compare(doc, conflict: 0)
        XCTAssertEqual(c.kind, .editDelete)
        XCTAssertNil(c.current)
        try a.resolve(c, with: .takeOther)
        XCTAssertEqual(try a.content(doc), Data("kept\n".utf8))
    }
}
