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
    public var userInfo: [String: Any] {
        [Self.openedKey: (try? JSONEncoder().encode(self)).map { String(decoding: $0, as: UTF8.self) } ?? ""]
    }

    public init?(userInfo: [AnyHashable: Any]) {
        guard let text = userInfo[Self.openedKey] as? String,
              let note = try? JSONDecoder().decode(PushNote.self, from: Data(text.utf8)) else { return nil }
        self = note
    }
}

/// This device's own key, which the app makes and its notification extension reads.
public enum PushKey {
    static let service = "Quark notifications"
    static let account = "device key"

    /// The key, made on first use.
    public static func own() throws -> Curve25519.KeyAgreement.PrivateKey {
        if let key = saved() { return key }
        let key = Curve25519.KeyAgreement.PrivateKey()
        try SharedKeychain.save(key.rawRepresentation, service: service, account: account)
        return key
    }

    public static func saved() -> Curve25519.KeyAgreement.PrivateKey? {
        SharedKeychain.read(service: service, account: account).flatMap { try? Curve25519.KeyAgreement.PrivateKey(rawRepresentation: $0) }
    }

    /// Forgets it: what was sealed to it can't be opened any more.
    public static func forget() { SharedKeychain.remove(service: service, account: account) }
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
