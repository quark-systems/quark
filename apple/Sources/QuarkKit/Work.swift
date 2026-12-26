import Foundation

// The parts of quarkd's API the iPhone and iPad app adds to what QuarkBar reads: Projects,
// decisions, the coordinator's conversation and workers (crates/quark-systems/src).

/// `GET /v1/projects`.
public struct Project: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var status: String
    public var statusDetail: String?
    public var goal: String?
    /// The glyph and colour names people picked; `ProjectIcon` draws them.
    public var icon: String?
    public var iconColor: String?
    /// The program office a team belongs to.
    public var parentId: String?
    public var hidden: Bool?

    public var isHidden: Bool { hidden ?? false }

    public init(id: String, name: String, status: String = "ready", icon: String? = nil, iconColor: String? = nil,
                parentId: String? = nil, hidden: Bool? = nil) {
        self.id = id
        self.name = name
        self.status = status
        self.icon = icon
        self.iconColor = iconColor
        self.parentId = parentId
        self.hidden = hidden
    }
}

/// `GET /v1/decisions/{id}`.
public struct Decision: Codable, Equatable, Identifiable, Sendable {
    public enum State: String, Codable, Sendable, UnknownDecodable {
        case open, answered, acted
        case withCoordinator = "with_coordinator"
        case unknown
    }

    public struct Option: Codable, Equatable, Sendable {
        public var label: String
        public var consequence: String?
    }

    public struct Evidence: Codable, Equatable, Sendable {
        public var label: String
        public var url: String?
    }

    public struct Brief: Codable, Equatable, Sendable {
        public var context: String?
        public var options: [Option]?
        /// The label of the option the asker recommends.
        public var recommended: String?
        public var recommendedWhy: String?
        public var evidence: [Evidence]?
        /// The team whose coordinator asked, when it asked in its program office.
        public var team: String?
    }

    public var id: String
    /// Shown as `D-<number>`.
    public var number: Int64
    public var projectId: String
    public var taskId: String?
    public var question: String
    public var state: State
    public var openedAt: Date?
    public var brief: Brief?
    public var answer: String?
    public var answeredBy: String?

    /// Its options, the recommended one first.
    public var options: [Option] {
        let all = brief?.options ?? []
        guard let r = brief?.recommended else { return all }
        return all.filter { $0.label == r } + all.filter { $0.label != r }
    }

    public func isRecommended(_ option: Option) -> Bool { option.label == brief?.recommended }
}

/// One entry of a coordinator's or worker's conversation.
public struct TranscriptItem: Codable, Equatable, Identifiable, Sendable {
    public enum Role: String, Codable, Sendable, UnknownDecodable {
        case user, assistant, thinking, compaction, unknown
        case toolCall = "tool_call"
        case toolResult = "tool_result"
        case compactionSummary = "compaction_summary"
    }

    public struct Tool: Codable, Equatable, Sendable {
        public var title: String
    }

    public var id: Int64
    public var role: Role
    public var text: String
    public var ts: Date?
    public var toolName: String?
    /// Pairs a result with its call.
    public var toolCallId: String?
    public var tool: Tool?
    public var isError: Bool
    public var truncated: Bool
    /// The harness ended its turn here.
    public var turnEnd: Bool?
    /// The sent message this entry records.
    public var messageId: String?
}

/// A message sent to a coordinator that its conversation may not show yet
/// (`GET /v1/coordinators/{id}/outbox`).
public struct SentMessage: Codable, Equatable, Identifiable, Sendable {
    public enum State: String, Codable, Sendable, UnknownDecodable {
        case queued, sending, sent, unconfirmed, failed, cancelled, unknown
    }

    public var id: String
    public var text: String
    public var state: State
    public var error: String?
    public var entryId: Int64?
}

/// A worker, which the API calls a task.
public struct Worker: Codable, Equatable, Identifiable, Sendable {
    public enum State: String, Codable, Sendable, UnknownDecodable {
        case queued, running, blocked, paused, done, failed, cancelled, unknown
        case needsDecision = "needs_decision"
        case inReview = "in_review"
    }

    public var id: String
    public var projectId: String
    public var title: String
    public var state: State
    public var stateNote: String?
    public var harness: String?
    public var model: String?
    public var branch: String?
    public var pullRequestUrl: String?
    public var clearedAt: Date?
    public var updatedAt: Date?

    public var isOver: Bool { state == .done || state == .failed || state == .cancelled }

    /// Whether the engine calls it `name`: its branch is `quark/<name>`.
    public func isCalled(_ name: String) -> Bool { id == name || branch == name || branch?.hasSuffix("/" + name) == true }
}

