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
            switch sharedGroup() {
            case let .shared(shared):
                var there = add
                there[kSecAttrAccessGroup as String] = shared
                status = SecItemAdd(there as CFDictionary, nil)
            case .none, .failed:
                // A build no team signed has no group: its extensions can't
                // read this, the app can. As before when the probe fails.
                status = SecItemAdd(add as CFDictionary, nil)
            }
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

    /// Every account saved under `service`, so the extension can list the keys
    /// there without the app naming them.
    static func accounts(service: String) -> [String] {
        var q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service]
        q[kSecReturnAttributes as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitAll
        var out: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess,
              let items = out as? [[String: Any]] else { return [] }
        return items.compactMap { $0[kSecAttrAccount as String] as? String }
    }

    /// Adds a new item only: never overwrites one that is already there.
    /// Returns whether it was added; `errSecDuplicateItem` means one already is.
    /// When a shared group is known, a failure there is returned as it is:
    /// falling back to the app's own group would save a key the extension
    /// could never read, and `own` would find it every time.
    static func add(_ data: Data, service: String, account: String) -> OSStatus {
        var add = item(service, account)
        add[kSecValueData as String] = data
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        switch sharedGroup() {
        case let .shared(shared):
            var there = add
            there[kSecAttrAccessGroup as String] = shared
            return SecItemAdd(there as CFDictionary, nil)
        case .none:
            return SecItemAdd(add as CFDictionary, nil)
        case let .failed(status):
            return status
        }
    }

    /// What a probe can tell about the shared group: its name, that this
    /// build has none, or that the probe itself failed just now (for
    /// example a probe left behind by a concurrent probe or a crash), in
    /// which case no answer is better than a wrong one.
    enum SharedGroup {
        case shared(String)
        case none
        case failed(OSStatus)
    }

    private static func item(_ service: String, _ account: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account]
    }

    /// The group with this team's prefix, which only an item already saved can tell.
    private static func sharedGroup() -> SharedGroup {
        let probe = item("Quark notifications", "probe")
        var add = probe
        add[kSecReturnAttributes as String] = true
        var out: CFTypeRef?
        SecItemDelete(probe as CFDictionary)
        defer { SecItemDelete(probe as CFDictionary) }
        let status = SecItemAdd(add as CFDictionary, &out)
        if status == errSecDuplicateItem {
            // A probe is already there, from a concurrent probe or a crash:
            // read its attributes instead of guessing.
            var query = probe
            query[kSecReturnAttributes as String] = true
            var existing: CFTypeRef?
            guard SecItemCopyMatching(query as CFDictionary, &existing) == errSecSuccess,
                  let own = (existing as? [String: Any])?[kSecAttrAccessGroup as String] as? String,
                  let prefix = own.split(separator: ".").first, prefix.count == 10 else { return .failed(status) }
            return .shared("\(prefix).\(group)")
        }
        guard status == errSecSuccess else { return .failed(status) }
        guard let own = (out as? [String: Any])?[kSecAttrAccessGroup as String] as? String,
              let prefix = own.split(separator: ".").first, prefix.count == 10 else { return .none }
        return .shared("\(prefix).\(group)")
    }
}
#endif
