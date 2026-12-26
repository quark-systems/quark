import QuarkKit
import QuarkUI
import SwiftUI

/// What happened, newest first: across every Project, or in one.
struct ActivityView: View {
    @Environment(LiveQuark.self) private var live
    var project: String?
    @State private var entries: [ActivityEntry]?
    @State private var hasMore = false
    @State private var epoch: Int?
    @State private var problem: String?

    /// A Project's own, or its part of what was read for all of them until that arrives.
    private var shown: [ActivityEntry] {
        guard let project else { return live.activity }
        return entries ?? live.activity.filter { $0.projectId == project }
    }

    var body: some View {
        List {
            ForEach(shown) { ActivityRow(entry: $0, showsProject: project == nil) }
            if hasMore, project != nil {
                ProgressView().frame(maxWidth: .infinity).task(id: shown.last?.seq) { await older() }
            }
        }
        .listStyle(.plain)
        .overlay {
            if shown.isEmpty {
                if live.phase == .empty { NoProjects() } else if live.phase == .connecting || (project != nil && entries == nil && problem == nil) {
                    ProgressView()
                } else {
                    ContentUnavailableView("Nothing yet", systemImage: "waveform.path.ecg", description: problem.map { Text($0) })
                }
            }
        }
        .task(id: project.map { live.revision("project:\($0)") }) { await newest() }
        .refreshable { if project == nil { await live.readAll() } else { await newest() } }
        .navigationTitle(project == nil ? "Activity" : "")
    }

    private func newest() async {
        guard let project else { return }
        do {
            let page = try await live.client.activity(project: project)
            if Task.isCancelled { return }
            if epoch != live.epoch { entries = nil }
            epoch = live.epoch
            // Keep the older pages already read where the new one reaches them.
            if let old = entries, let last = page.entries.last, old.contains(where: { $0.seq >= last.seq }) {
                entries = page.entries + old.filter { $0.seq < last.seq }
            } else {
                entries = page.entries
                hasMore = page.more
            }
            problem = nil
        } catch { if !Task.isCancelled { problem = error.localizedDescription } }
    }

    private func older() async {
        guard let project, let last = entries?.last else { return }
        guard let page = try? await live.client.activity(project: project, before: last.seq), !Task.isCancelled else { return }
        entries = (entries ?? []) + page.entries.filter { $0.seq < last.seq }
        hasMore = page.more && !page.entries.isEmpty
    }
}

private struct ActivityRow: View {
    @Environment(LiveQuark.self) private var live
    let entry: ActivityEntry
    let showsProject: Bool

    private var place: Place {
        if let d = entry.ref(.decision) { return .decision(d.id) }
        if let t = entry.actor.taskId ?? entry.ref(.task)?.id {
            return .worker(id: t, title: entry.ref(.task)?.label ?? entry.actor.name ?? "Worker", project: entry.projectId)
        }
        return .project(entry.projectId)
    }

    var body: some View {
        if showsProject || place != .project(entry.projectId) {
            NavigationLink(value: place) { content }
        } else {
            content
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Circle().fill(entry.status.color).frame(width: 8, height: 8).accessibilityHidden(true)
                Text(entry.actor.label).fontWeight(.medium).lineLimit(1)
                if showsProject { Text("in"); ProjectLabel(id: entry.projectId) }
                Spacer(minLength: 4)
                if let at = entry.atDate { Text(ago(at)).fixedSize() }
            }
            .font(.footnote).foregroundStyle(.secondary)
            Text(Prose.inline(entry.text)).lineLimit(4)
            if let detail = entry.detail, !detail.isEmpty {
                Text(Prose.inline(detail)).font(.footnote).foregroundStyle(.secondary).lineLimit(2)
            }
        }
        .padding(.vertical, 2)
    }
}
