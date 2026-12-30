import Foundation

/// What the iPhone and iPad widgets show. They can't read a Quark themselves, because only the
/// app renews its sign-in: the app leaves this for them each time it reads, and the notification
/// extension adds what arrives in between.
public struct Glance: Codable, Equatable, Sendable {
    /// A Project's row.
    public struct Row: Codable, Equatable, Identifiable, Sendable {
        public var id: String
        public var name: String
        public var tone: Tone
        /// What it is doing; nil when quiet.
        public var line: String?
        public var lastActive: Date?
        /// How many things there wait on the person.
        public var attention: Int
        /// What it was doing before a notification said that it needs the person.
        var before: Before?

        struct Before: Codable, Equatable, Sendable {
            var tone: Tone
            var line: String?
        }

        public init(id: String, name: String, tone: Tone, line: String?, lastActive: Date?, attention: Int) {
            self.id = id
            self.name = name
            self.tone = tone
            self.line = line
            self.lastActive = lastActive
            self.attention = attention
        }
    }

    public var readAt: Date
    /// The sign-in `projects` and the items written by the app were read from, if any.
    /// Absent in a Glance saved by an earlier version.
    public var signIn: PushSignIn?
    /// What waits on the person, oldest first: the first few of `waiting`.
    public private(set) var items: [AttentionItem]
    public var waiting: Int { projectOf.count }
    /// Everything that waits, by sign-in and id: `items` may leave some out.
    /// Two sign-ins can wait on the same Project or decision id, so the sign-in
    /// is part of the key; an entry without one came from the old shared key.
    private var projectOf: [String: Entry]
    /// Each waiting thing's item keys, by its `projectOf` key. The item key
    /// names the sign-in too, so two sign-ins waiting on the same id each
    /// have their own item; one entry can own several items of the same id,
    /// of different kinds (a worker and a pull request).
    private var itemKeyOf: [String: [String]]

    private struct Entry: Codable, Equatable, Sendable {
        var project: String
        var targetId: String
        var signIn: PushSignIn?
        /// Whether the row counts this entry, though its sign-in is not the
        /// one the rows were read from: it took the place of a counted entry
        /// without a sign-in. Absent in a state saved before the mark.
        var countsInRow: Bool?

        init(project: String, targetId: String, signIn: PushSignIn?, countsInRow: Bool? = nil) {
            self.project = project
            self.targetId = targetId
            self.signIn = signIn
            self.countsInRow = countsInRow
        }

        enum CodingKeys: String, CodingKey { case project, targetId, signIn, countsInRow }

        // A Glance saved by an earlier version held the Project as a bare string
        // under the bare id, with no sign-in and no target id of its own.
        init(from decoder: Decoder) throws {
            if let string = try? decoder.singleValueContainer().decode(String.self) {
                project = string
                targetId = ""
                signIn = nil
                countsInRow = nil
                return
            }
            let container = try decoder.container(keyedBy: CodingKeys.self)
            project = try container.decode(String.self, forKey: .project)
            targetId = try container.decodeIfPresent(String.self, forKey: .targetId) ?? ""
            signIn = try container.decodeIfPresent(PushSignIn.self, forKey: .signIn)
            countsInRow = try container.decodeIfPresent(Bool.self, forKey: .countsInRow)
        }
    }

    public private(set) var projects: [Row]

    enum CodingKeys: String, CodingKey { case readAt, signIn, items, projectOf, itemKeyOf, projects }

    /// More than the largest widget shows; the Keychain is no place for more.
    static let most = 12

    public init(readAt: Date, items: [AttentionItem], projects: [Row], signIn: PushSignIn? = nil) {
        self.readAt = readAt
        self.signIn = signIn
        self.items = items.prefix(Self.most).map(Self.short)
        var byKey: [String: Entry] = [:]
        var keys: [String: [String]] = [:]
        for item in items {
            let key = Self.key(signIn: signIn, id: item.targetId)
            if byKey[key] == nil {
                byKey[key] = Entry(project: item.projectId, targetId: item.targetId, signIn: signIn)
            }
            if self.items.contains(where: { $0.key == item.key }) {
                keys[key, default: []].append(item.key)
            }
        }
        projectOf = byKey
        itemKeyOf = keys
        self.projects = Array(projects.prefix(Self.most))
    }

    private static func key(signIn: PushSignIn?, id: String) -> String { "\(signIn?.id ?? "")\u{0}\(id)" }

    /// The item key for a waiting thing: the sign-in is part of it, so two
    /// sign-ins waiting on the same id do not share an item.
    private static func itemKey(kind: AttentionKind, signIn: PushSignIn?, id: String) -> String {
        signIn.map { "\(kind.rawValue):\($0.id):\(id)" } ?? "\(kind.rawValue):\(id)"
    }

