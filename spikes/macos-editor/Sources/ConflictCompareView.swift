import AppKit
import Foundation
import MarkrightCore
import Observation
import SwiftUI

// MRK-76 (MRK-R18 AC3): compare and resolve a sync conflict on Mac.
//
// The view never overwrites either original. A resolution is a new revision
// in the core, so "your version" and "their version" both stay listed under
// Recoverable originals, and either can be restored as a new edit later.
// Transport is the caller's (the in-memory remote in checks; MRK-75 wires
// the real one).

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
                message = "That version is not on this Mac. Connect to sync to restore it."
                return
            }
            try replica.edit(document, content: content)
            message = nil
        } catch {
            message = error.message
        }
        reload()
    }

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

private func lines(_ data: Data?) -> [String] {
    guard let data else { return [] }
    return String(decoding: data, as: UTF8.self).components(separatedBy: "\n")
}

/// One column of the compare: a version, with lines the base lacks marked.
private struct VersionColumn: View {
    let title: String
    let path: String
    let content: Data?
    let base: Data?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.headline)
            Text(path).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
            ScrollView {
                if content == nil {
                    Text("Deleted").italic().foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                } else {
                    let baseLines = Set(lines(base))
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(lines(content).enumerated()), id: \.offset) { _, line in
                            let changed = base != nil && !baseLines.contains(line)
                            Text(line.isEmpty ? " " : line)
                                .font(.system(.body, design: .monospaced))
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .background(changed ? Color.accentColor.opacity(0.15) : Color.clear)
                                .accessibilityLabel(changed ? "Changed: \(line)" : line)
                        }
                    }
                    .textSelection(.enabled)
                }
            }
            .frame(minHeight: 160)
            .padding(6)
            .background(RoundedRectangle(cornerRadius: 6).strokeBorder(.separator))
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(title)
    }
}

struct ConflictCompareView: View {
    @Bindable var model: ConflictResolutionModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if model.comparisons.count > 1 {
                Picker("Conflict", selection: $model.selection) {
                    ForEach(model.comparisons.indices, id: \.self) { i in
                        Text("\(i + 1). \(model.comparisons[i].kind.title)").tag(i)
                    }
                }
            }
            if let c = model.selected {
                Text(c.kind.title).font(.title3)
                HStack(alignment: .top, spacing: 8) {
                    if c.base != nil {
                        VersionColumn(title: "Before", path: c.currentPath, content: c.base, base: nil)
                    }
                    VersionColumn(title: "Your version", path: c.currentPath, content: c.current, base: c.base)
                    VersionColumn(title: "Other version", path: c.otherPath, content: c.other, base: c.base)
                }
                if let draft = Binding($model.mergedDraft) {
                    Text("Merged version").font(.headline)
                    TextEditor(text: draft)
                        .font(.system(.body, design: .monospaced))
                        .frame(minHeight: 120)
                        .accessibilityLabel("Merged version")
                    HStack {
                        Button("Save Merged Version") { model.saveMerged() }
                            .keyboardShortcut(.defaultAction)
                        Button("Cancel") { model.cancelMerge() }
                            .keyboardShortcut(.cancelAction)
                    }
                } else {
                    HStack {
                        Button("Keep Your Version") { model.keepCurrent() }
                        Button("Use Other Version") { model.useOther() }
                        Button("Merge…") { model.beginMerge() }
                            .disabled(c.kind == .rename)
                    }
                    Text("Both versions stay recoverable whichever you choose.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            } else {
                Text("No conflicts").foregroundStyle(.secondary)
            }
            if let message = model.message {
                Text(message).foregroundStyle(.red).accessibilityAddTraits(.isStaticText)
            }
            if !model.originals.isEmpty {
                Divider()
                Text("Recoverable originals").font(.headline)
                ForEach(model.originals) { o in
                    HStack {
                        Text(o.label)
                        Text(o.path).foregroundStyle(.secondary)
                        Text(String(o.revision.prefix(8))).font(.caption.monospaced()).foregroundStyle(.secondary)
                        Spacer()
                        Button("Restore") { model.restore(o) }
                            .disabled(o.content == nil)
                            .accessibilityLabel("Restore \(o.label.lowercased()) as a new edit")
                    }
                }
            }
        }
        .padding()
        .frame(minWidth: 640)
    }
}
