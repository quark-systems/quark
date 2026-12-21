import Foundation
import XCTest
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
@testable import QuarkKit

final class ConnectionsTests: XCTestCase {
    var dir: URL!

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("quark-conn-\(UUID().uuidString)")
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: dir)
    }

    /// The file the Rust side (crates/quark-client) checks too.
    func testReadsTheSharedVector() throws {
        let vector = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("crates/quark-client/tests/vectors/connections.json")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try FileManager.default.copyItem(at: vector, to: dir.appendingPathComponent(ConnectionStore.file))
        let list = try ConnectionStore(dir: dir).list()
        XCTAssertEqual(list.map(\.kind), [.local, .hosted, .cloud])
        XCTAssertEqual(list[1].state?.asleep, true)
        XCTAssertEqual(list[2].cluster, "dp_pilot")
        XCTAssertEqual(list[2].state?.signedIn, true)
        XCTAssertEqual(list[2].secretAccount, "cloud:https://cloud.quark.example")
        XCTAssertEqual(list[1].secretAccount, "hosted:https://ws.example.com")
    }

    func testWritesArePrivateNewestFirstAndKeepUnknownFields() throws {
        let store = ConnectionStore(dir: dir)
        XCTAssertEqual(try store.list(), [])
        try store.upsert(Connection(id: "local", kind: .local, name: "This Mac", address: "http://127.0.0.1:7380", lastUsed: "2026-12-10"))
        let attrs = try FileManager.default.attributesOfItem(atPath: store.path.path)
        XCTAssertEqual((attrs[.posixPermissions] as? NSNumber)?.intValue, 0o600)

        // A newer client's fields and another client's state survive an upsert.
        var raw = try store.readRaw()
        var items = raw["connections"] as! [[String: Any]]
        items[0]["window"] = "main"
        items[0]["state"] = ["asleep": true, "since": "y"]
        raw["connections"] = items
        raw["future"] = true
        try store.write(raw)
        try store.upsert(Connection(id: "local", kind: .local, name: "This Mac", address: "http://127.0.0.1:7380", lastUsed: "2026-12-12"))
        try store.upsert(Connection(id: "hosted:https://w", kind: .hosted, name: "w", address: "https://w", lastUsed: "2026-12-11"))
        raw = try store.readRaw()
        XCTAssertEqual(raw["future"] as? Bool, true)
        let local = (raw["connections"] as! [[String: Any]]).first { $0["id"] as? String == "local" }!
        XCTAssertEqual(local["window"] as? String, "main")
        XCTAssertEqual((local["state"] as? [String: Any])?["since"] as? String, "y")
        XCTAssertEqual(try store.list().map(\.id), ["local", "hosted:https://w"])
        XCTAssertTrue(try store.remove("local"))
        XCTAssertFalse(try store.remove("local"))
    }

    func testSetStateMergesWhatWasSeen() throws {
        let store = ConnectionStore(dir: dir)
        try store.upsert(Connection(id: "local", kind: .local, name: "This Mac", address: "x"))
        try store.setState("local", ConnectionState(signedIn: true))
        try store.setState("local", ConnectionState(asleep: true, lastError: "asleep"))
        let s = try XCTUnwrap(try store.get("local")?.state)
        XCTAssertEqual(s.signedIn, true)
        XCTAssertEqual(s.asleep, true)
        XCTAssertEqual(s.lastError, "asleep")
        XCTAssertFalse(try store.setState("nope", ConnectionState()))
    }

    #if os(macOS)
    /// The desktop app posts the same notification after its writes.
    func testAWatchHearsAWrite() throws {
        let heard = expectation(description: "change heard")
        heard.assertForOverFulfill = false
        let watch = ConnectionStore.watch { heard.fulfill() }
        try ConnectionStore(dir: dir).upsert(Connection(id: "local", kind: .local, name: "This Mac", address: "x"))
        wait(for: [heard], timeout: 5)
        withExtendedLifetime(watch) {}
    }
    #endif

    func testALinkCanNameAnotherConnection() {
        let url = DeskLink.project("prj_1").url(on: "cloud:https://cp|dp1")
        XCTAssertEqual(url.scheme, "quark")
        XCTAssertEqual(url.path, "/p/prj_1")
        let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems
        XCTAssertEqual(items?.first { $0.name == "connection" }?.value, "cloud:https://cp|dp1")
    }

    func testDevFileSecretsRoundTrip() throws {
        let s = FileSecrets(dir: dir)
        XCTAssertNil(try s.get("cloud:https://cp"))
        try s.set("cloud:https://cp", "rt_1")
        XCTAssertEqual(try s.get("cloud:https://cp"), "rt_1")
        try s.delete("cloud:https://cp")
        XCTAssertNil(try s.get("cloud:https://cp"))
    }

    /// The same rule as crates/quark-client, so the app and QuarkBar look in the same place.
    func testOnlyTeamSignedBuildsUseTheKeychain() {
        XCTAssertFalse(useFileSecrets(wanted: nil, devBuild: false, teamSigned: true))
        XCTAssertFalse(useFileSecrets(wanted: "file", devBuild: false, teamSigned: true))
        XCTAssertTrue(useFileSecrets(wanted: "file", devBuild: true, teamSigned: true))
        for devBuild in [true, false] {
            XCTAssertTrue(useFileSecrets(wanted: nil, devBuild: devBuild, teamSigned: false))
            XCTAssertFalse(useFileSecrets(wanted: "keychain", devBuild: devBuild, teamSigned: false))
        }
    }

    /// QuarkBar and the app share one rotating sign-in: refreshes take turns and re-read it.
    func testTwoClientsShareARotatingSignInWithoutRevokingIt() async throws {
        let control = "https://cp.test"
        FakeCloud.reset()
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [FakeCloud.self]
        let session = URLSession(configuration: config)
        let store = ConnectionStore(dir: dir)
        try FileSecrets(dir: dir).set(ConnectionStore.cloudAccount(control), "rt_0")
        let a = QuarkCloud(store: store, secrets: FileSecrets(dir: dir), session: session)
        let b = QuarkCloud(store: store, secrets: FileSecrets(dir: dir), session: session)
        try await withThrowingTaskGroup(of: String.self) { group in
            for i in 0..<10 {
                let c = i % 2 == 0 ? a : b
                group.addTask { try await c.sessionToken(control) }
            }
            for try await _ in group {}
        }
        XCTAssertFalse(FakeCloud.revoked)
        XCTAssertEqual(FakeCloud.refreshes, 10)
    }

    func testARevokedSignInSaysSignInAgain() async throws {
        let control = "https://cp.test"
        FakeCloud.reset()
        FakeCloud.revoked = true
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [FakeCloud.self]
        let secrets = FileSecrets(dir: dir)
        try secrets.set(ConnectionStore.cloudAccount(control), "rt_0")
        let c = QuarkCloud(store: ConnectionStore(dir: dir), secrets: secrets, session: URLSession(configuration: config))
        do {
            _ = try await c.sessionToken(control)
            XCTFail("signed in")
        } catch {
            XCTAssertEqual(error as? CloudError, .signedOut)
        }
        XCTAssertNil(try secrets.get(ConnectionStore.cloudAccount(control)))
    }
}

