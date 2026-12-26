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
    public var tool: Tool?
    public var isError: Bool
    public var truncated: Bool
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
    public var pullRequestUrl: String?
    public var clearedAt: Date?
    public var updatedAt: Date?

    public var isOver: Bool { state == .done || state == .failed || state == .cancelled }
}

extension QuarkClient {
    public func projects() async throws -> [Project] { try await get("/v1/projects") }

    public func openDecisions() async throws -> [Decision] {
        try await get("/v1/decisions", query: [.init(name: "state", value: "open")])
    }

    public func decision(_ id: String) async throws -> Decision { try await get("/v1/decisions/\(Self.segment(id))") }

    public func workers(project: String) async throws -> [Worker] {
        try await get("/v1/projects/\(Self.segment(project))/tasks")
    }

    public func worker(_ id: String) async throws -> Worker { try await get("/v1/tasks/\(Self.segment(id))") }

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
