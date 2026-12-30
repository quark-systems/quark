#if canImport(CryptoKit) && canImport(Security)
import CryptoKit
import Foundation
import Security

/// A notification as a Quark sealed it for this device (crates/quarkd/src/push.rs).
public struct PushNote: Codable, Equatable, Sendable {
    public enum About: String, Codable, Sendable, UnknownDecodable {
        case decision, worker, digest
        /// Takes away the notifications about `id`.
        case clear
        case unknown
    }

    public var about: About
    /// The decision's or the worker's.
    public var id: String?
    public var project: String
    public var title: String?
    public var body: String?
    /// Answers to offer, the recommended one first.
    public var options: [String]?
    public var recommended: Bool?
    /// The worker failed, and can be started again.
    public var failed: Bool?

    /// Where a push carries it, and where the opened one is kept on the notification.
    public static let sealedKey = "quark"
    public static let openedKey = "quark-note"
    /// Beside the opened note: the sign-in of the key that opened it. Never in
    /// the sealed text, which the sender cannot name.
    public static let signInKey = "quark-sign-in"

    static let info = Data("quark push v1".utf8)

    /// `sealed` is the sender's one-time key and the ciphertext, base64url.
    public static func open(_ sealed: String, with key: Curve25519.KeyAgreement.PrivateKey) throws -> PushNote {
        guard let all = Data(base64url: sealed), all.count > 32 else { throw CocoaError(.coderReadCorrupt) }
        var recipient = try HPKE.Recipient(privateKey: key, ciphersuite: .Curve25519_SHA256_ChachaPoly, info: info,
                                           encapsulatedKey: Data(all.prefix(32)))
        return try JSONDecoder().decode(PushNote.self, from: recipient.open(Data(all.dropFirst(32))))
    }
}

extension PushNote {
    /// Itself on a notification's `userInfo`, and back.
    public var userInfo: [String: Any] { userInfo(signIn: nil) }

    public func userInfo(signIn: PushSignIn?) -> [String: Any] {
        var info: [String: Any] = [Self.openedKey: (try? JSONEncoder().encode(self)).map { String(decoding: $0, as: UTF8.self) } ?? ""]
        if let signIn { info[Self.signInKey] = signIn.id }
        return info
    }

    public init?(userInfo: [AnyHashable: Any]) {
        guard let text = userInfo[Self.openedKey] as? String,
              let note = try? JSONDecoder().decode(PushNote.self, from: Data(text.utf8)) else { return nil }
        self = note
    }

    /// The sign-in of the key that opened what `userInfo` holds, if any.
    public static func signIn(in userInfo: [AnyHashable: Any]) -> PushSignIn? {
        userInfo[Self.signInKey].flatMap { $0 as? String }.map(PushSignIn.init(id:))
    }
}

/// This device's keys, one per sign-in, which the app makes and its notification
/// extension reads. The old shared key stays until every sign-in has registered
/// with its own: a Quark out of reach still seals to it.
public enum PushKey {
    static let service = "Quark notifications"
    static let legacyAccount = "device key"
    static let signInPrefix = "sign-in:"

    static func account(for signIn: PushSignIn) -> String { signInPrefix + signIn.id }

    /// The sign-in's key, made on first use. A new key is made only when the
    /// Keychain says there is none; any other failure makes no key and
    /// overwrites none, so a later pass can try again.
    public static func own(for signIn: PushSignIn) throws -> Curve25519.KeyAgreement.PrivateKey {
        if let key = saved(for: signIn) { return key }
        let key = Curve25519.KeyAgreement.PrivateKey()
        switch SharedKeychain.add(key.rawRepresentation, service: service, account: account(for: signIn)) {
        case errSecSuccess: return key
        case errSecDuplicateItem: guard let saved = saved(for: signIn) else { throw CocoaError(.coderReadCorrupt) }; return saved
        default: throw ConnectionStoreError.io("Keychain write failed")
        }
    }

