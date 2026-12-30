import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// The quarkd HTTP API, as Quark's Apple apps use it.
public struct QuarkClient: Sendable {
    /// Where the desktop app also looks for quarkd unless `QUARK_DAEMON` says otherwise.
    public static let defaultBase = URL(string: "http://127.0.0.1:7380")!

    public var base: URL
    var session: URLSession
    /// The token for each request: a Quark Cluster's, or this device's own (`DeviceSignIns`); nil
    /// for this Mac's quarkd.
    public var bearer: (@Sendable () async throws -> String)?

    public init(base: URL = QuarkClient.configuredBase(), session: URLSession = .quark,
                bearer: (@Sendable () async throws -> String)? = nil) {
        self.base = base
        self.session = session
        self.bearer = bearer
    }

    /// `QUARK_DAEMON` when set, as for the desktop app, else the default address.
    public static func configuredBase(_ env: [String: String] = ProcessInfo.processInfo.environment) -> URL {
        if let d = env["QUARK_DAEMON"], !d.isEmpty, let url = URL(string: d) { return url }
        return defaultBase
    }

    public func health(timeout: TimeInterval = 30) async throws -> Health {
        try await get("/v1/health", timeout: timeout)
    }

    /// What needs you and every Project's agents.
    public func status() async throws -> StatusView {
        try await get("/v1/status")
    }

    /// The newest moments across every Project (`GET /v1/activity`).
    public func activity(limit: Int = 40) async throws -> ActivityPage {
        try await get("/v1/activity", query: [URLQueryItem(name: "limit", value: String(limit))])
    }

    /// The collections the Projects list groups by.
    public func collections() async throws -> [ProjectCollection] {
        try await get("/v1/collections")
    }

    /// App-wide preferences, such as whether Projects are grouped.
    public func preferences() async throws -> Preferences {
        try await get("/v1/preferences")
    }

    /// Every account with its latest quota reading. `refresh` reads each
    /// account's quota now instead of returning the last reading.
    /// Every account. `refresh` has quarkd read each one's quota first,
    /// which takes as long as the slowest reader (Kiro's can take a minute).
    public func accounts(refresh: Bool = false) async throws -> [Account] {
        try await get(
            "/v1/accounts",
            query: refresh ? [URLQueryItem(name: "refresh", value: "true")] : [],
            timeout: refresh ? 150 : 30
        )
    }

    public func harnesses() async throws -> [Harness] {
        try await get("/v1/harnesses")
    }

    public func hosts(hours: Int = 1) async throws -> HostsView {
        try await get("/v1/hosts", query: [URLQueryItem(name: "hours", value: String(hours))])
    }

    /// What quarkd's updater last found.
    public func update() async throws -> UpdateStatus {
        try await get("/v1/update")
    }

    /// Checks the update feed now (Check for Updates…).
    public func checkUpdate() async throws -> UpdateStatus {
        try await send("POST", "/v1/update/check", timeout: 120)
    }

    /// Installs the downloaded update; quarkd and both apps restart.
    public func installUpdate() async throws -> UpdateStatus {
        try await send("POST", "/v1/update/install", timeout: 120)
    }

    /// Goes back to the Quark the last update replaced.
    public func rollBackUpdate() async throws -> UpdateStatus {
        try await send("POST", "/v1/update/rollback", timeout: 60)
    }

    /// The WebSocket URL of the event stream, replaying after `cursor` when given.
    public func eventsURL(cursor: Int64?) -> URL {
        var c = URLComponents(url: base.appendingPathComponent("v1/events"), resolvingAgainstBaseURL: false)!
        c.scheme = base.scheme == "https" ? "wss" : "ws"
        if let cursor { c.queryItems = [URLQueryItem(name: "cursor", value: String(cursor))] }
        return c.url!
    }

    /// The request that opens the event stream. The token goes in a header, never in the
    /// URL, which every proxy on the way may log.
    func eventsRequest(cursor: Int64?) async throws -> URLRequest {
        var req = URLRequest(url: eventsURL(cursor: cursor))
        if let bearer { req.setValue("Bearer \(try await bearer())", forHTTPHeaderField: "authorization") }
        return req
    }

    func get<T: Decodable>(_ path: String, query: [URLQueryItem] = [], timeout: TimeInterval = 30) async throws -> T {
        try await send("GET", path, query: query, timeout: timeout)
    }

    func send<T: Decodable>(_ method: String, _ path: String, query: [URLQueryItem] = [], body: Data? = nil,
                            headers: [String: String] = [:], timeout: TimeInterval = 30, limit: Int? = nil) async throws -> T {
        let data = try await data(method, path, query: query, body: body, headers: headers, timeout: timeout, limit: limit)
        return try JSONDecoder.quark.decode(T.self, from: data)
    }

