import Foundation
import MarkrightCore
import Observation
import SwiftUI

// MRK-76, MRK-78 (MRK-R18 AC3): the compare/resolve state that the Mac
// ConflictCompareView and the iOS ConflictResolveView share.
//
// The model never overwrites either original. A resolution is a new revision
// in the core, so "your version" and "their version" both stay listed under
// Recoverable originals, and either can be restored as a new edit later.
// Transport is the caller's (the in-memory remote in checks and tests;
// MRK-75 wires the real one).

/// One version a conflict showed, kept so it can be read or restored.
struct RecoverableOriginal: Identifiable, Equatable {
    enum Side: Equatable { case current, other }
    var id: String { revision }
    let revision: String
    let side: Side
    let path: String
    /// Nil for a deleted side.
    let content: Data?

    var label: String {
        switch side {
        case .current: "Your version"
        case .other: "Other version"
        }
    }
}

@MainActor @Observable
final class ConflictResolutionModel {
    let replica: RevisionReplica
    let document: String
    /// Where collected originals are fetched back from; nil when offline.
    let remote: RevisionMemoryRemote?

    private(set) var comparisons: [ConflictComparison] = []
    var selection = 0
    /// The text being composed for a merged resolution; nil when not merging.
    var mergedDraft: String?
    private(set) var originals: [RecoverableOriginal] = []
    private(set) var message: String?

    init(replica: RevisionReplica, document: String, remote: RevisionMemoryRemote? = nil) {
        self.replica = replica
        self.document = document
        self.remote = remote
        reload()
    }

    var selected: ConflictComparison? {
        comparisons.indices.contains(selection) ? comparisons[selection] : nil
    }

    func reload() {
        do throws(RevisionError) {
            comparisons = try replica.comparisons(document)
            if !comparisons.indices.contains(selection) { selection = 0 }
            for c in comparisons { remember(c) }
        } catch {
            comparisons = []
            message = error.message
        }
    }

    func keepCurrent() { resolve(.keepCurrent) }
    func useOther() { resolve(.takeOther) }

    func beginMerge() {
        guard let c = selected else { return }
        mergedDraft = c.current.map { String(decoding: $0, as: UTF8.self) }
            ?? c.other.map { String(decoding: $0, as: UTF8.self) } ?? ""
    }

    func saveMerged() {
        guard let draft = mergedDraft else { return }
        resolve(.merged(Data(draft.utf8)))
    }

    func cancelMerge() { mergedDraft = nil }

    /// Resolve the selected conflict. A comparison the core no longer has
    /// (another device or window resolved it) is refused, never applied.
    func resolve(_ resolution: ConflictResolution) {
        guard let c = selected else { return }
        do throws(RevisionError) {
            remember(c)
            try replica.resolve(c, with: resolution)
            mergedDraft = nil
            message = nil
        } catch {
            message = error == .unknownConflict
                ? "This conflict changed since it was shown. Nothing was changed; review it again."
                : error.message
        }
        reload()
    }

    /// Restore an original as a new edit. Nothing is lost: the version it
    /// replaces stays in history too.
    func restore(_ original: RecoverableOriginal) {
        do throws(RevisionError) {
            var content = try replica.revisionContent(original.revision)
            if content == nil, let remote {
                try replica.recover(original.revision, from: remote)
                content = try replica.revisionContent(original.revision)
            }
            guard let content else {
                message = "That version is not on this \(Self.deviceNoun). Connect to sync to restore it."
                return
            }
            try replica.edit(document, content: content)
            message = nil
        } catch {
            message = error.message
        }
        reload()
    }

    #if os(macOS)
    private static let deviceNoun = "Mac"
    #else
    private static let deviceNoun = "device"
    #endif

    private func remember(_ c: ConflictComparison) {
        let found = [
            RecoverableOriginal(revision: c.currentRevision, side: .current, path: c.currentPath, content: c.current),
            RecoverableOriginal(revision: c.otherRevision, side: .other, path: c.otherPath, content: c.other),
        ]
        for o in found where !originals.contains(where: { $0.revision == o.revision }) {
            originals.append(o)
        }
    }
}

extension ConflictKind {
    var title: String {
        switch self {
        case .content: "Edited on two devices"
        case .rename: "Renamed on two devices"
        case .editDelete: "Deleted on one device, edited on another"
        }
    }
}

/// The lines of one compared version; empty for a deleted side.
func conflictLines(_ data: Data?) -> [String] {
    guard let data else { return [] }
    return String(decoding: data, as: UTF8.self).components(separatedBy: "\n")
}

extension ConflictResolutionModel {
    /// Text binding for the merge editor. Not `Binding($model.mergedDraft)`:
    /// that force-unwraps, and the text view still reads it once while
    /// saving clears the draft (MRK-78, MRK-82).
    var mergedDraftText: Binding<String> {
        Binding(get: { self.mergedDraft ?? "" }, set: { self.mergedDraft = $0 })
    }
}