/// A file in a project's library (`GET /v1/projects/{id}/artifacts/{slug}`).
public struct Artifact: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var slug: String
    public var title: String
    /// `doc`, `page`, `diagram`, `image`, `data` or `file`.
    public var kind: String
    public var summary: String?
    public var currentVersion: Int
    public var fileName: String
    public var mime: String
    public var bytes: Int64

    /// The kind in the app's words (app/src/ui/ArtifactCard.tsx).
    public static func label(_ kind: String) -> String {
        ["doc": "Document", "page": "Page", "diagram": "Diagram", "image": "Image", "data": "Data"][kind] ?? "File"
    }
}

/// A pull request with its checks (`GET /v1/pull-requests/{id}`).
public struct PullRequest: Codable, Equatable, Identifiable, Sendable {
    public enum State: String, Codable, Sendable, UnknownDecodable { case open, draft, merged, closed, unknown }
    public enum Checks: String, Codable, Sendable, UnknownDecodable { case passing, failing, pending, cancelled, none, unknown }

    public struct Check: Codable, Equatable, Sendable {
        public enum Status: String, Codable, Sendable, UnknownDecodable { case pending, success, failure, neutral, cancelled, unknown }

        public var name: String
        public var status: Status
        /// The forge's own word, such as `timed_out`.
        public var conclusion: String?
        public var detailsUrl: String?

        /// A cancelled check stopped before it finished: it says nothing about the
        /// change, so it is not a failure (app/GLOSSARY.md, app/src/prs.ts).
        public var isCancelled: Bool { status == .cancelled }
        public var isFailed: Bool { status == .failure }
        /// How it went, in the app's words (app/src/prs.ts).
        public var outcome: String {
            if let c = conclusion, !c.isEmpty { return c.replacingOccurrences(of: "_", with: " ") }
            switch status {
            case .pending: return "running"
            case .success: return "passed"
            case .failure: return "failed"
            case .neutral: return "neutral"
            case .cancelled: return "cancelled"
            case .unknown: return ""
            }
        }
    }

    public var id: String
    public var projectId: String
    /// The worker that opened it.
    public var taskId: String?
    public var url: String
    public var repo: String
    public var number: UInt64
    public var title: String?
    public var state: State
    public var baseRef: String?
    public var mergeable: String?
    public var checksState: Checks
    public var checks: [Check]

    public var isOpen: Bool { state == .open || state == .draft }
    public var hasConflicts: Bool { mergeable == "conflicting" }
    /// Failed checks first, then running ones, then the rest, by name.
    public var sortedChecks: [Check] {
        func rank(_ c: Check) -> Int { c.isFailed ? 0 : c.status == .pending ? 1 : 2 }
        return checks.sorted { (rank($0), $0.name) < (rank($1), $1.name) }
    }

    /// What to send to have it fixed; nil when nothing is wrong with it.
    public var fixRequest: String? {
        guard isOpen else { return nil }
        var wrong: [String] = []
        if checksState == .failing {
            let failed = sortedChecks.filter(\.isFailed).map { c in
                "- \(c.name): \(c.outcome)" + (c.detailsUrl.map { " (\($0))" } ?? "")
            }
            wrong.append((["These checks fail:"] + failed).joined(separator: "\n"))
        }
        if hasConflicts { wrong.append("It has merge conflicts with \(baseRef ?? "its base branch").") }
        guard !wrong.isEmpty else { return nil }
        let whose = taskId == nil ? "Have the pull request \(url) fixed." : "Fix your pull request \(url)."
        return ([whose] + wrong + ["Find the cause, fix it on the same branch and push."]).joined(separator: "\n\n")
    }
}

extension QuarkClient {
    public func projects() async throws -> [Project] { try await get("/v1/projects") }

    public func openDecisions() async throws -> [Decision] {
        try await get("/v1/decisions", query: [.init(name: "state", value: "open")])
    }

    /// Every decision of a project, answered ones too.
    public func decisions(project: String) async throws -> [Decision] {
        try await get("/v1/decisions", query: [.init(name: "project_id", value: project)])
    }

    public func artifact(project: String, slug: String) async throws -> Artifact {
        try await get("/v1/projects/\(Self.segment(project))/artifacts/\(Self.segment(slug))")
    }

    public func artifactContent(project: String, slug: String, version: Int) async throws -> Data {
        try await data("GET", "/v1/projects/\(Self.segment(project))/artifacts/\(Self.segment(slug))/versions/\(version)/content", timeout: 60)
    }

    public func decision(_ id: String) async throws -> Decision { try await get("/v1/decisions/\(Self.segment(id))") }

    public func workers(project: String) async throws -> [Worker] {
        try await get("/v1/projects/\(Self.segment(project))/tasks")
    }

    public func worker(_ id: String) async throws -> Worker { try await get("/v1/tasks/\(Self.segment(id))") }

    public func pullRequest(_ id: String) async throws -> PullRequest { try await get("/v1/pull-requests/\(Self.segment(id))") }

