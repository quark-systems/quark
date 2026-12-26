import Foundation

// A conversation as a phone shows it: what was said, what came of it, and the work between
// folded away.

/// One thing the agent did: a tool call with its result, or a stretch of thinking.
public struct Step: Equatable, Identifiable, Sendable {
    public var call: TranscriptItem
    public var result: TranscriptItem?
    public var id: Int64 { call.id }
    public var isFailed: Bool { result?.isError == true }

    public var title: String {
        switch call.role {
        case .thinking: return call.text.isEmpty ? "Thinking" : call.text
        case .assistant: return call.text
        default: return call.tool?.title ?? call.toolName ?? "A step"
        }
    }
}

/// What a step made that is worth its own card.
public enum Made: Equatable, Sendable {
    /// A question put to the person; `number` finds its decision.
    case question(number: Int64?, text: String, context: String?, options: [String], recommended: String?)
    case artifact(slug: String, title: String, kind: String, version: Int)
    case worker(title: String, line: String)
    /// Proposed for the project's memory.
    case memory(text: String, change: String)
    case plan(title: String)

    /// What `step` made, or nil for an ordinary step or one that failed.
    init?(_ step: Step) {
        guard step.call.role == .toolCall, !step.isFailed else { return nil }
        var name = step.call.toolName ?? ""
        var input = (try? JSONSerialization.jsonObject(with: Data(step.call.text.utf8))) as? [String: Any] ?? [:]
        // Kiro's generic call, as entries stored before quarkd unwrapped it have it.
        if name == "tool_call", let id = input["tool_id"] as? String {
            name = id.components(separatedBy: "::").last ?? ""
            input = input["arguments"] as? [String: Any] ?? [:]
        }
        if name.hasPrefix("mcp__quark-coordinator__") { name = String(name.dropFirst("mcp__quark-coordinator__".count)) }
        func word(_ key: String) -> String? {
            let s = (input[key] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
            return s?.isEmpty == false ? s : nil
        }
        let said = (step.result?.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        switch name {
        case "ask_user":
            guard let question = word("question") else { return nil }
            let options = (input["options"] as? [Any] ?? []).compactMap { ($0 as? String) ?? ($0 as? [String: Any])?["label"] as? String }
            self = .question(number: said.groups(#"\(decision (\d+)\)"#).flatMap { Int64($0[1]) }, text: question,
                             context: word("context"), options: options, recommended: word("recommended"))
        case "publish_artifact":
            guard let m = said.groups(#"^Published (doc|page|diagram|image|data|file) "(.*)" as ([a-z0-9-]+) version (\d+) \("#) else { return nil }
            self = .artifact(slug: m[3], title: m[2], kind: m[1], version: Int(m[4]) ?? 1)
        case "start_task":
            guard let title = word("title"), !said.isEmpty else { return nil }
            // "Started <name> on <agent>.": the name is the engine's own.
            let line = said.groups(#"^Started \S+ on ([\s\S]*)\.$"#).map { "Started on \($0[1])" }
                ?? said.groups(#"^Queued \S+: ([\s\S]*)$"#).map { "Queued: \($0[1])" } ?? "Waits for an agent"
            self = .worker(title: title, line: line)
        case "remember":
            guard let fact = word("fact") else { return nil }
            self = .memory(text: fact, change: "Proposed for project memory")
        case "revise_memory":
            guard let text = word("text") else { return nil }
            self = .memory(text: text, change: "Proposed a change to project memory")
        case "propose_split": self = .plan(title: "Wrote a plan to split the project")
        case "propose_transfer": self = .plan(title: "Wrote a plan to hand work to another project")
        default: return nil
        }
    }
}

/// What someone said or something that happened, the work it led to, and the answer.
public struct Turn: Equatable, Identifiable, Sendable {
    public var id: Int64
    /// What a person sent.
    public var said: TranscriptItem?
    /// What the engine sent instead.
    public var event: EngineEvent?
    /// Steps, and what the agent said between them, in order.
    public var work: [Step] = []
    /// What the agent said last.
    public var answer: [TranscriptItem] = []
    /// The summary, where the harness compacted the conversation.
    public var compacted: String?
    public var startedAt: Date?
    public var endedAt: Date?
    /// Nothing says the agent ended it.
    public var isOpen = false

    public var made: [Made] { work.compactMap(Made.init) }
    /// An engine message the agent had nothing to say about.
    public var isQuiet: Bool { event != nil && answer.isEmpty && made.isEmpty && !isOpen }

    /// What an agent still at work said last.
    public var latest: TranscriptItem? { isOpen ? work.last { $0.call.role == .assistant }?.call : nil }

    /// "12 steps · 2 notes · 4 min": what is folded away.
    public var workLine: String {
        let notes = work.filter { $0.call.role == .assistant }.count
        let steps = work.count - notes
        var parts: [String] = []
        if steps > 0 { parts.append("\(steps) step\(steps == 1 ? "" : "s")") }
        if notes > 0 { parts.append("\(notes) note\(notes == 1 ? "" : "s")") }
        if let a = startedAt, let b = endedAt, b.timeIntervalSince(a) >= 60 { parts.append("\(Int(b.timeIntervalSince(a) / 60)) min") }
        let failed = work.filter(\.isFailed).count
        if failed > 0 { parts.append("\(failed) failed") }
        return parts.joined(separator: " · ")
    }

    public static func group(_ items: [TranscriptItem]) -> [Turn] {
        var out: [Turn] = []
        var isStarted = false
        func open(_ id: Int64) {
            out.append(Turn(id: id, isOpen: true))
            isStarted = true
        }
        for i in items {
            switch i.role {
            case .user:
                if i.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { continue }
                if !out.isEmpty { out[out.count - 1].isOpen = false }
                open(i.id)
                out[out.count - 1].event = EngineEvent(i.text)
                if out[out.count - 1].event == nil { out[out.count - 1].said = i }
            case .compaction, .compactionSummary:
                if i.role == .compactionSummary, !isStarted, out.last?.compacted?.isEmpty == true {
                    out[out.count - 1].compacted = i.text
                    continue
                }
                if !out.isEmpty { out[out.count - 1].isOpen = false }
                out.append(Turn(id: i.id, compacted: i.role == .compactionSummary ? i.text : "", startedAt: i.ts, endedAt: i.ts))
                isStarted = false
                continue
            case .assistant:
                if i.turnEnd == true || i.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    if isStarted { out[out.count - 1].isOpen = false }
                    continue
                }
                if !isStarted { open(i.id) }
                out[out.count - 1].answer.append(i)
                out[out.count - 1].isOpen = false
            case .thinking, .toolCall:
                if !isStarted { open(i.id) }
                // What it said before going on was on the way, not the answer.
                out[out.count - 1].work += out[out.count - 1].answer.map { Step(call: $0) } + [Step(call: i)]
                out[out.count - 1].answer = []
                out[out.count - 1].isOpen = true
            case .toolResult:
                guard isStarted else { continue }
                let work = out[out.count - 1].work
                let at = i.toolCallId.map { id in work.lastIndex { $0.call.toolCallId == id } }
                    ?? work.lastIndex { $0.call.role == .toolCall && $0.result == nil }
                if let at { out[out.count - 1].work[at].result = i }
            case .unknown: continue
            }
            guard let ts = i.ts, !out.isEmpty else { continue }
            if out[out.count - 1].startedAt == nil { out[out.count - 1].startedAt = ts }
            out[out.count - 1].endedAt = ts
        }
        // A finished turn that ended on a step: what it said last is still its answer.
        for n in out.indices where out[n].answer.isEmpty && !out[n].isOpen {
            if let k = out[n].work.lastIndex(where: { $0.call.role == .assistant }) { out[n].answer = [out[n].work.remove(at: k).call] }
        }
        return out
    }
}