/// A Quark Cloud that rotates refresh tokens, expires sessions at once and revokes on reuse.
final class FakeCloud: URLProtocol {
    static let lock = NSLock()
    nonisolated(unsafe) static var current = 0
    nonisolated(unsafe) static var refreshes = 0
    nonisolated(unsafe) static var revoked = false

    static func reset() {
        lock.lock(); defer { lock.unlock() }
        current = 0; refreshes = 0; revoked = false
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        var body = request.httpBody
        if body == nil, let stream = request.httpBodyStream {
            stream.open()
            var data = Data()
            var buf = [UInt8](repeating: 0, count: 4096)
            while stream.hasBytesAvailable {
                let n = stream.read(&buf, maxLength: buf.count)
                if n <= 0 { break }
                data.append(buf, count: n)
            }
            stream.close()
            body = data
        }
        let sent = (try? JSONSerialization.jsonObject(with: body ?? Data())) as? [String: Any]
        let (status, out): (Int, [String: Any]) = {
            FakeCloud.lock.lock(); defer { FakeCloud.lock.unlock() }
            guard request.url?.path == "/v1/auth/refresh" else { return (404, [:]) }
            if FakeCloud.revoked || sent?["refresh_token"] as? String != "rt_\(FakeCloud.current)" {
                FakeCloud.revoked = true
                return (401, ["error": ["message": "revoked"]])
            }
            FakeCloud.current += 1
            FakeCloud.refreshes += 1
            return (200, ["refresh_token": "rt_\(FakeCloud.current)", "access_token": "at_\(FakeCloud.current)", "expires_in": 0])
        }()
        let resp = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: ["content-type": "application/json"])!
        client?.urlProtocol(self, didReceive: resp, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: try! JSONSerialization.data(withJSONObject: out))
        client?.urlProtocolDidFinishLoading(self)
    }
}
