import Combine
import Foundation
import QuarkKit
import WidgetKit

/// What quarkd last told the menubar. Read on a timer and again whenever an
/// event says something changed; nothing here is computed from anything but
/// quarkd's answers.
@MainActor
final class Store: ObservableObject {
    enum Connection: Equatable {
        case connecting
        case connected(Health)
        case unreachable(String)
    }

    @Published private(set) var connection: Connection = .connecting
    /// The status without hidden Projects (see `StatusView.withoutHidden`).
    @Published private(set) var status: StatusView?
    /// Hidden Projects' ids; their notices are not shown either.
    private(set) var hiddenProjects: Set<String> = []
    /// The collections the Projects list groups by, and whether it groups:
    /// the desktop app's own settings, read from quarkd.
    @Published private(set) var collections: [ProjectCollection] = []
    @Published private(set) var groupByCollection = false
    @Published private(set) var accounts: [Account] = []
    @Published private(set) var hosts: HostsView?
    /// The newest moments across shown Projects, newest first; empty when this
    /// quarkd has no activity timeline.
    @Published private(set) var activity: [ActivityEntry] = []
    @Published private(set) var harnessNames: [String: String] = [:]
    @Published private(set) var refreshingQuota = false
    @Published private(set) var now = Date()
    /// quarkd's updater; nil when this quarkd has none.
    @Published private(set) var update: UpdateStatus?
    /// An update action under way: "check", "install" or "rollback".
    @Published private(set) var updating: String?
    @Published private(set) var updateError: String?

    /// Called once per version when an update is downloaded and ready.
    var onUpdateReady: ((UpdateStatus.Offer) -> Void)?
    private var announced: String?

    /// Called with each update the away policy decided to tell you about.
    var onNotice: ((Notice) -> Void)?

    let client: QuarkClient
    private var poll: Task<Void, Never>?
    private var events: Task<Void, Never>?
    private var pending: Task<Void, Never>?
    private var pendingActivity: Task<Void, Never>?

    /// Event types after which the status, accounts or hosts are read again.
    private static let reloadOn = ["task.", "decision.", "pr.", "check.", "project.", "account.", "host.", "collection.", "preferences."]
    /// Event types after which only the activity is read again.
    private static let activityOn = ["coordinator.", "memory.", "beads.", "artifact."]

    init(client: QuarkClient = QuarkClient()) {
        self.client = client
    }

    var isConnected: Bool {
        if case .connected = connection { return true }
        return false
    }

    var needsYou: Int { status?.attention.count ?? 0 }

    func start() {
        poll = Task { [weak self] in
            while !Task.isCancelled {
                await self?.load()
                try? await Task.sleep(nanoseconds: 60 * 1_000_000_000)
            }
        }
        events = Task { [weak self, client] in
            for await event in quarkEvents(client) {
                guard let self else { return }
                if let notice = event.notice, !self.hiddenProjects.contains(notice.projectId) { self.onNotice?(notice) }
                if Self.reloadOn.contains(where: event.type.hasPrefix) {
                    self.loadSoon()
                } else if Self.activityOn.contains(where: event.type.hasPrefix) {
                    self.loadActivitySoon()
                }
            }
        }
    }

    /// Reads everything now.
    func load() async {
        now = Date()
        do {
            let health = try await client.health()
            connection = .connected(health)
            if health.has("update") { setUpdate(try? await client.update()) }
        } catch {
            connection = .unreachable(error.localizedDescription)
            return
        }
        async let status = client.status()
        async let accounts = client.accounts()
        async let hosts = client.hosts()
        async let harnesses = client.harnesses()
        async let collections = client.collections()
        async let preferences = client.preferences()
        async let activity = client.activity()
        if let s = try? await status {
            hiddenProjects = s.hiddenIds
            self.status = s.withoutHidden()
        }
        // A quarkd without collections or preferences lists Projects flat.
        let c = (try? await collections) ?? []
        if c != self.collections { self.collections = c }
        let grouped = (try? await preferences)?.groupByCollection ?? false
        if grouped != groupByCollection { groupByCollection = grouped }
        if let a = try? await accounts { self.accounts = a.filter(\.isEnabled) }
        if let h = try? await hosts { self.hosts = h }
        setActivity(try? await activity)
        if let hs = try? await harnesses, !hs.isEmpty {
            harnessNames = Dictionary(hs.map { ($0.id, $0.name) }, uniquingKeysWith: { a, _ in a })
        }
        reloadWidgetsIfChanged()
    }

    private var widgetsShow: (StatusView?, [Account])?

    /// The widgets read quarkd themselves every few minutes; this brings them
    /// up to date as soon as what they show changes.
    private func reloadWidgetsIfChanged() {
        let now = (status, accounts)
        if let last = widgetsShow, last.0 == now.0, last.1 == now.1 { return }
        widgetsShow = now
        WidgetCenter.shared.reloadAllTimelines()
    }

    /// Reads again shortly, folding a burst of events into one read.
    func loadSoon() {
        pending?.cancel()
        pending = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 500_000_000)
            guard !Task.isCancelled else { return }
            await self?.load()
        }
    }

    /// Reads the activity again shortly; a coordinator streaming its reply sends
    /// many events, so these fold over a longer wait than `loadSoon`.
    func loadActivitySoon() {
        pendingActivity?.cancel()
        pendingActivity = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard !Task.isCancelled, let self else { return }
            self.setActivity(try? await self.client.activity())
        }
    }

    /// Keeps moments from shown Projects, without the coordinator's thinking.
    private func setActivity(_ page: ActivityPage?) {
        guard let page else { return }
        let shown = page.entries.filter { !hiddenProjects.contains($0.projectId) && $0.kind != .thinking }
        if shown != activity { activity = shown }
    }

    /// Asks quarkd to read every account's quota now.
    func refreshQuota() {
        guard !refreshingQuota else { return }
        refreshingQuota = true
        Task {
            if let a = try? await client.accounts(refresh: true) { accounts = a.filter(\.isEnabled) }
            refreshingQuota = false
            now = Date()
        }
    }

    private func setUpdate(_ u: UpdateStatus?) {
        guard let u else { return }
        update = u
        if u.state == .ready, let offer = u.offer, announced != offer.version {
            announced = offer.version
            onUpdateReady?(offer)
        }
    }

    /// Check for Updates…, Install and restart, Roll back: asks quarkd, which
    /// does the work (crates/quarkd/src/update.rs).
    func updateAction(_ name: String) {
        guard updating == nil else { return }
        updating = name
        updateError = nil
        Task {
            do {
                switch name {
                case "install": setUpdate(try await client.installUpdate())
                case "rollback": setUpdate(try await client.rollBackUpdate())
                default: setUpdate(try await client.checkUpdate())
                }
            } catch {
                updateError = error.localizedDescription
            }
            updating = nil
        }
    }

    func harnessName(_ id: String) -> String {
        harnessNames[id] ?? id
    }

    func projectName(_ id: String) -> String? {
        status?.projects.first { $0.id == id }?.name
    }
}
