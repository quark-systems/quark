import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import XCTest
@testable import QuarkKit

final class HardeningTests: XCTestCase {
    private let health = #"{"status":"ok","version":"0.6.0","engine":"native","last_seq":4}"#
    private let base = URL(string: "https://quark.test:7380")!

    private func dir() -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("quark-hard-\(UUID().uuidString)")
    }

    // ---- 1. Redirects ----

    func testRedirectToAnotherHostIsRefused() async {
        let web = FakeWeb { req in
            req.url == "https://quark.test:7380/v1/health" ? .redirect(to: "https://other.example/v1/health") : .json(self.health)
        }
        let client = QuarkClient(base: base, session: web.session)
        do { _ = try await client.health(); XCTFail("health") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(web.requests.count, 1, "the second address must never be asked")
    }

    func testRedirectToAnotherPortIsRefused() async {
        let web = FakeWeb { req in
            req.url == "https://quark.test:7380/v1/health" ? .redirect(to: "https://quark.test:9999/v1/health") : .json(self.health)
        }
        let client = QuarkClient(base: base, session: web.session)
        do { _ = try await client.health(); XCTFail("health") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(web.requests.count, 1)
    }

    func testRedirectFromHTTPSToHTTPIsRefused() async {
        let web = FakeWeb { req in
            req.url == "https://quark.test:7380/v1/health" ? .redirect(to: "http://quark.test:7380/v1/health") : .json(self.health)
        }
        let client = QuarkClient(base: base, session: web.session)
        do { _ = try await client.health(); XCTFail("health") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(web.requests.count, 1)
    }

    func testRedirectAnswerThatArrivesIsRefused() async {
        // A URLProtocol fake hands the 3xx over as an ordinary answer;
        // the delegate never runs. The fetch refuses it with the fixed
        // error. Following a same-address redirect is covered against
        // a real server in RealServerTests.
        let web = FakeWeb { req in
            req.url == "https://quark.test:7380/v1/health" ? .redirect(to: "https://quark.test:7380/v1/health?again=1") : .json(self.health)
        }
        let client = QuarkClient(base: base, session: web.session)
        do { _ = try await client.health(); XCTFail("health") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(web.requests.count, 1)
    }

    func testRedirectWithABearerIsRefused() async {
        let web = FakeWeb { _ in .redirect(to: "https://quark.test:7380/v1/health?again=1") }
        let client = QuarkClient(base: base, session: web.session, bearer: { "fake-token" })
        do { _ = try await client.health(); XCTFail("health") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(web.requests.count, 1)
    }

    func testRefreshRedirectIsRefused() async throws {
        let d = dir()
        let secrets = FileSecrets(dir: d)
        try secrets.set(ConnectionStore.cloudAccount("https://cp.test"), "rt_fake")
        let web = FakeWeb { _ in .redirect(to: "https://other.example/v1/auth/refresh") }
        let cloud = QuarkCloud(store: ConnectionStore(dir: d), secrets: secrets, session: web.session)
        do { _ = try await cloud.sessionToken("https://cp.test"); XCTFail("refresh") }
        catch { XCTAssertEqual(error as? CloudError, .redirectRefused) }
        XCTAssertEqual(web.requests.count, 1)
    }

    func testPairingRedirectIsRefused() async {
        let d = dir()
        let web = FakeWeb { _ in .redirect(to: "https://other.example/v1/paired-devices/pair") }
        let signIns = DeviceSignIns(store: ConnectionStore(dir: d), secrets: FileSecrets(dir: d), session: web.session)
        do { try await signIns.pair(base, code: "fake-code", name: "Test", kind: "phone"); XCTFail("pair") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(web.requests.count, 1)
    }

    // ---- 2. Addresses named by Quark Cloud ----

    func testCloudNamedAddressRules() throws {
        XCTAssertEqual(QuarkAddress.cloudAddress("https://x/dp/dp_1")?.absoluteString, "https://x/dp/dp_1")
        XCTAssertEqual(QuarkAddress.cloudAddress("http://localhost:7380")?.absoluteString, "http://localhost:7380")
        XCTAssertEqual(QuarkAddress.cloudAddress("http://quark.localhost:8091/dp/dp_1")?.absoluteString, "http://quark.localhost:8091/dp/dp_1")
        XCTAssertEqual(QuarkAddress.cloudAddress("https://box.tail1234.ts.net:7381/dp/dp_1")?.absoluteString, "https://box.tail1234.ts.net:7381/dp/dp_1")
        XCTAssertEqual(QuarkAddress.cloudAddress("http://[::1]:7380")?.port, 7380)
        XCTAssertNil(QuarkAddress.cloudAddress("http://box.tail1234.ts.net:7381"), "no Tailscale exception")
        XCTAssertNil(QuarkAddress.cloudAddress("http://quark.example.com"))
        XCTAssertNil(QuarkAddress.cloudAddress("https://me:pw@quark.example.com"))
        XCTAssertNil(QuarkAddress.cloudAddress("ftp://quark.example.com"))
        let runtime = try JSONDecoder().decode(CloudRuntime.self,
            from: Data(#"{"id":"dp_1","name":"a","status":"active","address":"http://box.tail1234.ts.net:7381","created_by":"u1"}"#.utf8))
        XCTAssertNil(runtime.usableAddress)
        XCTAssertNotNil(runtime.addressProblem)
    }

    // ---- 3. The browser's answer ----

    func testCallbackMustBeTheExactLink() throws {
        func fresh() throws -> CloudSignIn { try CloudSignIn(address: "quark.example.com") }
        var s = try fresh()
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-out?state=\(s.state)&code=abc")!))
        s = try fresh()
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in/extra?state=\(s.state)&code=abc")!))
        s = try fresh()
        XCTAssertThrowsError(try s.code(from: URL(string: "https://signed-in?state=\(s.state)&code=abc")!))
        s = try fresh()
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?state=\(s.state)&state=\(s.state)&code=abc")!))
    }

    func testCallbackIsUsedOnceAlsoWhenItFailed() throws {
        var s = try CloudSignIn(address: "quark.example.com")
        XCTAssertEqual(try s.code(from: URL(string: "quark://signed-in?state=\(s.state)&code=abc")!), "abc")
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?state=\(s.state)&code=abc")!)) {
            XCTAssertEqual($0 as? CloudError, .refused("already_used"))
        }
        s = try CloudSignIn(address: "quark.example.com")
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?state=wrong&code=abc")!))
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?state=\(s.state)&code=abc")!)) {
            XCTAssertEqual($0 as? CloudError, .refused("already_used"))
        }
    }

    func testCallbackErrorTextIsCapped() throws {
        let s = try CloudSignIn(address: "quark.example.com")
        let long = String(repeating: "x", count: 500)
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?error=\(long)&state=\(s.state)")!)) {
            XCTAssertEqual($0 as? CloudError, .refused(String(repeating: "x", count: 100)))
        }
    }

    // ---- 4. Limits ----

    func testServerTextCapCutsOnACharacter() {
        let text = String(repeating: "🚀", count: 400)
        XCTAssertEqual(ServerText.cap(text).count, 300)
        XCTAssertEqual(ServerText.cap("short"), "short")
    }

    func testServerTextCapLimitsUnicodeScalarsToo() {
        // One Character: a letter plus 10,000 combining marks.
        var text = "e"
        text.unicodeScalars.append(contentsOf: repeatElement(Unicode.Scalar(0x301)!, count: 10_000))
        let capped = ServerText.cap(text)
        XCTAssertLessThanOrEqual(capped.unicodeScalars.count, 300)
        XCTAssertLessThanOrEqual(capped.count, 300)
        // The first scalar is the letter; "e" alone is not a Character
        // boundary inside the cluster, so hasPrefix("e") is false.
        XCTAssertEqual(capped.unicodeScalars.first?.value, 0x65)
    }

    func testSameAddressFillsInTheDefaultPort() {
        func same(_ a: String, _ b: String) -> Bool {
            RedirectPolicy.sameAddress(URL(string: a)!, URL(string: b)!)
        }
        XCTAssertTrue(same("https://host", "https://host:443"))
        XCTAssertTrue(same("https://host:443", "https://host"))
        XCTAssertTrue(same("http://host", "http://host:80"))
        XCTAssertFalse(same("https://host:444", "https://host"))
        XCTAssertFalse(same("http://host", "https://host"))
        XCTAssertFalse(same("https://host:443", "http://host:443"))
    }

    func testQuarkSessionIsOneSharedSession() {
        XCTAssertTrue(URLSession.quark === URLSession.quark)
    }

    func testServerErrorMessageIsCapped() {
        let message = String(repeating: "y", count: 400)
        let body = #"{"error":{"message":"\#(message)"}}"#
        let resp = HTTPURLResponse(url: base, statusCode: 500, httpVersion: "HTTP/1.1", headerFields: nil)!
        XCTAssertEqual(QuarkError(resp, Data(body.utf8)), .status(500, String(repeating: "y", count: 300)))
    }

    func testTokenAnswerPastTheLimitIsRefused() async throws {
        let d = dir()
        let big = #"{"refresh_token":"rt","access_token":"at","expires_in":900,"pad":"\#(String(repeating: "z", count: AnswerLimits.signIn + 1))"}"#
        let web = FakeWeb { _ in .json(big) }
        let cloud = QuarkCloud(store: ConnectionStore(dir: d), secrets: FileSecrets(dir: d), session: web.session)
        let s = try CloudSignIn(address: "https://cp.test")
        do {
            try await cloud.finish(s, callback: URL(string: "quark://signed-in?state=\(s.state)&code=abc")!)
            XCTFail("finish")
        } catch { XCTAssertEqual(error as? CloudError, .answerTooLarge) }
    }

    // ---- 5. connections.json ----

    func testMissingAndBlankFilesMeanEmpty() throws {
        let d = dir()
        XCTAssertEqual(try ConnectionStore(dir: d).list(), [])
        try FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        try Data("  \n\t".utf8).write(to: d.appendingPathComponent(ConnectionStore.file))
        XCTAssertEqual(try ConnectionStore(dir: d).list(), [])
    }

    func testUnreadableFileIsAnErrorAndIsNotOverwritten() throws {
        let d = dir()
        try FileManager.default.createDirectory(at: d.appendingPathComponent(ConnectionStore.file), withIntermediateDirectories: true)
        let store = ConnectionStore(dir: d)
        XCTAssertThrowsError(try store.list())
        XCTAssertThrowsError(try store.upsert(Connection(id: "local", kind: .local, name: "This Mac", address: "x"))) {
            XCTAssertEqual($0 as? ConnectionStoreError, .io("connections.json could not be read"))
        }
        var isDir: ObjCBool = false
        XCTAssertTrue(FileManager.default.fileExists(atPath: store.path.path, isDirectory: &isDir))
        XCTAssertTrue(isDir.boolValue)
    }

    func testInvalidContentThrowsAndIsLeftUntouched() throws {
        let d = dir()
        let store = ConnectionStore(dir: d)
        try FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        let bad = Data("{not json".utf8)
        try bad.write(to: store.path)
        XCTAssertThrowsError(try store.list()) { XCTAssertEqual($0 as? ConnectionStoreError, .invalidContent) }
        XCTAssertThrowsError(try store.upsert(Connection(id: "local", kind: .local, name: "This Mac", address: "x")))
        XCTAssertThrowsError(try store.setState("local", ConnectionState(signedIn: true)))
        XCTAssertThrowsError(try store.remove("local"))
        XCTAssertEqual(try Data(contentsOf: store.path), bad)
    }

    func testMissingFileInAMissingFolderIsEmpty() throws {
        XCTAssertEqual(try ConnectionStore(dir: dir().appendingPathComponent("no-such-folder")).list(), [])
    }
}
