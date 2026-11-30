#if canImport(AppKit)
import AppKit
import MarkrightCore
@testable import MarkrightLivePreview
import XCTest

/// MRK-70, MRK-77 (MRK-R8): table grids, images and includes in a real,
/// offscreen NSTextView. The text is never changed, nothing is fetched from
/// the network, and nothing outside the collection is read. Images and
/// includes are resolved by the Rust core's reference rules and composer.
@MainActor
final class LivePreviewMediaTests: XCTestCase {
    private var root: URL!

    override func setUp() async throws {
        root = FileManager.default.temporaryDirectory
            .appendingPathComponent("mrk77-\(UUID().uuidString)", isDirectory: true)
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

    private var library: LivePreviewMediaLibrary!

    private var scope: LivePreviewMediaScope {
        if library == nil { library = LivePreviewMediaLibrary(collection: root) }
        return library.scope(for: "notes/doc.mrk")
    }

    // MARK: Scope (the core decides; these check the wiring)

    func testScopeUsesTheCoreReferenceRules() {
        var s = scope
        s.maxImageBytes = 32
        XCTAssertNil(library.unavailable)
        let cases: [(String, MediaRefusal)] = [
            ("http://example.com/a.png", .url),
            ("https://example.com/a.png", .url),
            ("/etc/a.png", .external),
            ("~/a.png", .external),
            ("../../outside.png", .invalid),
            ("../.hidden/h.png", .invalid),
            ("link.png", .symbolicLink),
            ("linkdir/r.png", .symbolicLink),
            ("a.txt", .unsupported),
            ("missing.png", .missing),
            ("../d.png", .notAFile),
            ("big.png", .tooLarge),
        ]
        for (target, want) in cases {
            let why = s.image(target).failure
            XCTAssertEqual(why?.reason, want, target)
            XCTAssertFalse(why?.message.isEmpty ?? true, target)
        }
    }

    func testScopeReadsImagesInsideTheCollection() throws {
        let data = try scope.image("img/p.png").get()
        XCTAssertEqual(NSImage(data: data)?.size, NSSize(width: 40, height: 20))
        XCTAssertNoThrow(try scope.image("../top.png").get())
        XCTAssertNoThrow(try scope.image("../real/r.png").get())
    }

    func testAMissingCollectionIsUnavailable() {
        let gone = LivePreviewMediaLibrary(collection: root.appendingPathComponent("none"))
        XCTAssertNotNil(gone.unavailable)
        XCTAssertEqual(gone.scope(for: "a.mrk").image("p.png").failure?.reason, .unreadable)
    }

    func testIncludeExcerptsAndSnippets() {
        let text = "markright 0.1\n\n::include{src=\"../parts/p.mrk#snippet=s\"}\n\n::include{src=\"../parts/long.md\"}\n"
        let got = scope.includes(in: text)
        XCTAssertEqual(got.includes.count, 2)
        XCTAssertEqual(got.includes.first?.excerpt, "Snippet *line*.")
        XCTAssertEqual(got.includes.first?.path, "parts/p.mrk")
        XCTAssertEqual(got.includes.first?.range.location, (text as NSString).range(of: "::include").location)
        let long = got.includes.last?.excerpt ?? ""
        XCTAssertEqual(long.split(separator: "\n").count, 13)
        XCTAssertTrue(long.hasPrefix("Line 1\nLine 2\n"))
        XCTAssertTrue(long.hasSuffix("Line 12\n…"))
        XCTAssertTrue(got.diagnostics.isEmpty)
    }

    func testIncludeErrorsAreLocalDiagnostics() throws {
        try Data("A.\n\n::include{src=\"b.mrk\"}\n".utf8).write(to: root.appendingPathComponent("parts/a.mrk"))
        try Data("B.\n\n::include{src=\"a.mrk\"}\n".utf8).write(to: root.appendingPathComponent("parts/b.mrk"))
        library = LivePreviewMediaLibrary(collection: root)
        let text = "Doc.\n\n::include{src=\"../parts/gone.mrk\"}\n\n::include{src=\"../parts/a.mrk\"}\n"
        let got = scope.includes(in: text)
        XCTAssertEqual(got.includes.count, 2, "\(got)")
        XCTAssertEqual(got.includes.first?.refusal, .missing)
        XCTAssertEqual(got.includes.first?.severity, .error)
        XCTAssertEqual(got.includes.last?.refusal, MediaRefusal.none)
        XCTAssertEqual(got.includes.last?.severity, .error)
        XCTAssertTrue(got.includes.last?.message.contains("parts/a.mrk") ?? false, "\(got)")
        let ns = text as NSString
        XCTAssertTrue(got.diagnostics.contains {
            !$0.nested && $0.range.location == ns.range(of: "::include").location
        }, "\(got)")
        XCTAssertTrue(got.diagnostics.contains {
            $0.nested && $0.range.location == ns.range(of: "::include{src=\"../parts/a").location
        }, "\(got)")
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
            + "::include{src=\"../parts/p.mrk#snippet=s\"}\n\n::include{src=\"../parts/gone.mrk\"}\n\nend"
        let (view, controller) = makeView(text, height: 60)
        let overlay = LivePreviewMediaOverlay(textView: view, scope: scope, itemHeight: 60)
        controller.onApply = { overlay.update($0) }
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        XCTAssertEqual(overlay.items.map(\.target), [
            "img/p.png", "http://example.com/y.png", "../parts/p.mrk#snippet=s", "../parts/gone.mrk",
        ])
        XCTAssertEqual(overlay.items[0].content, .image(NSSize(width: 40, height: 20)))
        guard case .refused(let remote) = overlay.items[1].content else { return XCTFail("\(overlay.items)") }
        XCTAssertEqual(remote.reason, .url)
        XCTAssertEqual(overlay.items[2].content, .include("Snippet *line*.", problem: nil))
        guard case .refused(let gone) = overlay.items[3].content else { return XCTFail("\(overlay.items)") }
        XCTAssertEqual(gone.reason, .missing)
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
        XCTAssertEqual(overlay.items.map(\.target), ["../parts/p.mrk#snippet=s", "../parts/gone.mrk"])
        XCTAssertEqual(view.subviews.filter { $0 is NSImageView }.count, 0)
        XCTAssertEqual(view.string, text)

        // No scope: nothing is read.
        overlay.scope = nil
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        XCTAssertTrue(overlay.items.allSatisfy { $0.content == .refused(.noCollection) })
    }

    func testOverlayShowsNestedIncludeProblemsBesideTheInclude() throws {
        try Data("Outer.\n\n::include{src=\"gone.mrk\"}\n".utf8).write(to: root.appendingPathComponent("parts/outer.mrk"))
        let text = "markright 0.1\n\n::include{src=\"../parts/outer.mrk\"}\n\nend"
        let (view, controller) = makeView(text, height: 60)
        let overlay = LivePreviewMediaOverlay(textView: view, scope: scope, itemHeight: 60)
        controller.onApply = { overlay.update($0) }
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        guard case .include(let excerpt, let problem?) = overlay.items.first?.content else {
            return XCTFail("\(overlay.items)")
        }
        XCTAssertTrue(excerpt.hasPrefix("Outer."))
        XCTAssertEqual(problem.severity, .error)
        XCTAssertTrue(problem.message.hasPrefix("In parts/outer.mrk"), problem.message)
        XCTAssertEqual(view.string, text)
    }

    func testSavingAnIncludedFileRefreshesDependentPreviews() throws {
        let text = "markright 0.1\n\n::include{src=\"../parts/p.mrk#snippet=s\"}\n\nend"
        try Data(text.utf8).write(to: root.appendingPathComponent("notes/doc.mrk"))
        let (view, controller) = makeView(text, height: 60)
        let overlay = LivePreviewMediaOverlay(textView: view, scope: scope, itemHeight: 60)
        controller.onApply = { overlay.update($0) }
        view.setSelectedRange(NSRange(location: (text as NSString).length, length: 0))
        XCTAssertEqual(overlay.items.first?.content, .include("Snippet *line*.", problem: nil))
        XCTAssertTrue(library.affects(document: "notes/doc.mrk", changed: "parts/p.mrk"))
        XCTAssertFalse(library.affects(document: "notes/doc.mrk", changed: "parts/long.md"))

        let edited = "markright 0.1\n\n:::snippet{id=\"s\"}\nEdited.\n:::\n"
        try Data(edited.utf8).write(to: root.appendingPathComponent("parts/p.mrk"))
        library.changed("parts/p.mrk")
        let deadline = Date().addingTimeInterval(2)
        while overlay.items.first?.content != .include("Edited.", problem: nil), Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        }
        XCTAssertEqual(overlay.items.first?.content, .include("Edited.", problem: nil))
        XCTAssertEqual(view.string, text)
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
