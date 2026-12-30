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
    @ObservationIgnored let cloud: QuarkCloud
    @ObservationIgnored private let signIns: DeviceSignIns
    @ObservationIgnored private let network = NWPathMonitor()

    /// One sign-in in progress: what `signIn` and `adopt` carry between them.
    private final class SignInAttempt {
        var finished = false
        /// Who signed in, once known; nil before that.
        var who: SignInRelation?
        /// This attempt put the address in the held set: only it may take
        /// the hold away, release or mark the connection.
        var ownsHold = false
    }

    /// A second sign-in at an address that is already signing in.
    struct AlreadySigningIn: LocalizedError {
        var errorDescription: String? { "Signing in is already in progress." }
    }
    @ObservationIgnored private var isActive = false
    /// Quark Cloud addresses with a sign-in in progress, by address, not by
    /// connection: a new connection there starts held too.
    var heldAddresses: Set<String> = []
    /// Answers on their way from a notification: they go on without a window.
    @ObservationIgnored private var acting = 0
    /// The Quarks at their own address asked to notify this device since the app started. One
    /// that was out of reach is asked when it answers.
    @ObservationIgnored private var asked: Set<String> = []

    init(files: Files = Files(), session: URLSession = .quark) {
        self.files = files
        let store = ConnectionStore(dir: files.dir)
        let secrets = defaultSecrets(store: store)
        cloud = QuarkCloud(store: store, secrets: secrets, session: session)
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
        notifications.syncRemoteRegistration()
        notifications.cleanUpKeys()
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

    /// The connection a Project is on, shown from now on; `place` opens in it. Nil when none
    /// here is known to have it: another one must not get what was meant for it. With a
    /// sign-in, only homes of that sign-in count, even when the open one knows the Project.
    func show(project: String, opening place: Place?, signIn: PushSignIn? = nil) async -> LiveQuark? {
        load()
        // One home of the sign-in: it is the one, whether the Project is new
        // or the cache is empty.
        if let signIn, let only = homes.filter({ $0.signIn == signIn }).first,
           homes.filter({ $0.signIn == signIn }).count == 1 {
            if only.id != live?.home.id { open(only) }
            if let place { opening = place }
            return live
        }
        if signIn != nil && (live?.home.signIn != signIn || live?.project(project) == nil)
            || signIn == nil && live?.project(project) == nil {
            guard let home = await owner(of: project, signIn: signIn) else { return nil }
            if home.id != live?.home.id { open(home) }
        }
        guard PushCleanup.shownMatches(liveSignIn: live?.home.signIn, asked: signIn) else { return nil }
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
        _ = await show(project: project, opening: place, signIn: said("signIn").map(PushSignIn.init(id:)))
    }

    /// A sign-in at this home's address is in progress: who it is is not
    /// known yet, so nothing here talks to it with the sign-in.
    func isHeld(_ home: Home) -> Bool { !home.isDirect && heldAddresses.contains(home.control) }

    /// Looks in what was read on this device, then asks each Quark Cloud: a Project may be new,
    /// or on a connection not opened here yet.
    private func owner(of project: String, signIn: PushSignIn? = nil) async -> Home? {
        let candidates = (signIn.map { s in homes.filter { $0.signIn == s } } ?? homes).filter { !isHeld($0) }
        if let home = candidates.first(where: { LiveQuark.knows(project, in: $0, files: files) }) { return home }
        for home in candidates {
            // The hold can come while an earlier home was being asked.
            if isHeld(home) { continue }
            if let client = home.directClient(signIns) {
                if let there = try? await client.projects(), there.contains(where: { $0.id == project }) {
                    return self.homes.first { $0.id == home.id }
                }
                continue
            }
            guard let org = home.org, let user = home.user else { continue }
            var runtime = home.runtime
            if runtime == nil { runtime = try? await cloud.runtime(home.control, org: org.id, of: user.id) }
            guard let runtime, let there = try? await cloud.projects(home.control, org: org.id, runtime: runtime.id) else { continue }
            if there.contains(where: { $0.id == project }) { return self.homes.first { $0.id == home.id } }
        }
        return nil
    }

    /// Has this Quark Cloud send this device notifications, with the sign-in's key.
    /// Whether it sends any. Throws when it could not be told.
    func registerCloud(control: String, token: Data, sandbox: Bool, key: Curve25519.KeyAgreement.PublicKey) async throws -> Bool {
        try await cloud.register(control, token: token, sandbox: sandbox, key: key)
    }

    enum DirectRegistration {
        case registered(sends: Bool)
        case finalAnswer
        case unreachable
    }

    /// Has this Quark at its own address send this device notifications, with
    /// the sign-in's key. A final answer counts as registered: an older one
    /// sends none, and one that no longer knows this sign-in keeps none either.
    func registerDirect(home: Home, token: Data, sandbox: Bool, key: Curve25519.KeyAgreement.PublicKey) async -> DirectRegistration {
        guard let client = home.directClient(signIns) else { return .unreachable }
        asked.insert(home.id)
        do {
            let said = try await client.register(token: token, sandbox: sandbox, key: key, name: UIDevice.current.name)
            guard let i = homes.firstIndex(where: { $0.id == home.id }) else {
                // Removed while registering: end what was just registered,
                // and write nothing into `homes`.
                if let id = said.id { try? await client.unregister(device: id) }
                return .registered(sends: said.notifications)
            }
            if homes[i].device != said.id {
                homes[i].device = said.id
                save()
            }
            return .registered(sends: said.notifications)
        } catch let error as QuarkError {
            if (error.statusCode.map(PushCleanup.isFinalAnswer) ?? false) || error == .needsCode {
                return .finalAnswer
            }
            asked.remove(home.id)
            return .unreachable
        } catch {
            asked.remove(home.id)
            return .unreachable
        }
    }

    func touched() { live?.touched() }

    // ---- signing in ----

    /// Signs in through `authenticate`, which shows the browser, and opens the first org's Projects.
    func signIn(address: String, authenticate: (URL) async throws -> URL) async throws {
        let attempt = try CloudSignIn(address: address)
        let state = SignInAttempt()
        lastAddress = address
        guard !heldAddresses.contains(attempt.control) else { throw AlreadySigningIn() }
        var replaced: [Home] = []
        do {
            let callback = try await authenticate(attempt.startURL(device: "Quark on \(UIDevice.current.model)"))
            // Hold only from just before `finish`: the new sign-in is stored
            // before `adopt` knows who it is, and connections at this
            // address send nothing meanwhile. The browser sheet may take
            // minutes, and the connection shows as it is until then. Two
            // sheets can be open while nothing is held yet: refuse here too.
            // `replaced` is taken in this same step, with the hold and with
            // no await between: another sign-in may have finished while the
            // sheet was open, and `adopt` must compare with who is here now.
            guard !heldAddresses.contains(attempt.control) else { throw AlreadySigningIn() }
            heldAddresses.insert(attempt.control)
            replaced = homes.filter { !$0.isDirect && $0.control == attempt.control }
            state.ownsHold = true
            if let live = replacedLive(replaced) { await live.hold() }
            try await cloud.finish(attempt, callback: callback)
            state.finished = true
            try await adopt(attempt.control, state: state, replaced: replaced)
        } catch {
            // Only the attempt that put the address in the held set may
            // settle it: a refused second sign-in, or a sheet closed before
            // the hold, touches nothing.
            guard state.ownsHold else { throw error }
            // The one place a failed sign-in is settled: `adopt` only throws
            // and says through `state` who it is. First the new sign-in is
            // taken away on this device, then the connection at the address
            // says signed out; the server is told beside it, and nothing
            // waits for that. The hold goes only after the sign-in is gone
            // here. Not finished, or the same person: the hold goes and
            // everything goes on, and what was skipped is made up for.
            if !state.finished || state.who == .same {
                heldAddresses.remove(attempt.control)
                if let live = replacedLive(replaced) { await live.release() }
            } else {
                // First the sign-in is gone on this device, then the address
                // leaves the held set, so a connection opened during the
                // settling below starts unheld, then settle whichever
                // connection at the address is open.
                let refresh = await cloud.signOutLocal(attempt.control)
                heldAddresses.remove(attempt.control)
                Task { await cloud.signOutServer(attempt.control, refresh: refresh) }
                if let live = replacedLive(replaced) { await live.markSignedOut() }
            }
            if !homes.isEmpty {
                notifications.registerAgain()
                Task { await notifications.register() }
            }
            throw error
        }
    }

    /// The open connection, only when it is one of `replaced`.
    private func replacedLive(_ replaced: [Home]) -> LiveQuark? {
        guard let live, replaced.contains(where: { $0.id == live.home.id }) else { return nil }
        return live
    }

    /// Ends the replaced connection, if it is the one still open after the
    /// wait, and clears it only when it is still the same object.
    private func endReplaced(_ replaced: [Home], waiting: Bool) async {
        guard let live = replacedLive(replaced) else { return }
        if waiting { await live.end() } else { live.endNow() }
        if self.live === live { self.live = nil }
    }

    /// Lists the orgs of a Quark Cloud just signed in to. Throws, and says
    /// through `state` who it is; `signIn` settles a failure.
    private func adopt(_ control: String, state: SignInAttempt, replaced: [Home]) async throws {
        let account = try await cloud.account(control)
        let relation = SignInSwitch.relation(existingUserIds: replaced.map(\.user?.id), newUserId: account.user.id)
        state.who = relation
        let previousOpenId = live?.home.id
        var found: [Home] = []
        for org in account.orgs {
            let runtime = try await cloud.runtime(control, org: org.id, of: account.user.id)
            found.append(Home(control: control, org: org, user: account.user, runtime: runtime))
        }
        guard !found.isEmpty else {
            if relation == .same {
                // A sign-out of this address: `signOut` opens the next
                // connection, or clears the widgets and switches
                // notifications off, and the message is thrown as today.
                await signOut(control)
            }
            // Another person without an organization is settled as a
            // failed sign-in by `signIn`: the new sign-in ends, the former
            // homes and their files stay and say signed out.
            throw CloudError.status(404, "you are not in any organization yet. Open Quark Cloud in a browser first")
        }
        if relation == .other {
            // Files go last: `replaceSignIn` reads the known Projects
            // from the cache files first.
            await endReplaced(replaced, waiting: false)
            await replaceSignIn(control: control, replaced: replaced)
            removeFiles(for: replaced)
        } else {
            // The same person: only homes they no longer have lose
            // their files, and the wait for a delivery under way is
            // bounded, so the next connection reads the file as it is.
            let gone = replaced.filter { r in !found.contains { $0.id == r.id } }
            await endReplaced(gone, waiting: true)
            removeFiles(for: gone)
            await endReplaced(replaced, waiting: true)
        }
        // The hold leaves before the new homes open, so they open unheld.
        heldAddresses.remove(control)
        homes = homes.filter { $0.isDirect || $0.control != control } + found
        notifications.registerAgain()
        let first = found.first(where: { $0.runtime != nil }) ?? found.first!
        open(found.first { $0.id == previousOpenId } ?? first)
        Task { await notifications.register() }
    }

    /// Another person at this address: the former person's key must not
    /// carry over. A new sign-in after a sign-out gets a new key by itself.
    private func replaceSignIn(control: String, replaced: [Home]) async {
        guard !replaced.isEmpty else { return }
        let knownProjects = Set(replaced.flatMap { LiveQuark.knowsProjects(in: $0, files: files) })
        notifications.replaceSignIn(.cloud(control: control), knownProjects: knownProjects)
        pruneGlance(removed: [.cloud(control: control)], knownProjects: knownProjects)
    }

    /// Takes a home's files away: its cache and its outbox. `forget` and
    /// `adopt` both go through this, so a kept file is not forgotten in one.
    func removeFiles(for homes: [Home]) {
        for h in homes {
            files.remove(Files.name("cache", h))
            files.remove(Files.name("outbox", h))
        }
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
        notifications.registerAgain()
        open(home)
    }

    func open(_ home: Home) {
        live?.endNow()
        let next = LiveQuark(home: home, cloud: cloud, files: files, held: isHeld(home))
        next.onHomeChanged = { [weak self, weak next] h in
            // Only the connection now shown writes: a late answer of one
            // replaced can still find the new home under the same id.
            guard let self, self.live === next, let i = self.homes.firstIndex(where: { $0.id == h.id }) else { return }
            self.homes[i] = h
            self.save()
        }
        next.onRead = { [weak self] open, projects in
            guard let self else { return }
            Task {
                await self.notifications.keep(decisions: open, projects: projects, signIn: home.signIn)
                if home.isDirect ? !self.asked.contains(home.id) : !self.notifications.askedCloud(home.control) {
                    await self.notifications.register()
                }
            }
        }
        live = next
        save()
        next.share()
        if isActive { next.start() }
    }

    /// Signs this device out of a Quark Cloud and forgets what it showed.
    /// Everything on this device goes first, the stored token included; the
    /// servers are told next, and the remaining connections register again
    /// only after that logout.
    func signOut(_ control: String) async {
        let ending = forget(homes.filter { !$0.isDirect && $0.control == control }, serverWork: false)
        await cloud.signOut(control)
        Task {
            await endServers(ending)
            if !homes.isEmpty { await notifications.register() }
        }
    }

    /// A direct connection still to be ended at its server.
    struct Ending {
        var client: QuarkClient
        var device: String?
    }

    /// Takes the removed sign-ins out of what the widgets show, before any
    /// network work. The widgets reload when something changed.
    private func pruneGlance(removed: Set<PushSignIn>, knownProjects: Set<String>) {
        guard var glance = Glance.saved(), glance.remove(signIns: removed, knownProjects: knownProjects) else { return }
        if glance.save() { WidgetCenter.shared.reloadAllTimelines() }
    }

    /// Takes connections off this device, with what was read from them. Their Projects stay as they are.
    /// Everything on this device is finished before the first await; telling
    /// the servers and registering the remaining ones happen in a Task after
    /// that, so the person is never left looking at nothing. Returns what
    /// still has to be ended there, when `serverWork` is false.
    @discardableResult
    func forget(_ gone: [Home], serverWork: Bool = true) -> [Ending] {
        let ids = Set(gone.map(\.id))
        if let id = live?.home.id, ids.contains(id) {
            live?.endNow()
            live = nil
        }
        // As kept here: the open connection's copy may be from before this device registered.
        let kept = homes.filter { ids.contains($0.id) }
        // Before their cache files go: which Projects they knew, for what was
        // sealed to the old key.
        let knownProjects = Set(kept.flatMap { LiveQuark.knowsProjects(in: $0, files: files) })
        // Another organization of the same Quark Cloud may remain: its
        // sign-in's waiting things and rows stay.
        let toForget = PushCleanup.signInsToForget(removed: kept.map(\.signIn),
                                                   remaining: homes.filter { !ids.contains($0.id) }.map(\.signIn))
        pruneGlance(removed: Set(toForget), knownProjects: knownProjects)
        homes.removeAll { ids.contains($0.id) }
        notifications.syncRemoteRegistration()
        notifications.forgot(removed: kept.map(\.signIn), remaining: homes.map(\.signIn),
                             knownProjects: knownProjects, isLoaded: isLoaded)
        var ending: [Ending] = []
        for h in kept {
            asked.remove(h.id)
            if let address = URL(string: h.control), let client = h.directClient(signIns) {
                // Its client keeps the token, to end the sign-in there as well.
                try? signIns.forget(address)
                ending.append(Ending(client: client, device: h.device))
            }
        }
        removeFiles(for: kept)
        if let next = homes.first, live == nil { open(next) } else { save() }
        if homes.isEmpty {
            Glance.forget()
            WidgetCenter.shared.reloadAllTimelines()
        }
        if serverWork {
            let ending = ending
            Task {
                await endServers(ending)
                // Register again only after the removals have ended, or the
                // late removal could end the new registration.
                if !homes.isEmpty { await notifications.register() }
            }
        }
        return ending
    }

    private func endServers(_ ending: [Ending]) async {
        for entry in ending {
            if let device = entry.device { try? await entry.client.unregister(device: device) }
            if entry.client.bearer != nil { try? await entry.client.endSignIn() }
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
