import QuarkKit
import QuarkUI
import SwiftUI

/// Where a list row leads.
enum Place: Hashable {
    case project(String)
    case worker(id: String, title: String, project: String)
    case decision(String)
    case pullRequest(id: String, title: String, project: String)
    case artifact(slug: String, title: String, project: String)

    /// Where one of the desktop app's own links leads (app/src/nav.ts), as far as this app shows it.
    init?(link: String, title: String, project: String) {
        let parts = link.drop { $0 == "#" || $0 == "/" }.split(separator: "/").map { String($0).removingPercentEncoding ?? String($0) }
        switch (parts.first, parts.count) {
        case ("t", 2): self = .worker(id: parts[1], title: title, project: project)
        case ("pr", 2): self = .pullRequest(id: parts[1], title: title, project: project)
        case ("inbox", 2): self = .decision(parts[1])
        case ("p", 2): self = .project(parts[1])
        case ("p", 4) where parts[2] == "decisions": self = .decision(parts[3])
        case ("p", 4) where parts[2] == "prs": self = .pullRequest(id: parts[3], title: title, project: parts[1])
        case ("p", 4) where parts[2] == "a" || parts[2] == "library": self = .artifact(slug: parts[3], title: title, project: parts[1])
        default: return nil
        }
    }

    /// Where what waits on the person is dealt with.
    init(_ item: AttentionItem) {
        switch item.kind {
        case .decision: self = .decision(item.targetId)
        case .worker: self = .worker(id: item.targetId, title: item.title, project: item.projectId)
        case .pullRequest: self = .pullRequest(id: item.targetId, title: item.title, project: item.projectId)
        case .unknown: self = .project(item.projectId)
        }
    }

    /// What an activity moment is about, else its Project.
    init(_ entry: ActivityEntry) {
        if let d = entry.ref(.decision) {
            self = .decision(d.id)
        } else if let pr = entry.ref(.pullRequest), !pr.id.hasPrefix("http") {
            self = .pullRequest(id: pr.id, title: pr.label, project: entry.projectId)
        } else if let t = entry.actor.taskId ?? entry.ref(.task)?.id {
            self = .worker(id: t, title: entry.ref(.task)?.label ?? entry.actor.name ?? "Worker", project: entry.projectId)
        } else {
            self = .project(entry.projectId)
        }
    }
}

struct MainView: View {
    @Environment(AppModel.self) private var model
    @Environment(LiveQuark.self) private var live
    @State private var shown = Shown.needsYou
    @State private var needsYou: [Place] = []

    private enum Shown { case needsYou, projects, activity }

    var body: some View {
        TabView(selection: $shown) {
            Tab("Needs you", systemImage: "tray.full", value: Shown.needsYou) { Screen(path: $needsYou) { NeedsYouView() } }
                .badge(live.attention.count)
            Tab("Projects", systemImage: "square.stack.3d.up", value: Shown.projects) { Own { ProjectsView() } }
            Tab("Activity", systemImage: "waveform.path.ecg", value: Shown.activity) { Own { ActivityView() } }
        }
        .tabViewStyle(.sidebarAdaptable)
        // A notification was tapped: over whatever was open.
        .onChange(of: model.opening, initial: true) { _, place in
            guard let place else { return }
            shown = .needsYou
            needsYou = [place]
            model.opening = nil
        }
    }
}

/// One tab: its own navigation, the connection at the top and how it is doing.
private struct Screen<Content: View>: View {
    @Binding var path: [Place]
    @ViewBuilder var content: Content

    var body: some View {
        NavigationStack(path: $path) {
            content
                .toolbar { ToolbarItem(placement: .topBarLeading) { ConnectionMenu() } }
                .withPlaces()
                .withStatus()
        }
    }
}

/// A tab only the person navigates.
private struct Own<Content: View>: View {
    @State private var path: [Place] = []
    @ViewBuilder var content: Content

    var body: some View { Screen(path: $path) { content } }
}

extension View {
    /// Opens a `Place` from anywhere in a stack.
    func withPlaces() -> some View {
        navigationDestination(for: Place.self) { place in
            Group {
                switch place {
                case let .project(id): ProjectView(id: id)
                case let .worker(id, title, project): WorkerView(id: id, title: title, project: project)
                case let .decision(id): DecisionView(id: id)
                case let .artifact(slug, title, project): ArtifactView(slug: slug, title: title, project: project)
                case let .pullRequest(id, title, project): PullRequestView(id: id, title: title, project: project)
                }
            }
            .withStatus()
        }
    }

