import QuarkKit
import QuarkUI
import SwiftUI

/// Where a list row leads.
enum Place: Hashable {
    case project(String)
    case worker(id: String, title: String, project: String)
    case decision(String)
}

struct MainView: View {
    @Environment(LiveQuark.self) private var live

    var body: some View {
        TabView {
            Tab("Needs you", systemImage: "tray.full") { Screen { NeedsYouView() } }
                .badge(live.attention.count)
            Tab("Projects", systemImage: "square.stack.3d.up") { Screen { ProjectsView() } }
            Tab("Activity", systemImage: "waveform.path.ecg") { Screen { ActivityView() } }
        }
        .tabViewStyle(.sidebarAdaptable)
    }
}

/// One tab: its own navigation, the connection at the top and how it is doing.
private struct Screen<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        NavigationStack {
            content
                .toolbar { ToolbarItem(placement: .topBarLeading) { ConnectionMenu() } }
                .withPlaces()
                .withStatus()
        }
    }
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
            case let .offline(why): row("\(why)\(age)", icon: "wifi.exclamationmark")
            case .signedOut:
                row("You are signed out.", icon: "person.crop.circle.badge.xmark") { Button("Sign in") { isSigningIn = true } }
            }
        }
        .sheet(isPresented: $isSigningIn) { NavigationStack { SignInView(address: live.home.control) } }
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
                    if home.id == live.home.id { Label(home.org.name, systemImage: "checkmark") } else { Text(home.org.name) }
                    Text(home.host)
                }
            }
            Divider()
            Button("Add connection", systemImage: "plus") { isAdding = true }
            Button("Sign out of \(live.home.host)", systemImage: "rectangle.portrait.and.arrow.right", role: .destructive) { isLeaving = true }
        } label: {
            HStack(spacing: 4) {
                Image("QuarkMark").resizable().frame(width: 20, height: 20)
                Text(live.home.org.name).lineLimit(1).truncationMode(.tail).frame(maxWidth: 160)
                Image(systemName: "chevron.down").imageScale(.small).foregroundStyle(.secondary)
            }
            .font(.subheadline.weight(.medium))
        }
        .accessibilityLabel("Connection: \(live.home.org.name). Switch connection")
        .accessibilityIdentifier("connection")
        .sheet(isPresented: $isAdding) {
            NavigationStack {
                SignInView().toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { isAdding = false } } }
            }
        }
        .confirmationDialog("Sign out of \(live.home.host)?", isPresented: $isLeaving, titleVisibility: .visible) {
            Button("Sign out", role: .destructive) { Task { await model.signOut(live.home.control) } }
        } message: {
            Text(live.outbox.items.isEmpty ? "Your projects stay as they are." : "What you sent and has not arrived yet is dropped.")
        }
    }
}
