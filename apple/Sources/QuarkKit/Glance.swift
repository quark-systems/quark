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
    /// What waits on the person, oldest first: the first few of `waiting`.
    public private(set) var items: [AttentionItem]
    public private(set) var waiting: Int
    public private(set) var projects: [Row]

    /// More than the largest widget shows; the Keychain is no place for more.
    static let most = 12

    public init(readAt: Date, items: [AttentionItem], projects: [Row]) {
        self.readAt = readAt
        self.items = items.prefix(Self.most).map(Self.short)
        waiting = items.count
        self.projects = Array(projects.prefix(Self.most))
    }

    private static func short(_ item: AttentionItem) -> AttentionItem {
        var item = item
        item.title = String(item.title.prefix(200))
        return item
    }

    /// Takes away what is settled.
    public mutating func settle(_ id: String) {
        guard items.contains(where: { $0.targetId == id }) else { return }
        items.removeAll { $0.targetId == id }
        waiting -= 1
    }

    /// The app's own link to where `item` is dealt with.
    public static func link(_ item: AttentionItem) -> URL { link(DeskLink(item), project: item.projectId, title: String(item.title.prefix(80))) }

    public static func link(_ project: Row) -> URL { link(.project(project.id), project: project.id, title: project.name) }

    private static func link(_ place: DeskLink, project: String, title: String) -> URL {
        var c = URLComponents(url: place.url, resolvingAgainstBaseURL: false)!
        c.queryItems = [URLQueryItem(name: "project", value: project), URLQueryItem(name: "title", value: title)]
        return c.url!
    }
}

#if canImport(CryptoKit) && canImport(Security)
extension Glance {
    /// Adds what a notification says needs the person.
    public mutating func add(_ note: PushNote, at date: Date) {
        guard let id = note.id, !items.contains(where: { $0.targetId == id }) else { return }
        let kind: AttentionKind
        switch note.about {
        case .decision: kind = .decision
        case .worker where note.failed == true: kind = .worker
        default: return
        }
        waiting += 1
        if items.count < Self.most {
            items.append(Self.short(AttentionItem(key: "\(kind.rawValue):\(id)", kind: kind, targetId: id, title: note.body ?? "", projectId: note.project,
                                                  projectName: note.title ?? "", since: ISO8601DateFormatter().string(from: date))))
        }
        if let i = projects.firstIndex(where: { $0.id == note.project }) {
            projects[i].attention += 1
            projects[i].tone = .needsYou
            projects[i].line = "Needs you"
        }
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
