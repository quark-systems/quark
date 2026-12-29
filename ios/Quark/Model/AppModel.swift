import CryptoKit
import Foundation
import Network
import Observation
import QuarkKit
import UIKit
import WidgetKit

/// The connections this app has and the one it shows.
@MainActor
@Observable
final class AppModel {
    /// The app's one: a notification's button may start the app without a window.
    static let shared = AppModel()

    private struct Saved: Codable {
        var homes: [Home]
        var current: String?
    }

    private(set) var homes: [Home] = []
    /// Whether `homes` was read. A silent notification can start the app while the phone is
    /// locked, when it can't be: having none then does not mean signed out.
    private(set) var isLoaded = false
    private(set) var live: LiveQuark?
    /// The address signed in to last, for the form.
    private(set) var lastAddress = ""
    /// What a notification asks to be shown, until it is.
    var opening: Place?
    /// A sign-in code's link, scanned or tapped, until a form takes it.
    var pairLink: PairLink?
    /// Whether a form of its own is up for `pairLink`.
    var isPairing = false
    /// The sign-in forms on screen: one of them takes the link, or else a new one.
    @ObservationIgnored var forms = 0
    @ObservationIgnored let notifications = Notifications()

    @ObservationIgnored private let files: Files
    @ObservationIgnored private let cloud: QuarkCloud
    @ObservationIgnored private let signIns: DeviceSignIns
    @ObservationIgnored private let network = NWPathMonitor()
    @ObservationIgnored private var isActive = false
    /// Answers on their way from a notification: they go on without a window.
    @ObservationIgnored private var acting = 0
    /// The Quarks at their own address asked to notify this device since the app started. One
    /// that was out of reach is asked when it answers.
    @ObservationIgnored private var asked: Set<String> = []

