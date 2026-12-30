import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif
#if canImport(Security)
import Security
#endif

// The connection list QuarkBar shares with the desktop app (client
// connections design, step 3). The Rust side is crates/quark-client; both
// read and write the same files and Keychain items, and both check
// crates/quark-client/tests/vectors.
//
// - `connections.json` in Application Support: names, kinds, addresses and
//   last-known state, never a secret. Writers take a `flock` on
//   `connections.lock`, re-read, change, write a temporary file and rename
//   it over, then post the Darwin notification `systems.quark.connections`.
//   Fields this version does not know are kept.
// - Secrets: login Keychain generic passwords, service "Quark connection",
//   account `cloud:<Quark Cloud URL>` for a Quark Cloud sign-in (it covers
//   all its Clusters) or the connection id. A build no team signed (one from
//   source) uses `dev-secrets.json` instead: macOS ties an item to whichever
//   such build wrote it last, and the sign-in is rewritten every few minutes,
//   so the app and QuarkBar would keep setting off the Keychain prompt.
//   QUARK_DEV_SECRETS=keychain or =file overrides that for development.

public enum ConnectionKind: String, Codable, Sendable {
    case local, hosted, cloud, unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = ConnectionKind(rawValue: raw) ?? .unknown
    }
}

public struct ConnectionState: Codable, Equatable, Sendable {
    public var signedIn: Bool?
    public var asleep: Bool?
    public var lastError: String?
    public var updatedAt: String?

    public init(signedIn: Bool? = nil, asleep: Bool? = nil, lastError: String? = nil, updatedAt: String? = nil) {
        self.signedIn = signedIn
        self.asleep = asleep
        self.lastError = lastError
        self.updatedAt = updatedAt
    }

    enum CodingKeys: String, CodingKey {
        case signedIn = "signed_in", asleep, lastError = "last_error", updatedAt = "updated_at"
    }
}

/// One named way to reach a quarkd.
public struct Connection: Codable, Equatable, Identifiable, Sendable {
    /// `local`, `daemon:<url>`, `hosted:<origin>` or `cloud:<control>|<cluster>`.
    public var id: String
    public var kind: ConnectionKind
    public var name: String
    /// The daemon's address (Local, Hosted) or the Cluster's last known one (Cloud).
    public var address: String
    /// Quark Cloud's URL, for Cloud.
    public var control: String?
    /// The Cluster's id in Quark Cloud, for Cloud.
    public var cluster: String?
    public var lastUsed: String
    public var state: ConnectionState?

    public init(id: String, kind: ConnectionKind, name: String, address: String, control: String? = nil,
                cluster: String? = nil, lastUsed: String = "", state: ConnectionState? = nil) {
        self.id = id
        self.kind = kind
        self.name = name
        self.address = address
        self.control = control
        self.cluster = cluster
        self.lastUsed = lastUsed
        self.state = state
    }

    enum CodingKeys: String, CodingKey {
        case id, kind, name, address, control, cluster, lastUsed = "last_used", state
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        kind = try c.decode(ConnectionKind.self, forKey: .kind)
        name = try c.decode(String.self, forKey: .name)
        address = try c.decode(String.self, forKey: .address)
        control = try c.decodeIfPresent(String.self, forKey: .control)
        cluster = try c.decodeIfPresent(String.self, forKey: .cluster)
        lastUsed = try c.decodeIfPresent(String.self, forKey: .lastUsed) ?? ""
        state = try c.decodeIfPresent(ConnectionState.self, forKey: .state)
    }

    /// The Keychain account of its secret: one per Quark Cloud, otherwise its own id.
    public var secretAccount: String {
        if kind == .cloud, let control { return ConnectionStore.cloudAccount(control) }
        return id
    }

    /// A Quark someone runs themselves, at an address other than this computer's own.
    public var isDirect: Bool { id.hasPrefix("daemon:") }