    public static func saved(for signIn: PushSignIn) -> Curve25519.KeyAgreement.PrivateKey? {
        SharedKeychain.read(service: service, account: account(for: signIn))
            .flatMap { try? Curve25519.KeyAgreement.PrivateKey(rawRepresentation: $0) }
    }

    public static func forget(for signIn: PushSignIn) { SharedKeychain.remove(service: service, account: account(for: signIn)) }

    /// The sign-ins with a key saved.
    public static func signIns() -> [PushSignIn] {
        SharedKeychain.accounts(service: service).compactMap {
            $0.hasPrefix(signInPrefix) ? PushSignIn(id: String($0.dropFirst(signInPrefix.count))) : nil
        }
    }

    /// Every key, each with the sign-in it belongs to; the old shared key last,
    /// with no sign-in.
    public static func all() -> [(signIn: PushSignIn?, key: Curve25519.KeyAgreement.PrivateKey)] {
        signIns().compactMap { signIn in saved(for: signIn).map { (signIn: signIn, key: $0) } }
            + (savedLegacy().map { [(signIn: nil, key: $0)] } ?? [])
    }

    /// Opens what was sealed to any of this device's keys, with the sign-in of
    /// the key that opened it. Nil when no key opens it.
    public static func open(_ sealed: String) -> (note: PushNote, signIn: PushSignIn?)? {
        for entry in all() {
            if let note = try? PushNote.open(sealed, with: entry.key) { return (note, entry.signIn) }
        }
        return nil
    }

    public static func savedLegacy() -> Curve25519.KeyAgreement.PrivateKey? {
        SharedKeychain.read(service: service, account: legacyAccount)
            .flatMap { try? Curve25519.KeyAgreement.PrivateKey(rawRepresentation: $0) }
    }

    public static func forgetLegacy() { SharedKeychain.remove(service: service, account: legacyAccount) }
}

extension Data {
    init?(base64url text: String) {
        var t = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        t += String(repeating: "=", count: (4 - t.count % 4) % 4)
        self.init(base64Encoded: t)
    }
}

/// What a Quark at its own address says to a device that asks for notifications.
public struct RegisteredDevice: Decodable, Sendable {
    /// Nil when it sends none.
    public var id: String?
    public var notifications: Bool
}

extension QuarkClient {
    /// Has this Quark notify this device at `token`, with its own push key if it has one.
    public func register(token: Data, sandbox: Bool, key: Curve25519.KeyAgreement.PublicKey, name: String) async throws -> RegisteredDevice {
        let body = try JSONSerialization.data(withJSONObject: [
            "push_token": token.map { String(format: "%02x", $0) }.joined(), "sandbox": sandbox,
            "public_key": CloudSignIn.base64url(key.rawRepresentation), "name": name,
        ])
        return try await send("POST", "/v1/devices", body: body, timeout: 15)
    }

    /// Ends this Quark's notifications to a device it registered.
    public func unregister(device: String) async throws {
        try await data("DELETE", "/v1/devices/\(Self.segment(device))", timeout: 15)
    }
}

extension QuarkCloud {
    /// Has this sign-in's device notified at `token`. Whether that Quark Cloud sends notifications.
    public func register(_ control: String, token: Data, sandbox: Bool, key: Curve25519.KeyAgreement.PublicKey) async throws -> Bool {
        struct Answer: Decodable { var notifications: Bool }
        // Renews the sign-in when it is due, so that the refresh token read next is the current one.
        let session = try await sessionToken(control)
        guard let refresh = try secrets.get(ConnectionStore.cloudAccount(control)) else { throw CloudError.notSignedIn }
        let body = try JSONSerialization.data(withJSONObject: [
            "refresh_token": refresh, "push_token": token.map { String(format: "%02x", $0) }.joined(),
            "sandbox": sandbox, "public_key": CloudSignIn.base64url(key.rawRepresentation),
        ])
        do {
            let data = try await request("POST", control, "/v1/me/devices", body: body, bearer: session)
            return try JSONDecoder().decode(Answer.self, from: data).notifications
        } catch CloudError.status(404, _) {
            return false // an older Quark Cloud
        }
    }
}
#endif
