#if canImport(CryptoKit)
import CryptoKit
#endif
import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

// Signing in to Quark Cloud and what it says about the person: their orgs, their Quark in
// each, and their Projects. As crates/quark-client/src/cloud.rs does for the desktop app.

/// `GET /v1/me`.
public struct CloudAccount: Codable, Equatable, Sendable {
    public var user: CloudUser
    public var orgs: [CloudOrg]

    public init(user: CloudUser, orgs: [CloudOrg]) {
        self.user = user
        self.orgs = orgs
    }
}

public struct CloudUser: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var login: String?

    public init(id: String, name: String, login: String? = nil) {
        self.id = id
        self.name = name
        self.login = login
    }
}

public struct CloudOrg: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String

    public init(id: String, name: String) {
        self.id = id
        self.name = name
    }
}

/// One Quark of an org (`GET /v1/orgs/{org}/data-planes`). People never see it, only its Projects.
public struct CloudRuntime: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    /// `active` once it can be used.
    public var status: String
    public var address: String?
    /// The person it belongs to.
    public var createdBy: String?

    /// The address checked as a typed one is (`QuarkAddress.cloudAddress`).
    /// Nil when Quark Cloud named an unusable one: show it as unusable
    /// and send no token there.
    public var usableAddress: URL? { address.flatMap(QuarkAddress.cloudAddress) }
    public var addressProblem: String? {
        guard address != nil, usableAddress == nil else { return nil }
        return "Quark Cloud named an address that can't be used."
    }
}

/// A Project as Quark Cloud knows it, which it does while the Quark it is on sleeps.
public struct CloudProject: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var status: String
    /// `working`, `needs_you` or `idle`.
    public var activity: String?
    public var lastActive: Date?
    /// The runtime it is on.
    public var runtime: String

    public var tone: Tone {
        switch activity {
        case "working": return .busy
        case "needs_you": return .needsYou
        default: return status == "failed" ? .failed : .idle
        }
    }
}

/// One sign-in through the browser: GitHub, then back to the app with a one-time code only
/// this sign-in can use (PKCE). A class, so an answer can mark the attempt used once.
public final class CloudSignIn: @unchecked Sendable {
    public static let scheme = "quark"
    static let redirect = "quark://signed-in"

    public let control: String
    let verifier: String
    let state: String
    private let usedLock = NSLock()
    private var used = false

    /// `address` is what the person typed; a missing `https://` is added.
    public init(address: String) throws {
        control = try Self.controlURL(address)
        verifier = Self.random()
        state = Self.random()
    }

    /// `https://…`, or a loopback `http://…` for a Quark Cloud run locally.
    public static func controlURL(_ address: String) throws -> String {
        var raw = address.trimmingCharacters(in: .whitespacesAndNewlines)
        if !raw.isEmpty, !raw.contains("://") { raw = "https://" + raw }
        guard let c = URLComponents(string: raw), let host = c.host?.lowercased(), !host.isEmpty,
              c.user == nil, c.password == nil else { throw CloudError.badAddress }
        let loopback = host == "localhost" || host.hasSuffix(".localhost") || host == "127.0.0.1" || host == "[::1]" || host == "::1"
        guard c.scheme == "https" || (c.scheme == "http" && loopback) else { throw CloudError.badAddress }
        var out = URLComponents()
        out.scheme = c.scheme
        out.host = c.host
        out.port = c.port
        guard let url = out.string else { throw CloudError.badAddress }
        return url
    }

    /// Where the browser starts. `device` names this sign-in on the person's account page.
    public func startURL(device: String) -> URL {
        var c = URLComponents(string: "\(control)/v1/auth/github/start")!
        c.queryItems = [
            .init(name: "redirect_uri", value: Self.redirect),
            .init(name: "code_challenge", value: Self.challenge(verifier)),
            .init(name: "code_challenge_method", value: "S256"),
            .init(name: "state", value: state),
            .init(name: "device", value: String(device.prefix(80))),
        ]
        return c.url!
    }

    /// The one-time code in the link the browser came back with. Only the
    /// exact link `redirect` named, each parameter at most once, and only
    /// once per attempt: a second answer is refused, also when the first
    /// failed. The attempt is marked used before anything is checked.
    func code(from callback: URL) throws -> String {
        usedLock.lock()
        let first = !used
        used = true
        usedLock.unlock()
        guard first else { throw CloudError.refused("already_used") }
        guard let c = URLComponents(url: callback, resolvingAgainstBaseURL: false),
              c.scheme?.lowercased() == Self.scheme, c.host?.lowercased() == "signed-in",
              c.path.isEmpty, c.user == nil, c.password == nil, c.fragment == nil,
              let items = c.queryItems else { throw CloudError.refused("bad_answer") }
        var seen: Set<String> = []
        for item in items where !seen.insert(item.name).inserted {
            throw CloudError.refused("bad_answer")
        }
        func value(_ name: String) -> String? { items.first { $0.name == name }?.value }
        if let error = value("error") { throw CloudError.refused(ServerText.cap(error, limit: 100)) }
        guard value("state") == state, let code = value("code"), !code.isEmpty else { throw CloudError.refused("bad_answer") }
        return code
    }