    /// Where QuarkBar talks to it now: Local and Hosted at their address, a Cluster at the
    /// address its last token named.
    public var url: URL? { URL(string: address) }
}

public enum ConnectionStoreError: Error, LocalizedError, Equatable {
    case io(String)
    /// The file exists and was read, but its content is not a JSON object.
    case invalidContent

    public var errorDescription: String? {
        switch self {
        case let .io(m): return m
        case .invalidContent: return "connections.json is not a JSON object"
        }
    }
}

/// `connections.json` and its lock in one folder.
public struct ConnectionStore: Sendable {
    public static let file = "connections.json"
    public static let lockFile = "connections.lock"
    public static let notifyName = "systems.quark.connections"
    static let version = 1

    public let dir: URL

    public init(dir: URL = ConnectionStore.defaultDir()) {
        self.dir = dir
    }

    public static func cloudAccount(_ control: String) -> String { "cloud:\(control)" }

    /// `QUARK_CONNECTIONS_DIR`, else `~/Library/Application Support/Quark`, as the desktop app.
    public static func defaultDir(_ env: [String: String] = ProcessInfo.processInfo.environment) -> URL {
        if let d = env["QUARK_CONNECTIONS_DIR"], !d.isEmpty { return URL(fileURLWithPath: d, isDirectory: true) }
        #if os(macOS)
        return FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/Quark", isDirectory: true)
        #elseif os(iOS)
        // The app's own container; nothing else reads it.
        return URL.applicationSupportDirectory.appendingPathComponent("Quark", isDirectory: true)
        #else
        let home = FileManager.default.homeDirectoryForCurrentUser
        if let x = env["XDG_CONFIG_HOME"], x.hasPrefix("/") { return URL(fileURLWithPath: x).appendingPathComponent("quark") }
        return home.appendingPathComponent(".config/quark", isDirectory: true)
        #endif
    }

    public var path: URL { dir.appendingPathComponent(Self.file) }

    /// Every connection, most recently used first. A missing file is an empty list.
    public func list() throws -> [Connection] {
        let raw = try readRaw()
        let items = (raw["connections"] as? [Any]) ?? []
        let data = try JSONSerialization.data(withJSONObject: items)
        let list = (try? JSONDecoder().decode([Lossy<Connection>].self, from: data))?.compactMap(\.value) ?? []
        return list.sorted { $0.lastUsed > $1.lastUsed }
    }

    public func get(_ id: String) throws -> Connection? {
        try list().first { $0.id == id }
    }

    /// Adds `c` or replaces the connection with its id, keeping fields it does not set.
    public func upsert(_ c: Connection) throws {
        let new = try Self.object(c)
        try change { items in
            if let i = items.firstIndex(where: { ($0["id"] as? String) == c.id }) {
                var merged = items[i]
                let oldState = merged["state"]
                for (k, v) in new { merged[k] = v }
                if new["state"] == nil, let oldState { merged["state"] = oldState }
                items[i] = merged
            } else {
                items.append(new)
            }
        }
    }

    /// Records what QuarkBar saw of a connection. Returns false when it is not listed.
    @discardableResult
    public func setState(_ id: String, _ state: ConnectionState) throws -> Bool {
        var found = false
        let patch = try Self.object(state)
        try change { items in
            guard let i = items.firstIndex(where: { ($0["id"] as? String) == id }) else { return }
            found = true
            var s = (items[i]["state"] as? [String: Any]) ?? [:]
            for (k, v) in patch { s[k] = v }
            if state.lastError == nil { s.removeValue(forKey: "last_error") }
            items[i]["state"] = s
        }
        return found
    }

    @discardableResult
    public func remove(_ id: String) throws -> Bool {
        var found = false
        try change { items in
            let before = items.count
            items.removeAll { ($0["id"] as? String) == id }
            found = items.count != before
        }
        return found
    }

