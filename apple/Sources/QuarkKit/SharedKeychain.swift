#if canImport(Security)
import Foundation
import Security

/// What the iPhone and iPad app shares with its extensions. It stays on this device, never in a
/// backup, and can be read while the device is locked, once it was unlocked since it started.
enum SharedKeychain {
    /// The Keychain group they share, after the team's prefix (their .entitlements).
    static let group = "systems.quark.ios.shared"

    static func save(_ data: Data, service: String, account: String) throws {
        let item = item(service, account)
        let new: [String: Any] = [kSecValueData as String: data]
        var status = SecItemUpdate(item as CFDictionary, new as CFDictionary)
        if status == errSecItemNotFound {
            var add = item.merging(new) { $1 }
            add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            status = errSecMissingEntitlement
            if let shared = sharedGroup() {
                var there = add
                there[kSecAttrAccessGroup as String] = shared
                status = SecItemAdd(there as CFDictionary, nil)
            }
            // A build no team signed has no group: its extensions can't read this, the app can.
            if status != errSecSuccess { status = SecItemAdd(add as CFDictionary, nil) }
        }
        guard status == errSecSuccess else { throw ConnectionStoreError.io("Keychain write failed (\(status))") }
    }

    static func read(service: String, account: String) -> Data? {
        var q = item(service, account)
        q[kSecReturnData as String] = true
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess else { return nil }
        return out as? Data
    }

    static func remove(service: String, account: String) { SecItemDelete(item(service, account) as CFDictionary) }

    private static func item(_ service: String, _ account: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account]
    }

    /// The group with this team's prefix, which only an item already saved can tell.
    private static func sharedGroup() -> String? {
        let probe = item("Quark notifications", "probe")
        var add = probe
        add[kSecReturnAttributes as String] = true
        var out: CFTypeRef?
        SecItemDelete(probe as CFDictionary)
        defer { SecItemDelete(probe as CFDictionary) }
        guard SecItemAdd(add as CFDictionary, &out) == errSecSuccess,
              let own = (out as? [String: Any])?[kSecAttrAccessGroup as String] as? String,
              let prefix = own.split(separator: ".").first, prefix.count == 10 else { return nil }
        return "\(prefix).\(group)"
    }
}
#endif
