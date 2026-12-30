import Foundation
import XCTest
@testable import QuarkKit

final class CloudAccountTests: XCTestCase {
    func testTakesAnAddressAsPeopleTypeIt() throws {
        XCTAssertEqual(try CloudSignIn.controlURL(" quark.example.com/ "), "https://quark.example.com")
        XCTAssertEqual(try CloudSignIn.controlURL("https://quark.example.com/console?x=1"), "https://quark.example.com")
        XCTAssertEqual(try CloudSignIn.controlURL("http://localhost:8080"), "http://localhost:8080")
        XCTAssertEqual(try CloudSignIn.controlURL("http://quark.localhost:8080/"), "http://quark.localhost:8080")
        for bad in ["", "  ", "http://quark.example.com", "ftp://quark.example.com", "https://me:pw@quark.example.com", "not an address"] {
            XCTAssertThrowsError(try CloudSignIn.controlURL(bad), bad)
        }
    }

    func testStartsWithPKCEAndTheAppsOwnLink() throws {
        let s = try CloudSignIn(address: "quark.example.com")
        let c = try XCTUnwrap(URLComponents(url: s.startURL(device: "Quark on Sam's iPhone"), resolvingAgainstBaseURL: false))
        let q = Dictionary(uniqueKeysWithValues: (c.queryItems ?? []).map { ($0.name, $0.value ?? "") })
        XCTAssertEqual(c.path, "/v1/auth/github/start")
        XCTAssertEqual(q["redirect_uri"], "quark://signed-in")
        XCTAssertEqual(q["code_challenge_method"], "S256")
        XCTAssertEqual(q["code_challenge"]?.count, 43)
        XCTAssertEqual(q["device"], "Quark on Sam's iPhone")
        XCTAssertNotEqual(q["code_challenge"], s.verifier)
        XCTAssertEqual(s.verifier.count, 43)
        // RFC 7636, appendix B.
        XCTAssertEqual(CloudSignIn.challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
    }

    func testTakesOnlyItsOwnAnswer() throws {
        func fresh() throws -> CloudSignIn { try CloudSignIn(address: "quark.example.com") }
        var s = try fresh()
        XCTAssertEqual(try s.code(from: URL(string: "quark://signed-in?state=\(s.state)&code=abc")!), "abc")
        s = try fresh()
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?state=other&code=abc")!))
        s = try fresh()
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?code=abc")!))
        s = try fresh()
        XCTAssertThrowsError(try s.code(from: URL(string: "quark://signed-in?error=not_invited&state=\(s.state)")!)) {
            XCTAssertEqual($0 as? CloudError, .refused("not_invited"))
        }
    }

    func testFindsTheirOwnRuntimeAndItsProjects() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("quark-cloud-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let control = "https://cp.test"
        let web = FakeWeb { req in
            switch (req.method, req.path) {
            case ("POST", "/v1/auth/token"):
                return req.json["code"] as? String == "one-time" && (req.json["code_verifier"] as? String)?.count == 43
                    ? .json(#"{"refresh_token":"rt","access_token":"at","expires_in":900}"#) : .json("{}", 400)
            case _ where req.headers["authorization"] != "Bearer at": return .json("{}", 401)
            case ("GET", "/v1/me"): return .json(#"{"user":{"id":"u1","name":"Sam","login":"sam"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#)
            case ("GET", "/v1/orgs/o1/data-planes"): return .json(#"{"data_planes":[{"id":"dp_2","name":"b","status":"active","address":"https://x/dp/dp_2","created_by":"u2"},{"id":"dp_1","name":"a","status":"active","address":"https://x/dp/dp_1","created_by":"u1"}]}"#)
            case ("GET", "/v1/orgs/o1/projects"): return .json(#"{"projects":[{"id":"p1","name":"Orchard","status":"ready","activity":"needs_you","last_active":"2026-12-24T10:00:00Z","runtime":"dp_1"},{"id":"p2","name":"Other","status":"ready","activity":null,"runtime":"dp_2"}]}"#)
            default: return .json("{}", 404)
            }
        }
        let store = ConnectionStore(dir: dir)
        let cloud = QuarkCloud(store: store, secrets: FileSecrets(dir: dir), session: web.session)
        let s = try CloudSignIn(address: control)
        try await cloud.finish(s, callback: URL(string: "quark://signed-in?state=\(s.state)&code=one-time")!)
        let signedIn = await cloud.isSignedIn(control)
        XCTAssertTrue(signedIn)
        let me = try await cloud.account(control)
        XCTAssertEqual(me.orgs.map(\.name), ["Acme"])
        let runtime = try await cloud.runtime(control, org: "o1", of: me.user.id)
        XCTAssertEqual(runtime?.id, "dp_1")
        let projects = try await cloud.projects(control, org: "o1", runtime: "dp_1")
        XCTAssertEqual(projects.map(\.name), ["Orchard"])
        XCTAssertEqual(projects.first?.tone, .needsYou)
        await cloud.signOut(control)
        let after = await cloud.isSignedIn(control)
        XCTAssertFalse(after)
        XCTAssertEqual(web.requests.last?.path, "/v1/auth/logout")
        // Tokens travel in headers and bodies, never in an address.
        XCTAssertFalse(web.requests.contains { $0.url.contains("rt") && $0.url.contains("token=") })
    }
}
