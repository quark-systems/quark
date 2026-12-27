import Foundation

// Mirrors of the quarkd API types the menubar reads (crates/quark-systems/src).
// Only the fields the menubar shows are decoded; quarkd may send more.
// Enums decode values this build does not know as `.unknown`, so a newer quarkd
// never breaks an older menubar.

/// `GET /v1/health`.
public struct Health: Codable, Equatable, Sendable {
    public var status: String
    public var version: String
    public var engine: String
    public var lastSeq: Int64
    /// The newest `/v1` contract quarkd serves; daemons from before it existed serve 1.
    public var apiVersion: Int?
    /// The oldest contract it still serves.
    public var apiMin: Int?
    /// Optional capabilities (quark_systems::FEATURES).
    public var features: [String]?
    /// Which Quark this is; another one has another id and its own events.
    public var instanceId: String?

    /// The `/v1` contract this QuarkBar is built for (quark_systems::API_CONTRACT).
    public static let apiContract = 1

    /// Why this QuarkBar can't use this quarkd, or nil when it can. Mirrors the desktop
    /// app's `apiMismatch` (app/src/api/client.ts).
    public var apiMismatch: String? {
        let newest = apiVersion ?? 1
        let oldest = apiMin ?? min(newest, 1)
        if oldest <= Health.apiContract && Health.apiContract <= newest { return nil }
        return Health.apiContract < oldest
            ? "quarkd \(version) is newer than this QuarkBar. Update Quark."
            : "quarkd \(version) is older than this QuarkBar. Restart quarkd."
    }

    public func has(_ feature: String) -> Bool { features?.contains(feature) ?? false }
}

// MARK: Updates

/// `GET /v1/update`: what quarkd's updater found, and the last install
/// (crates/quarkd/src/update.rs). QuarkBar shows it and asks quarkd to act.
public struct UpdateStatus: Codable, Equatable, Sendable {
    public enum State: String, Codable, Sendable {
        case disabled, idle, checking, upToDate = "up_to_date", available, downloading, ready, failed, installing, unknown
        public init(from decoder: Decoder) throws {
            self = State(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
        }
    }
    public struct Offer: Codable, Equatable, Sendable {
        public var version: String
        public var notes: String?
        public var replacesPulled: Bool?
        public var rollbackNeedsRestore: Bool?
    }
    public struct Install: Codable, Equatable, Sendable {
        public var from: String
        public var to: String
        public var rollback: Bool?
        public var phase: String
        public var startedAt: String
        public var error: String?
    }
    public var state: State
    public var currentVersion: String
    public var disabledReason: String?
    public var offer: Offer?
    public var blocked: String?
    public var error: String?
    public var lastInstall: Install?
    public var canRollBack: Bool?

    public init(state: State, currentVersion: String, offer: Offer? = nil, lastInstall: Install? = nil, canRollBack: Bool? = nil) {
        self.state = state
        self.currentVersion = currentVersion
        self.offer = offer
        self.lastInstall = lastInstall
        self.canRollBack = canRollBack
    }

    /// The menu's line about updates, or nil when there's nothing to say.
    public var menuLine: String? {
        switch state {
        case .ready: return offer.map { "Quark \($0.version) is ready to install" }
        case .available: return offer.map { "Quark \($0.version) is available" }
        case .downloading: return offer.map { "Downloading Quark \($0.version)…" }
        case .installing: return "Installing Quark \(lastInstall?.to ?? offer?.version ?? "")…"
        default:
            if let l = lastInstall, l.phase == "rolled_back", l.rollback != true {
                return "Quark \(l.to) didn't start; back on \(l.from)"
            }
            if let l = lastInstall, l.phase == "failed" { return "The update to Quark \(l.to) failed" }
            return nil
        }
    }
}

// MARK: Status

/// `GET /v1/status`: what needs you and how every Project and its agents are doing.
public struct StatusView: Codable, Equatable, Sendable {
    /// Everything that waits on you, oldest first.
    public var attention: [AttentionItem]
    public var counts: ToneCounts
    public var projects: [ProjectSummary]