    /// Runs `body` holding the store's exclusive lock, as a token refresh must.
    public func withLock<T>(_ body: () throws -> T) throws -> T {
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let fd = open(dir.appendingPathComponent(Self.lockFile).path, O_CREAT | O_WRONLY, 0o600)
        guard fd >= 0 else { throw ConnectionStoreError.io("could not open the connection lock") }
        defer { close(fd) }
        while flock(fd, LOCK_EX) != 0 {
            if errno != EINTR { throw ConnectionStoreError.io("could not lock the connection list") }
        }
        defer { flock(fd, LOCK_UN) }
        return try body()
    }

    /// Calls `onChange` whenever any app changes the list (the Darwin notification
    /// `notifyName`). Keep the returned watch; dropping it stops watching.
    public static func watch(_ onChange: @escaping @Sendable () -> Void) -> ConnectionWatch {
        ConnectionWatch(onChange)
    }

    // ---- raw read and write, keeping unknown fields ----

    func readRaw() throws -> [String: Any] {
        // Only "no such file" and a blank file mean an empty list.
        // `fileExists` is also false when the folder cannot be read, so
        // read the file and treat only ENOENT as missing; everything
        // else is an error, and `change` must not overwrite what it
        // could not read.
        let data: Data
        do {
            data = try Data(contentsOf: path)
        } catch let e as NSError
            where e.domain == NSCocoaErrorDomain && e.code == NSFileReadNoSuchFileError {
            return [:]
        } catch {
            throw ConnectionStoreError.io("connections.json could not be read")
        }
        if data.allSatisfy({ [0x20, 0x0a, 0x0d, 0x09].contains($0) }) { return [:] }
        guard let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw ConnectionStoreError.invalidContent
        }
        return obj
    }

    func change(_ f: (inout [[String: Any]]) -> Void) throws {
        try withLock {
            var raw = try readRaw()
            var items = ((raw["connections"] as? [Any]) ?? []).compactMap { $0 as? [String: Any] }
            f(&items)
            raw["connections"] = items
            raw["version"] = Self.version
            try write(raw)
        }
        Self.notifyChanged()
    }

    func write(_ raw: [String: Any]) throws {
        var data = try JSONSerialization.data(withJSONObject: raw, options: [.prettyPrinted, .sortedKeys])
        data.append(0x0a)
        let tmp = dir.appendingPathComponent(".\(Self.file).\(getpid()).tmp")
        FileManager.default.createFile(atPath: tmp.path, contents: data, attributes: [.posixPermissions: 0o600])
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: tmp.path)
        guard rename(tmp.path, path.path) == 0 else { throw ConnectionStoreError.io("could not save connections.json") }
    }

    static func notifyChanged() {
        #if os(macOS)
        CFNotificationCenterPostNotification(
            CFNotificationCenterGetDarwinNotifyCenter(),
            CFNotificationName(notifyName as CFString), nil, nil, true)
        #endif
    }

    static func object<T: Encodable>(_ v: T) throws -> [String: Any] {
        let data = try JSONEncoder().encode(v)
        return (try JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
    }
}

/// A live watch on the connection list; it ends when released.
public final class ConnectionWatch: @unchecked Sendable {
    let onChange: @Sendable () -> Void

    init(_ onChange: @escaping @Sendable () -> Void) {
        self.onChange = onChange
        #if os(macOS)
        let observer = Unmanaged.passUnretained(self).toOpaque()
        CFNotificationCenterAddObserver(
            CFNotificationCenterGetDarwinNotifyCenter(), observer,
            { _, observer, _, _, _ in
                guard let observer else { return }
                Unmanaged<ConnectionWatch>.fromOpaque(observer).takeUnretainedValue().onChange()
            },
            ConnectionStore.notifyName as CFString, nil, .deliverImmediately)
        #endif
    }

    deinit {
        #if os(macOS)
        CFNotificationCenterRemoveEveryObserver(
            CFNotificationCenterGetDarwinNotifyCenter(), Unmanaged.passUnretained(self).toOpaque())
        #endif
    }
}

