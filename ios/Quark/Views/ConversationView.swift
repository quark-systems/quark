import QuarkKit
import QuarkUI
import SwiftUI

/// A coordinator's or worker's conversation, and the box to write to it: what was said and what
/// came of it, with the work between folded into a line that opens beside it.
struct ConversationView: View {
    @Environment(LiveQuark.self) private var live
    let of: Conversation
    @State private var items: [TranscriptItem] = []
    @State private var sent: [SentMessage] = []
    @State private var isRead = false
    @State private var hasEarlier = false
    @State private var epoch: Int?
    @State private var problem: String?
    @State private var known = Known()
    @State private var position = ScrollPosition(edge: .bottom)
    @State private var isAway = false

    init(of: Conversation) { self.of = of }

    /// Entries read at first, and with "Earlier messages": all quarkd gives at once.
    private static let page = 300, most = 1000

    private var key: String {
        switch of {
        case let .coordinator(p): return "chat:\(p)"
        case let .worker(w): return "worker:\(w)"
        }
    }

    private var target: Outgoing.Target {
        switch of {
        case let .coordinator(p): return .coordinator(project: p)
        case let .worker(w): return .worker(w)
        }
    }

    /// Messages quarkd has that the conversation does not show yet.
    private var waiting: [SentMessage] {
        let shown = Set(items.compactMap(\.messageId))
        return sent.filter { $0.entryId == nil && !shown.contains($0.id) && $0.state != .cancelled && $0.state != .sent }
    }

    var body: some View {
        let turns = Turn.group(items)
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 18) {
                if hasEarlier {
                    Button("Earlier messages") { Task { await read(earlier: true) } }
                        .font(.footnote).frame(maxWidth: .infinity)
                }
                ForEach(TalkRow.rows(turns)) { row in
                    if let at = row.breakBefore { TimeBreak(at: at) }
                    switch row.kind {
                    case let .quiet(turns): QuietRow(turns: turns, known: known)
                    case let .turn(t): TurnView(turn: t, isLast: t.id == turns.last?.id, isBrief: isBrief(t, turns), known: known)
                    }
                }
                ForEach(waiting) { m in
                    Bubble(text: m.text) {
                        Text(m.state == .failed ? m.error ?? "It did not arrive." : m.state == .queued ? "Waits for the current turn to end" : "Sending…")
                            .foregroundStyle(m.state == .failed ? .red : .secondary)
                    }
                }
                ForEach(live.outbox.items.filter { $0.out.target == target }) { item in
                    Bubble(text: item.out.text) { Sending(item: item) }
                }
            }
            .padding(16)
            .frame(maxWidth: 720)
            .frame(maxWidth: .infinity)
        }
        .defaultScrollAnchor(.bottom)
        .scrollPosition($position)
        .onScrollGeometryChange(for: Bool.self) { g in
            g.contentOffset.y + g.containerSize.height < g.contentSize.height - 500
        } action: { _, away in isAway = away }
        .scrollDismissesKeyboard(.interactively)
        .overlay(alignment: .bottomTrailing) {
            if isAway {
                Button { withAnimation { position.scrollTo(edge: .bottom) } } label: {
                    Image(systemName: "arrow.down").font(.body.weight(.semibold)).frame(width: 40, height: 40)
                }
                .buttonStyle(.plain).background(.regularMaterial, in: .circle).padding(14)
                .accessibilityLabel("Newest message")
            }
        }
        .overlay {
            if items.isEmpty, waiting.isEmpty, !live.outbox.items.contains(where: { $0.out.target == target }) {
                if let problem {
                    ContentUnavailableView("The conversation can't be read now", systemImage: "bubble.left.and.exclamationmark.bubble.right", description: Text(problem))
                } else if isRead {
                    ContentUnavailableView("Nothing said yet", systemImage: "bubble.left")
                } else {
                    ProgressView()
                }
            }
        }
        .safeAreaInset(edge: .bottom) {
            Composer(prompt: prompt) {
                let sent = live.send(target, $0)
                if sent != nil { position.scrollTo(edge: .bottom) }
                return sent != nil
            }
        }
        .task(id: revision) { await read() }
    }

    /// A question of the coordinator's is answered in its project, not in its conversation.
    private var revision: Int {
        if case let .coordinator(p) = of { return live.revision(key) + live.revision("project:\(p)") }
        return live.revision(key)
    }

    private var prompt: String {
        if case .coordinator = of { return "Message the coordinator" } else { return "Message this worker" }
    }

    /// A worker's first message is its instructions: long, and rarely what one came for.
    private func isBrief(_ t: Turn, _ all: [Turn]) -> Bool {
        if case .worker = of { return !hasEarlier && t.id == all.first?.id } else { return false }
    }

    /// The newest entries first time, then what came since.
    private func read(earlier: Bool = false) async {
        do {
            let client = try await live.client
            let now = live.epoch
            if epoch != now {
                items = []
                sent = []
                known = Known()
                epoch = now
            }
            if items.isEmpty || earlier {
                let page = try await client.conversation(of, limit: earlier ? Self.most : Self.page)
                if Task.isCancelled { return }
                items = page
                hasEarlier = !earlier && page.count == Self.page
            } else {
                var more = true
                while more {
                    let last = items.last?.id ?? 0
                    let page = try await client.conversation(of, after: last)
                    if Task.isCancelled { return }
                    items += page.filter { $0.id > last }
                    more = page.count == 200
                }
            }
            if case let .coordinator(p) = of {
                sent = (try? await client.sentMessages(project: p)) ?? []
                var next = known
                await next.read(client, project: p, for: Turn.group(items))
                known = next
            }
            isRead = true
            problem = nil
        } catch {
            if !Task.isCancelled { problem = error.localizedDescription }
        }
    }
}

