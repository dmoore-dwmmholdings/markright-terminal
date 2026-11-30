import AppKit
import Foundation
import MarkrightCore
import SwiftUI

// MRK-76 (MRK-R18 AC3): the Mac conflict compare/resolve view keeps both
// originals recoverable. Offscreen, synthetic documents, in-memory remote.

private struct ConflictCheckFailure: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

@MainActor private func conflictRequire(_ condition: @autoclosure () -> Bool, _ message: String) throws {
    if !condition() { throw ConflictCheckFailure(message) }
}

private let conflictDoc = "fedcba9876543210fedcba9876543210"
private let conflictBase = "# Plan\nalpha\nbravo\ncharlie\n"

private func text(_ s: String) -> Data { Data(s.utf8) }

/// Two devices that edited the same line offline, then synced.
@MainActor private func makeConflict() throws -> (RevisionMemoryRemote, RevisionReplica, RevisionReplica) {
    let remote = RevisionMemoryRemote()
    let mac = try RevisionReplica(device: "mac")
    let phone = try RevisionReplica(device: "phone")
    try mac.create(conflictDoc, path: "notes/plan.md", content: text(conflictBase))
    try mac.sync(with: remote)
    try phone.sync(with: remote)
    try mac.edit(conflictDoc, content: text(conflictBase.replacingOccurrences(of: "charlie", with: "charlie mac")))
    try phone.edit(conflictDoc, content: text(conflictBase.replacingOccurrences(of: "charlie", with: "charlie phone")))
    for _ in 0..<2 {
        try mac.sync(with: remote)
        try phone.sync(with: remote)
    }
    return (remote, mac, phone)
}

@MainActor private func host(_ model: ConflictResolutionModel) -> (NSWindow, NSHostingView<ConflictCompareView>) {
    let view = NSHostingView(rootView: ConflictCompareView(model: model))
    let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 700),
                          styleMask: [.titled], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.contentView = view
    view.layoutSubtreeIfNeeded()
    return (window, view)
}

@MainActor func runConflictCompareChecks() async throws {
    let mine = conflictBase.replacingOccurrences(of: "charlie", with: "charlie mac")
    let theirs = conflictBase.replacingOccurrences(of: "charlie", with: "charlie phone")

    // Compare: both versions and the base, hosted offscreen.
    let (remote, mac, phone) = try makeConflict()
    let model = ConflictResolutionModel(replica: mac, document: conflictDoc, remote: remote)
    let (window, view) = host(model)
    defer { window.contentView = nil; window.close() }
    try conflictRequire(model.comparisons.count == 1, "Compare view did not list the conflict")
    guard let shown = model.selected else { throw ConflictCheckFailure("No selected conflict") }
    try conflictRequire(shown.kind == .content && shown.current == text(mine) && shown.other == text(theirs)
                        && shown.base == text(conflictBase), "Compare did not show current, other and base")
    try conflictRequire(view.fittingSize.width >= 640 && view.fittingSize.height > 200, "Compare view did not lay out")
    try conflictRequire(model.originals.map(\.revision) == [shown.currentRevision, shown.otherRevision],
                        "Both originals were not listed as recoverable")

    // Use the other version: both originals stay readable in the core.
    model.useOther()
    try conflictRequire(model.comparisons.isEmpty && model.message == nil, "Resolution did not close the conflict")
    let afterUse = try mac.content(conflictDoc)
    try conflictRequire(afterUse == text(theirs), "Use Other did not take the other version")
    let keptMine = try mac.revisionContent(shown.currentRevision)
    let keptTheirs = try mac.revisionContent(shown.otherRevision)
    try conflictRequire(keptMine == text(mine) && keptTheirs == text(theirs),
                        "An original was lost by the resolution")
    view.layoutSubtreeIfNeeded()

    // A stale compare (resolved elsewhere) is refused, never applied.
    let stale = ConflictResolutionModel(replica: phone, document: conflictDoc, remote: remote)
    try conflictRequire(stale.comparisons.count == 1, "Second device did not show the conflict")
    try phone.resolve(stale.comparisons[0], with: .keepCurrent)
    stale.useOther()
    try conflictRequire(stale.message?.contains("changed since it was shown") == true,
                        "A stale resolution was not refused with a message")
    let phoneNow = try phone.content(conflictDoc)
    try conflictRequire(phoneNow == text(theirs) || phoneNow == text(mine),
                        "A refused resolution changed content")

    // Converge, then garbage-collect: the originals are pruned locally,
    // and Restore fetches one back from the remote as a new edit.
    for _ in 0..<2 {
        try mac.sync(with: remote)
        try phone.sync(with: remote)
    }
    let report = try mac.collectGarbage(keepHistory: 0)
    try conflictRequire(report.revisions > 0, "GC collected nothing after convergence")
    let collected = try mac.revisionContent(shown.currentRevision)
    try conflictRequire(collected == nil, "Expected the original to be collected")
    guard let mineOriginal = model.originals.first(where: { $0.side == .current }) else {
        throw ConflictCheckFailure("Your original is not listed")
    }
    model.restore(mineOriginal)
    try conflictRequire(model.message == nil, "Restore failed: \(model.message ?? "")")
    let restored = try mac.content(conflictDoc)
    try conflictRequire(restored == text(mine), "Restore did not bring back your version")

    // Merge: compose from both; the draft starts from your version.
    let (remote2, mac2, _) = try makeConflict()
    let merging = ConflictResolutionModel(replica: mac2, document: conflictDoc, remote: remote2)
    let (window2, view2) = host(merging)
    defer { window2.contentView = nil; window2.close() }
    merging.beginMerge()
    try conflictRequire(merging.mergedDraft == mine, "Merge draft did not start from your version")
    view2.layoutSubtreeIfNeeded()
    merging.mergedDraft = conflictBase.replacingOccurrences(of: "charlie", with: "charlie mac and phone")
    // MRK-82: the editor's binding must survive Save clearing the draft.
    let draftBinding = merging.mergedDraftText
    merging.saveMerged()
    try conflictRequire(draftBinding.wrappedValue == "", "Binding did not read empty after the draft cleared")
    draftBinding.wrappedValue = "late write"
    merging.cancelMerge()
    view2.layoutSubtreeIfNeeded()
    try await Task.sleep(for: .milliseconds(200))
    view2.layoutSubtreeIfNeeded()
    try conflictRequire(merging.comparisons.isEmpty && merging.mergedDraft == nil, "Merged resolution did not close")
    let mergedNow = try mac2.content(conflictDoc)
    try conflictRequire(mergedNow == text(conflictBase.replacingOccurrences(of: "charlie", with: "charlie mac and phone")),
                        "Merged content was not saved")
    try conflictRequire(merging.originals.count == 2, "Originals list lost an entry after merging")
    print("PASS conflict compare/resolve (MRK-R18 AC3): compare with base, use other, stale refusal, merge, GC then restore from remote; both originals recoverable")
}