/// Decodes what it can; an entry a newer client wrote in another shape is skipped.
struct Lossy<T: Decodable>: Decodable {
    var value: T?
    init(from decoder: Decoder) throws { value = try? T(from: decoder) }
}

// ---- secrets ----------------------------------------------------------------

public protocol ConnectionSecrets: Sendable {
    func get(_ account: String) throws -> String?
    func set(_ account: String, _ secret: String) throws
    func delete(_ account: String) throws
}

#if canImport(Security)
/// Login Keychain items the desktop app also reads (service "Quark connection").
public struct KeychainSecrets: ConnectionSecrets {
    public static let service = "Quark connection"
    public init() {}

    func query(_ account: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: Self.service,
         kSecAttrAccount as String: account]
    }

    public func get(_ account: String) throws -> String? {
        var q = query(account)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: AnyObject?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = out as? Data else {
            throw ConnectionStoreError.io("Keychain read failed (\(status))")
        }
        return String(decoding: data, as: UTF8.self)
    }

    public func set(_ account: String, _ secret: String) throws {
        let data = Data(secret.utf8)
        let status = SecItemUpdate(query(account) as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status == errSecItemNotFound {
            var add = query(account)
            add[kSecValueData as String] = data
            #if os(iOS)
            // This phone only: never in a backup, never on another device.
            add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            #endif
            let s = SecItemAdd(add as CFDictionary, nil)
            guard s == errSecSuccess else { throw ConnectionStoreError.io("Keychain write failed (\(s))") }
        } else if status != errSecSuccess {
            throw ConnectionStoreError.io("Keychain write failed (\(status))")
        }
    }

    public func delete(_ account: String) throws {
        let status = SecItemDelete(query(account) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw ConnectionStoreError.io("Keychain delete failed (\(status))")
        }
    }
}
#endif

/// Development only: `dev-secrets.json` (0600) beside the list. Callers hold the store's
/// lock around anything that must not race.
public struct FileSecrets: ConnectionSecrets {
    public static let file = "dev-secrets.json"
    let path: URL

    public init(dir: URL) { path = dir.appendingPathComponent(Self.file) }

    func read() throws -> [String: String] {
        guard let data = try? Data(contentsOf: path) else { return [:] }
        return try JSONDecoder().decode([String: String].self, from: data)
    }

    func write(_ m: [String: String]) throws {
        try FileManager.default.createDirectory(at: path.deletingLastPathComponent(), withIntermediateDirectories: true)
        let data = try JSONEncoder().encode(m)
        let tmp = path.deletingLastPathComponent().appendingPathComponent(".\(Self.file).\(getpid()).tmp")
        FileManager.default.createFile(atPath: tmp.path, contents: data, attributes: [.posixPermissions: 0o600])
        guard rename(tmp.path, path.path) == 0 else { throw ConnectionStoreError.io("could not save dev secrets") }
    }

    public func get(_ account: String) throws -> String? { try read()[account] }
    public func set(_ account: String, _ secret: String) throws { var m = try read(); m[account] = secret; try write(m) }
    public func delete(_ account: String) throws {
        var m = try read()
        if m.removeValue(forKey: account) != nil { try write(m) }
    }
}

/// Whether to use the dev file, as `use_file` in crates/quark-client: a build without a team's
/// signature does unless told `keychain`; a team-signed one only when a debug build told `file`.
func useFileSecrets(wanted: String?, devBuild: Bool, teamSigned: Bool) -> Bool {
    switch wanted {
    case "keychain": return false
    case "file": return devBuild || !teamSigned
    default: return !teamSigned
    }
}

