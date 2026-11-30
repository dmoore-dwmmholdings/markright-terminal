import Foundation
import MarkrightCore
import SwiftUI

// MRK-78 (MRK-R18 AC3): compare and resolve a sync conflict on iOS.
//
// Same model as the Mac ConflictCompareView (ConflictResolutionModel), so
// the rules are the same: a resolution is a new revision in the core, a
// stale compare is refused, and both originals stay listed under
// Recoverable originals with Restore. The layout adapts to compact width
// and accessibility text sizes; changed lines are marked with a symbol as
// well as colour, and VoiceOver reads them as "Changed line".

/// One column of the compare: a version, with lines the base lacks marked.
private struct ConflictVersionColumn: View {
    let title: String
    let path: String
    let content: Data?
    let base: Data?
    let identifier: String
    @ScaledMetric(relativeTo: .body) private var minHeight = 120.0

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.headline).accessibilityAddTraits(.isHeader)
            Text(path).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                .accessibilityLabel("Path \(path)")
            Group {
                if content == nil {
                    Text("Deleted").italic().foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityLabel("\(title) was deleted")
                } else {
                    let baseLines = Set(conflictLines(base))
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(conflictLines(content).enumerated()), id: \.offset) { _, line in
                            let changed = base != nil && !baseLines.contains(line)
                            HStack(alignment: .firstTextBaseline, spacing: 4) {
                                Image(systemName: changed ? "plus" : "minus")
                                    .font(.caption.weight(.bold))
                                    .opacity(changed ? 1 : 0)
                                    .accessibilityHidden(true)
                                Text(line.isEmpty ? " " : line)
                                    .font(.system(.body, design: .monospaced))
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .background(changed ? Color.accentColor.opacity(0.15) : Color.clear)
                            .accessibilityElement(children: .ignore)
                            .accessibilityLabel(changed ? "Changed line: \(line)" : (line.isEmpty ? "Blank line" : line))
                        }
                    }
                    .textSelection(.enabled)
                }
            }
            .frame(minHeight: minHeight, alignment: .top)
            .padding(6)
            .background(RoundedRectangle(cornerRadius: 6).strokeBorder(.separator))
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(title)
        .accessibilityIdentifier(identifier)
    }
}

struct ConflictResolveView: View {
    @Bindable var model: ConflictResolutionModel
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @ScaledMetric(relativeTo: .body) private var mergeHeight = 160.0

    /// Columns side by side only when there is room for them.
    private var columns: AnyLayout {
        sizeClass == .regular && !dynamicTypeSize.isAccessibilitySize
            ? AnyLayout(HStackLayout(alignment: .top, spacing: 8))
            : AnyLayout(VStackLayout(alignment: .leading, spacing: 12))
    }

