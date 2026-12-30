import Foundation
import QuarkKit

/// One connection of this app: a person's Projects in one org of a Quark Cloud, or a Quark
/// they run themselves, at its own address.
struct Home: Codable, Equatable, Identifiable {
    /// The Quark Cloud's address, or the Quark's own.
    var control: String
    /// Both nil for a Quark at its own address.
    var org: CloudOrg?
    var user: CloudUser?
    /// Where the Projects run on Quark Cloud; nil until the person has any. Never shown.
    var runtime: CloudRuntime?
    /// What the person calls it.
    var label: String?
    /// This device, as a Quark at its own address that notifies it knows it.
    var device: String?

    /// Whether the app reaches this Quark itself, with no Quark Cloud.
    var isDirect: Bool { org == nil }

    /// The sign-in its notifications belong to: one per Quark Cloud address,
    /// shared by its organizations, or one per Quark at its own address.
    var signIn: PushSignIn { isDirect ? .direct(control: control) : .cloud(control: control) }
    var id: String { org.map { "\(control)|\($0.id)" } ?? "daemon:\(control)" }
    var name: String { label ?? org?.name ?? host }

    var host: String {
        guard let url = URL(string: control), let host = url.host() else { return control }
        return isDirect ? url.port.map { "\(host):\($0)" } ?? host : host
    }

    /// Reaches a Quark at its own address.
    func directClient(_ signIns: DeviceSignIns) -> QuarkClient? { isDirect ? URL(string: control).map(signIns.client) : nil }

    var isOnTailnet: Bool { isDirect && QuarkAddress.isOnTailnet(URL(string: control)?.host() ?? "") }
}

/// Where this app keeps what it knows, unreadable while the phone is locked.
struct Files {
    var dir: URL = ConnectionStore.defaultDir()

    func read<T: Decodable>(_ type: T.Type, _ name: String) -> T? { (try? load(type, name)) ?? nil }

    /// Nil when there is nothing to read. Throws when there is but it can't be read now, as
    /// while the phone is locked.
    func load<T: Decodable>(_ type: T.Type, _ name: String) throws -> T? {
        let data: Data
        do { data = try Data(contentsOf: dir.appending(path: name)) } catch CocoaError.fileReadNoSuchFile { return nil }
        return try? JSONDecoder().decode(type, from: data)
    }

    func write<T: Encodable>(_ value: T, _ name: String) {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        guard let data = try? JSONEncoder().encode(value) else { return }
        try? data.write(to: dir.appending(path: name), options: .private)
    }

    func remove(_ name: String) {
        try? FileManager.default.removeItem(at: dir.appending(path: name))
    }

    /// A file name for a connection's own files. Its id holds an address, so not that.
    static func name(_ kind: String, _ home: Home) -> String {
        let safe = Data(home.id.utf8).base64EncodedString().replacingOccurrences(of: "/", with: "_")
        return "\(kind)-\(safe).json"
    }
}