    /// Ids of the hidden Projects.
    public var hiddenIds: Set<String> { Set(projects.filter(\.isHidden).map(\.id)) }

    /// The view without hidden Projects: their rows, what of theirs waits on
    /// you, and their workers in the counts. The desktop app leaves them out
    /// the same way until "Show hidden projects" reveals them.
    public func withoutHidden() -> StatusView {
        let hidden = hiddenIds
        guard !hidden.isEmpty else { return self }
        let shown = projects.filter { !hidden.contains($0.id) }
        var total = ToneCounts(busy: 0, needsYou: 0, ready: 0, failed: 0, parked: 0, idle: 0)
        for p in shown { total.add(p.counts) }
        return StatusView(
            attention: attention.filter { !hidden.contains($0.projectId) },
            counts: total,
            projects: shown
        )
    }
}

public struct AttentionItem: Codable, Equatable, Identifiable, Sendable {
    public var key: String
    public var kind: AttentionKind
    /// The decision's, pull request's or worker's id.
    public var targetId: String
    public var title: String
    public var projectId: String
    public var projectName: String
    /// RFC 3339; empty when quarkd does not know.
    public var since: String
    public var id: String { key }
    public var sinceDate: Date? { RFC3339.parse(since) }
}

public enum AttentionKind: String, Codable, Sendable, UnknownDecodable {
    case decision
    case pullRequest = "pull_request"
    case worker
    case unknown
}

/// The glossary's state words.
public enum Tone: String, Codable, Sendable, UnknownDecodable {
    case busy
    case needsYou = "needs_you"
    case ready, failed, parked, idle
    case unknown
}

public struct ToneCounts: Codable, Equatable, Sendable {
    public var busy: UInt32
    public var needsYou: UInt32
    public var ready: UInt32
    public var failed: UInt32
    public var parked: UInt32
    public var idle: UInt32

    mutating func add(_ o: ToneCounts) {
        busy += o.busy; needsYou += o.needsYou; ready += o.ready
        failed += o.failed; parked += o.parked; idle += o.idle
    }
}

public struct ProjectSummary: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    /// `provisioning`, `ready` or `failed`.
    public var status: String
    public var statusDetail: String?
    public var attention: UInt32
    public var openDecisions: UInt32
    public var openPullRequests: UInt32
    public var failingPullRequests: UInt32
    public var counts: ToneCounts
    public var workers: [WorkerSummary]
    public var lastActivity: Date?
    /// Hidden in the desktop app ("Hide this project"); absent from a quarkd
    /// older than the field, which means shown.
    public var hidden: Bool?

    public var isHidden: Bool { hidden ?? false }
}

public struct WorkerSummary: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var title: String
    public var state: String
    public var tone: Tone
    public var note: String?
    public var harness: String?
    public var pullRequestUrl: String?
    public var updatedAt: Date?
}

/// `notice.posted` payload: an update the away policy decided to tell you about.
public struct Notice: Codable, Equatable, Sendable {
    public var projectId: String
    /// `now` (one update), `digest` or `return`.
    public var kind: String
    public var text: String
    /// The task's API id, which `DeskLink.worker` opens. Updates from before
    /// quarkd resolved it carry the engine's name for the task here instead.
    public var taskId: String?
    /// The engine's name for the task, as `text` starts with it.
    public var worker: String?
    public var occasion: String?
}

// MARK: Accounts

/// `GET /v1/accounts`: one account of a harness, with its latest quota reading.
public struct Account: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var harness: String
    public var label: String
    public var `default`: Bool
    public var health: HarnessAuth
    public var quota: AccountQuota
    public var activeTasks: UInt32
    /// False once the person disabled the account for Quark. Absent from a
    /// quarkd older than account enable/disable, where every account is on.
    public var enabled: Bool?
}

public struct HarnessAuth: Codable, Equatable, Sendable {
    public var state: AuthState
    public var detail: String
}