    private static func short(_ item: AttentionItem) -> AttentionItem {
        var item = item
        item.title = String(item.title.prefix(200))
        return item
    }

    /// Takes away what is settled, as `PushCleanup.clearedMatches` does: an entry
    /// without a sign-in goes by id, one with a sign-in only for its own.
    public mutating func settle(_ id: String, signIn: PushSignIn? = nil) {
        let key = Self.key(signIn: signIn, id: id)
        let entry: Entry
        let foundKey: String
        if let found = projectOf[key] {
            entry = found
            foundKey = key
        } else if let legacy = projectOf.first(where: { $0.value.signIn == nil && $0.value.targetId == id }) {
            // An entry without a sign-in goes by id, whichever sign-in settled it.
            entry = legacy.value
            foundKey = legacy.key
        } else {
            return
        }
        projectOf.removeValue(forKey: foundKey)
        if let itemKeys = itemKeyOf.removeValue(forKey: foundKey) {
            items.removeAll { itemKeys.contains($0.key) }
        }
        // The rows change only for the sign-in they were read from (or, when
        // neither side names one, as before), or for an entry marked as
        // counted in them.
        guard entry.signIn == self.signIn || entry.countsInRow == true, let i = projects.firstIndex(where: { $0.id == entry.project }) else { return }
        projects[i].attention = max(0, projects[i].attention - 1)
        guard projects[i].attention == 0, projects[i].tone == .needsYou else { return }
        projects[i].tone = projects[i].before?.tone ?? .idle
        projects[i].line = projects[i].before?.line
        projects[i].before = nil
    }

    /// Takes away everything of the given sign-ins, and entries without a
    /// sign-in whose Project one of the removed connections knew. The rows go
    /// when they were read from one of the removed sign-ins, and, when no
    /// sign-in read them, rows whose id one of the removed connections knew.
    /// Returns whether anything changed.
    @discardableResult
    public mutating func remove(signIns removed: Set<PushSignIn>, knownProjects: Set<String>) -> Bool {
        let gone = projectOf.filter { entry in
            if let signIn = entry.value.signIn { return removed.contains(signIn) }
            return knownProjects.contains(entry.value.project)
        }
        let rowsGone = signIn.map(removed.contains) ?? false
        var changed = !gone.isEmpty || rowsGone
        if signIn == nil, knownProjects.isEmpty == false {
            let before = projects.count
            projects.removeAll { knownProjects.contains($0.id) }
            changed = changed || projects.count != before
        }
        guard changed else { return false }
        for (_, entry) in gone where entry.signIn == signIn || entry.countsInRow == true {
            guard let i = projects.firstIndex(where: { $0.id == entry.project }) else { continue }
            projects[i].attention = max(0, projects[i].attention - 1)
            if projects[i].attention == 0, projects[i].tone == .needsYou {
                projects[i].tone = projects[i].before?.tone ?? .idle
                projects[i].line = projects[i].before?.line
                projects[i].before = nil
            }
        }
        for key in gone.keys {
            projectOf.removeValue(forKey: key)
            if let itemKeys = itemKeyOf.removeValue(forKey: key) {
                items.removeAll { itemKeys.contains($0.key) }
            }
        }
        if rowsGone { projects = []; self.signIn = nil }
        return true
    }

    /// The app's own link to where `item` is dealt with.
    public static func link(_ item: AttentionItem, signIn: PushSignIn? = nil) -> URL {
        link(DeskLink(item), project: item.projectId, title: String(item.title.prefix(80)), signIn: signIn)
    }

    public static func link(_ project: Row, signIn: PushSignIn? = nil) -> URL {
        link(.project(project.id), project: project.id, title: project.name, signIn: signIn)
    }

    /// This Glance's link, naming the sign-in of the waiting thing with this
    /// item's key.
    public func link(_ item: AttentionItem) -> URL {
        let signIn = projectOf.first { itemKeyOf[$0.key]?.contains(item.key) == true }?.value.signIn
        return Self.link(item, signIn: signIn)
    }

    public func link(_ project: Row) -> URL { Self.link(project, signIn: signIn) }

    private static func link(_ place: DeskLink, project: String, title: String, signIn: PushSignIn? = nil) -> URL {
        var c = URLComponents(url: place.url, resolvingAgainstBaseURL: false)!
        var queryItems = [URLQueryItem(name: "project", value: project), URLQueryItem(name: "title", value: title)]
        if let signIn { queryItems.append(URLQueryItem(name: "signIn", value: signIn.id)) }
        c.queryItems = queryItems
        return c.url!
    }
}

