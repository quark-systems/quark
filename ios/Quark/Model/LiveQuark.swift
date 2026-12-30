import Foundation
import Observation
import QuarkKit
import QuarkUI
import WidgetKit

/// One connection as the app shows it: what it last read, kept current while the app is on
/// screen, and what is on its way out.
@MainActor
@Observable
final class LiveQuark {
    enum Phase: Equatable {
        case connecting
        case live
        /// Asleep on Quark Cloud. What was last read stays; Projects' states stay current.
        case asleep
        case waking
        case offline(String)
        case signedOut
        /// No Project here yet.
        case empty
    }

    /// What to show while there is no client: held waits, an unusable
    /// address says so, and an offline text that came from an
    /// `addressProblem` goes to `.empty` once no address is named any
    /// more. Any other offline text stays. Returns the new phase and
    /// what `addressProblem` text is now shown, if any.
    nonisolated static func clientNilPhase(held: Bool, addressProblem: String?, current: Phase, shown: String?)
        -> (phase: Phase, shown: String?) {
        if held { return (.connecting, nil) }
        if let problem = addressProblem { return (.offline(problem), problem) }
        if let shown, case let .offline(why) = current, why == shown { return (.empty, nil) }
        if case .offline = current { return (current, shown) }
        return (.empty, nil)
    }

    private struct Cache: Codable {
        var projects: [Project] = []
        var states: [CloudProject] = []
        var status: StatusView?
        var decisions: [Decision] = []
        var activity: [ActivityEntry] = []
        var readAt: Date?
    }

    private(set) var home: Home
    private(set) var phase: Phase = .connecting
    /// The `addressProblem` last shown as `.offline`, so a later answer
    /// without an address can drop it instead of keeping the sentence.
    private var addressProblemShown: String?
    /// Why the last Wake did not work.
    private(set) var wakeError: String?
    private var cache: Cache
    let outbox: Outbox
    /// Grows when a conversation, a Project's workers or its activity changed.
    private var revisions: [String: Int] = [:]
    /// Grows with each connect: what a screen could not read before, it can now.
    private var connects = 0
    /// Grows when quarkd went back in time or is another one. What was read before then,
    /// and the place to read on from, count for nothing.
    private(set) var epoch = 0
    /// What was sent since the app opened and arrived, by `Outgoing` id.
    private(set) var arrived: Set<String> = []
    /// Decisions answered here that quarkd's list may still hold.
    private var answered: Set<String> = []

    @ObservationIgnored var onHomeChanged: ((Home) -> Void)?
    /// Called with the open decisions and the Projects, each time they are read.
    @ObservationIgnored var onRead: ((Set<String>, Set<String>) -> Void)?
    @ObservationIgnored private let cloud: QuarkCloud
    @ObservationIgnored private let files: Files
    @ObservationIgnored private var run: Task<Void, Never>?
    @ObservationIgnored private var beat: Task<Void, Never>?
    @ObservationIgnored private var follower: EventFollower?
    @ObservationIgnored private var nap: Task<Void, Never>?
    @ObservationIgnored private var reload: Task<Void, Never>?
    @ObservationIgnored private var lastTouch = Date()
    /// Ended for good: the connection was forgotten or replaced. `stop()`
    /// only pauses for the background; after `end()` nothing writes.
    @ObservationIgnored private(set) var ended = false

    /// Whether a sign-in at this address is in progress: nothing reads or
    /// sends until it is known who it is.
    var isHeld = false

    init(home: Home, cloud: QuarkCloud, files: Files, held: Bool = false) {
        self.home = home
        self.cloud = cloud
        self.files = files
        isHeld = held
        cache = files.read(Cache.self, Files.name("cache", home)) ?? Cache()
        let route = Route(home: home, cloud: cloud, signIns: DeviceSignIns(store: ConnectionStore(dir: files.dir)), held: held)
        outbox = Outbox(file: files.dir.appending(path: Files.name("outbox", home))) { out in
            guard let client = await route.client else { throw URLError(.cannotFindHost) }
            try await client.deliver(out)
        }
        self.route = route
        outbox.onDelivered = { [weak self] out in self?.delivered(out) }
    }

