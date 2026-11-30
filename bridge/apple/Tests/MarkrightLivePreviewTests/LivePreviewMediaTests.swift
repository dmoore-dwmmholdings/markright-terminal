#if canImport(AppKit)
import AppKit
import MarkrightCore
@testable import MarkrightLivePreview
import XCTest

/// MRK-70 (MRK-R8): table grids, images and includes in a real, offscreen
/// NSTextView. The text is never changed, nothing is fetched from the
/// network, and nothing outside the collection is read.
@MainActor
final class LivePreviewMediaTests: XCTestCase {
    private var root: URL!

    override func setUp() async throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("mrk70-\(UUID().uuidString)", isDirectory: true)
        let fm = FileManager.default
        for dir in ["notes/img", "parts", "d.png", ".hidden", "real"] {
            try fm.createDirectory(at: root.appendingPathComponent(dir), withIntermediateDirectories: true)
        }
        try Self.png(width: 40, height: 20).write(to: root.appendingPathComponent("notes/img/p.png"))
        try Self.png(width: 8, height: 8).write(to: root.appendingPathComponent("top.png"))
        try Self.png(width: 8, height: 8).write(to: root.appendingPathComponent(".hidden/h.png"))
        try Self.png(width: 8, height: 8).write(to: root.appendingPathComponent("real/r.png"))
        try Data("x".utf8).write(to: root.appendingPathComponent("notes/a.txt"))
        try fm.createSymbolicLink(
            at: root.appendingPathComponent("notes/link.png"),
            withDestinationURL: root.appendingPathComponent("top.png"))
        try fm.createSymbolicLink(
            at: root.appendingPathComponent("notes/linkdir"), withDestinationURL: root.appendingPathComponent("real"))
        try Data(count: 64).write(to: root.appendingPathComponent("notes/big.png"))
        let snippet = "markright 0.1\n\n# Part\n\n:::snippet{id=\"s\"}\nSnippet *line*.\n:::\n\nAfter.\n"
        try Data(snippet.utf8).write(to: root.appendingPathComponent("parts/p.mrk"))
        let long = (1...30).map { "Line \($0)" }.joined(separator: "\n") + "\n"
        try Data(long.utf8).write(to: root.appendingPathComponent("parts/long.md"))
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: root)
    }

    private static func png(width: Int, height: Int) -> Data {
        let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height, bitsPerSample: 8, samplesPerPixel: 4,
            hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        rep.setColor(.systemTeal, atX: 0, y: 0)
        return rep.representation(using: .png, properties: [:])!
    }

    private var scope: LivePreviewMediaScope { LivePreviewMediaScope(collection: root, document: "notes/doc.mrk")! }

    // MARK: Scope

    func testScopeRefusesNetworkOutsideHiddenAndLinks() {
        var s = scope
        s.maxImageBytes = 32
        let cases: [(String, LivePreviewMediaScope.Refusal)] = [
            ("http://example.com/a.png", .remote),
            ("https://example.com/a.png", .remote),
            ("file:///etc/hosts.png", .remote),
            ("data:image/png;base64,AAAA", .remote),
            ("//example.com/a.png", .remote),
            ("/etc/a.png", .absolute),
            ("~/a.png", .absolute),
            ("../../outside.png", .outsideCollection),
            ("%2E%2E/%2E%2E/outside.png", .outsideCollection),
            ("img/../../../x.png", .outsideCollection),
            ("../.hidden/h.png", .hidden),
            ("link.png", .symbolicLink),
            ("linkdir/r.png", .symbolicLink),
            ("a.txt", .unsupported),
            ("img/p.png?x=1", .unsupported),
            ("img\\p.png", .unsupported),
            ("missing.png", .notFound),
            ("../d.png", .notRegularFile),
            ("big.png", .tooLarge),
        ]
        for (target, want) in cases {
            XCTAssertEqual(s.image(target).failure, want, target)
        }
        XCTAssertNil(LivePreviewMediaScope(collection: root, document: "../doc.mrk"))
    }

    func testScopeReadsImagesInsideTheCollection() throws {
        let data = try scope.image("img/p.png").get()
        XCTAssertEqual(NSImage(data: data)?.size, NSSize(width: 40, height: 20))
        XCTAssertNoThrow(try scope.image("../top.png").get())
        XCTAssertNoThrow(try scope.image("./img/../img/p.png").get())
        XCTAssertNoThrow(try scope.image("../real/r.png").get())
    }

    func testIncludeExcerptsAndSnippets() throws {
        XCTAssertEqual(try scope.include("../parts/p.mrk#snippet=s").get(), "Snippet *line*.")
        XCTAssertEqual(scope.include("../parts/p.mrk#snippet=nope").failure, .snippetNotFound)
        XCTAssertEqual(scope.include("../parts/p.mrk#top").failure, .unsupported)
        XCTAssertEqual(scope.include("https://example.com/p.mrk").failure, .remote)
        XCTAssertEqual(scope.include("img/p.png").failure, .unsupported)
        let long = try scope.include("../parts/long.md").get()
        XCTAssertEqual(long.split(separator: "\n").count, 13)
        XCTAssertTrue(long.hasPrefix("Line 1\nLine 2\n"))
        XCTAssertTrue(long.hasSuffix("Line 12\n…"))
    }

    // MARK: Text view

    private func makeView(_ text: String, height: CGFloat = 0) -> (NSTextView, LivePreviewTextController) {
        let view = NSTextView(frame: NSRect(x: 0, y: 0, width: 600, height: 800))
        view.isRichText = false
        view.string = text
        var theme = LivePreviewTheme()
        theme.mediaBlockHeight = height
        let controller = LivePreviewTextController(
            textView: view, kind: .markright, styler: LivePreviewStyler(theme: theme))
        return (view, controller)
    }

    func testTableGridLinesUpPipesWithoutChangingText() {
        let text = "| Name | Qty |\n| :-- | --: |\n| **Apple** | 3 |\n| Kiwi fruit | 12 |\n\nend"
        let (view, controller) = makeView(text)
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        XCTAssertEqual(view.string, text)
        let roles = controller.preview!.decorations.map(\.role)
        XCTAssertTrue(roles.contains(.tableHeader))
        XCTAssertTrue(roles.contains(.tableDelimiter))
        XCTAssertTrue(roles.contains(.tablePad(columns: 5)))
        // Force TextKit 1 to read glyph positions; every row's pipes share
        // the same x positions.
        let layout = view.layoutManager!
        layout.ensureLayout(for: view.textContainer!)
        let ns = text as NSString
        var rows: [[CGFloat]] = []
        ns.enumerateSubstrings(in: NSRange(location: 0, length: ns.range(of: "\n\nend").location), options: .byLines) {
            _, line, _, _ in
            var xs: [CGFloat] = []
            for i in line.location..<NSMaxRange(line) where ns.character(at: i) == 0x7C {
                let glyph = layout.glyphIndexForCharacter(at: i)
                xs.append(layout.location(forGlyphAt: glyph).x
                    + layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).minX)
            }
            rows.append(xs)
        }
        XCTAssertEqual(rows.count, 4)
        for row in rows {
            XCTAssertEqual(row.count, 3)
            for (x, want) in zip(row, rows[0]) { XCTAssertEqual(x, want, accuracy: 0.5, "\(rows)") }
        }
        // The caret in the table makes it literal: no pads.
        view.setSelectedRange(NSRange(location: 3, length: 0))
        XCTAssertFalse(controller.preview!.decorations.contains { if case .tablePad = $0.role { true } else { false } })
        XCTAssertEqual(view.string, text)
    }

    func testOverlayShowsImagesIncludesAndRefusals() {
        let text = "markright 0.1\n\nSee ![a](img/p.png) and ![b](http://example.com/y.png)\n\n"
            + "::include{src=\"../parts/p.mrk#snippet=s\"}\n\nend"
        let (view, controller) = makeView(text, height: 60)
        let overlay = LivePreviewMediaOverlay(textView: view, scope: scope, itemHeight: 60)
        controller.onApply = { overlay.update($0) }
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        XCTAssertEqual(overlay.items.map(\.target), ["img/p.png", "http://example.com/y.png", "../parts/p.mrk#snippet=s"])
        XCTAssertEqual(overlay.items.map(\.content), [
            .image(NSSize(width: 40, height: 20)), .refused(.remote), .include("Snippet *line*."),
        ])
        XCTAssertEqual(overlay.items[1].frame.minY - overlay.items[0].frame.minY, 60, accuracy: 0.01)
        XCTAssertGreaterThan(overlay.items[2].frame.minY, overlay.items[1].frame.maxY)
        XCTAssertEqual(view.subviews.filter { $0 is NSImageView }.count, 1)
        XCTAssertEqual(view.string, text)
        // Reserved space: the line after the image block starts below both
        // items.
        let layout = view.layoutManager!
        layout.ensureLayout(for: view.textContainer!)
        let after = (text as NSString).range(of: "::include").location
        let y = layout.lineFragmentRect(forGlyphAt: layout.glyphIndexForCharacter(at: after), effectiveRange: nil).minY
        XCTAssertGreaterThanOrEqual(y + view.textContainerOrigin.y, overlay.items[1].frame.maxY)

        // The caret in the image block makes it literal and removes its views.
        view.setSelectedRange(NSRange(location: 20, length: 0))
        XCTAssertEqual(overlay.items.map(\.target), ["../parts/p.mrk#snippet=s"])
        XCTAssertEqual(view.subviews.filter { $0 is NSImageView }.count, 0)
        XCTAssertEqual(view.string, text)

        // No scope: nothing is read.
        overlay.scope = nil
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        XCTAssertTrue(overlay.items.allSatisfy { $0.content == .refused(.outsideCollection) })
    }

    func testDefaultThemeReservesNoMediaSpace() {
        let text = "![a](img/p.png)\n\nend"
        let (view, _) = makeView(text)
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        XCTAssertNil(view.textStorage!.attribute(.paragraphStyle, at: 0, effectiveRange: nil))
    }

    /// Incremental restyle equals a full restyle with tables, pads and
    /// media spacing (MRK-69 check extended for MRK-70).
    func testIncrementalRestyleMatchesAFullRestyleWithMedia() {
        let text = "markright 0.1\n\n| a | bb |\n| - | - |\n| ccc | **d** |\n\n![x](img/p.png) ![y](z.png)\nsecond line\n\n"
            + "::include{src=\"../parts/p.mrk\"}\n\n```markright-table id=\"t\" columns=\"n:integer\"\n| n |\n| --: |\n| 120 |\n```\n\nend"
        let (view, controller) = makeView(text, height: 40)
        func check(_ step: String) {
            let copy = NSTextStorage(string: view.string)
            let full = try! MarkrightCore.livePreview(
                source: view.string, kind: .markright, mode: controller.mode, selection: view.selectedRange())
            copy.beginEditing()
            controller.styler.apply(full, to: copy)
            copy.endEditing()
            let storage = view.textStorage!
            var at = 0
            while at < storage.length {
                var a = NSRange(), b = NSRange()
                let mine = NSDictionary(dictionary: storage.attributes(at: at, effectiveRange: &a))
                let want = NSDictionary(dictionary: copy.attributes(at: at, effectiveRange: &b))
                XCTAssertEqual(mine, want, "\(step) at \(at)")
                if mine != want { return }
                at = min(NSMaxRange(a), NSMaxRange(b))
            }
        }
        let ns = { view.string as NSString }
        view.setSelectedRange(NSRange(location: ns().length, length: 0))
        check("initial")
        for (i, target) in ["| ccc", "![x]", "second", "::include", "| 120", "end"].enumerated() {
            view.setSelectedRange(NSRange(location: ns().range(of: target).location + 1, length: 0))
            check("caret \(i)")
            view.insertText(i % 2 == 0 ? "wide cell |" : "![q](img/p.png)", replacementRange: view.selectedRange())
            check("typed \(i)")
        }
        view.setSelectedRange(NSRange(location: ns().length, length: 0))
        check("end")
        for _ in 0..<12 { view.deleteBackward(nil) }
        check("deleted")
    }
}

private extension Result {
    var failure: Failure? {
        if case .failure(let e) = self { return e }
        return nil
    }
}
#endif