#if os(macOS)
/// Whether a team signed this build. True when macOS cannot say, so a failed check never
/// moves a release build's secrets out of the Keychain.
func isTeamSigned() -> Bool {
    var code: SecCode?
    guard SecCodeCopySelf([], &code) == errSecSuccess, let code else { return true }
    var onDisk: SecStaticCode?
    guard SecCodeCopyStaticCode(code, [], &onDisk) == errSecSuccess, let onDisk else { return true }
    var info: CFDictionary?
    let flags = SecCSFlags(rawValue: kSecCSSigningInformation)
    guard SecCodeCopySigningInformation(onDisk, flags, &info) == errSecSuccess,
          let info = info as? [String: Any] else { return true }
    return info[kSecCodeInfoTeamIdentifier as String] != nil
}
#endif

/// The Keychain, or the dev file for a macOS build no team signed.
public func defaultSecrets(store: ConnectionStore, env: [String: String] = ProcessInfo.processInfo.environment) -> ConnectionSecrets {
    #if os(macOS)
    #if DEBUG
    let devBuild = true
    #else
    let devBuild = false
    #endif
    if useFileSecrets(wanted: env["QUARK_DEV_SECRETS"], devBuild: devBuild, teamSigned: isTeamSigned()) {
        return FileSecrets(dir: store.dir)
    }
    return KeychainSecrets()
    #elseif os(iOS)
    return KeychainSecrets()
    #else
    return FileSecrets(dir: store.dir)
    #endif
}

// ---- Quark Cloud tokens -----------------------------------------------------

/// A Cluster token from Quark Cloud.
public struct ClusterToken: Decodable, Sendable {
    public var token: String
    public var address: String?
    public var role: String?
    public var expiresIn: Int

    enum CodingKeys: String, CodingKey { case token, address, role, expiresIn = "expires_in" }
}

public enum CloudError: Error, Equatable, LocalizedError {
    case notSignedIn
    case signedOut
    case status(Int, String)
    /// Not an address a Quark Cloud can have.
    case badAddress
    /// The sign-in page said no: `access_denied`, `not_invited` or another code.
    case refused(String)
    /// The answer sent the request to another address, and it was not
    /// followed. The target address is never named.
    case redirectRefused
    /// The answer passed its size limit.
    case answerTooLarge

    public var errorDescription: String? {
        switch self {
        case .badAddress: return "Enter your Quark Cloud's address, such as https://quark.example.com."
        case .refused("access_denied"): return "The sign-in was cancelled."
        case .refused("not_invited"): return "This Quark Cloud is invite only. Ask its admin to invite your GitHub account."
        case .refused: return "The sign-in did not finish. Try again."
        case .notSignedIn: return "not signed in to this Quark Cloud"
        case .signedOut: return "signed out by Quark Cloud; sign in again"
        case .redirectRefused: return "This Quark Cloud address forwards to another one, and Quark doesn't follow that. Sign in at the final address."
        case .answerTooLarge: return "Quark Cloud's answer was too large to read."
        case let .status(code, m): return "Quark Cloud answered \(code): \(m)"
        }
    }
}