public enum AuthState: String, Codable, Sendable, UnknownDecodable {
    case configured
    case notConfigured = "not_configured"
    case unknown
}

public struct AccountQuota: Codable, Equatable, Sendable {
    public var state: QuotaState
    /// What limits the account now, 0 to 100.
    public var remainingPercent: Double?
    public var plan: String?
    public var windows: [QuotaWindow]
    public var detail: String?
    public var checkedAt: Date?
}

public enum QuotaState: String, Codable, Sendable, UnknownDecodable {
    case pending, known, unavailable, error, unsupported, unknown
}

/// One rate-limit window of an account's plan, e.g. the 5-hour session or the week.
public struct QuotaWindow: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var label: String
    public var percentRemaining: Double?
    public var resetsAt: Date?
    /// Spent and allowed this window, in `unit` (Bob's Bobcoins, Kiro's credits).
    public var used: Double?
    public var limit: Double?
    public var unit: String?
    /// The part of `used` past `limit`, billed as overage.
    public var overage: Double?
}

/// `GET /v1/harnesses`: the menubar only needs each harness's display name.
public struct Harness: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
}

// MARK: Hosts

/// `GET /v1/hosts`.
public struct HostsView: Codable, Equatable, Sendable {
    public var hours: UInt32
    public var hosts: [HostView]
    public var error: String?
}

public struct HostView: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var runtime: HostRuntime
    public var os: String
    public var arch: String
    public var capacity: HostCapacity
    public var health: HostHealth
    public var latest: HostReading?
    public var projects: [ProjectUsage]
    public var worktrees: HostWorktrees?
}

public enum HostRuntime: String, Codable, Sendable, UnknownDecodable {
    case local, ssh, hosted
    case privateCloud = "private_cloud"
    case unknown
}

public struct HostCapacity: Codable, Equatable, Sendable {
    public var cpus: UInt32
    public var memoryBytes: UInt64
    public var diskBytes: UInt64
    public var maxWorkers: UInt32
}

public struct HostHealth: Codable, Equatable, Sendable {
    public var status: HostHealthStatus
    public var reason: String?
    public var since: Date?
}

public enum HostHealthStatus: String, Codable, Sendable, UnknownDecodable {
    case healthy, degraded, unreachable, unknown
}

public struct HostReading: Codable, Equatable, Sendable {
    public var at: Date
    /// 0 to 1 across all cores.
    public var cpu: Double
    public var memoryUsedBytes: UInt64
    public var memoryTotalBytes: UInt64
    /// 0 (none) to 1 (critical).
    public var memoryPressure: Double
    public var diskFreeBytes: UInt64
}

public struct ProjectUsage: Codable, Equatable, Sendable {
    public var projectId: String
    public var projectName: String?
    public var cpu: Double
    public var memoryBytes: UInt64
}

public struct HostWorktrees: Codable, Equatable, Sendable {
    public var idle: UInt32
    public var inUse: UInt32
    public var dirty: UInt32
    public var leased: UInt32
    public var quarantined: UInt32
    public var error: String?
}

// MARK: Activity

/// `GET /v1/activity`: the newest moments across every Project, newest first
/// (crates/quark-systems/src/activity.rs). The desktop app's Activity tab reads
/// the same entries per Project.
public struct ActivityPage: Codable, Equatable, Sendable {
    public var entries: [ActivityEntry]
    /// The event seq the page was read at.
    public var head: Int64
    public var more: Bool
}

public struct ActivityEntry: Codable, Equatable, Identifiable, Sendable {
    public var seq: Int64
    /// RFC 3339.
    public var at: String
    public var projectId: String
    public var kind: ActivityKind
    public var actor: ActivityActor
    public var text: String
    public var detail: String?
    public var status: ActivityStatus
    public var refs: [ActivityRef]?

    public var id: Int64 { seq }
    public var atDate: Date? { RFC3339.parse(at) }
    public func ref(_ kind: ActivityRefKind) -> ActivityRef? { refs?.first { $0.kind == kind } }
}

