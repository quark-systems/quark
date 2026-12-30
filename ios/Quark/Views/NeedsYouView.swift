import QuarkKit
import QuarkUI
import SwiftUI

/// Everything that waits on the person, oldest first.
struct NeedsYouView: View {
    @Environment(AppModel.self) private var model
    @Environment(LiveQuark.self) private var live
    /// One Project's only, over that Project.
    var project: String?

    private var items: [AttentionItem] { live.attention.filter { project == nil || $0.projectId == project } }

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 12) {
                if project == nil, model.notifications.isOffered { NotificationOffer(notifications: model.notifications) }
                ForEach(items) { AttentionCard(item: $0, showsProject: project == nil) }
            }
            .padding(16)
            .frame(maxWidth: 720)
            .frame(maxWidth: .infinity)
        }
        .overlay {
            if items.isEmpty, project != nil || !model.notifications.isOffered {
                if live.phase == .empty {
                    NoProjects()
                } else if live.readAt == nil {
                    if live.phase == .connecting { ProgressView() }
                } else {
                    ContentUnavailableView("Nothing needs you", systemImage: "checkmark.circle", description: Text("Questions and failed work show here."))
                }
            }
        }
        .refreshable { await live.readAll() }
        .navigationTitle("Needs you")
    }
}

/// Asks once, where the person sees what they would be told about.
private struct NotificationOffer: View {
    let notifications: Notifications

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Label("Get notified when something needs you", systemImage: "bell.badge").font(.headline)
            Text("You can answer from the lock screen. Only this device can read what a notification says.")
                .font(.subheadline).foregroundStyle(.secondary)
            HStack {
                Button("Turn on") { Task { await notifications.turnOn() } }.buttonStyle(.borderedProminent)
                Button("Not now") { notifications.decline() }.buttonStyle(.bordered)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(16)
        .background(.background.secondary, in: .rect(cornerRadius: 16))
        .accessibilityElement(children: .contain)
    }
}

struct NoProjects: View {
    var body: some View {
        ContentUnavailableView("No projects yet", systemImage: "square.stack.3d.up", description: Text("Create your first project in Quark on a computer. It shows here."))
    }
}

private struct AttentionCard: View {
    @Environment(LiveQuark.self) private var live
    let item: AttentionItem
    let showsProject: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            NavigationLink(value: Place(item)) {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        if showsProject { ProjectLabel(id: item.projectId, fallback: item.projectName) }
                        Text([showsProject ? "·" : nil, item.kind.label, item.sinceDate.map { "· \(ago($0))" }].compactMap { $0 }.joined(separator: " "))
                            .lineLimit(1).layoutPriority(1)
                        Spacer(minLength: 0)
                        Image(systemName: "chevron.right").imageScale(.small)
                    }
                    .font(.footnote).foregroundStyle(.secondary)
                    if let team = live.decision(item.targetId)?.brief?.team {
                        Text("From the \(live.project(team)?.name ?? "team") team").font(.footnote).foregroundStyle(.secondary)
                    }
                    Text(Prose.inline(item.title)).font(.headline).multilineTextAlignment(.leading).lineLimit(6)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            if let d = live.decision(item.targetId) { DecisionAnswer(decision: d, isCompact: true) }
        }
        .padding(16)
        .background(.background.secondary, in: .rect(cornerRadius: 16))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("needs-you-\(item.targetId)")
    }
}

/// A decision's options as buttons, or how the answer is doing.
struct DecisionAnswer: View {
    @Environment(LiveQuark.self) private var live
    let decision: Decision
    /// On a card: labels only.
    var isCompact = false
    @State private var notSent = false

    var body: some View {
        if let item = live.answer(to: decision.id) {
            VStack(alignment: .leading, spacing: 6) {
                Text("You answered: \(item.out.text)").font(.subheadline).lineLimit(isCompact ? 3 : nil)
                Sending(item: item)
            }
        } else {
            VStack(spacing: 8) {
                if notSent { Text("Your answer was not sent.").font(.footnote).foregroundStyle(.red) }
                ForEach(decision.options, id: \.label) { option in
                    let picked = decision.isRecommended(option)
                    Button {
                        if live.send(.decision(decision.id), option.label) == nil { notSent = true }
                    } label: {
                        VStack(alignment: .leading, spacing: 3) {
                            HStack {
                                Text(option.label).fontWeight(.semibold).multilineTextAlignment(.leading)
                                Spacer(minLength: 8)
                                if picked { Text("Recommended").font(.caption) }
                            }
                            if !isCompact, let c = option.consequence, !c.isEmpty {
                                Text(c).font(.footnote).multilineTextAlignment(.leading).opacity(0.85)
                            }
                        }
                        .frame(maxWidth: .infinity, minHeight: 28, alignment: .leading)
                    }
                    .buttonStyle(.bordered)
                    .tint(picked ? .purple : nil)
                }
            }
        }
    }
}

/// One decision: the question, what informs it, and the answer.
struct DecisionView: View {
    @Environment(LiveQuark.self) private var live
    let id: String
    @State private var read: Decision?
    @State private var problem: String?

    private var decision: Decision? { live.decision(id) ?? read }

    var body: some View {
        ScrollView {
            if let d = decision {
                VStack(alignment: .leading, spacing: 18) {
                    HStack { ProjectLabel(id: d.projectId); Text("· D-\(String(d.number))") }.font(.subheadline).foregroundStyle(.secondary)
                    Text(Prose.inline(d.question)).font(.title2.bold()).textSelection(.enabled)
                    if let c = d.brief?.context, !c.isEmpty { Prose(text: c) }
                    if let why = d.brief?.recommendedWhy, !why.isEmpty {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Why \(d.brief?.recommended ?? "this")").font(.subheadline.weight(.semibold)).foregroundStyle(.purple)
                            Prose(text: why)
                        }
                    }
                    ForEach(Array((d.brief?.evidence ?? []).enumerated()), id: \.offset) { _, e in
                        // Only a web page: a link an agent wrote opens nothing else.
                        if let url = e.url.flatMap(URL.init(string:)), url.scheme == "https" {
                            Link(destination: url) { Label(e.label, systemImage: "link") }
                        } else {
                            Label(e.label, systemImage: "doc.text")
                        }
                    }
                    if d.state == .open {
                        DecisionAnswer(decision: d)
                    } else if let a = d.answer {
                        Label("\(d.answeredBy ?? "Someone") answered: \(a)", systemImage: "checkmark.circle")
                    }
                }
                .padding(16)
                .frame(maxWidth: 720)
                .frame(maxWidth: .infinity)
            }
        }
        .overlay {
            if decision == nil {
                if let problem { ContentUnavailableView("This decision can't be shown", systemImage: "questionmark.bubble", description: Text(problem)) } else { ProgressView() }
            }
        }
        .safeAreaInset(edge: .bottom) {
            if decision?.state == .open, live.answer(to: id) == nil {
                Composer(prompt: "Answer in your own words") { live.send(.decision(id), $0) != nil }
            }
        }
        .navigationTitle("Decision")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: live.attention.contains { $0.targetId == id }) {
            do { read = try await live.client.decision(id) } catch { problem = error.localizedDescription }
        }
    }
}
