import QuarkKit
import QuarkUI
import SwiftUI

/// What a coordinator's conversation names but does not hold: its decisions and its workers.
struct Known {
    var decisions: [Decision] = []
    var workers: [Worker] = []
    var project: String?

    func worker(_ name: String) -> Worker? { workers.first { $0.isCalled(name) } }

    /// Reads them only when the conversation names one.
    mutating func read(_ client: QuarkClient, project: String, for turns: [Turn]) async {
        self.project = project
        if turns.contains(where: { $0.made.contains { if case .question = $0 { true } else { false } } }) {
            decisions = (try? await client.decisions(project: project)) ?? decisions
        }
        let names = turns.flatMap { $0.event?.items ?? [] }.compactMap(\.worker)
        if names.contains(where: { worker($0) == nil }) { workers = (try? await client.workers(project: project)) ?? workers }
    }
}

/// One row of a conversation.
struct TalkRow: Identifiable {
    enum Kind {
        case turn(Turn)
        /// Engine messages in a row that the agent had nothing to say about.
        case quiet([Turn])
    }

    var id: Int64
    var kind: Kind
    /// The time to say above it, after a pause.
    var breakBefore: Date?

    static func rows(_ turns: [Turn]) -> [TalkRow] {
        var out: [TalkRow] = []
        var last: Date?
        for t in turns {
            var pause: Date?
            if let at = t.startedAt, let before = last, at.timeIntervalSince(before) >= 3600 || !Calendar.current.isDate(at, inSameDayAs: before) { pause = at }
            last = t.endedAt ?? t.startedAt ?? last
            if t.isQuiet {
                if pause == nil, case let .quiet(earlier)? = out.last?.kind { out[out.count - 1].kind = .quiet(earlier + [t]) } else {
                    out.append(TalkRow(id: t.id, kind: .quiet([t]), breakBefore: pause))
                }
            } else {
                out.append(TalkRow(id: t.id, kind: .turn(t), breakBefore: pause))
            }
        }
        return out
    }
}

struct TimeBreak: View {
    let at: Date
    var body: some View {
        Text(Calendar.current.isDateInToday(at) ? at.formatted(date: .omitted, time: .shortened) : at.formatted(date: .abbreviated, time: .shortened))
            .font(.caption).foregroundStyle(.secondary).frame(maxWidth: .infinity)
    }
}

/// What was said or happened, a line for the work it led to, what that made, and the answer.
struct TurnView: View {
    let turn: Turn
    let isLast: Bool
    var isBrief = false
    let known: Known
    @State private var isShowingWork = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let summary = turn.compacted { CompactedRow(summary: summary) }
            if let item = turn.said { SaidView(text: item.text, isBrief: isBrief, project: known.project) }
            if let event = turn.event { EventCard(event: event, known: known) }
            if turn.isOpen, isWorking { working } else if !turn.work.isEmpty { workLine }
            ForEach(Array(turn.made.enumerated()), id: \.offset) { _, made in MadeCard(made: made, known: known) }
            if let latest = turn.latest { Folded(text: latest.text, lines: isLast ? 24 : 8) }
            ForEach(turn.answer) { Folded(text: $0.text, lines: isLast ? 30 : 10) }
        }
        .sheet(isPresented: $isShowingWork) { WorkSheet(turn: turn) }
    }

    /// Nothing recorded for half an hour: it is not at work, whatever the log says.
    private var isWorking: Bool { isLast && (turn.endedAt.map { Date().timeIntervalSince($0) < 1800 } ?? true) }

    private var workLine: some View {
        Button { isShowingWork = true } label: {
            HStack(spacing: 5) {
                Text(turn.workLine)
                Image(systemName: "chevron.right").imageScale(.small)
            }
            .font(.footnote).foregroundStyle(.secondary).contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityHint("Shows what it did")
    }

    private var working: some View {
        Button { isShowingWork = true } label: {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text(turn.work.last { $0.call.role != .assistant }?.title ?? "Working").lineLimit(1)
                if !turn.work.isEmpty { Image(systemName: "chevron.right").imageScale(.small) }
            }
            .font(.footnote).foregroundStyle(.secondary).contentShape(.rect)
        }
        .buttonStyle(.plain).disabled(turn.work.isEmpty)
    }
}

/// Everything the agent did in a turn, over the conversation instead of in it.
private struct WorkSheet: View {
    @Environment(\.dismiss) private var dismiss
    let turn: Turn