    /// How to reach this Quark; shared with the outbox, which outlives a change of it.
    actor Route {
        private var home: Home
        private var held = false
        let cloud: QuarkCloud
        let signIns: DeviceSignIns

        init(home: Home, cloud: QuarkCloud, signIns: DeviceSignIns, held: Bool = false) {
            self.home = home
            self.held = held
            self.cloud = cloud
            self.signIns = signIns
        }

        func set(_ home: Home) { self.home = home }

        /// Sends nothing while held: a sign-in at this address is in progress
        /// and who it is is not known yet.
        func setHeld(_ held: Bool) { self.held = held }

        func isHeld() -> Bool { held }

        var client: QuarkClient? {
            guard !held else { return nil }
            if home.isDirect { return home.directClient(signIns) }
            guard let runtime = home.runtime, let base = runtime.usableAddress else { return nil }
            let control = home.control, cloud = self.cloud, id = runtime.id
            let route = self
            return QuarkClient(base: base, bearer: {
                // A client made before the hold asks for its token later:
                // while held it must not get the new sign-in's token.
                if await route.isHeld() { throw URLError(.cannotConnectToHost) }
                let token = try await cloud.clusterToken(control, cluster: id).token
                // The hold may have come while the token was being minted.
                if await route.isHeld() { throw URLError(.cannotConnectToHost) }
                return token
            })
        }
    }

    @ObservationIgnored private let route: Route

    // ---- what the screens read ----

    var readAt: Date? { cache.readAt }
    var activity: [ActivityEntry] {
        let hidden = hiddenIds
        return cache.activity.filter { !hidden.contains($0.projectId) }
    }

    private var hiddenIds: Set<String> { Set(cache.projects.filter(\.isHidden).map(\.id)) }

