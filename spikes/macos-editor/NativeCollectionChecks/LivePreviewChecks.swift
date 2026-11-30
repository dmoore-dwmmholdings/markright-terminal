import AppKit
import Darwin
import Foundation
import MarkrightCore
import MarkrightLivePreview
import Observation
import SwiftUI

// MRK-67 (MRK-R8): the live-preview text controller inside the Mac editor.
// Offscreen, synthetic sources only; no OS input method or VoiceOver claim.

private struct LiveCheckFailure: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

@MainActor private func liveRequire(_ condition: @autoclosure () -> Bool, _ message: String) throws {
    if !condition() { throw LiveCheckFailure(message) }
}

@MainActor private func liveWait(_ label: String, _ condition: () -> Bool) async throws {
    let deadline = ContinuousClock.now.advanced(by: .seconds(6))
    while !condition() {
        guard ContinuousClock.now < deadline else { throw LiveCheckFailure("Timed out: " + label) }
        try await Task.sleep(for: .milliseconds(10))
    }
}

@MainActor private func liveFindSource(_ root: NSView) -> MacSourceTextView? {
    if let text = root as? MacSourceTextView { return text }
    for child in root.subviews { if let text = liveFindSource(child) { return text } }
    return nil
}

/// True when any character in `range` carries the hidden-syntax display attribute.
@MainActor private func hasHidden(_ text: NSTextView, in range: NSRange) -> Bool {
    guard let storage = text.textStorage else { return false }
    var found = false
    storage.enumerateAttribute(.markrightHiddenSyntax, in: range) { value, _, stop in
        if value != nil { found = true; stop.pointee = true }
    }
    return found
}

@MainActor private func hasAnyHidden(_ text: NSTextView) -> Bool {
    hasHidden(text, in: NSRange(location: 0, length: (text.string as NSString).length))
}

@MainActor private func fontIsMonospaced(_ text: NSTextView, at location: Int) -> Bool {
    guard let font = text.textStorage?.attribute(.font, at: location, effectiveRange: nil) as? NSFont else { return false }
    return font.fontDescriptor.symbolicTraits.contains(.monoSpace)
}

@MainActor @Observable private final class LiveProbe {
    var value: String
    var selection: NSRange
    var mode: PreviewMode = .live
    var kind: DocumentKind = .markdown
    var callbacks: [(String, Bool, NSRange)] = []
    init(_ value: String, selection: NSRange) { self.value = value; self.selection = selection }
}

@MainActor private struct LiveProbeView: View {
    @Bindable var probe: LiveProbe
    var body: some View {
        MacSourceEditor(value: probe.value, selection: probe.selection, isEditable: true,
                        mode: probe.mode, kind: probe.kind) { value, composing, selection in
            probe.callbacks.append((value, composing, selection))
            // Mirror the workspace: the model follows the view.
            probe.value = value
            probe.selection = selection
        }
    }
}

@MainActor private final class LiveUndoDelegate: NSObject, NSWindowDelegate {
    let manager = UndoManager()
    func windowWillReturnUndoManager(_ window: NSWindow) -> UndoManager? { manager }
}

