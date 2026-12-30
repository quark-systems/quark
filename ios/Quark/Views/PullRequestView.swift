import QuarkKit
import QuarkUI
import SwiftUI

/// One pull request: what is wrong with it, and having it fixed.
struct PullRequestView: View {
    @Environment(LiveQuark.self) private var live
    let id: String
    let title: String
    let project: String
    @State private var pr: PullRequest?
    @State private var problem: String?
    /// The request to fix it, once sent from here.
    @State private var asked: String?
    @State private var notSent = false
    /// The latest message written here. It leaves the request to fix it alone.
    @State private var said: String?
    @State private var isClosing = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 6) {
                    ProjectLabel(id: project)
                    if let pr { Text("· \(pr.repo) #\(String(pr.number))").lineLimit(1).truncationMode(.middle) }
                }
                .font(.subheadline).foregroundStyle(.secondary)
                Text(Prose.inline(pr?.title ?? title)).font(.title2.bold()).textSelection(.enabled)
                if let pr { details(pr) }
                if let problem { Text(problem).font(.footnote).foregroundStyle(.red) }
            }
            .padding(16)
            .frame(maxWidth: 720, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .overlay { if pr == nil, problem == nil { ProgressView() } }
        .safeAreaInset(edge: .bottom) {
            if let pr, pr.isOpen {
                Composer(prompt: pr.taskId == nil ? "Message the coordinator" : "Message its worker") { said = live.send(target(pr), about(pr, $0)); return said != nil }
            }
        }
        .navigationTitle("PR")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if let pr, pr.isOpen {
                ToolbarItem(placement: .primaryAction) {
                    Menu("PR actions", systemImage: "ellipsis") {
                        Button("Close without merging", systemImage: "xmark.circle", role: .destructive) { isClosing = true }
                            .disabled(live.phase != .live)
                    }
                }
            }
        }
        .confirmationDialog("Close this PR without merging it?", isPresented: $isClosing, titleVisibility: .visible) {
            Button("Close without merging", role: .destructive) { close() }
            Button("Keep it open", role: .cancel) {}
        }
        .task(id: live.revision("project:\(project)")) { await read() }
        .refreshable { await read() }
    }

    @ViewBuilder private func details(_ pr: PullRequest) -> some View {
        HStack(spacing: 16) {
            Label(summary(pr), systemImage: icon(pr)).foregroundStyle(color(pr))
            if let url = web(pr.url) { Link(destination: url) { Label("Open the PR", systemImage: "arrow.up.right") } }
        }
        .font(.subheadline)
        if pr.isOpen, pr.hasConflicts {
            Label("It has merge conflicts with \(pr.baseRef ?? "its base branch").", systemImage: "exclamationmark.triangle").foregroundStyle(.red)
        }
        request(pr)
        if let said { delivery(said, pr) }
        if let task = pr.taskId {
            NavigationLink(value: Place.worker(id: task, title: title, project: project)) { Label("Its worker", systemImage: "person") }
        }
        if !pr.checks.isEmpty {
            VStack(alignment: .leading, spacing: 12) {
                Text("Checks").font(.headline)
                ForEach(Array(pr.sortedChecks.enumerated()), id: \.offset) { _, check in row(check) }
            }
        }
    }

    /// The button that has it fixed, or how that request is doing.
    @ViewBuilder private func request(_ pr: PullRequest) -> some View {
        if let asked, live.arrived.contains(asked) || live.outbox.items.contains(where: { $0.id == asked }) {
            delivery(asked, pr)
        } else if let text = pr.fixRequest {
            if notSent { Text("Your request was not sent.").font(.footnote).foregroundStyle(.red) }
            Button {
                asked = live.send(target(pr), text)
                if asked == nil { notSent = true }
            } label: {
                Text(pr.taskId == nil ? "Ask the coordinator to fix it" : "Ask its worker to fix it")
                    .fontWeight(.semibold).frame(maxWidth: .infinity, minHeight: 28)
            }
            .buttonStyle(.borderedProminent).tint(.purple)
        }
    }

    @ViewBuilder private func delivery(_ id: String, _ pr: PullRequest) -> some View {
        if let item = live.outbox.items.first(where: { $0.id == id }) {
            Sending(item: item)
        } else if live.arrived.contains(id) {
            Label(pr.taskId == nil ? "Sent to the coordinator" : "Sent to its worker", systemImage: "checkmark.circle").foregroundStyle(.secondary)
        }
    }

    private func row(_ check: PullRequest.Check) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Circle().fill(check.isFailed ? .red : check.isCancelled ? .secondary : check.status == .pending ? .yellow : check.status == .success ? .green : .secondary)
                .frame(width: 9, height: 9).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(check.name).lineLimit(2)
                Text(check.outcome).font(.footnote).foregroundStyle(.secondary)
            }
            Spacer(minLength: 8)
            if let url = check.detailsUrl.flatMap(web) { Link("Log", destination: url).font(.subheadline) }
        }
    }

    private func target(_ pr: PullRequest) -> Outgoing.Target { pr.taskId.map(Outgoing.Target.worker) ?? .coordinator(project: project) }

    /// A coordinator has many PRs: say which one is meant.
    private func about(_ pr: PullRequest, _ text: String) -> String { pr.taskId == nil ? "About the pull request \(pr.url):\n\n\(text)" : text }

    /// Only a web page: nothing else opens from here.
    private func web(_ address: String) -> URL? { URL(string: address).flatMap { $0.scheme == "https" ? $0 : nil } }

    private func summary(_ pr: PullRequest) -> String {
        switch pr.state {
        case .merged: return "Merged"
        case .closed: return "Closed"
        case .open, .draft, .unknown: break
        }
        switch pr.checksState {
        case .passing: return "Checks passing"
        case .failing: return "Checks failing"
        case .pending: return "Checks running"
        case .cancelled: return "A check was cancelled"
        case .none, .unknown: return "No checks"
        }
    }

    private func icon(_ pr: PullRequest) -> String {
        guard pr.isOpen else { return "arrow.triangle.pull" }
        switch pr.checksState {
        case .passing: return "checkmark.circle"
        case .failing: return "xmark.octagon"
        case .pending: return "clock"
        case .cancelled: return "circle.slash"
        case .none, .unknown: return "minus.circle"
        }
    }

    private func color(_ pr: PullRequest) -> Color {
        guard pr.isOpen else { return .secondary }
        return pr.checksState == .failing ? .red : pr.checksState == .passing ? .green : .secondary
    }

    private func read() async {
        do {
            pr = try await live.client.pullRequest(id)
            problem = nil
        } catch { if !Task.isCancelled, pr == nil { problem = error.localizedDescription } }
    }

    private func close() {
        problem = nil
        Task {
            do {
                try await live.client.close(pullRequest: id)
                await read()
            } catch { problem = error.localizedDescription }
        }
    }
}
