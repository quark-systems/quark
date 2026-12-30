import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// This device's sign-ins to Quarks people run themselves (docs/engine/hosted-listener.md). A
/// code from `quarkd pair`, or from a device already signed in, is traded once for a token of
/// this device's own. The token is kept under the connection's id, so on a Mac the desktop app,
/// QuarkBar and the CLI share one per address (the Rust side: crates/quark-client/src/pairing.rs).
public struct DeviceSignIns: Sendable {
    public enum Problem: Error, Equatable, LocalizedError {
        case wrongCode
        case tooManyCodes
        case notWithACode
        case refused(String)

        public var errorDescription: String? {
            switch self {
            case .wrongCode: return "That code doesn't work. It may have been used, or be over 10 minutes old."
            case .tooManyCodes: return "Too many wrong codes. Wait a minute, then try again."
            case .notWithACode: return "This Quark doesn't sign devices in with a code."
            case let .refused(why): return why
            }
        }
    }

    let store: ConnectionStore
    let secrets: ConnectionSecrets
    let session: URLSession

    public init(store: ConnectionStore, secrets: ConnectionSecrets? = nil, session: URLSession = .quark) {
        self.store = store
        self.secrets = secrets ?? defaultSecrets(store: store)
        self.session = session
    }

    /// The connection id of a Quark at `address`, and its token's Keychain account.
    public static func account(_ address: URL) -> String {
        var text = address.absoluteString
        while text.hasSuffix("/") { text.removeLast() }
        return "daemon:\(text)"
    }

    /// Reaches the Quark at `address`, with this device's token when it has one. One that
    /// checks no caller, or leaves it to a proxy, needs none.
    public func client(_ address: URL) -> QuarkClient {
        do {
            guard let token = try secrets.get(Self.account(address)) else { return QuarkClient(base: address, session: session) }
            return QuarkClient(base: address, session: session, bearer: { token })
        } catch {
            // Not the same as having none, which would read as signed out.
            return QuarkClient(base: address, session: session, bearer: { throw error })
        }
    }

    /// Trades `code` for this device's own sign-in, called `name` there, and keeps it.
    public func pair(_ address: URL, code: String, name: String, kind: String) async throws {
        struct Answer: Decodable { var token: String }
        let body = try JSONSerialization.data(withJSONObject: ["code": code, "name": Self.name(name), "kind": kind])
        let answer: Answer
        do {
            answer = try await QuarkClient(base: address, session: session).send("POST", "/v1/paired-devices/pair", body: body, timeout: 15, limit: AnswerLimits.signIn)
        } catch let QuarkError.status(status, message) {
            switch status {
            case 400: throw Problem.wrongCode
            case 429: throw Problem.tooManyCodes
            case 404, 409: throw Problem.notWithACode
            default: throw Problem.refused(message)
            }
        }
        try store.withLock { try secrets.set(Self.account(address), answer.token) }
    }

    /// Forgets this device's token for `address`. A client made before still has it, to end the
    /// sign-in there too (`endSignIn`).
    public func forget(_ address: URL) throws {
        try store.withLock { try secrets.delete(Self.account(address)) }
    }

    /// A name quarkd takes: one line of at most 80 characters.
    static func name(_ name: String) -> String {
        let line = name.components(separatedBy: .controlCharacters).joined(separator: " ").trimmingCharacters(in: .whitespaces)
        // Counted as quarkd counts them.
        let short = String(String.UnicodeScalarView(line.unicodeScalars.prefix(80))).trimmingCharacters(in: .whitespaces)
        return short.isEmpty ? "Quark" : short
    }
}

extension QuarkClient {
    /// Ends this device's own sign-in, and with it that Quark's notifications to it.
    public func endSignIn() async throws {
        try await data("DELETE", "/v1/paired-devices/current", timeout: 15)
    }
}

/// `quark://pair?address=…&code=…`: what a sign-in code's QR code holds.
public struct PairLink: Equatable, Sendable {
    public var address: String
    public var code: String

    public init?(_ url: URL) {
        guard url.scheme?.lowercased() == "quark", url.host == "pair",
              let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems else { return nil }
        func said(_ name: String) -> String? { items.first { $0.name == name }?.value }
        guard let address = said("address"), !address.isEmpty, let code = said("code"), !code.isEmpty else { return nil }
        self.address = address
        self.code = code
    }
}
