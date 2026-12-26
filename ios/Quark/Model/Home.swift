import Foundation
import QuarkKit

/// One connection of this app: a person's Projects in one org of a Quark Cloud.
struct Home: Codable, Equatable, Identifiable {
    /// The Quark Cloud's address.
    var control: String
    var org: CloudOrg
    var user: CloudUser
    /// Where the Projects run; nil until the person has any. Never shown.
    var runtime: CloudRuntime?

    var id: String { "\(control)|\(org.id)" }
    var host: String { URL(string: control)?.host() ?? control }
}

/// Where this app keeps what it knows, unreadable while the phone is locked.
struct Files {
    var dir: URL = ConnectionStore.defaultDir()

    func read<T: Decodable>(_ type: T.Type, _ name: String) -> T? {
        guard let data = try? Data(contentsOf: dir.appending(path: name)) else { return nil }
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
