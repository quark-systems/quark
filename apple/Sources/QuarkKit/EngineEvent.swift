import Foundation

// Messages the engine, not a person, put into an agent's session, read back from their text as
// the desktop app does (app/src/components/transcript/events.ts and commands.ts).

/// One such message, in plain words.
public struct EngineEvent: Equatable, Sendable {
    public enum Kind: Equatable, Sendable { case wake, job, note, memory, command, warning }

    /// One thing a wake asks the coordinator to judge.
    public struct Item: Equatable, Sendable {
        /// Why it woke the coordinator, in the app's words.
        public var label: String
        public var tone: Tone
        /// The engine's name for the worker it is about.
        public var worker: String?
        public var text: String
    }

    public var kind: Kind
    public var title: String
    public var tone: Tone = .idle
    /// The line under the title.
    public var detail: String?
    /// What it carried: a job's output, a memory's words, the note itself.
    public var body: String?
    public var items: [Item] = []

    /// The event a user entry carries, or nil when a person wrote it.
    public init?(_ text: String) {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if let op = t.groups(#"^\x{2063}?FIRSTMATE_OP: (?:v1 )?([\w-]+): ?([\s\S]*)"#) {
            // A task's instructions are meant to be read, so they stay a message.
            guard op[1] != "launch-brief" else { return nil }
            self.init(.note, "Engine message", body: op[2])
        } else if t.groups(#"(?:^|\n|: )Quark decision check: "#) != nil {
            self.init(.note, "Reminded to ask with decisions")
        } else if let e = Self.kiroJob(t) ?? Self.claudeJob(t) ?? Self.wake(t) ?? Self.note(t) ?? Self.tagged(t) {
            self = e
        } else {
            return nil
        }
    }

    init(_ kind: Kind, _ title: String, tone: Tone = .idle, detail: String? = nil, body: String? = nil, items: [Item] = []) {
        self.kind = kind
        self.title = title
        self.tone = tone
        self.detail = detail
        self.body = body.flatMap { $0.isEmpty ? nil : $0 }
        self.items = items
    }

    // ---- wakes ----

    /// The needs a wake names (`Need::as_str` in quark-coordinator), in the app's words.
    private static let needs: [String: (String, Tone)] = [
        "decision": ("Question", .needsYou), "blocked": ("Blocked", .needsYou), "failed": ("Failed", .failed),
        "done": ("Finished", .ready), "merged": ("Merged", .ready), "message": ("Message", .busy),
        "answered": ("You answered", .busy), "requested": ("Requested", .busy), "rule failed": ("Rule failed", .failed),
        "match a rule": ("Match a rule", .needsYou), "pick an agent": ("Pick an agent", .needsYou),
        "spawn failed": ("Could not start", .failed), "host unhealthy": ("Host unhealthy", .failed),
        "not landed": ("Not landed", .needsYou), "base closed": ("Base closed", .needsYou),
        "policy": ("Update", .idle), "memory": ("Memory", .idle),
    ]

