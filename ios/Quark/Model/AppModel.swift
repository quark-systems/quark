import Foundation
import Network
import Observation
import QuarkKit
import UIKit

/// The connections this app has and the one it shows.
@MainActor
@Observable
final class AppModel {
    private struct Saved: Codable {
        var homes: [Home]
        var current: String?
    }

    private(set) var homes: [Home] = []
    private(set) var live: LiveQuark?
    /// The address signed in to last, for the form.
    private(set) var lastAddress = ""

    @ObservationIgnored private let files: Files
    @ObservationIgnored private let cloud: QuarkCloud
    @ObservationIgnored private let network = NWPathMonitor()
    @ObservationIgnored private var isActive = false

    init(files: Files = Files()) {
        self.files = files
        let store = ConnectionStore(dir: files.dir)
        cloud = QuarkCloud(store: store, secrets: defaultSecrets(store: store))
        if let saved = files.read(Saved.self, "homes.json") {
            homes = saved.homes
            if let h = homes.first(where: { $0.id == saved.current }) ?? homes.first { open(h) }
        }
        network.pathUpdateHandler = { [weak self] path in
            guard path.status == .satisfied else { return }
            Task { @MainActor in self?.live?.networkChanged() }
        }
        network.start(queue: .main)
    }

    /// The app came to the front, or left it. Nothing stays connected in the background.
    func setActive(_ active: Bool) {
        isActive = active
        if active { live?.start() } else { live?.stop() }
    }

    func touched() { live?.touched() }

    // ---- signing in ----

    /// Signs in through `authenticate`, which shows the browser, and opens the first org's Projects.
    func signIn(address: String, authenticate: (URL) async throws -> URL) async throws {
        let attempt = try CloudSignIn(address: address)
        lastAddress = address
        let callback = try await authenticate(attempt.startURL(device: "Quark on \(UIDevice.current.model)"))
        try await cloud.finish(attempt, callback: callback)
        try await adopt(attempt.control)
    }

    /// Lists the orgs of a Quark Cloud just signed in to.
    private func adopt(_ control: String) async throws {
        let account = try await cloud.account(control)
        var found: [Home] = []
        for org in account.orgs {
            let runtime = try await cloud.runtime(control, org: org.id, of: account.user.id)
            found.append(Home(control: control, org: org, user: account.user, runtime: runtime))
        }
        guard let first = found.first(where: { $0.runtime != nil }) ?? found.first else {
            throw CloudError.status(404, "you are not in any organization yet. Open Quark Cloud in a browser first")
        }
        homes = homes.filter { $0.isDirect || $0.control != control } + found
        open(found.first { $0.id == live?.home.id } ?? first)
    }

    /// Adds a Quark at its own address and shows it, once it answers there.
    func add(address: String, name: String) async throws {
        let found = try await QuarkAddress.find(address)
        if let why = found.health.tooOldOrNew { throw QuarkAddress.Problem.noAnswer(why) }
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let home = Home(control: found.address.absoluteString, label: name.isEmpty ? nil : name)
        if let i = homes.firstIndex(where: { $0.id == home.id }) { homes[i] = home } else { homes.append(home) }
        open(home)
    }

    func open(_ home: Home) {
        live?.stop()
        let next = LiveQuark(home: home, cloud: cloud, files: files)
        next.onHomeChanged = { [weak self] h in
            guard let self, let i = self.homes.firstIndex(where: { $0.id == h.id }) else { return }
            self.homes[i] = h
            self.save()
        }
        live = next
        save()
        if isActive { next.start() }
    }

    /// Signs this device out of a Quark Cloud and forgets what it showed.
    func signOut(_ control: String) async {
        forget(homes.filter { !$0.isDirect && $0.control == control })
        await cloud.signOut(control)
    }

    /// Takes connections off this device, with what was read from them. Their Projects stay as they are.
    func forget(_ gone: [Home]) {
        let ids = Set(gone.map(\.id))
        if let id = live?.home.id, ids.contains(id) {
            live?.stop()
            live = nil
        }
        homes.removeAll { ids.contains($0.id) }
        for h in gone {
            files.remove(Files.name("cache", h))
            files.remove(Files.name("outbox", h))
        }
        if let next = homes.first, live == nil { open(next) } else { save() }
    }

    private func save() {
        files.write(Saved(homes: homes, current: live?.home.id), "homes.json")
    }

    #if DEBUG
    /// Why the sign-in below failed, shown so that a UI test can say so.
    private(set) var testProblem: String?

    /// UI tests can't use the system sign-in sheet: they come with a one-time code instead.
    func signInForTests() async {
        let env = ProcessInfo.processInfo.environment
        guard let address = env["QUARK_TEST_CLOUD"] else { return }
        forget(homes.filter(\.isDirect))
        for h in homes { await signOut(h.control) }
        do {
            try await signIn(address: address) { start in
                let state = URLComponents(url: start, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "state" }?.value ?? ""
                return URL(string: "quark://signed-in?state=\(state)&code=test")!
            }
        } catch { testProblem = "Test sign-in failed: \(error)" }
    }
    #endif
}