    var body: some View {
        NavigationStack {
            List(turn.work) { step in
                if step.call.role == .assistant {
                    Prose(text: step.call.text)
                } else {
                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        Image(systemName: step.isFailed ? "xmark.circle.fill" : "circle.fill").font(.system(size: step.isFailed ? 11 : 6))
                            .foregroundStyle(step.isFailed ? .red : .secondary).frame(width: 12)
                            .accessibilityLabel(step.isFailed ? "Failed" : "Done")
                        Text(step.title).font(.subheadline).foregroundStyle(.secondary).lineLimit(3)
                    }
                }
            }
            .listStyle(.plain)
            .navigationTitle(turn.workLine)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
        .presentationBackground(Color(.systemBackground)) // glass lets the conversation behind show through its text
    }
}

/// Markdown that shows its start, and the rest when asked: one long message doesn't fill the screen.
struct Folded: View {
    let text: String
    var lines = 12
    @State private var isOpen = false

    /// About how many lines it takes on a phone.
    private var isLong: Bool {
        var n = 0
        for line in text.components(separatedBy: "\n") { n += max(1, (line.count + 44) / 45) }
        return n > lines + 4
    }

    var body: some View {
        if isLong {
            VStack(alignment: .leading, spacing: 6) {
                if isOpen {
                    Prose(text: text)
                } else {
                    Prose(text: text)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(height: CGFloat(lines) * 21, alignment: .top)
                        .clipped()
                        .mask(LinearGradient(stops: [.init(color: .black, location: 0.8), .init(color: .clear, location: 1)], startPoint: .top, endPoint: .bottom))
                        .allowsHitTesting(false)
                }
                Button(isOpen ? "Show less" : "Show all") { isOpen.toggle() }.font(.footnote.weight(.medium))
            }
        } else {
            Prose(text: text)
        }
    }
}

/// What a person sent, with the object it is about and the side chat briefs it carried as cards.
private struct SaidView: View {
    let text: String
    let isBrief: Bool
    let project: String?

    var body: some View {
        let said = SaidMessage(text)
        VStack(alignment: .trailing, spacing: 6) {
            if let about = said.about { aboutCard(about) }
            if !said.body.isEmpty { Bubble(text: said.body, lines: isBrief ? 3 : 10) { EmptyView() } }
            ForEach(Array(said.briefs.enumerated()), id: \.offset) { _, b in
                Card(icon: "bubble.left.and.text.bubble.right", title: b.intent, detail: "From side chat: \(b.chat)") {
                    Text(Prose.inline(b.ask)).lineLimit(4)
                }
            }
        }
    }

    @ViewBuilder private func aboutCard(_ about: SaidMessage.About) -> some View {
        let place = project.flatMap { Place(link: about.link, title: about.title, project: $0) }
        let card = Card(icon: "link", title: about.title, detail: place.map(Self.kind) ?? "Page", isLink: place != nil) { EmptyView() }
        if let place { NavigationLink(value: place) { card }.buttonStyle(.plain) } else { card }
    }

    private static func kind(_ place: Place) -> String {
        switch place {
        case .project: return "Project"
        case .worker: return "Worker"
        case .decision: return "Decision"
        case .pullRequest: return "PR"
        case .artifact: return "Artifact"
        }
    }
}

struct Bubble<Footer: View>: View {
    let text: String
    var lines = 10
    @ViewBuilder var footer: Footer
    @State private var isOpen = false

    var body: some View {
        VStack(alignment: .trailing, spacing: 4) {
            Text(Prose.inline(text)).textSelection(.enabled).lineLimit(isOpen ? nil : lines)
                .padding(.horizontal, 14).padding(.vertical, 10)
                .background(.blue.opacity(0.18), in: .rect(cornerRadius: 18))
            if text.count > lines * 40 || text.components(separatedBy: "\n").count > lines {
                Button(isOpen ? "Show less" : "Show all") { isOpen.toggle() }.font(.footnote.weight(.medium))
            }
            footer.font(.footnote)
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 48)
    }
}

// ---- cards ----