/// Hosted MacSourceEditor: keystroke typing, caret moves, mode switching,
/// programmatic replacement, undo and marked text, all on a real NSTextView.
@MainActor private func checkHostedLiveEditor() async throws {
    let line1 = "Plain **bold** text\n"
    let source = line1 + "Second line\n"
    let ns = source as NSString
    let line2End = ns.length - 1
    let probe = LiveProbe(source, selection: NSRange(location: line2End, length: 0))
    let host = NSHostingView(rootView: LiveProbeView(probe: probe))
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 700, height: 500),
                          styleMask: [.titled], backing: .buffered, defer: false)
    let undoDelegate = LiveUndoDelegate()
    window.delegate = undoDelegate
    window.isReleasedWhenClosed = false
    window.contentView = host
    host.layoutSubtreeIfNeeded()
    defer { window.contentView = nil; window.delegate = nil; window.close() }
    try await liveWait("hosted live editor") { liveFindSource(host) != nil }
    guard let text = liveFindSource(host), let coordinator = text.delegate as? MacSourceEditor.Coordinator,
          let controller = coordinator.preview else {
        throw LiveCheckFailure("Editor did not install the live-preview controller")
    }
    try liveRequire(window.makeFirstResponder(text), "Cannot focus the live editor")
    text.setSelectedRange(NSRange(location: line2End, length: 0))
    let boldMarkers = (line1 as NSString).range(of: "**")
    // AC1: inactive line hides its delimiters; the source is untouched.
    try liveRequire(controller.mode == .live && controller.kind == .markdown, "Controller mode/kind not passed through")
    try liveRequire(SourceSelection.sameText(text.string, source), "Live styling changed source text")
    try liveRequire(hasHidden(text, in: boldMarkers), "Inactive emphasis markers are not hidden in live mode")
    try liveRequire(!fontIsMonospaced(text, at: 0), "Live mode kept the monospaced source face")

    // Caret into line 1: the active line reveals its syntax, the caret stays.
    let caret1 = NSRange(location: 3, length: 0)
    text.setSelectedRange(caret1)
    try liveRequire(text.selectedRange() == caret1, "Restyle moved the caret")
    try liveRequire(!hasHidden(text, in: NSRange(location: 0, length: (line1 as NSString).length)),
                    "Active line still hides syntax")

    // Keystroke by keystroke on line 2: no caret jumps, never born hidden.
    text.setSelectedRange(NSRange(location: line2End, length: 0))
    var expected = source
    var caret = line2End
    for key in [" ", "*", "i", "t", "*"] {
        text.insertText(key, replacementRange: NSRange(location: NSNotFound, length: 0))
        expected = (expected as NSString).replacingCharacters(in: NSRange(location: caret, length: 0), with: key)
        caret += (key as NSString).length
        try liveRequire(SourceSelection.sameText(text.string, expected), "Typing '\(key)' changed other source bytes")
        try liveRequire(text.selectedRange() == NSRange(location: caret, length: 0), "Caret jumped after typing '\(key)'")
        let line2 = NSRange(location: (line1 as NSString).length, length: caret - (line1 as NSString).length)
        try liveRequire(!hasHidden(text, in: line2), "Text on the active line was hidden while typing '\(key)'")
    }
    try liveRequire(probe.callbacks.last.map { SourceSelection.sameText($0.0, expected) } == true,
                    "Coordinator did not report the typed source")
    // Leave line 2: its new emphasis markers hide.
    text.setSelectedRange(caret1)
    let italic = (expected as NSString).range(of: "*it*")
    try liveRequire(hasHidden(text, in: NSRange(location: italic.location, length: 1)) &&
                    hasHidden(text, in: NSRange(location: NSMaxRange(italic) - 1, length: 1)),
                    "Typed emphasis did not hide after the caret left its line")

    // Mode switching through SwiftUI updates.
    probe.mode = .source
    try await liveWait("source mode applied") { host.layoutSubtreeIfNeeded(); return controller.mode == .source }
    try liveRequire(!hasAnyHidden(text) && fontIsMonospaced(text, at: 0) && text.isEditable,
                    "Source mode is not plain, monospaced and editable")
    try liveRequire(text.selectedRange() == caret1 && SourceSelection.sameText(text.string, expected),
                    "Source mode changed text or selection")
    probe.mode = .reading
    try await liveWait("reading mode applied") { host.layoutSubtreeIfNeeded(); return controller.mode == .reading }
    try liveRequire(!text.isEditable && text.isSelectable, "Reading mode is not read-only and selectable")
    try liveRequire(hasHidden(text, in: boldMarkers), "Reading mode does not hide syntax on the caret line")
    try liveRequire(text.selectedRange() == caret1 && SourceSelection.sameText(text.string, expected),
                    "Reading mode changed text or selection")
    probe.mode = .live
    try await liveWait("live mode applied") { host.layoutSubtreeIfNeeded(); return controller.mode == .live }
    try liveRequire(text.isEditable && !hasHidden(text, in: boldMarkers), "Back in live mode the caret line is not revealed")

    // A programmatic replacement (no change notification) is restyled.
    try liveRequire(window.makeFirstResponder(nil), "Cannot resign before programmatic replacement")
    let replaced = "Top line\n**new** bold\n"
    probe.value = replaced
    probe.selection = NSRange(location: 0, length: 0)
    try await liveWait("programmatic replacement") {
        host.layoutSubtreeIfNeeded(); return SourceSelection.sameText(text.string, replaced)
    }
    try liveRequire(hasHidden(text, in: (replaced as NSString).range(of: "**")),
                    "Programmatic replacement was not restyled")

    // Undo and redo through the real text system restore exact bytes.
    try liveRequire(window.makeFirstResponder(text), "Cannot refocus for undo")
    let undo = undoDelegate.manager
    undo.groupsByEvent = false
    undo.removeAllActions()
    text.setSelectedRange(NSRange(location: (replaced as NSString).length, length: 0))
    undo.beginUndoGrouping()
    text.insertText("_x_", replacementRange: NSRange(location: NSNotFound, length: 0))
    undo.endUndoGrouping()
    let typed = replaced + "_x_"
    try liveRequire(SourceSelection.sameText(text.string, typed) && undo.canUndo, "Typed text or undo registration failed")
    undo.undo()
    try liveRequire(SourceSelection.sameText(text.string, replaced), "Undo did not restore exact source in live mode")
    undo.redo()
    try liveRequire(SourceSelection.sameText(text.string, typed), "Redo did not restore typed source in live mode")
    undo.removeAllActions()
    undo.groupsByEvent = true

    // Marked text pauses restyling and is never disturbed.
    text.breakUndoCoalescing()
    let before = controller.restyleCount
    text.setMarkedText("仮", selectedRange: NSRange(location: 1, length: 0), replacementRange: NSRange(location: NSNotFound, length: 0))
    try liveRequire(text.hasMarkedText(), "Marked-text positive control failed")
    try liveRequire(controller.restyleCount == before, "Restyle ran during marked text")
    coordinator.finishComposition(text)
    text.insertText(" ", replacementRange: NSRange(location: NSNotFound, length: 0))
    try liveRequire(!text.hasMarkedText() && controller.restyleCount > before, "Restyle did not resume after composition")
    try liveRequire(controller.lastError == nil, "Controller reported an error: \(String(describing: controller.lastError))")
    print("PASS hosted live editor: inactive syntax hidden, active line revealed, keystroke typing without caret jumps, source/live/reading switching, programmatic restyle, undo/redo and marked-text pause")
}