extension Glance {
    // A Glance saved by an earlier version has no sign-in and bare-id keys:
    // the generated decoder would refuse the missing key, so decode it by
    // hand and bring its keys into the sign-in + id form.
    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        readAt = try container.decode(Date.self, forKey: .readAt)
        signIn = try container.decodeIfPresent(PushSignIn.self, forKey: .signIn)
        items = try container.decode([AttentionItem].self, forKey: .items)
        let decoded = try container.decode([String: Entry].self, forKey: .projectOf)
        var normalized: [String: Entry] = [:]
        for (key, var entry) in decoded {
            if entry.targetId.isEmpty {
                entry.targetId = key.split(separator: "\u{0}", maxSplits: 1).last.map(String.init) ?? key
            }
            normalized[Self.key(signIn: entry.signIn, id: entry.targetId)] = entry
        }
        projectOf = normalized
        if let saved = try? container.decode([String: [String]].self, forKey: .itemKeyOf) {
            itemKeyOf = saved.filter { normalized[$0.key] != nil }
        } else if let saved = try? container.decode([String: String].self, forKey: .itemKeyOf) {
            // Saved before an entry could own several items: one key each.
            itemKeyOf = saved.filter { normalized[$0.key] != nil }.mapValues { [$0] }
        } else {
            // No item keys were saved: match each item to the entry with its
            // id and the Glance's sign-in, which is how the app wrote them.
            let readSignIn = signIn
            var rebuilt: [String: [String]] = [:]
            for item in items {
                if let entry = normalized.first(where: { $0.value.targetId == item.targetId && $0.value.signIn == readSignIn }) {
                    rebuilt[entry.key, default: []].append(item.key)
                }
            }
            itemKeyOf = rebuilt
        }
        projects = try container.decode([Row].self, forKey: .projects)
    }
}

#if canImport(CryptoKit) && canImport(Security)
extension Glance {
    /// Adds what a notification says needs the person.
    public mutating func add(_ note: PushNote, at date: Date, signIn: PushSignIn?) {
        guard let id = note.id else { return }
        let key = Self.key(signIn: signIn, id: id)
        guard projectOf[key] == nil else { return }
        let kind: AttentionKind
        switch note.about {
        case .decision: kind = .decision
        case .worker where note.failed == true: kind = .worker
        default: return
        }
        // An entry without a sign-in for the same id and Project, saved by
        // the older version: this one takes its place, so it counts once,
        // with its sign-in, and the row's count does not move.
        let replacedLegacy = projectOf.first { $0.value.signIn == nil && $0.value.targetId == id && $0.value.project == note.project }
        if let replaced = replacedLegacy {
            projectOf.removeValue(forKey: replaced.key)
            if let itemKeys = itemKeyOf.removeValue(forKey: replaced.key) {
                items.removeAll { itemKeys.contains($0.key) }
            }
        }
        // The new entry remembers whether the replaced one counted in the
        // row, so settling or removing it lowers the count as its
        // predecessor would have.
        let counted = replacedLegacy.map { $0.value.countsInRow ?? ($0.value.signIn == self.signIn) }
        projectOf[key] = Entry(project: note.project, targetId: id, signIn: signIn, countsInRow: counted)
        if items.count < Self.most {
            let item = AttentionItem(key: Self.itemKey(kind: kind, signIn: signIn, id: id), kind: kind, targetId: id,
                                     title: note.body ?? "", projectId: note.project,
                                     projectName: note.title ?? "", since: ISO8601DateFormatter().string(from: date))
            items.append(Self.short(item))
            itemKeyOf[key, default: []].append(item.key)
        }
        // The rows change only when this sign-in read them; the waiting thing
        // is added in any case.
        guard replacedLegacy == nil, signIn == self.signIn, let i = projects.firstIndex(where: { $0.id == note.project }) else { return }
        projects[i].attention += 1
        if projects[i].tone != .needsYou { projects[i].before = .init(tone: projects[i].tone, line: projects[i].line) }
        projects[i].tone = .needsYou
        projects[i].line = "Needs you"
    }

    private static let service = "Quark widgets", account = "glance"

    public static func saved() -> Glance? {
        SharedKeychain.read(service: service, account: account).flatMap { try? JSONDecoder().decode(Glance.self, from: $0) }
    }

    /// Whether it says anything new and was saved.
    public func save() -> Bool {
        if var old = Self.saved(), readAt.timeIntervalSince(old.readAt) < 300 {
            old.readAt = readAt
            if old == self { return false }
        }
        guard let data = try? JSONEncoder().encode(self) else { return false }
        return (try? SharedKeychain.save(data, service: Self.service, account: Self.account)) != nil
    }

    public static func forget() { SharedKeychain.remove(service: service, account: account) }
}
#endif
