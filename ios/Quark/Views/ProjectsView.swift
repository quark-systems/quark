import QuarkKit
import QuarkUI
import SwiftUI

/// Every Project, teams under their program office.
struct ProjectsView: View {
    @Environment(LiveQuark.self) private var live

    var body: some View {
        let all = live.projects
        let ids = Set(all.map(\.id))
        List {
            ForEach(all.filter { $0.parentId.map { !ids.contains($0) } ?? true }) { p in
                ProjectRow(project: p)
                ForEach(all.filter { $0.parentId == p.id }) { team in
                    ProjectRow(project: team).padding(.leading, 26)
                }
            }
        }
        .overlay {
            if all.isEmpty {
                if live.phase == .connecting { ProgressView() } else if live.phase == .empty || live.phase == .live { NoProjects() }
            }
        }
        .refreshable { await live.readAll() }
        .navigationTitle("Projects")
    }
}

private struct ProjectRow: View {
    @Environment(LiveQuark.self) private var live
    let project: Project

    private var line: String {
        // Asleep or offline, only what Quark Cloud still knows is true.
        if live.phase == .live, let s = live.summary(project.id) { return s.line() }
        let tone = live.tone(project.id)
        if tone != .idle { return tone.label }
        return live.lastActive(project.id).map { "Quiet · \(ago($0))" } ?? "Quiet"
    }

    var body: some View {
        NavigationLink(value: Place.project(project.id)) {
            HStack(spacing: 12) {
                ProjectMark(icon: project.icon, color: project.iconColor).font(.title3).frame(width: 26)
                VStack(alignment: .leading, spacing: 2) {
                    Text(project.name).font(.body.weight(.medium)).lineLimit(1)
                    Text(line).font(.footnote).foregroundStyle(.secondary).lineLimit(1)
                }
                Spacer(minLength: 8)
                ToneDot(tone: live.tone(project.id))
            }
        }
        .accessibilityIdentifier("project-\(project.id)")
    }
}

/// One Project: its activity, what needs the person, its coordinator and its workers.
struct ProjectView: View {
    enum Part: String, CaseIterable { case activity = "Activity", needsYou = "Needs you", chat = "Chat", workers = "Workers" }

    @Environment(LiveQuark.self) private var live
    let id: String
    @State private var part = Part.activity

    var body: some View {
        Group {
            switch part {
            case .activity: ActivityView(project: id)
            case .needsYou: NeedsYouView(project: id)
            case .chat: ConversationView(of: .coordinator(project: id))
            case .workers: WorkersView(project: id)
            }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            Picker("Show", selection: $part) {
                ForEach(Part.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .background(.bar)
        }
        .navigationTitle(live.project(id)?.name ?? "Project")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItem(placement: .principal) { ProjectLabel(id: id).font(.headline) } }
    }
}

/// A Project's workers that are not over, then the ones that ended lately.
private struct WorkersView: View {
    @Environment(LiveQuark.self) private var live
    let project: String
    @State private var workers: [Worker]?
    @State private var problem: String?

    var body: some View {
        let shown = (workers ?? []).filter { $0.clearedAt == nil }.sorted { ($0.updatedAt ?? .distantPast) > ($1.updatedAt ?? .distantPast) }
        List {
            section("Working and waiting", shown.filter { !$0.isOver })
            section("Finished", shown.filter(\.isOver))
        }
        .overlay {
            if shown.isEmpty {
                if let problem, workers == nil {
                    ContentUnavailableView("Workers can't be read now", systemImage: "wifi.exclamationmark", description: Text(problem))
                } else if workers == nil {
                    ProgressView()
                } else {
                    ContentUnavailableView("No workers", systemImage: "person.2", description: Text("Ask the coordinator for something and it starts them."))
                }
            }
        }
        .task(id: live.revision("project:\(project)")) { await read() }
        .refreshable { await read() }
    }

    private func read() async {
        do { workers = try await live.client.workers(project: project) } catch { if !Task.isCancelled { problem = error.localizedDescription } }
    }

    @ViewBuilder private func section(_ title: String, _ list: [Worker]) -> some View {
        if !list.isEmpty {
            Section(title) {
                ForEach(list) { w in
                    NavigationLink(value: Place.worker(id: w.id, title: w.title, project: project)) {
                        HStack(spacing: 12) {
                            ToneDot(tone: w.tone)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(w.title).lineLimit(2)
                                Text([w.state.label, w.stateNote].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · "))
                                    .font(.footnote).foregroundStyle(.secondary).lineLimit(1)
                            }
                        }
                    }
                }
            }
        }
    }
}

extension Worker {
    var tone: Tone {
        switch state {
        case .running: return .busy
        case .needsDecision, .blocked: return .needsYou
        case .inReview, .done: return .ready
        case .failed: return .failed
        case .queued, .paused: return .parked
        case .cancelled, .unknown: return .idle
        }
    }
}

extension Worker.State {
    /// The app's words (app/GLOSSARY.md, app/src/util.ts).
    var label: String {
        switch self {
        case .queued: return "Queued"
        case .running: return "Running"
        case .needsDecision: return "Needs decision"
        case .blocked: return "Blocked"
        case .paused: return "Paused"
        case .inReview: return "In review"
        case .done: return "Done"
        case .failed: return "Failed"
        case .cancelled: return "Cancelled"
        case .unknown: return "Unknown"
        }
    }
}