private struct LiveFixture {
    let root: URL
    init() throws {
        guard let physical = FileManager.default.temporaryDirectory.path.withCString({ realpath($0, nil) }) else {
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
        }
        defer { free(physical) }
        root = URL(fileURLWithPath: String(cString: physical), isDirectory: true)
            .appendingPathComponent("MarkrightLiveChecks-" + UUID().uuidString, isDirectory: true)
    }
    func document(_ name: String) -> URL { root.appendingPathComponent("Live").appendingPathComponent(name) }
    func remove() {
        guard root.lastPathComponent.hasPrefix("MarkrightLiveChecks-"),
              UUID(uuidString: String(root.lastPathComponent.dropFirst("MarkrightLiveChecks-".count))) != nil else { return }
        do { if FileManager.default.fileExists(atPath: root.path) { try FileManager.default.removeItem(at: root) } }
        catch { FileHandle.standardError.write(Data("Live fixture cleanup warning: \(error)\n".utf8)) }
    }
}

/// The real workspace: default live mode, typed edits save exact bytes, and
/// mode switches never write to disk.
@MainActor private func checkWorkspaceLiveEditor() async throws {
    let fixture = try LiveFixture()
    defer { fixture.remove() }
    let store = CollectionStore(root: fixture.root)
    let workspace = MacCollectionWorkspaceModel(store: store)
    let original = "First **bold** line\r\n\r\nSecond [link](https://example.invalid) line\r\n"
    _ = await workspace.createCollection("Live")
    _ = await workspace.createDocument(name: "Live.md", source: original)
    guard let session = workspace.session else { throw LiveCheckFailure("Live workspace session missing") }
    try liveRequire(workspace.editorMode == .live, "Workspace does not default to live mode")
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1000, height: 700),
                          styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    let undoDelegate = LiveUndoDelegate()
    window.delegate = undoDelegate
    let container = NSView(frame: NSRect(x: 0, y: 0, width: 1000, height: 700))
    window.contentView = container
    let root = NSHostingView(rootView: MacCollectionWorkspace(model: workspace, allowsSourceCopyExportPresentation: false))
    root.frame = container.bounds
    root.autoresizingMask = [.width, .height]
    container.addSubview(root)
    defer {
        if let text = liveFindSource(root) { text.onTextStateChanged = nil; text.delegate = nil }
        window.delegate = nil
        window.contentView = nil
        window.close()
    }
    try await liveWait("workspace live editor") {
        root.layoutSubtreeIfNeeded(); return !workspace.isBusy && liveFindSource(root) != nil
    }
    guard let text = liveFindSource(root), let controller = (text.delegate as? MacSourceEditor.Coordinator)?.preview else {
        throw LiveCheckFailure("Workspace editor has no live-preview controller")
    }
    try liveRequire(controller.kind == .markdown, "A .md document was not previewed as Markdown")
    try liveRequire(window.makeFirstResponder(text), "Cannot focus the workspace editor")
    let length = (original as NSString).length
    text.setSelectedRange(NSRange(location: length, length: 0))
    let bold = (original as NSString).range(of: "**")
    try liveRequire(hasHidden(text, in: bold), "Workspace editor does not hide inactive syntax")

    text.insertText("*typed*", replacementRange: NSRange(location: NSNotFound, length: 0))
    let edited = original + "*typed*"
    try await liveWait("session follows typed source") { SourceSelection.sameText(session.model.documentSource, edited) }
    let saved = await session.flush()
    try liveRequire(saved, "Typed live-mode edit did not save")
    let disk = try Data(contentsOf: fixture.document("Live.md"))
    try liveRequire(disk == Data(edited.utf8), "Saved bytes differ from the typed source (styling leaked into the file)")

    let revision = session.model.sourceRevision
    for mode in [PreviewMode.reading, .source, .live] {
        workspace.editorMode = mode
        try await liveWait("workspace mode \(mode)") { root.layoutSubtreeIfNeeded(); return controller.mode == mode }
        try liveRequire(text.isEditable == (mode != .reading), "Editability wrong in \(mode) mode")
        try liveRequire(SourceSelection.sameText(text.string, edited), "Mode \(mode) changed the source")
    }
    try liveRequire(session.model.sourceRevision == revision, "A mode switch created a source revision")
    let after = try Data(contentsOf: fixture.document("Live.md"))
    try liveRequire(after == Data(edited.utf8), "A mode switch wrote to disk")
    try liveRequire(window.makeFirstResponder(nil), "Cannot resign the workspace editor")
    print("PASS workspace live editor: default live mode, Markdown kind from .md, exact typed bytes saved, source/live/reading switching without revisions or writes")
}