    /// The answer's body, or the refusal as a `QuarkError`.
    @discardableResult
    func data(_ method: String, _ path: String, query: [URLQueryItem] = [], body: Data? = nil,
              headers: [String: String] = [:], timeout: TimeInterval = 30, limit: Int? = nil) async throws -> Data {
        // `path` is already escaped where it holds an id (`segment`).
        var c = URLComponents(url: base, resolvingAgainstBaseURL: false)!
        while c.percentEncodedPath.hasSuffix("/") { c.percentEncodedPath.removeLast() }
        c.percentEncodedPath += path
        if !query.isEmpty { c.queryItems = query }
        guard let url = c.url else { throw QuarkError.notHTTP }
        var req = URLRequest(url: url)
        req.httpMethod = method
        req.timeoutInterval = timeout
        if let body {
            req.httpBody = body
            req.setValue("application/json", forHTTPHeaderField: "content-type")
        }
        for (name, value) in headers { req.setValue(value, forHTTPHeaderField: name) }
        if let bearer { req.setValue("Bearer \(try await bearer())", forHTTPHeaderField: "authorization") }
        let (data, resp) = try await quarkFetch(session: session, request: req, limit: limit,
            redirectError: { QuarkError.redirectRefused }, tooLargeError: { QuarkError.answerTooLarge })
        guard let http = resp as? HTTPURLResponse else { throw QuarkError.notHTTP }
        guard (200..<300).contains(http.statusCode) else { throw QuarkError(http, data) }
        return data
    }

    /// `id` as one path segment.
    static func segment(_ id: String) -> String {
        id.addingPercentEncoding(withAllowedCharacters: .alphanumerics.union(CharacterSet(charactersIn: "-_.~"))) ?? id
    }
}

struct ErrorBody: Decodable {
    struct Detail: Decodable {
        var code: String?
        var message: String
    }
    var error: Detail
}

public enum QuarkError: Error, Equatable, LocalizedError {
    case notHTTP
    case status(Int, String)
    /// Quark Cloud put this Quark to sleep. Reading never wakes it; a request with
    /// `wake` does.
    case asleep
    /// It is waking; ask again in a few seconds. Holds why the last try failed, if it did.
    case waking(String?)
    /// It is saving a snapshot and answers again in about a second.
    case saving
    /// It signs devices in with a code, and this one has not signed in there, or its sign-in ended.
    case needsCode
    /// The answer sent the request to another address, and it was not
    /// followed. The target address is never named.
    case redirectRefused
    /// The answer passed its size limit.
    case answerTooLarge

    /// What the gateway in front of a Quark on Quark Cloud says with a 503
    /// (deploy/k8s/services/workspace-gateway/clusters.go).
    init(_ http: HTTPURLResponse, _ data: Data) {
        let detail = (try? JSONDecoder().decode(ErrorBody.self, from: data))?.error
        if http.statusCode == 503 {
            if http.value(forHTTPHeaderField: "x-quark-workspace-asleep") == "1" { self = .asleep; return }
            if http.value(forHTTPHeaderField: "x-quark-saving") == "1" { self = .saving; return }
            if detail?.code == "waking" { self = .waking(http.value(forHTTPHeaderField: "x-quark-wake-error").map { ServerText.cap($0) }); return }
        }
        if http.statusCode == 401, ["pairing_required", "device_signed_out"].contains(detail?.code) { self = .needsCode; return }
        self = .status(http.statusCode, detail.map { ServerText.cap($0.message) } ?? ServerText.cap(data))
    }

    /// The HTTP status it answered with, when it answered.
    public var statusCode: Int? {
        if case let .status(code, _) = self { return code }
        return nil
    }

    /// Whether the same request can succeed later with nothing changed.
    public var isTemporary: Bool {
        switch self {
        case .asleep, .waking, .saving: return true
        case let .status(code, _): return code == 408 || code == 429 || code >= 502
        case .notHTTP, .needsCode, .redirectRefused, .answerTooLarge: return false
        }
    }

    public var errorDescription: String? {
        switch self {
        case .notHTTP: return "quarkd sent something other than HTTP"
        case let .status(code, message): return "quarkd answered \(code): \(message)"
        case .asleep: return "Quark is asleep"
        case let .waking(why): return why.map { "Quark is still waking: \($0)" } ?? "Quark is waking"
        case .saving: return "Quark is saving a snapshot"
        case .needsCode: return "This device is not signed in to that Quark"
        case .redirectRefused: return "This address forwards to another one, and Quark doesn't follow that. Enter the final address."
        case .answerTooLarge: return "The answer was too large to read."
        }
    }
}