    /// Closes a pull request without merging it.
    public func close(pullRequest: String) async throws {
        try await data("POST", "/v1/pull-requests/\(Self.segment(pullRequest)):close", timeout: 60)
    }

    /// The newest entries, or those after `after`.
    public func conversation(_ of: Conversation, after: Int64? = nil, limit: Int = 200) async throws -> [TranscriptItem] {
        var query = [URLQueryItem(name: "limit", value: String(limit))]
        if let after { query.append(.init(name: "after", value: String(after))) }
        return try await get(of.path, query: query)
    }

    public func sentMessages(project: String) async throws -> [SentMessage] {
        try await get("/v1/coordinators/\(Self.segment(project))/outbox")
    }

    public func activity(project: String, before: Int64? = nil, limit: Int = 60) async throws -> ActivityPage {
        var query = [URLQueryItem(name: "limit", value: String(limit))]
        if let before { query.append(.init(name: "before", value: String(before))) }
        return try await get("/v1/projects/\(Self.segment(project))/activity", query: query)
    }

    /// Stops what a worker is doing now; it stays and takes messages.
    public func interrupt(worker: String) async throws {
        try await data("POST", "/v1/tasks/\(Self.segment(worker)):interrupt")
    }

    public func cancel(worker: String) async throws {
        try await data("POST", "/v1/tasks/\(Self.segment(worker)):cancel")
    }

    /// Starts a worker that stopped again, where it left off, waking this Quark for it.
    public func relaunch(worker: String) async throws {
        try await data("POST", "/v1/tasks/\(Self.segment(worker)):relaunch",
                       headers: ["x-quark-wake": "1", "prefer": "wait=50"], timeout: 120)
    }

    /// Says the app is on screen and in use, so Quark Cloud doesn't put this Quark to sleep.
    /// It never wakes one.
    public func inUse() async throws { try await data("POST", "/_gateway/active", timeout: 15) }

    /// Wakes this Quark and returns once it answers. A cold start can take a minute or more.
    public func wake(for patience: TimeInterval = 180) async throws -> Health {
        let until = Date().addingTimeInterval(patience)
        while true {
            do {
                return try await send("GET", "/v1/health", headers: ["x-quark-wake": "1"])
            } catch let error as QuarkError where error.isTemporary && error != .asleep && Date() < until {
                try await Task.sleep(nanoseconds: 2_000_000_000)
            }
        }
    }

    /// Sends an answer or a message, waking this Quark for it. The gateway holds the request
    /// for up to 50 seconds while it wakes; past that this throws `.waking`, and sending the
    /// same `Outgoing` again is safe where quarkd has the `idempotency_key` feature.
    public func deliver(_ out: Outgoing) async throws {
        try await data("POST", out.path, body: out.body, headers: [
            "idempotency-key": out.id, "x-quark-wake": "1", "prefer": "wait=50",
        ], timeout: 75)
    }
}

/// Whose conversation.
public enum Conversation: Hashable, Sendable {
    case coordinator(project: String)
    case worker(String)

    var path: String {
        switch self {
        case let .coordinator(id): return "/v1/coordinators/\(QuarkClient.segment(id))/messages"
        case let .worker(id): return "/v1/tasks/\(QuarkClient.segment(id))/transcript"
        }
    }
}

/// An answer or a message on its way, with the id that makes sending it twice harmless.
public struct Outgoing: Codable, Equatable, Identifiable, Sendable {
    public enum Target: Codable, Equatable, Sendable {
        case coordinator(project: String)
        case worker(String)
        case decision(String)
    }

    public var id: String
    public var target: Target
    /// What the person wrote or picked.
    public var text: String
    /// Who is answering, recorded with a decision.
    public var by: String?
    public var createdAt: Date

    public init(_ target: Target, text: String, by: String? = nil, id: String = UUID().uuidString.lowercased(), createdAt: Date = Date()) {
        self.id = id
        self.target = target
        self.text = text
        self.by = by
        self.createdAt = createdAt
    }

    var path: String {
        switch target {
        case let .coordinator(p): return "/v1/coordinators/\(QuarkClient.segment(p))/messages"
        case let .worker(w): return "/v1/tasks/\(QuarkClient.segment(w))/messages"
        case let .decision(d): return "/v1/decisions/\(QuarkClient.segment(d)):answer"
        }
    }

    var body: Data {
        var o: [String: Any]
        switch target {
        // Waits for the coordinator's turn to end instead of cutting into it.
        case .coordinator: o = ["text": text, "queue": true]
        case .worker: o = ["text": text]
        case .decision:
            o = ["answer": text, "via": "phone"]
            // quarkd takes one line of at most 128 bytes.
            if let by { o["answered_by"] = String(decoding: Data(by.utf8).prefix(120), as: UTF8.self) }
        }
        return (try? JSONSerialization.data(withJSONObject: o, options: .sortedKeys)) ?? Data()
    }
}