    /// A count line, then `- [need] summary` rows; indented lines continue the row above.
    private static func wake(_ t: String) -> EngineEvent? {
        guard t.groups(#"^Wake \S+: \d+ items? needs? your judgment\."#) != nil else { return nil }
        var rows: [(need: String, text: String)] = []
        for line in t.components(separatedBy: "\n").dropFirst() {
            if let m = line.groups(#"^- \[([^\]]+)\] (.*)$"#) {
                rows.append((m[1], m[2]))
            } else if !rows.isEmpty, !line.trimmingCharacters(in: .whitespaces).isEmpty {
                rows[rows.count - 1].text += "\n" + line.trimmingCharacters(in: .whitespaces)
            }
        }
        // What Quark adds from the project's memory is nothing to handle.
        let asks = rows.filter { $0.need != "memory" }.map { item($0.need, $0.text) }
        guard let first = asks.first else { return EngineEvent(.wake, "Project event") }
        return EngineEvent(.wake, asks.count == 1 ? first.label : "\(asks.count) updates", tone: first.tone, items: asks)
    }

    private static func item(_ need: String, _ summary: String) -> Item {
        let (label, tone): (String, Tone) = needs[need] ?? (String(need.prefix(1)).uppercased() + String(need.dropFirst()), .idle)
        let m = summary.groups(#"^([a-z0-9][a-z0-9-]*): ([\s\S]*)$"#)
        // The label already says what the engine repeats after the worker's name.
        let text = (m?[2] ?? summary)
            .replacing(#"^(merged|done|asks|match a rule|pick an agent|could not start|blocked|failed):\s*"#, "")
            .replacing(#" Start any work that was waiting on it\.$"#, "")
            .replacing(#"\.$"#, "")
        return Item(label: label, tone: tone, worker: m?[1], text: text)
    }

    // ---- notes ----

    private static func note(_ t: String) -> EngineEvent? {
        guard t.hasPrefix("Engine note: ") else { return nil }
        let what = String(t.dropFirst("Engine note: ".count))
        if let c = command(what) { return c }
        for (prefix, title) in [("Project memory:", "Project memory updated"), ("Memory shared by every Project:", "Shared memory updated")] where what.hasPrefix(prefix) {
            // The entry follows the first paragraph, indented.
            let said = what.dropFirst(prefix.count).trimmingCharacters(in: .whitespaces)
            let entry = said.components(separatedBy: "\n\n").dropFirst().joined(separator: "\n\n").replacing(#"(?m)^  "#, "")
            return EngineEvent(.memory, title, body: entry.isEmpty ? said : entry)
        }
        if what.hasPrefix("the user set this Project's persona to ") { return EngineEvent(.note, "Persona changed", body: what) }
        return EngineEvent(.note, "Engine note", body: what)
    }

    /// Catch up, Status report and Wrap up: what was asked for, not the facts the engine gathered.
    private static func command(_ what: String) -> EngineEvent? {
        if what.hasPrefix("The user asked to catch up") { return EngineEvent(.command, "You asked to catch up", body: what) }
        if what.hasPrefix("The user asked for a status report") { return EngineEvent(.command, "You asked for a status report", body: what) }
        if what.hasPrefix("The user asked you to wrap up") { return EngineEvent(.command, "You asked to wrap up", body: what) }
        guard let full = what.groups(#"^Your context holds about (\d+)k tokens"#) else { return nil }
        return EngineEvent(.command, "Wrap up before compacting", detail: "The conversation holds about \(full[1])k tokens", body: what)
    }

    // ---- background jobs ----

    private static func job(_ description: String, status: String, exit: Int?, ran: String? = nil, output: String? = nil) -> EngineEvent {
        let failed = status.groups(#"(?i)^(failed|error|killed|timed?[ _-]?out)$"#) != nil || (exit ?? 0) != 0
        let fine = status.groups(#"(?i)^(completed|succeeded|success|done|ok)$"#) != nil
        var facts = [failed ? "Failed" : fine ? "Finished" : String(status.prefix(1)).uppercased() + String(status.dropFirst())]
        if failed, let exit { facts.append("exit \(exit)") }
        if let ran { facts.append("ran \(ran)") }
        return EngineEvent(.job, description, tone: failed ? .failed : fine ? .ready : .idle, detail: facts.joined(separator: " · "), body: output)
    }

    /// Kiro's `[JOB NOTIFICATION]`.
    private static func kiroJob(_ t: String) -> EngineEvent? {
        guard t.hasPrefix("[JOB NOTIFICATION]") else { return nil }
        let n = t.groups(#"<notification\b([^>]*)>([\s\S]*)</notification>"#)
        let head = n?[1] ?? ""
        func attr(_ name: String) -> String? { head.groups(#"\b"# + name + #"="([^"]*)""#).map { unescape($0[1]) } }
        var output = n.flatMap { tag("result", in: $0[2]) } ?? ""
        var exit = attr("exitCode").flatMap(Int.init)
        if let code = output.groups(#"\n?Exit Code: (-?\d+)\s*$"#) {
            exit = exit ?? Int(code[1])
            output = String(output.dropLast(code[0].count))
        }
        output = output.replacing(#"^\s*Output:\n?"#, "").trimmingCharacters(in: .whitespacesAndNewlines)
        let status = attr("status") ?? exit.map { $0 == 0 ? "completed" : "failed" } ?? "ended"
        return job(attr("description").flatMap { $0.isEmpty ? nil : $0 } ?? "Background job", status: status, exit: exit, ran: attr("ranFor"), output: output)
    }

    /// Claude Code's `<task-notification>`, alone or with a pointer to its output.
    private static func claudeJob(_ t: String) -> EngineEvent? {
        guard let m = t.groups(#"^<task-notification>([\s\S]*?)</task-notification>([\s\S]*)$"#) else { return nil }
        let rest = m[2].trimmingCharacters(in: .whitespacesAndNewlines)
        guard rest.isEmpty || rest.groups(#"^Read the output file to retrieve the result: \S+$"#) != nil,
              let summary = tag("summary", in: m[1])?.trimmingCharacters(in: .whitespacesAndNewlines),
              !summary.isEmpty, summary != "Stop hook feedback" else { return nil }
        let q = summary.groups(#"^Background (?:command|task|shell command) "([\s\S]+)" (\w+)(?: \(exit code (-?\d+)\))?"#)
        let status = tag("status", in: m[1])?.trimmingCharacters(in: .whitespacesAndNewlines) ?? q?[2] ?? "ended"
        return job(q?[1] ?? summary, status: status, exit: q.flatMap { Int($0[3]) })
    }

    /// What else a harness wraps in its own tags. Words outside them were typed by a person.
    private static func tagged(_ t: String) -> EngineEvent? {
        if t.groups(#"^<(local-command-stdout|local-command-stderr|command-name|command-message|bash-stdout|bash-stderr)>"#) != nil {
            return EngineEvent(.note, "Local command output", body: t)
        }
        let rest = t.replacing(#"<(task-notification|system-reminder)>[\s\S]*?</\1>"#, "")
        guard rest != t, rest.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        let said = (tag("system-reminder", in: t) ?? tag("summary", in: t) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if said.range(of: "watcher auto-arm FAILED", options: .caseInsensitive) != nil {
            return EngineEvent(.warning, "Project monitoring could not restart", tone: .failed, body: said)
        }
        return EngineEvent(.note, "Engine note", body: said)
    }

    private static func tag(_ name: String, in text: String) -> String? { text.groups("<\(name)>([\\s\\S]*?)</\(name)>")?[1] }

    private static func unescape(_ s: String) -> String {
        [("&quot;", "\""), ("&apos;", "'"), ("&#39;", "'"), ("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&")]
            .reduce(s) { $0.replacingOccurrences(of: $1.0, with: $1.1) }
    }
}

/// What a sent message carries besides its words: the object it is about (app/src/objectRefs.ts)
/// and the side chat briefs after it (app/src/sideChat.ts).
public struct SaidMessage: Equatable, Sendable {
    public struct About: Equatable, Sendable {
        public var title: String
        /// The desktop app's own route, such as `#/t/tsk_1`.
        public var link: String
    }

    public struct Brief: Equatable, Sendable {
        /// `Do this`, `For context`, `Remember` or `Needs a decision`.
        public var intent: String
        public var chat: String
        public var ask: String
    }

    public var about: About?
    public var body: String
    public var briefs: [Brief] = []

    public init(_ text: String) {
        body = text
        let head = #"(?m)^(?:Brief|Update) from side chat sc[_-][\w-]+ "(.*)"(?: about .*)? \[(Do this|For context|Remember|Needs a decision)\]$"#
        if let start = body.range(of: head, options: .regularExpression)?.lowerBound {
            let tail = String(body[start...])
            var found: [Brief] = []
            for line in tail.components(separatedBy: "\n") {
                if let m = line.groups(head) {
                    found.append(Brief(intent: m[2], chat: m[1], ask: ""))
                } else if line.hasPrefix("Ask: "), let last = found.indices.last, found[last].ask.isEmpty {
                    found[last].ask = String(line.dropFirst(5))
                }
            }
            if found.allSatisfy({ !$0.ask.isEmpty }) {
                briefs = found
                body = body[..<start].trimmingCharacters(in: .whitespacesAndNewlines)
            }
        }
        if let m = body.groups(#"^About "(.*)" \((#/[^\s)]*)\):[ \t]*(?:\r?\n|$)"#) {
            about = About(title: m[1], link: m[2])
            body = String(body.dropFirst(m[0].count))
        }
    }
}

extension String {
    /// The first match of `pattern` and its groups, empty where one took no part.
    func groups(_ pattern: String) -> [String]? {
        guard let re = try? NSRegularExpression(pattern: pattern),
              let m = re.firstMatch(in: self, range: NSRange(startIndex..., in: self)) else { return nil }
        return (0..<m.numberOfRanges).map { i in Range(m.range(at: i), in: self).map { String(self[$0]) } ?? "" }
    }

    func replacing(_ pattern: String, _ with: String) -> String {
        replacingOccurrences(of: pattern, with: with, options: .regularExpression)
    }
}