    /// The line that says the screen is not live, and what to do about it.
    func withStatus() -> some View { safeAreaInset(edge: .top, spacing: 0) { StatusLine() } }
}

private struct StatusLine: View {
    @Environment(AppModel.self) private var model
    @Environment(LiveQuark.self) private var live
    @State private var isSigningIn = false

    var body: some View {
        Group {
            if live.isHeld {
                row("Signing in…", busy: true)
            } else {
                switch live.phase {
                case .live, .empty: EmptyView()
                case .connecting:
                    if live.readAt == nil { EmptyView() } else { row("Updating…", busy: true) }
                case .waking: row("Quark is waking. This can take a minute.", busy: true)
                case .asleep:
                    if live.outbox.isWaking {
                        row("Waking Quark for what you sent…", busy: true)
                    } else {
                        row(live.wakeError.map { "Quark did not wake: \($0)" } ?? "Quark is asleep\(age)", icon: "moon.zzz") {
                            Button("Wake") { Task { await live.wake() } }
                        }
                    }
                case let .offline(why):
                    row("\(why)\(age)" + (live.home.isOnTailnet ? " · Check that Tailscale is on" : ""), icon: "wifi.exclamationmark")
                case .signedOut:
                    row(live.home.isDirect ? "This \(UIDevice.current.model) is not signed in to this Quark." : "You are signed out.", icon: "person.crop.circle.badge.xmark") { Button("Sign in") { isSigningIn = true } }
                }
            }
        }
        .sheet(isPresented: $isSigningIn) { NavigationStack { SignInView(again: live.home) } }
    }

    /// " · as of 5 min. ago", when what is on screen is not current.
    private var age: String { live.readAt.map { " · as of \(ago($0))" } ?? "" }

    private func row<Action: View>(_ text: String, icon: String? = nil, busy: Bool = false,
                                   @ViewBuilder action: () -> Action = { EmptyView() }) -> some View {
        HStack(spacing: 10) {
            if busy { ProgressView().controlSize(.small) }
            if let icon { Image(systemName: icon).foregroundStyle(.secondary).accessibilityHidden(true) }
            Text(text).font(.subheadline).lineLimit(3).frame(maxWidth: .infinity, alignment: .leading)
            action().buttonStyle(.bordered).controlSize(.small)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        // Not up into the title above it.
        .background(.bar, ignoresSafeAreaEdges: .horizontal)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("status-line")
    }
}

/// The connection shown now; opens the list of them.
private struct ConnectionMenu: View {
    @Environment(AppModel.self) private var model
    @Environment(LiveQuark.self) private var live
    @State private var isAdding = false
    @State private var isLeaving = false

    var body: some View {
        Menu {
            ForEach(model.homes) { home in
                Button { model.open(home) } label: {
                    if home.id == live.home.id { Label(home.name, systemImage: "checkmark") } else { Text(home.name) }
                    Text(home.host)
                }
            }
            Divider()
            Button("Add connection", systemImage: "plus") { isAdding = true }
            if live.home.isDirect {
                Button("Remove \(live.home.name)", systemImage: "trash", role: .destructive) { isLeaving = true }
            } else {
                Button("Sign out of \(live.home.host)", systemImage: "rectangle.portrait.and.arrow.right", role: .destructive) { isLeaving = true }
            }
        } label: {
            HStack(spacing: 4) {
                Image("QuarkMark").resizable().frame(width: 20, height: 20)
                Text(live.home.name).lineLimit(1).truncationMode(.tail).frame(maxWidth: 160)
                Image(systemName: "chevron.down").imageScale(.small).foregroundStyle(.secondary)
            }
            .font(.subheadline.weight(.medium))
        }
        .accessibilityLabel("Connection: \(live.home.name). Switch connection")
        .accessibilityIdentifier("connection")
        .sheet(isPresented: $isAdding) {
            NavigationStack {
                SignInView().toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { isAdding = false } } }
            }
        }
        .confirmationDialog(live.home.isDirect ? "Remove \(live.home.name) from this \(UIDevice.current.model)?" : "Sign out of \(live.home.host)?",
                            isPresented: $isLeaving, titleVisibility: .visible) {
            if live.home.isDirect {
                Button("Remove", role: .destructive) { model.forget([live.home]) }
            } else {
                Button("Sign out", role: .destructive) { Task { await model.signOut(live.home.control) } }
            }
        } message: {
            Text(live.outbox.items.isEmpty ? "Your projects stay as they are." : "What you sent and has not arrived yet is dropped.")
        }
    }
}
