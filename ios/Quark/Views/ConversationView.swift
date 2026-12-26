import QuarkKit
import QuarkUI
import SwiftUI

/// A coordinator's or worker's conversation, and the box to write to it.
struct ConversationView: View {
    @Environment(LiveQuark.self) private var live
    let of: Conversation
    @State private var items: [TranscriptItem] = []
    @State private var sent: [SentMessage] = []
    @State private var isRead = false
    @State private var epoch: Int?
    @State private var problem: String?

    init(of: Conversation) { self.of = of }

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
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                ForEach(Turn.group(items)) { TurnView(turn: $0) }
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
        .scrollDismissesKeyboard(.interactively)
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
            Composer(prompt: prompt) { live.send(target, $0) }
        }
        .task(id: live.revision(key)) { await read() }
    }

    private var prompt: String {
        if case .coordinator = of { return "Message the coordinator" } else { return "Message this worker" }
    }

    /// The newest entries first time, then what came since.
    private func read() async {
        do {
            let client = try await live.client
            let now = live.epoch
            if epoch != now {
                items = []
                sent = []
                epoch = now
            }
            var more = true
            while more {
                let last = items.last?.id
                let page = try await client.conversation(of, after: last)
                if Task.isCancelled { return }
                items += page.filter { $0.id > last ?? .min }
                more = last != nil && page.count == 200
            }
            if case let .coordinator(p) = of { sent = (try? await client.sentMessages(project: p)) ?? [] }
            isRead = true
            problem = nil
        } catch {
            if !Task.isCancelled { problem = error.localizedDescription }
        }
    }
}

/// What the conversation shows as one thing: a message, or a run of an agent's steps.
struct Turn: Identifiable, Equatable {
    enum Kind: Equatable { case said(TranscriptItem), steps([TranscriptItem]) }
    var kind: Kind
    var id: Int64 {
        switch kind {
        case let .said(i): return i.id
        case let .steps(s): return s[0].id
        }
    }

    static func group(_ items: [TranscriptItem]) -> [Turn] {
        var out: [Turn] = []
        for i in items {
            switch i.role {
            case .user, .assistant:
                if !i.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { out.append(Turn(kind: .said(i))) }
            case .toolCall, .thinking, .compaction:
                if case let .steps(s) = out.last?.kind { out[out.count - 1].kind = .steps(s + [i]) } else { out.append(Turn(kind: .steps([i]))) }
            // A step's output stays on the computer; the step says what it did.
            case .toolResult, .compactionSummary, .unknown: break
            }
        }
        return out
    }
}

private struct TurnView: View {
    let turn: Turn
    @State private var isOpen = false

    var body: some View {
        switch turn.kind {
        case let .said(i):
            if i.role == .user { Bubble(text: i.text) { EmptyView() } } else { Prose(text: i.text) }
        case let .steps(steps):
            DisclosureGroup(isExpanded: $isOpen) {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(steps) { Text($0.step).lineLimit(4).frame(maxWidth: .infinity, alignment: .leading) }
                }
                .padding(.top, 6)
            } label: {
                Text(steps.count == 1 ? steps[0].step : "\(steps.count) steps · \(steps[steps.count - 1].step)").lineLimit(1)
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
        }
    }
}

extension TranscriptItem {
    var step: String {
        switch role {
        case .thinking: return text.isEmpty ? "Thinking" : text
        case .compaction: return "Made room in its memory"
        default: return tool?.title ?? toolName ?? "A step"
        }
    }
}

private struct Bubble<Footer: View>: View {
    let text: String
    @ViewBuilder var footer: Footer

    var body: some View {
        VStack(alignment: .trailing, spacing: 4) {
            Text(Prose.inline(text)).textSelection(.enabled)
                .padding(.horizontal, 14).padding(.vertical, 10)
                .background(.blue.opacity(0.18), in: .rect(cornerRadius: 18))
            footer.font(.footnote)
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 48)
    }
}

/// One worker: its conversation, and stopping it.
struct WorkerView: View {
    @Environment(LiveQuark.self) private var live
    let id: String
    let title: String
    let project: String
    @State private var worker: Worker?
    @State private var problem: String?
    @State private var isCancelling = false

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
                            Text([w.state.label, w.stateNote].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")).lineLimit(1)
                        }
                    }
                    .font(.footnote).foregroundStyle(.secondary)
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
                Text("It stops. Its working copy is kept, and Relaunch on a computer picks it up again.")
            }
            .task(id: live.revision("project:\(project)")) { worker = (try? await live.client.worker(id)) ?? worker }
    }

    /// Stopping something needs it to be running now, so it never waits for a wake.
    private var canStop: Bool { live.phase == .live && worker.map { !$0.isOver } == true }

    private func act(_ f: @escaping (QuarkClient) async throws -> Void) {
        problem = nil
        Task {
            do { try await f(live.client) } catch { problem = error.localizedDescription }
        }
    }
}
