import AppKit
import Foundation
import MarkrightCore
import SwiftUI

// MRK-76 (MRK-R18 AC3): compare and resolve a sync conflict on Mac. The
// model (ConflictResolutionModel) is shared with iOS in
// ../ios-editor/Sources/ConflictResolutionModel.swift (MRK-78).
//
// The view never overwrites either original. A resolution is a new revision
// in the core, so "your version" and "their version" both stay listed under
// Recoverable originals, and either can be restored as a new edit later.
// Transport is the caller's (the in-memory remote in checks; MRK-75 wires
// the real one).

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
                    let baseLines = Set(conflictLines(base))
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(conflictLines(content).enumerated()), id: \.offset) { _, line in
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
                if model.mergedDraft != nil {
                    Text("Merged version").font(.headline)
                    TextEditor(text: model.mergedDraftText)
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