/// Workspace media (MRK-70): an image in the document's collection shows
/// below its block, a web image is refused without a fetch, and neither the
/// source nor the file changes.
@MainActor private func checkWorkspaceMediaPreview() async throws {
    let fixture = try LiveFixture()
    defer { fixture.remove() }
    let store = CollectionStore(root: fixture.root)
    let workspace = MacCollectionWorkspaceModel(store: store, mediaRoot: fixture.root)
    let original = "![a](p.png)\n\n![b](https://example.invalid/x.png)\n\nend\n"
    _ = await workspace.createCollection("Live")
    let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 4, pixelsHigh: 3, bitsPerSample: 8,
                                  samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                  colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
    guard let png = bitmap?.representation(using: .png, properties: [:]) else { throw LiveCheckFailure("Cannot make PNG") }
    _ = await workspace.createDocument(name: "Media.md", source: original)
    guard let session = workspace.session else {
        throw LiveCheckFailure("Media workspace session missing: \(String(describing: workspace.errorMessage))")
    }
    // Written after the document opens: CollectionStore (shared with iOS)
    // refuses a collection that holds a non-document file. Follow-up.
    try png.write(to: fixture.document("p.png"))
    try liveRequire(workspace.mediaScope(for: session.document) != nil, "Workspace gave no media scope")
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1000, height: 700),
                          styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    let container = NSView(frame: NSRect(x: 0, y: 0, width: 1000, height: 700))
    window.contentView = container
    let root = NSHostingView(rootView: MacCollectionWorkspace(model: workspace, allowsSourceCopyExportPresentation: false))
    root.frame = container.bounds
    root.autoresizingMask = [.width, .height]
    container.addSubview(root)
    defer {
        if let text = liveFindSource(root) { text.onTextStateChanged = nil; text.delegate = nil }
        window.contentView = nil
        window.close()
    }
    try await liveWait("workspace media editor") {
        root.layoutSubtreeIfNeeded(); return !workspace.isBusy && liveFindSource(root) != nil
    }
    guard let text = liveFindSource(root), let coordinator = text.delegate as? MacSourceEditor.Coordinator else {
        throw LiveCheckFailure("Workspace editor has no coordinator")
    }
    text.setSelectedRange(NSRange(location: (original as NSString).length, length: 0))
    try await liveWait("media items") { coordinator.media?.items.count == 2 }
    guard let items = coordinator.media?.items else { throw LiveCheckFailure("No media overlay") }
    try liveRequire(items[0].target == "p.png" && items[0].content == .image(NSSize(width: 4, height: 3)),
                    "Collection image not shown: \(items[0])")
    guard case .refused(let web) = items[1].content, web.reason == .url else {
        throw LiveCheckFailure("Web image not refused: \(items[1])")
    }
    try liveRequire(items[0].frame.minY < items[1].frame.minY && items[0].frame.height > 0, "Media frames out of order")
    try liveRequire(SourceSelection.sameText(text.string, original), "Media display changed the source")
    let disk = try Data(contentsOf: fixture.document("Media.md"))
    try liveRequire(disk == Data(original.utf8), "Media display changed the file")

    // A caret inside the first image block makes it literal: its view goes.
    text.setSelectedRange(NSRange(location: 2, length: 0))
    try await liveWait("active image block") { coordinator.media?.items.map(\.target) == ["https://example.invalid/x.png"] }
    print("PASS workspace media preview: collection image shown below its block, web image refused without fetch, active block literal, source and file unchanged")
}

@MainActor func runLivePreviewEditorChecks() async throws {
    try liveRequire(MarkrightCore.abiVersion == MarkrightCore.expectedABIVersion, "Core ABI version mismatch")
    try await checkHostedLiveEditor()
    try await checkWorkspaceLiveEditor()
    try await checkWorkspaceMediaPreview()
}