/// The one look of everything in a conversation that nobody said.
struct Card<Content: View>: View {
    var icon: String
    var tone: Tone = .idle
    var title: String
    var detail: String?
    var isLink = false
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                Image(systemName: icon).foregroundStyle(tone == .idle ? .secondary : tone.color).frame(width: 22).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 1) {
                    Text(Prose.inline(title)).font(.subheadline.weight(.medium)).lineLimit(2)
                    if let detail { Text(detail).font(.footnote).foregroundStyle(.secondary).lineLimit(1) }
                }
                Spacer(minLength: 4)
                if isLink { Image(systemName: "chevron.right").imageScale(.small).foregroundStyle(.secondary) }
            }
            content.font(.subheadline)
        }
        .multilineTextAlignment(.leading)
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.background.secondary, in: .rect(cornerRadius: 12))
        .contentShape(.rect)
    }
}

/// What the engine told the agent. The whole of it opens over the conversation.
private struct EventCard: View {
    let event: EngineEvent
    let known: Known
    @State private var isOpen = false

    private var isWhole: Bool { event.items.isEmpty && event.body == nil }

    var body: some View {
        Button { isOpen = true } label: {
            Card(icon: event.icon, tone: event.tone, title: title, detail: detail, isLink: !isWhole) {
                if event.kind == .memory, let body = event.body {
                    Text(Prose.inline(body)).foregroundStyle(.secondary).lineLimit(3)
                } else if event.items.count > 1 {
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(Array(event.items.prefix(3).enumerated()), id: \.offset) { _, item in line(item) }
                        if event.items.count > 3 { Text("\(event.items.count - 3) more").font(.footnote).foregroundStyle(.secondary) }
                    }
                }
            }
        }
        .buttonStyle(.plain)
        .allowsHitTesting(!isWhole)
        .sheet(isPresented: $isOpen) { EventSheet(events: [event], known: known) }
    }

    /// One thing reads on the card itself: its worker, else what it says.
    private var title: String {
        guard event.items.count == 1, let i = event.items.first else { return event.title }
        return i.worker.map { known.worker($0)?.title ?? $0 } ?? i.text
    }

    private var detail: String? {
        guard event.items.count == 1, let i = event.items.first else { return event.detail }
        return i.worker == nil || i.text.isEmpty ? i.label : "\(i.label) · \(i.text.components(separatedBy: "\n")[0])"
    }

    private func line(_ i: EngineEvent.Item) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            ToneDot(tone: i.tone)
            Text("\(Text(i.label).fontWeight(.medium)) \(i.worker.map { known.worker($0)?.title ?? $0 } ?? i.text)").lineLimit(1)
        }
        .font(.footnote)
    }
}

extension EngineEvent {
    var icon: String {
        switch kind {
        case .wake: return "bolt"
        case .job: return "terminal"
        case .note: return "gearshape"
        case .memory: return "brain"
        case .command: return "text.badge.checkmark"
        case .warning: return "exclamationmark.triangle"
        }
    }
}

/// Engine messages nobody had to say anything about, in one line.
struct QuietRow: View {
    let turns: [Turn]
    let known: Known
    @State private var isOpen = false

    var body: some View {
        let events = turns.compactMap(\.event)
        if events.count == 1 { EventCard(event: events[0], known: known) } else {
            Button { isOpen = true } label: {
                Card(icon: "bolt", tone: events.contains { $0.tone == .failed } ? .failed : .idle, title: "\(events.count) updates",
                     detail: events.suffix(3).map { $0.items.first?.label ?? $0.title }.joined(separator: " · "), isLink: true) { EmptyView() }
            }
            .buttonStyle(.plain)
            .sheet(isPresented: $isOpen) { EventSheet(events: events, known: known) }
        }
    }
}

private struct EventSheet: View {
    @Environment(\.dismiss) private var dismiss
    let events: [EngineEvent]
    let known: Known

    var body: some View {
        NavigationStack {
            List {
                ForEach(Array(events.enumerated()), id: \.offset) { _, event in
                    Section {
                        if event.items.isEmpty {
                            if let body = event.body {
                                if event.kind == .job {
                                    Text(body).font(.system(.footnote, design: .monospaced)).textSelection(.enabled)
                                } else {
                                    Prose(text: body)
                                }
                            }
                        }
                        ForEach(Array(event.items.enumerated()), id: \.offset) { _, item in row(item) }
                    } header: {
                        VStack(alignment: .leading, spacing: 2) {
                            Label(event.title, systemImage: event.icon).lineLimit(3)
                            if let d = event.detail { Text(d).font(.footnote) }
                        }
                        .textCase(nil)
                    }
                }
            }
            .navigationTitle(events.count == 1 ? "Update" : "\(events.count) updates")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .withPlaces()
        }
        .presentationDetents([.medium, .large])
        .presentationBackground(Color(.systemBackground)) // glass lets the conversation behind show through its text
    }