/// A Quark Cloud sign-in: QuarkBar uses the one the desktop app made, the iPhone and iPad app
/// makes its own (`signIn`, CloudAccount.swift). The token is refreshed under the store's lock,
/// re-reading it first, because another app may have just rotated it (a reused token revokes
/// the sign-in).
public actor QuarkCloud {
    let store: ConnectionStore
    let secrets: ConnectionSecrets
    let session: URLSession
    var sessions: [String: (token: String, until: Date)] = [:]
    var tokens: [String: (token: ClusterToken, until: Date)] = [:]
    static let margin: TimeInterval = 60

    public init(store: ConnectionStore, secrets: ConnectionSecrets, session: URLSession = .quark) {
        self.store = store
        self.secrets = secrets
        self.session = session
    }

    struct Tokens: Decodable {
        var refreshToken: String
        var accessToken: String
        var expiresIn: Int
        enum CodingKeys: String, CodingKey {
            case refreshToken = "refresh_token", accessToken = "access_token", expiresIn = "expires_in"
        }
    }

    /// A session token for `control`, refreshing when due.
    public func sessionToken(_ control: String) async throws -> String {
        if let s = sessions[control], Date() < s.until { return s.token }
        let account = ConnectionStore.cloudAccount(control)
        let store = self.store, secrets = self.secrets, session = self.session
        // The lock is held across the request, off this actor's executor.
        let result: Result<Tokens, Error> = await withCheckedContinuation { cont in
            DispatchQueue.global().async {
                let sem = DispatchSemaphore(value: 0)
                var out: Result<Tokens, Error> = .failure(CloudError.notSignedIn)
                do {
                    try store.withLock {
                        guard let refresh = try secrets.get(account) else { out = .failure(CloudError.notSignedIn); return }
                        var req = URLRequest(url: URL(string: "\(control)/v1/auth/refresh")!)
                        req.httpMethod = "POST"
                        req.setValue("application/json", forHTTPHeaderField: "content-type")
                        req.httpBody = try JSONSerialization.data(withJSONObject: ["refresh_token": refresh])
                        Task {
                            defer { sem.signal() }
                            do {
                                let (data, resp) = try await quarkFetch(session: session, request: req, limit: AnswerLimits.signIn,
                                    redirectError: { CloudError.redirectRefused }, tooLargeError: { CloudError.answerTooLarge })
                                let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
                                if code == 401 {
                                    try? secrets.delete(account)
                                    out = .failure(CloudError.signedOut)
                                    return
                                }
                                guard (200..<300).contains(code),
                                      let t = try? JSONDecoder().decode(Tokens.self, from: data) else {
                                    out = .failure(CloudError.status(code, ServerText.cap(data)))
                                    return
                                }
                                do { try secrets.set(account, t.refreshToken); out = .success(t) } catch { out = .failure(error) }
                            } catch {
                                out = .failure(error)
                            }
                        }
                        sem.wait()
                    }
                } catch {
                    out = .failure(error)
                }
                cont.resume(returning: out)
            }
        }
        switch result {
        case let .success(t):
            sessions[control] = (t.accessToken, Self.until(t.expiresIn))
            return t.accessToken
        case let .failure(e):
            sessions[control] = nil
            if case CloudError.signedOut = e { markSignedIn(control, false) }
            throw e
        }
    }

    /// A token for one Cluster, minted again near expiry or when `fresh`.
    public func clusterToken(_ control: String, cluster: String, fresh: Bool = false) async throws -> ClusterToken {
        let key = "\(control)|\(cluster)"
        if !fresh, let t = tokens[key], Date() < t.until { return t.token }
        let s = try await sessionToken(control)
        var req = URLRequest(url: URL(string: "\(control)/v1/tokens")!)
        req.httpMethod = "POST"
        req.setValue("Bearer \(s)", forHTTPHeaderField: "authorization")
        req.setValue("application/json", forHTTPHeaderField: "content-type")
        req.httpBody = try JSONSerialization.data(withJSONObject: ["data_plane": cluster])
        let (data, resp) = try await quarkFetch(session: session, request: req,
            redirectError: { CloudError.redirectRefused }, tooLargeError: { CloudError.answerTooLarge })
        let code = (resp as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(code) else { throw CloudError.status(code, ServerText.cap(data)) }
        let t = try JSONDecoder().decode(ClusterToken.self, from: data)
        tokens[key] = (t, Self.until(t.expiresIn))
        return t
    }

    func markSignedIn(_ control: String, _ signedIn: Bool) {
        guard let list = try? store.list() else { return }
        for c in list where c.control == control {
            try? store.setState(c.id, ConnectionState(signedIn: signedIn))
        }
    }

    static func until(_ expiresIn: Int) -> Date {
        Date().addingTimeInterval(max(0, TimeInterval(expiresIn) - margin))
    }
}