    /// The Projects by name. One this phone hasn't read yet shows as Quark Cloud knows it.
    var projects: [Project] {
        let known = Set(cache.projects.map(\.id))
        let new = cache.states.filter { !known.contains($0.id) }.map { Project(id: $0.id, name: $0.name, status: $0.status) }
        return (cache.projects.filter { !$0.isHidden } + new).sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    func project(_ id: String) -> Project? { projects.first { $0.id == id } }

    func summary(_ project: String) -> ProjectSummary? { cache.status?.projects.first { $0.id == project } }

    /// A Project's state: live, or as Quark Cloud has it while this Quark sleeps.
    func tone(_ project: String) -> Tone {
        if phase != .live, let s = cache.states.first(where: { $0.id == project }) { return s.tone }
        if attention.contains(where: { $0.projectId == project }) { return .needsYou }
        return summary(project)?.tone ?? cache.states.first { $0.id == project }?.tone ?? .idle
    }

    func lastActive(_ project: String) -> Date? {
        [summary(project)?.lastActivity, cache.states.first { $0.id == project }?.lastActive].compactMap { $0 }.max()
    }

    /// What waits on the person, oldest first, without what was just answered here.
    var attention: [AttentionItem] {
        let hidden = hiddenIds
        return (cache.status?.attention ?? []).filter { !hidden.contains($0.projectId) && !answered.contains($0.targetId) }
    }

    func decision(_ id: String) -> Decision? { cache.decisions.first { $0.id == id } }

    func decision(_ number: Int64, project: String) -> Decision? { cache.decisions.first { $0.number == number && $0.projectId == project } }

    /// The answer on its way to a decision.
    func answer(to decision: String) -> Outbox.Item? {
        outbox.items.last { $0.out.target == .decision(decision) }
    }

    func revision(_ key: String) -> Int { connects + revisions[key, default: 0] }

    var client: QuarkClient { get async throws {
        guard let c = await route.client else { throw URLError(.cannotFindHost) }
        return c
    } }

    // ---- acting ----

    /// Sends it, and returns the id it travels under.
    @discardableResult
    func send(_ target: Outgoing.Target, _ text: String) -> String? {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        if case let .decision(id) = target, let old = answer(to: id) { outbox.discard(old.id) }
        let out = Outgoing(target, text: text, by: home.user?.name)
        guard outbox.send(out) else { return nil }
        lastTouch = Date()
        return out.id
    }

    /// Whether what was sent under `id` arrives in time.
    func arrives(_ id: String, within seconds: Double) async -> Bool {
        let until = Date().addingTimeInterval(seconds)
        while !arrived.contains(id), Date() < until, outbox.items.first(where: { $0.id == id })?.failure == nil {
            try? await Task.sleep(for: .milliseconds(200))
        }
        return arrived.contains(id)
    }

    /// Whether a connection had this Project when it was last read.
    static func knows(_ project: String, in home: Home, files: Files) -> Bool {
        knowsProjects(in: home, files: files).contains(project)
    }

    /// The Projects a connection had when it was last read.
    static func knowsProjects(in home: Home, files: Files) -> Set<String> {
        Set(files.read(Cache.self, Files.name("cache", home))?.projects.map(\.id) ?? [])
    }

    /// Leaves what the widgets show for them.
    func share() {
        guard !ended else { return }
        // Never read: the widgets must not say that nothing waits.
        guard cache.readAt != nil || !cache.states.isEmpty else {
            Glance.forget()
            return WidgetCenter.shared.reloadAllTimelines()
        }
        let waiting = attention
        let rows = projects.map { p in
            let tone = tone(p.id), known = phase == .live ? summary(p.id)?.row.line : nil
            return Glance.Row(id: p.id, name: p.name, tone: tone, line: known ?? (tone == .idle || tone == .unknown ? nil : tone.label),
                              lastActive: lastActive(p.id), attention: waiting.count { $0.projectId == p.id })
        }
        if Glance(readAt: cache.readAt ?? Date(), items: waiting, projects: rows, signIn: home.signIn).save() { WidgetCenter.shared.reloadAllTimelines() }
    }

    private func delivered(_ out: Outgoing) {
        arrived.insert(out.id)
        guard !ended else { return }
        if case let .decision(id) = out.target {
            answered.insert(id)
            share()
        }
        switch out.target {
        case let .coordinator(p): bump("chat:\(p)")
        case let .worker(w): bump("worker:\(w)")
        case .decision: reloadSoon()
        }
        // It took this Quark being awake to deliver it.
        if phase != .live { kick() }
    }

    func wake() async {
        wakeError = nil
        phase = .waking
        do {
            _ = try await client.wake()
            kick()
        } catch {
            guard !Task.isCancelled else { return }
            wakeError = error.localizedDescription
            phase = .asleep
        }
    }

    // ---- staying current ----

    func start() {
        guard run == nil else { return networkChanged() }
        lastTouch = Date()
        outbox.resume()
        run = Task { [weak self] in await self?.follow() }
        beat = Task { [weak self] in
            while !Task.isCancelled {
                await self?.sayInUse()
                try? await Task.sleep(for: .seconds(60))
            }
        }
    }

    func stop() {
        run?.cancel()
        beat?.cancel()
        reload?.cancel()
        nap?.cancel()
        run = nil
        beat = nil
        reload = nil
        follower = nil
        outbox.stop()
        if phase == .live { phase = .connecting }
    }

    /// Ends it for good: forgotten or replaced. Unlike `stop()`, a read
    /// already in flight writes nothing afterwards. Waits for a delivery
    /// already under way to settle its own item, so the next connection
    /// reads the file as it is.
    func end() async {
        ended = true
        await outbox.end()
        stop()
    }

    /// Ends it for good without waiting, used by `open`, by `forget`, and
    /// by another person's sign-in: only the same person waits.
    func endNow() {
        ended = true
        outbox.endNow()
        stop()
    }

    /// Sends nothing until `release()`: somebody is signing in at this
    /// address, and who it is is not known yet.
    func hold() async {
        isHeld = true
        await route.setHeld(true)
    }
    func release() async {
        isHeld = false
        await route.setHeld(false)
        nap?.cancel()
        outbox.resume()
    }

    /// Signed out for good: stops, takes the hold away after `stop()` and
    /// without resuming, so nothing sends again.
    func markSignedOut() async {
        stop()
        isHeld = false
        await route.setHeld(false)
        phase = .signedOut
    }

    func networkChanged() {
        outbox.resume()
        nap?.cancel()
        if let follower { Task { await follower.check() } }
    }

    func touched() { lastTouch = Date() }

    /// Ends the wait between two looks at a sleeping Quark.
    private func kick() { nap?.cancel() }

    private func pause(_ seconds: Double) async {
        let wait = Task { _ = try? await Task.sleep(for: .seconds(seconds)) }
        nap = wait
        await withTaskCancellationHandler { await wait.value } onCancel: { wait.cancel() }
    }

    /// Keeps this Quark awake only for someone who is looking at it.
    private func sayInUse() async {
        guard !home.isDirect, phase == .live, Date().timeIntervalSince(lastTouch) < 600 else { return }
        try? await client.inUse()
    }

    private func follow() async {
        var refused = 0
        while !Task.isCancelled {
            if isHeld { phase = .connecting; await pause(30); continue }
            await readCloud()
            if phase == .signedOut { return }
            guard let client = await route.client else {
                let next = Self.clientNilPhase(held: isHeld, addressProblem: home.runtime?.addressProblem,
                                                current: phase, shown: addressProblemShown)
                phase = next.phase
                addressProblemShown = next.shown
                await pause(30)
                continue
            }
            let follower = EventFollower(client: client)
            self.follower = follower
            var end: StreamSignal?
            for await signal in follower.signals() {
                if Task.isCancelled { return }
                switch signal {
                case .restarted:
                    // `.connected` follows, and reads everything again.
                    epoch += 1
                    answered = []
                case let .connected(health):
                    refused = 0
                    outbox.isRetrySafe = health.has("idempotency_key")
                    if let why = health.tooOldOrNew { phase = .offline(why); continue }
                    await readAll()
                    guard !ended else { return }
                    if phase != .signedOut { phase = .live }
                    share()
                    outbox.resume()
                    connects += 1
                case let .event(event): heard(event)
                case let .disconnected(why): if phase != .waking { phase = .offline(why) }
                case .asleep, .signedOut: end = signal
                }
            }
            self.follower = nil
            if Task.isCancelled { return }
            if end == .signedOut, home.isDirect {
                // A code starts over (`AppModel.add`).
                phase = .signedOut
                return
            }
            if end == .signedOut {
                // Held: go on with the loop instead of asking for a token.
                if isHeld { continue }
                // Its own token was refused; Quark Cloud has the last word on the sign-in.
                do {
                    guard let id = home.runtime?.id else { continue }
                    _ = try await cloud.clusterToken(home.control, cluster: id, fresh: true)
                    if isHeld { continue }
                    refused += 1
                    if refused > 1 { phase = .offline("Quark refused the sign-in") }
                    await pause(refused > 1 ? 30 : 1)
                } catch CloudError.signedOut, CloudError.notSignedIn {
                    phase = .signedOut
                    return
                } catch { await pause(5) }
                continue
            }
            await sleepThrough()
        }
    }

    /// Asleep: asks Quark Cloud, never the runtime, until a Project works again or it was woken here.
    private func sleepThrough() async {
        if phase != .waking { phase = .asleep }
        while !Task.isCancelled {
            await pause(60)
            // Cut short: it was woken, or the network or the app came back.
            if nap?.isCancelled == true || home.isDirect { return }
            await readCloud()
            if phase == .signedOut || cache.states.contains(where: { $0.activity == "working" }) { return }
        }
    }

    private func heard(_ event: Event) {
        switch event.type {
        case "worker.output", "account.quota_changed": return
        case "coordinator.message", "coordinator.outbox":
            if let p = event.projectId { bump("chat:\(p)") }
        case "worker.transcript":
            if let t = event.taskId { bump("worker:\(t)") }
            return
        default:
            if let t = event.taskId { bump("worker:\(t)") }
        }
        if let p = event.projectId { bump("project:\(p)") }
        reloadSoon()
    }

    private func bump(_ key: String) { revisions[key, default: 0] += 1 }

    /// Reads again shortly, folding a burst of events into one read.
    private func reloadSoon() {
        guard reload == nil else { return }
        reload = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(700))
            guard let self, !Task.isCancelled else { return }
            self.reload = nil
            await self.readAll()
        }
    }

    func readAll() async {
        guard let client = try? await self.client else { return }
        async let projects = client.projects()
        async let status = client.status()
        async let decisions = client.openDecisions()
        async let activity = client.activity(limit: 60)
        var next = cache
        // Each on its own: an older quarkd may lack one, and the rest still count.
        if let p = try? await projects { next.projects = p }
        let openDecisions = try? await decisions
        guard !ended else { return }
        if let d = openDecisions {
            next.decisions = d
            onRead?(Set(d.map(\.id)), Set(next.projects.map(\.id)))
        }
        if let a = try? await activity { next.activity = a.entries }
        if let s = try? await status {
            next.status = s
            next.readAt = Date()
            answered.formIntersection(s.attention.map(\.targetId))
        }
        if Task.isCancelled || ended { return }
        cache = next
        files.write(cache, Files.name("cache", home))
        share()
    }

    /// The Projects' states, which Quark Cloud knows while this Quark sleeps.
    private func readCloud() async {
        guard let org = home.org, let user = home.user, !ended else { return }
        if await route.isHeld() { return }
        do {
            if home.runtime?.usableAddress == nil || home.runtime?.status != "active" {
                let runtime = try await cloud.runtime(home.control, org: org.id, of: user.id)
                let held = await route.isHeld()
                guard !ended, !held else { return }
                if runtime != home.runtime {
                    home.runtime = runtime
                    onHomeChanged?(home)
                    await route.set(home)
                }
            }
            guard let runtime = home.runtime else { return }
            let states = try await cloud.projects(home.control, org: org.id, runtime: runtime.id)
            let held = await route.isHeld()
            guard !ended, !held else { return }
            cache.states = states
            share()
        } catch CloudError.signedOut, CloudError.notSignedIn {
            phase = .signedOut
        } catch {
            if Task.isCancelled { return }
            if phase == .connecting { phase = .offline(error.localizedDescription) }
        }
    }
}

extension Health {
    /// Why this app can't use this Quark, or nil when it can.
    var tooOldOrNew: String? {
        guard apiMismatch != nil else { return nil }
        return Health.apiContract < (apiMin ?? 1) ? "Update Quark on this device: your Quark is newer." : "Your Quark is older than this app. Ask its admin to update it."
    }
}