    @ViewBuilder private func row(_ i: EngineEvent.Item) -> some View {
        let worker = i.worker.flatMap(known.worker)
        let content = VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) { ToneDot(tone: i.tone); Text(i.label).font(.footnote).foregroundStyle(.secondary) }
            if let name = i.worker { Text(worker?.title ?? name).fontWeight(.medium) }
            if !i.text.isEmpty { Text(Prose.inline(i.text)).font(.subheadline) }
        }
        if let w = worker { NavigationLink(value: Place.worker(id: w.id, title: w.title, project: w.projectId)) { content } } else { content }
    }
}

/// What the coordinator made in a turn.
private struct MadeCard: View {
    @Environment(LiveQuark.self) private var live
    let made: Made
    let known: Known

    var body: some View {
        switch made {
        case let .question(number, text, context, options, recommended):
            question(number, text, context, options, recommended)
        case let .artifact(slug, title, kind, version):
            let card = Card(icon: Self.icon(kind), title: title, detail: "\(Artifact.label(kind)) · version \(version)", isLink: known.project != nil) { EmptyView() }
            if let p = known.project { NavigationLink(value: Place.artifact(slug: slug, title: title, project: p)) { card }.buttonStyle(.plain) } else { card }
        case let .worker(title, line):
            Card(icon: "person", title: title, detail: line) { EmptyView() }
        case let .memory(text, change):
            Card(icon: "brain", title: change) { Folded(text: text, lines: 4).foregroundStyle(.secondary) }
        case let .plan(title):
            Card(icon: "arrow.triangle.branch", title: title, detail: "Review it in Quark on a computer") { EmptyView() }
        }
    }

    static func icon(_ kind: String) -> String {
        ["doc": "doc.text", "page": "safari", "diagram": "point.3.connected.trianglepath.dotted", "image": "photo", "data": "tablecells"][kind] ?? "doc"
    }

    /// Answered in place while it is open.
    @ViewBuilder private func question(_ number: Int64?, _ text: String, _ context: String?, _ options: [String], _ recommended: String?) -> some View {
        let open = known.project.flatMap { p in number.flatMap { live.decision($0, project: p) } }
        let filed = open ?? known.decisions.last { number == nil ? $0.question == text : $0.number == number }
        let tag = number.map { "Decision D-\($0)" } ?? "Decision"
        VStack(alignment: .leading, spacing: 10) {
            let head = Card(icon: "questionmark.bubble", tone: open == nil ? .idle : .needsYou, title: filed?.question ?? text, detail: tag, isLink: filed != nil) {
                if let open {
                    if let context, !context.isEmpty { Text(Prose.inline(context)).foregroundStyle(.secondary).lineLimit(3) }
                    // Its buttons follow, outside the link.
                    if open.options.isEmpty { Text("Open it to answer").foregroundStyle(.secondary) }
                } else if let answer = filed?.answer {
                    Label(answer, systemImage: "checkmark").foregroundStyle(.secondary).lineLimit(2)
                } else if !options.isEmpty {
                    Text(options.map { $0 == recommended ? "\($0) (recommended)" : $0 }.joined(separator: " · ")).foregroundStyle(.secondary).lineLimit(3)
                }
            }
            if let filed { NavigationLink(value: Place.decision(filed.id)) { head }.buttonStyle(.plain) } else { head }
            if let open { DecisionAnswer(decision: open, isCompact: true) }
        }
    }
}

/// Where the harness replaced the conversation with a summary.
private struct CompactedRow: View {
    let summary: String
    @State private var isOpen = false

    var body: some View {
        Button { isOpen = true } label: {
            HStack(spacing: 8) {
                Image(systemName: "arrow.down.right.and.arrow.up.left").imageScale(.small)
                Text("Conversation compacted")
                if !summary.isEmpty { Image(systemName: "chevron.right").imageScale(.small) }
            }
            .font(.footnote).foregroundStyle(.secondary).frame(maxWidth: .infinity)
        }
        .buttonStyle(.plain).disabled(summary.isEmpty)
        .sheet(isPresented: $isOpen) {
            NavigationStack {
                ScrollView { Prose(text: summary).padding(16) }
                    .navigationTitle("Summary").navigationBarTitleDisplayMode(.inline)
                    .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { isOpen = false } } }
            }
        }
    }
}