    /// Action buttons wrap to a column at large text sizes.
    private var actions: AnyLayout {
        dynamicTypeSize > .xLarge || sizeClass == .compact
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8))
            : AnyLayout(HStackLayout(spacing: 12))
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if model.comparisons.count > 1 {
                    Picker("Conflict", selection: $model.selection) {
                        ForEach(model.comparisons.indices, id: \.self) { i in
                            Text("\(i + 1). \(model.comparisons[i].kind.title)").tag(i)
                        }
                    }
                    .pickerStyle(.menu)
                    .accessibilityIdentifier("conflict-picker")
                }
                if let c = model.selected {
                    Text(c.kind.title).font(.title3).accessibilityAddTraits(.isHeader)
                    columns {
                        if c.base != nil {
                            ConflictVersionColumn(title: "Before", path: c.currentPath, content: c.base, base: nil,
                                                  identifier: "conflict-before")
                        }
                        ConflictVersionColumn(title: "Your version", path: c.currentPath, content: c.current, base: c.base,
                                              identifier: "conflict-current")
                        ConflictVersionColumn(title: "Other version", path: c.otherPath, content: c.other, base: c.base,
                                              identifier: "conflict-other")
                    }
                    if model.mergedDraft != nil {
                        Text("Merged version").font(.headline).accessibilityAddTraits(.isHeader)
                        TextEditor(text: mergedText)
                            .font(.system(.body, design: .monospaced))
                            .frame(minHeight: mergeHeight)
                            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.separator))
                            .accessibilityLabel("Merged version")
                            .accessibilityIdentifier("conflict-merged-editor")
                        actions {
                            Button("Save Merged Version") { model.saveMerged() }
                                .buttonStyle(.borderedProminent)
                                .accessibilityIdentifier("conflict-save-merged")
                            Button("Cancel", role: .cancel) { model.cancelMerge() }
                                .accessibilityIdentifier("conflict-cancel-merge")
                        }
                    } else {
                        actions {
                            Button("Keep Your Version") { model.keepCurrent() }
                                .accessibilityHint("Both versions stay recoverable.")
                                .accessibilityIdentifier("conflict-keep-current")
                            Button("Use Other Version") { model.useOther() }
                                .accessibilityHint("Both versions stay recoverable.")
                                .accessibilityIdentifier("conflict-use-other")
                            Button("Merge…") { model.beginMerge() }
                                .disabled(c.kind == .rename)
                                .accessibilityLabel("Merge")
                                .accessibilityHint("Edit a version composed from both.")
                                .accessibilityIdentifier("conflict-merge")
                        }
                        .buttonStyle(.bordered)
                        Text("Both versions stay recoverable whichever you choose.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                } else {
                    Text("No conflicts").foregroundStyle(.secondary)
                        .accessibilityIdentifier("conflict-none")
                }
                if let message = model.message {
                    Label(message, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.red)
                        .accessibilityIdentifier("conflict-message")
                }
                if !model.originals.isEmpty {
                    Divider()
                    Text("Recoverable originals").font(.headline).accessibilityAddTraits(.isHeader)
                    ForEach(model.originals) { o in
                        ViewThatFits(in: .horizontal) {
                            HStack { originalSummary(o); Spacer(); restoreButton(o) }
                            VStack(alignment: .leading, spacing: 4) { originalSummary(o); restoreButton(o) }
                        }
                    }
                }
            }
            .padding()
        }
        .navigationTitle("Resolve Conflict")
        .onChange(of: model.message) { _, message in
            if let message { AccessibilityNotification.Announcement(message).post() }
        }
    }

    /// Not `Binding($model.mergedDraft)`: that force-unwraps, and the text
    /// view still reads it once while saving clears the draft.
    private var mergedText: Binding<String> {
        Binding(get: { model.mergedDraft ?? "" }, set: { model.mergedDraft = $0 })
    }

    private func originalSummary(_ o: RecoverableOriginal) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(o.label)
            Text(o.path).font(.caption).foregroundStyle(.secondary)
            Text(String(o.revision.prefix(8))).font(.caption.monospaced()).foregroundStyle(.secondary)
                .accessibilityLabel("Revision \(String(o.revision.prefix(8)))")
        }
        .accessibilityElement(children: .combine)
    }

    private func restoreButton(_ o: RecoverableOriginal) -> some View {
        Button("Restore") { model.restore(o) }
            .buttonStyle(.bordered)
            .disabled(o.content == nil)
            .accessibilityLabel("Restore \(o.label.lowercased()) as a new edit")
            .accessibilityIdentifier(o.side == .current ? "conflict-restore-current" : "conflict-restore-other")
    }
}

/// `--conflict-demo`: a synthetic two-device conflict over the core's
/// in-memory remote, for UI tests and screenshots. No files, no network.
struct ConflictDemoScreen: View {
    @State private var model: ConflictResolutionModel?
    @State private var failure: String?

    var body: some View {
        NavigationStack {
            if let model { ConflictResolveView(model: model) }
            else { Text(failure ?? "Preparing conflict…").padding() }
        }
        .task {
            guard model == nil else { return }
            do throws(RevisionError) { model = try Self.makeModel() }
            catch { failure = error.message }
        }
    }

    static let document = "0123456789abcdef0123456789abcdef"
    static let base = "# Plan\nalpha\nbravo\ncharlie\n"

    /// Two devices that edited the same line offline, then synced; the
    /// model shows the conflict as the phone sees it.
    static func makeModel() throws(RevisionError) -> ConflictResolutionModel {
        let remote = RevisionMemoryRemote()
        let mac = try RevisionReplica(device: "mac")
        let phone = try RevisionReplica(device: "phone")
        try phone.create(document, path: "notes/plan.md", content: Data(base.utf8))
        try phone.sync(with: remote)
        try mac.sync(with: remote)
        try phone.edit(document, content: Data(base.replacingOccurrences(of: "charlie", with: "charlie phone").utf8))
        try mac.edit(document, content: Data(base.replacingOccurrences(of: "charlie", with: "charlie mac").utf8))
        for _ in 0..<2 {
            try phone.sync(with: remote)
            try mac.sync(with: remote)
        }
        return ConflictResolutionModel(replica: phone, document: document, remote: remote)
    }
}