public enum ActivityKind: String, Codable, Sendable, UnknownDecodable {
    case message, reply, thinking, orchestration
    case taskStarted = "task_started", taskReport = "task_report", taskDone = "task_done"
    case taskFailed = "task_failed", taskBlocked = "task_blocked", taskCancelled = "task_cancelled"
    case decisionOpened = "decision_opened", decisionAnswered = "decision_answered"
    case prOpened = "pr_opened", prUpdated = "pr_updated", prMerged = "pr_merged", prClosed = "pr_closed"
    case checksFailed = "checks_failed", checksPassed = "checks_passed", checksCancelled = "checks_cancelled"
    case memoryProposed = "memory_proposed", memoryDecided = "memory_decided"
    case issueCreated = "issue_created", issueClosed = "issue_closed"
    case artifactPublished = "artifact_published", artifactUpdated = "artifact_updated"
    case notice
    case unknown
}

public struct ActivityActor: Codable, Equatable, Sendable {
    public var kind: ActorKind
    public var name: String?
    public var taskId: String?
}

public enum ActorKind: String, Codable, Sendable, UnknownDecodable {
    case person, coordinator, worker, quark
    case unknown
}

public enum ActivityStatus: String, Codable, Sendable, UnknownDecodable {
    case info, running, ok, failed
    case needsYou = "needs_you"
    case unknown
}

public struct ActivityRef: Codable, Equatable, Sendable {
    public var kind: ActivityRefKind
    public var id: String
    public var label: String
    public var url: String?
}

public enum ActivityRefKind: String, Codable, Sendable, UnknownDecodable {
    case task
    case pullRequest = "pull_request"
    case decision, memory, issue, artifact
    case unknown
}

// MARK: Events

/// One frame of `GET /v1/events` (WebSocket). Only `notice.posted` payloads are decoded
/// whole; for everything else the type and what it is about say what to read again.
public struct Event: Decodable, Equatable, Sendable {
    public var seq: Int64
    public var projectId: String?
    public var type: String
    public var ts: String
    /// The update, for `notice.posted`.
    public var notice: Notice?
    /// The worker it is about, where its payload names one.
    public var taskId: String?

    enum CodingKeys: String, CodingKey { case seq, projectId, type, ts, payload }
    private struct About: Decodable { var taskId: String? }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        seq = try c.decode(Int64.self, forKey: .seq)
        projectId = try c.decodeIfPresent(String.self, forKey: .projectId)
        type = try c.decode(String.self, forKey: .type)
        ts = try c.decode(String.self, forKey: .ts)
        notice = type == "notice.posted" ? try? c.decode(Notice.self, forKey: .payload) : nil
        taskId = (try? c.decode(About.self, forKey: .payload))?.taskId
    }
}

// MARK: Decoding

/// A string enum whose `unknown` case absorbs values this build does not know.
public protocol UnknownDecodable: RawRepresentable<String>, Decodable {
    static var unknown: Self { get }
}

extension UnknownDecodable {
    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = Self(rawValue: raw) ?? .unknown
    }
}

extension JSONDecoder {
    /// Decodes quarkd's JSON: snake_case keys and RFC 3339 UTC timestamps,
    /// with or without fractional seconds.
    public static var quark: JSONDecoder {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        d.dateDecodingStrategy = .custom { decoder in
            let s = try decoder.singleValueContainer().decode(String.self)
            if let date = RFC3339.parse(s) { return date }
            throw DecodingError.dataCorrupted(.init(
                codingPath: decoder.codingPath,
                debugDescription: "not an RFC 3339 timestamp: \(s)"))
        }
        return d
    }
}

enum RFC3339 {
    static func parse(_ s: String) -> Date? {
        let plain = ISO8601DateFormatter()
        plain.formatOptions = [.withInternetDateTime]
        if let d = plain.date(from: s) { return d }
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return fractional.date(from: s)
    }
}
