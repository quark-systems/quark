import XCTest
@testable import QuarkKit

final class DeviceSignInsTests: XCTestCase {
    private let address = URL(string: "https://box.tail1234.ts.net:7381")!
    private var dir: URL!

    override func setUp() { dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString) }
    override func tearDown() { try? FileManager.default.removeItem(at: dir) }

    private func signIns(_ web: FakeWeb) -> DeviceSignIns {
        DeviceSignIns(store: ConnectionStore(dir: dir), secrets: FileSecrets(dir: dir), session: web.session)
    }

    func testACodeBecomesAKeptTokenUntilItIsForgotten() async throws {
        let web = FakeWeb { r in
            switch (r.method, r.path) {
            case ("POST", "/v1/paired-devices/pair"): return .json(#"{"device":{"id":"pd_1"},"token":"qkd_test"}"#, 201)
            case ("DELETE", _): return .json("", 204)
            default:
                return r.headers["authorization"] == "Bearer qkd_test"
                    ? .json(#"{"status":"ok","version":"0.6.0","engine":"native","last_seq":4}"#)
                    : .json(#"{"error":{"code":"pairing_required","message":"sign in"}}"#, 401)
            }
        }
        let mine = signIns(web)
        do {
            _ = try await QuarkAddress.find("box.tail1234.ts.net:7381", signIns: mine)
            XCTFail("it asked for no code")
        } catch { XCTAssertEqual(error as? QuarkAddress.Problem, .needsCode(address)) }

        try await mine.pair(address, code: "BCDF-GHJK", name: " My\niPhone ", kind: "phone")
        let asked = try XCTUnwrap(web.requests.last)
        XCTAssertEqual(asked.json as? [String: String], ["code": "BCDF-GHJK", "name": "My iPhone", "kind": "phone"])
        XCTAssertNil(asked.headers["authorization"])
        // Where the desktop app and the CLI look for it.
        XCTAssertEqual(try FileSecrets(dir: dir).get("daemon:https://box.tail1234.ts.net:7381"), "qkd_test")
        let found = try await QuarkAddress.find("https://box.tail1234.ts.net:7381/", signIns: mine)
        XCTAssertEqual(found.address, address)

        let client = mine.client(address)
        try mine.forget(address)
        XCTAssertNil(mine.client(address).bearer)
        try await client.endSignIn()
        XCTAssertEqual(web.requests.last?.path, "/v1/paired-devices/current")
        XCTAssertEqual(web.requests.last?.headers["authorization"], "Bearer qkd_test")
    }

    func testARefusedCodeKeepsNothingAndSaysWhy() async throws {
        for (status, want) in [(400, DeviceSignIns.Problem.wrongCode), (429, .tooManyCodes), (409, .notWithACode), (404, .notWithACode)] {
            let mine = signIns(FakeWeb { _ in .json(#"{"error":{"code":"x","message":"no"}}"#, status) })
            do {
                try await mine.pair(address, code: "BCDF-GHJK", name: "x", kind: "phone")
                XCTFail("\(status) was taken")
            } catch { XCTAssertEqual(error as? DeviceSignIns.Problem, want) }
            XCTAssertNil(mine.client(address).bearer)
        }
    }

    func testNamesFitWhatQuarkdTakes() {
        XCTAssertEqual(DeviceSignIns.name(" \n "), "Quark")
        XCTAssertEqual(DeviceSignIns.name(String(repeating: "é", count: 90)).unicodeScalars.count, 80)
    }

    func testReadsTheLinkInAQRCode() {
        let link = PairLink(URL(string: "quark://pair?address=https%3A%2F%2Fbox.tail1234.ts.net%3A8443&code=BCDF-GHJK")!)
        XCTAssertEqual(link?.address, "https://box.tail1234.ts.net:8443")
        XCTAssertEqual(link?.code, "BCDF-GHJK")
        for bad in ["quark://open?address=a&code=b", "quark://pair?code=BCDF-GHJK", "https://pair?address=a&code=b", "quark://pair?address=a&code="] {
            XCTAssertNil(PairLink(URL(string: bad)!), bad)
        }
    }
}