    init(files: Files = Files()) {
        self.files = files
        let store = ConnectionStore(dir: files.dir)
        let secrets = defaultSecrets(store: store)
        cloud = QuarkCloud(store: store, secrets: secrets)
        signIns = DeviceSignIns(store: store, secrets: secrets)
        notifications.model = self
        load()
        NotificationCenter.default.addObserver(forName: UIApplication.protectedDataDidBecomeAvailableNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.load() }
        }
        network.pathUpdateHandler = { [weak self] path in
            guard path.status == .satisfied else { return }
            Task { @MainActor in self?.live?.networkChanged() }
        }
        network.start(queue: .main)
    }

    /// Reads the connections, once that is possible.
    func load() {
        guard !isLoaded, let saved = try? files.load(Saved.self, "homes.json") ?? Saved(homes: []) else { return }
        isLoaded = true
        homes = saved.homes
        guard let h = homes.first(where: { $0.id == saved.current }) ?? homes.first else { return }
        open(h)
        // Apple may have said where this device is before there was anyone to tell.
        Task { await notifications.register() }
    }

    /// The app came to the front, or left it. Nothing stays connected in the background.
    func setActive(_ active: Bool) {
        isActive = active
        if active {
            load()
            live?.start()
        } else if acting == 0 { live?.stop() }
    }

    /// Does `work`, which may outlast the window or have none.
    func inBackground(_ work: () async -> Void) async {
        acting += 1
        let time = UIApplication.shared.beginBackgroundTask()
        await work()
        UIApplication.shared.endBackgroundTask(time)
        acting -= 1
        if acting == 0, !isActive { live?.stop() }
    }

    /// The connection a Project is on, shown from now on; `place` opens in it. Nil when none here
    /// is known to have it: another one must not get what was meant for it.
    func show(project: String, opening place: Place?) async -> LiveQuark? {
        load()
        if live?.project(project) == nil {
            guard let home = await owner(of: project) else { return nil }
            if home.id != live?.home.id { open(home) }
        }
        if let place { opening = place }
        return live
    }

    /// A widget was tapped, or a sign-in code's QR code was scanned. A code is only filled in:
    /// the person sees the address before anything goes there.
    func follow(_ url: URL) async {
        if let link = PairLink(url) {
            pairLink = link
            if forms == 0 { isPairing = true }
            return
        }
        guard url.scheme == "quark", url.host() == "open", let link = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return }
        let said = { (name: String) in link.queryItems?.first { $0.name == name }?.value }
        guard let project = said("project"), let place = Place(link: link.percentEncodedPath, title: said("title") ?? "", project: project) else { return }
        _ = await show(project: project, opening: place)
    }

    /// Looks in what was read on this device, then asks each Quark Cloud: a Project may be new,
    /// or on a connection not opened here yet.
    private func owner(of project: String) async -> Home? {
        if let home = homes.first(where: { LiveQuark.knows(project, in: $0, files: files) }) { return home }
        for home in homes {
            if let client = home.directClient(signIns) {
                if let there = try? await client.projects(), there.contains(where: { $0.id == project }) { return home }
                continue
            }
            guard let org = home.org, let user = home.user else { continue }
            var runtime = home.runtime
            if runtime == nil { runtime = try? await cloud.runtime(home.control, org: org.id, of: user.id) }
            guard let runtime, let there = try? await cloud.projects(home.control, org: org.id, runtime: runtime.id) else { continue }
            if there.contains(where: { $0.id == project }) { return homes.first { $0.id == home.id } }
        }
        return nil
    }

    /// Whether any Quark here sends notifications to `token`.
    func register(token: Data, sandbox: Bool, key: Curve25519.KeyAgreement.PublicKey) async -> Bool {
        var sends = false
        for control in Set(homes.filter { !$0.isDirect }.map(\.control)) {
            if (try? await cloud.register(control, token: token, sandbox: sandbox, key: key)) == true { sends = true }
        }
        for home in homes where home.isDirect {
            guard let client = home.directClient(signIns) else { continue }
            asked.insert(home.id)
            do {
                let said = try await client.register(token: token, sandbox: sandbox, key: key, name: UIDevice.current.name)
                sends = sends || said.notifications
                if let i = homes.firstIndex(where: { $0.id == home.id }), homes[i].device != said.id {
                    homes[i].device = said.id
                    save()
                }
            } catch let error as QuarkError where !error.isTemporary {
                // It answered: an older one, which sends none.
            } catch { asked.remove(home.id) }
        }
        return sends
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
        Task { await notifications.register() }
    }

    /// Adds a Quark at its own address and shows it, once it answers there. One that signs
    /// devices in with a code takes `code`, once; without it this throws `needsCode`.
    func add(address: String, name: String, code: String = "") async throws {
        var found: (address: URL, health: Health)
        do {
            found = try await QuarkAddress.find(address, signIns: signIns)
        } catch let QuarkAddress.Problem.needsCode(url) {
            let code = code.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !code.isEmpty else { throw QuarkAddress.Problem.needsCode(url) }
            let device = UIDevice.current
            try await signIns.pair(url, code: code, name: device.name, kind: device.userInterfaceIdiom == .pad ? "tablet" : "phone")
            found = try await QuarkAddress.find(url.absoluteString, signIns: signIns)
        }
        if let why = found.health.tooOldOrNew { throw QuarkAddress.Problem.noAnswer(why) }
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        var home = Home(control: found.address.absoluteString, label: name.isEmpty ? nil : name)
        asked.remove(home.id)
        if let i = homes.firstIndex(where: { $0.id == home.id }) {
            home.label = home.label ?? homes[i].label
            home.device = homes[i].device
            homes[i] = home
        } else {
            homes.append(home)
        }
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
        next.onRead = { [weak self] open, projects in
            guard let self else { return }
            Task {
                await self.notifications.keep(decisions: open, projects: projects)
                if home.isDirect, !self.asked.contains(home.id) { await self.notifications.register() }
            }
        }
        live = next
        save()
        next.share()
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
        // As kept here: the open connection's copy may be from before this device registered.
        let kept = homes.filter { ids.contains($0.id) }
        homes.removeAll { ids.contains($0.id) }
        for h in kept {
            asked.remove(h.id)
            if let address = URL(string: h.control), let client = h.directClient(signIns) {
                // Its client keeps the token, to end the sign-in there as well.
                try? signIns.forget(address)
                Task {
                    if let device = h.device { try? await client.unregister(device: device) }
                    if client.bearer != nil { try? await client.endSignIn() }
                }
            }
            files.remove(Files.name("cache", h))
            files.remove(Files.name("outbox", h))
        }
        if let next = homes.first, live == nil { open(next) } else { save() }
        if homes.isEmpty {
            Glance.forget()
            WidgetCenter.shared.reloadAllTimelines()
        }
    }

    private func save() {
        // What could not be read must not be replaced.
        guard isLoaded else { return }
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
        notifications.pretend()
        do {
            try await signIn(address: address) { start in
                let state = URLComponents(url: start, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "state" }?.value ?? ""
                return URL(string: "quark://signed-in?state=\(state)&code=test")!
            }
        } catch { testProblem = "Test sign-in failed: \(error)" }
    }
    #endif
}