/// One worker: its conversation, stopping it, and starting it again.
struct WorkerView: View {
    @Environment(LiveQuark.self) private var live
    let id: String
    let title: String
    let project: String
    @State private var worker: Worker?
    @State private var problem: String?
    @State private var isCancelling = false
    @State private var isRelaunching = false

    var body: some View {
        ConversationView(of: .worker(id))
            .safeAreaInset(edge: .top, spacing: 0) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(worker?.title ?? title).font(.headline).lineLimit(3)
                    HStack(spacing: 6) {
                        ProjectLabel(id: project)
                        if let w = worker {
                            Text("·")
                            ToneDot(tone: w.tone)
                            Text(w.state.label).lineLimit(1)
                        }
                    }
                    .font(.footnote).foregroundStyle(.secondary)
                    if let note = worker?.stateNote, !note.isEmpty {
                        Text(Prose.inline(note)).font(.footnote).foregroundStyle(.secondary).lineLimit(isStopped ? 6 : 1)
                    }
                    if isStopped {
                        Button { relaunch() } label: {
                            if isRelaunching { ProgressView().controlSize(.small) } else { Label("Relaunch", systemImage: "arrow.clockwise") }
                        }
                        .buttonStyle(.bordered).tint(.purple).disabled(isRelaunching || live.phase != .live)
                    }
                    if let problem { Text(problem).font(.footnote).foregroundStyle(.red) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .background(.bar)
            }
            .navigationTitle("Worker")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Menu("Worker actions", systemImage: "ellipsis") {
                        if let url = worker?.pullRequestUrl.flatMap(URL.init(string:)), url.scheme == "https" {
                            Link(destination: url) { Label("Open its PR", systemImage: "arrow.triangle.pull") }
                        }
                        Button("Interrupt", systemImage: "pause") { act { try await $0.interrupt(worker: id) } }
                            .disabled(!canStop)
                        Button("Cancel worker", systemImage: "stop", role: .destructive) { isCancelling = true }
                            .disabled(!canStop)
                    }
                }
            }
            .confirmationDialog("Cancel this worker?", isPresented: $isCancelling, titleVisibility: .visible) {
                Button("Cancel worker", role: .destructive) { act { try await $0.cancel(worker: id) } }
                Button("Keep it", role: .cancel) {}
            } message: {
                Text("It stops. Its working copy is kept, and Relaunch picks it up again.")
            }
            .task(id: live.revision("project:\(project)")) { worker = (try? await live.client.worker(id)) ?? worker }
    }

    /// Stopping something needs it to be running now, so it never waits for a wake.
    private var canStop: Bool { live.phase == .live && worker.map { !$0.isOver } == true }

    /// It waits for someone: a message or starting it again.
    private var isStopped: Bool { worker.map { $0.state == .failed || $0.state == .blocked || $0.state == .cancelled } == true }

    private func relaunch() {
        problem = nil
        isRelaunching = true
        Task {
            do {
                let client = try await live.client
                try await client.relaunch(worker: id)
                worker = (try? await client.worker(id)) ?? worker
            } catch { problem = error.localizedDescription }
            isRelaunching = false
        }
    }

    private func act(_ f: @escaping (QuarkClient) async throws -> Void) {
        problem = nil
        Task {
            do { try await f(live.client) } catch { problem = error.localizedDescription }
        }
    }
}