    static func random() -> String {
        var g = SystemRandomNumberGenerator()
        return base64url(Data((0..<32).map { _ in UInt8.random(in: .min ... .max, using: &g) }))
    }

    static func base64url(_ d: Data) -> String {
        d.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    static func challenge(_ verifier: String) -> String {
        #if canImport(CryptoKit)
        return base64url(Data(SHA256.hash(data: Data(verifier.utf8))))
        #else
        fatalError("signing in needs CryptoKit")
        #endif
    }
}

extension QuarkCloud {
    /// Finishes a sign-in with the link the browser came back with, and keeps it.
    public func finish(_ signIn: CloudSignIn, callback: URL) async throws {
        let code = try signIn.code(from: callback)
        let body = try JSONSerialization.data(withJSONObject: ["code": code, "code_verifier": signIn.verifier])
        let data = try await request("POST", signIn.control, "/v1/auth/token", body: body, bearer: nil)
        let t = try JSONDecoder().decode(Tokens.self, from: data)
        let store = self.store, secrets = self.secrets
        try store.withLock { try secrets.set(ConnectionStore.cloudAccount(signIn.control), t.refreshToken) }
        forget(signIn.control)
        sessions[signIn.control] = (t.accessToken, Self.until(t.expiresIn))
        markSignedIn(signIn.control, true)
    }

    public func isSignedIn(_ control: String) -> Bool {
        ((try? secrets.get(ConnectionStore.cloudAccount(control))) ?? nil) != nil
    }

    /// Signs this device out. The sign-in is gone here even when Quark Cloud can't be told.
    public func signOut(_ control: String) async {
        let refresh = signOutLocal(control)
        await signOutServer(control, refresh: refresh)
    }

    /// The local part of signing out: the sign-in is gone on this device at
    /// once. Returns the refresh token, for `signOutServer`.
    public func signOutLocal(_ control: String) -> String? {
        forget(control)
        let account = ConnectionStore.cloudAccount(control)
        let store = self.store, secrets = self.secrets
        var refresh: String?
        try? store.withLock {
            refresh = try secrets.get(account)
            try secrets.delete(account)
        }
        markSignedIn(control, false)
        return refresh
    }

    /// Tells Quark Cloud the sign-in ended. The caller decides whether to
    /// wait for it.
    public func signOutServer(_ control: String, refresh: String?) async {
        guard let refresh, let body = try? JSONSerialization.data(withJSONObject: ["refresh_token": refresh]) else { return }
        _ = try? await request("POST", control, "/v1/auth/logout", body: body, bearer: nil)
    }

    public func account(_ control: String) async throws -> CloudAccount {
        try await read(control, "/v1/me")
    }

    /// The person's own Quark in an org, or nil when they have none there yet.
    public func runtime(_ control: String, org: String, of user: String) async throws -> CloudRuntime? {
        struct Answer: Decodable { var dataPlanes: [CloudRuntime] }
        let all: Answer = try await read(control, "/v1/orgs/\(QuarkClient.segment(org))/data-planes")
        let own = all.dataPlanes.filter { $0.createdBy == user }
        return own.first { $0.status == "active" } ?? own.first
    }

    /// The Projects on one runtime. An org admin is sent everyone's, so the rest are left out.
    public func projects(_ control: String, org: String, runtime: String) async throws -> [CloudProject] {
        struct Answer: Decodable { var projects: [CloudProject] }
        let all: Answer = try await read(control, "/v1/orgs/\(QuarkClient.segment(org))/projects")
        return all.projects.filter { $0.runtime == runtime }
    }

    private func read<T: Decodable>(_ control: String, _ path: String) async throws -> T {
        do {
            let data = try await request("GET", control, path, body: nil, bearer: try await sessionToken(control))
            return try JSONDecoder.quark.decode(T.self, from: data)
        } catch CloudError.status(401, _) {
            // The session ended early (a restart, a changed key): renew it once.
            sessions[control] = nil
            let data = try await request("GET", control, path, body: nil, bearer: try await sessionToken(control))
            return try JSONDecoder.quark.decode(T.self, from: data)
        }
    }

    func request(_ method: String, _ control: String, _ path: String, body: Data?, bearer: String?) async throws -> Data {
        guard let url = URL(string: control + path) else { throw CloudError.badAddress }
        var req = URLRequest(url: url)
        req.httpMethod = method
        req.timeoutInterval = 30
        if let body {
            req.httpBody = body
            req.setValue("application/json", forHTTPHeaderField: "content-type")
        }
        if let bearer { req.setValue("Bearer \(bearer)", forHTTPHeaderField: "authorization") }
        let (data, resp) = try await quarkFetch(session: session, request: req,
            limit: path == "/v1/auth/token" ? AnswerLimits.signIn : nil,
            redirectError: { CloudError.redirectRefused }, tooLargeError: { CloudError.answerTooLarge })
        let status = (resp as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let detail = (try? JSONDecoder().decode(ErrorBody.self, from: data))?.error.message
            throw CloudError.status(status, detail.map { ServerText.cap($0) } ?? "no reason given")
        }
        return data
    }

    private func forget(_ control: String) {
        sessions[control] = nil
        tokens = tokens.filter { !$0.key.hasPrefix(control + "|") }
    }
}
