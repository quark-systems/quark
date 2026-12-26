import CryptoKit
import Foundation
import XCTest
@testable import QuarkKit

final class WorkTests: XCTestCase {
    let base = URL(string: "https://quark.test/dp/dp_1")!

    func testReadsWhatTheGatewaySaysAboutSleep() async throws {
        for (headers, body, want) in [
            (["X-Quark-Workspace-Asleep": "1"], "{}", QuarkError.asleep),
            (["X-Quark-Saving": "1"], "{}", .saving),
            (["X-Quark-Wake-Error": "no room"], #"{"error":{"code":"waking","message":"waking"}}"#, .waking("no room")),
            ([:], #"{"error":{"code":"waking","message":"waking"}}"#, .waking(nil)),
            ([:], #"{"error":{"message":"busy"}}"#, .status(503, "busy")),
        ] as [([String: String], String, QuarkError)] {
            let web = FakeWeb { _ in .json(body, 503, headers) }
            do {
                _ = try await QuarkClient(base: base, session: web.session).health()
                XCTFail("answered")
            } catch { XCTAssertEqual(error as? QuarkError, want) }
        }
    }

    func testAnAnswerWakesQuarkAndCarriesItsId() async throws {
        let web = FakeWeb { _ in .json("{}") }
        let client = QuarkClient(base: base, session: web.session, bearer: { "secret" })
        let out = Outgoing(.decision("dec_1"), text: "Ship it", by: "Sam", id: "id-1")
        try await client.deliver(out)
        let r = try XCTUnwrap(web.requests.first)
        XCTAssertEqual(r.url, "https://quark.test/dp/dp_1/v1/decisions/dec_1:answer")
        XCTAssertEqual(r.headers["idempotency-key"], "id-1")
        XCTAssertEqual(r.headers["x-quark-wake"], "1")
        XCTAssertEqual(r.headers["prefer"], "wait=50")
        XCTAssertEqual(r.headers["authorization"], "Bearer secret")
        XCTAssertEqual(r.json as? [String: String], ["answer": "Ship it", "answered_by": "Sam", "via": "phone"])
        XCTAssertFalse(r.url.contains("secret"))
    }

    func testRelaunchingWakesQuark() async throws {
        let web = FakeWeb { _ in .json("{}") }
        try await QuarkClient(base: base, session: web.session).relaunch(worker: "t_1")
        let r = try XCTUnwrap(web.requests.first)
        XCTAssertEqual(r.url, "https://quark.test/dp/dp_1/v1/tasks/t_1:relaunch")
        XCTAssertEqual(r.headers["x-quark-wake"], "1")
        XCTAssertEqual(r.headers["prefer"], "wait=50")
    }

    func testRegistersThisDeviceWithAQuarkAtItsOwnAddress() async throws {
        let web = FakeWeb { _ in .json(#"{"id":"dev_1","notifications":true}"#) }
        let key = Curve25519.KeyAgreement.PrivateKey().publicKey
        let said = try await QuarkClient(base: base, session: web.session)
            .register(token: Data([0xAB, 0x01]), sandbox: true, key: key, name: "iPhone")
        XCTAssertEqual(said.id, "dev_1")
        let r = try XCTUnwrap(web.requests.first)
        XCTAssertEqual(r.url, "https://quark.test/dp/dp_1/v1/devices")
        let sent = try XCTUnwrap(r.json as? [String: Any])
        XCTAssertEqual(sent["push_token"] as? String, "ab01")
        XCTAssertEqual(sent["name"] as? String, "iPhone")
        XCTAssertEqual(sent["public_key"] as? String, CloudSignIn.base64url(key.rawRepresentation))
    }

    func testReadingNeverWakesAndAnIdCannotLeaveItsPath() async throws {
        let web = FakeWeb { _ in .json("[]") }
        let client = QuarkClient(base: base, session: web.session)
        _ = try await client.conversation(.worker("a/../b"), after: 7)
        let r = try XCTUnwrap(web.requests.first)
        XCTAssertNil(r.headers["x-quark-wake"])
        XCTAssertEqual(r.url, "https://quark.test/dp/dp_1/v1/tasks/a%2F..%2Fb/transcript?limit=200&after=7")
    }

    func testTheEventStreamsTokenIsAHeader() async throws {
        let client = QuarkClient(base: base, bearer: { "secret" })
        let r = try await client.eventsRequest(cursor: 7)
        XCTAssertEqual(r.url?.absoluteString, "wss://quark.test/dp/dp_1/v1/events?cursor=7")
        XCTAssertEqual(r.value(forHTTPHeaderField: "authorization"), "Bearer secret")
    }

    func testAFixRequestNamesWhatIsWrongWithAPullRequest() throws {
        func read(_ more: String) throws -> PullRequest {
            try JSONDecoder.quark.decode(PullRequest.self, from: Data(#"""
            {"id":"pr_1","project_id":"prj_1","url":"https://example.com/pull/7","repo":"acme/orchard","number":7,"base_ref":"main",
             "checks":[{"name":"lint","status":"success"},{"name":"test","status":"failure","conclusion":"timed_out","details_url":"https://example.com/run/1"}],
            """#.utf8 + Data(more.utf8)))
        }
        let red = try read(#""task_id":"tsk_1","state":"open","mergeable":"conflicting","checks_state":"failing"}"#)
        XCTAssertEqual(red.sortedChecks.map(\.name), ["test", "lint"])
        XCTAssertEqual(red.fixRequest, """
        Fix your pull request https://example.com/pull/7.

        These checks fail:
        - test: timed out (https://example.com/run/1)

        It has merge conflicts with main.

        Find the cause, fix it on the same branch and push.
        """)
        XCTAssertNil(try read(#""state":"open","mergeable":"mergeable","checks_state":"passing"}"#).fixRequest)
        XCTAssertNil(try read(#""state":"merged","mergeable":"unknown","checks_state":"failing"}"#).fixRequest)
    }

    func testACancelledCheckIsNotAFailure() throws {
        let pr = try JSONDecoder.quark.decode(PullRequest.self, from: Data(#"""
        {"id":"pr_1","project_id":"prj_1","url":"https://example.com/pull/7","repo":"acme/orchard","number":7,"base_ref":"main",
         "checks":[{"name":"lint","status":"success"},{"name":"test","status":"cancelled","conclusion":"cancelled","details_url":"https://example.com/run/2"}],
         "state":"open","mergeable":"mergeable","checks_state":"cancelled"}
        """#.utf8))
        XCTAssertEqual(pr.checksState, .cancelled)
        XCTAssertEqual(pr.checks.first { $0.name == "test" }?.isCancelled, true)
        XCTAssertFalse(pr.checks.contains { $0.isFailed })
        // Neither rank outranks the other: by name, as with the desktop app.
        XCTAssertEqual(pr.sortedChecks.map(\.name), ["lint", "test"])
        XCTAssertEqual(pr.checks.first { $0.name == "test" }?.outcome, "cancelled")
        // A cancelled check says nothing about the change: no fix is asked for.
        XCTAssertNil(pr.fixRequest)
    }

    func testAFailingCheckWinsOverACancelledOne() throws {
        let pr = try JSONDecoder.quark.decode(PullRequest.self, from: Data(#"""
        {"id":"pr_1","project_id":"prj_1","url":"https://example.com/pull/7","repo":"acme/orchard","number":7,"base_ref":"main",
         "checks":[{"name":"test","status":"failure"},{"name":"lint","status":"cancelled"}],
         "state":"open","mergeable":"mergeable","checks_state":"failing"}
        """#.utf8))
        XCTAssertEqual(pr.sortedChecks.map(\.name), ["test", "lint"])
        XCTAssertEqual(pr.fixRequest, """
        Have the pull request https://example.com/pull/7 fixed.

        These checks fail:
        - test: failed

        Find the cause, fix it on the same branch and push.
        """)
    }

    func testFutureCheckStatesAndActivityKindsDecodeAsUnknown() throws {
        let entry = try JSONDecoder.quark.decode(ActivityEntry.self, from: Data(#"""
        {"seq":1,"at":"2026-12-24T10:00:00Z","project_id":"prj_1","kind":"checks_cancelled","actor":{"kind":"quark"},"text":"A check was cancelled","status":"info"}
        """#.utf8))
        XCTAssertEqual(entry.kind, .checksCancelled)
        let future = try JSONDecoder.quark.decode(ActivityEntry.self, from: Data(#"""
        {"seq":2,"at":"2026-12-24T10:00:00Z","project_id":"prj_1","kind":"checks_something_new","actor":{"kind":"quark"},"text":"?","status":"info"}
        """#.utf8))
        XCTAssertEqual(future.kind, .unknown)
        let pr = try JSONDecoder.quark.decode(PullRequest.self, from: Data(#"""
        {"id":"pr_1","project_id":"prj_1","url":"https://example.com/pull/7","repo":"acme/orchard","number":7,
         "checks":[],"state":"open","mergeable":"mergeable","checks_state":"some_future_state"}
        """#.utf8))
        XCTAssertEqual(pr.checksState, .unknown)
    }

    func testDecodesADecisionWithTheRecommendedOptionFirst() throws {
        let d = try JSONDecoder.quark.decode(Decision.self, from: Data(#"""
        {"id":"dec_1","number":12,"project_id":"prj_1","question":"Which store?","state":"open","opened_at":"2026-12-24T10:00:00Z",
         "brief":{"options":[{"label":"SQLite"},{"label":"Postgres","consequence":"One more thing to run"}],"recommended":"Postgres","blocks":[]}}
        """#.utf8))
        XCTAssertEqual(d.options.map(\.label), ["Postgres", "SQLite"])
        XCTAssertTrue(d.isRecommended(d.options[0]))
        let later = try JSONDecoder.quark.decode(Decision.self, from: Data(#"{"id":"d","number":1,"project_id":"p","question":"?","state":"new_state","opened_at":"2026-12-24T10:00:00Z"}"#.utf8))
        XCTAssertEqual(later.state, .unknown)
        XCTAssertEqual(later.options, [])
    }

    func testDecodesAConversation() throws {
        let items = try JSONDecoder.quark.decode([TranscriptItem].self, from: Data(#"""
        [{"id":1,"role":"user","text":"Hi","is_error":false,"truncated":false,"message_id":"msg_1","ts":"2026-12-24T10:00:00.123Z"},
         {"id":2,"role":"tool_call","text":"{}","tool_name":"Bash","tool":{"kind":"shell","title":"Run the tests"},"is_error":false,"truncated":false}]
        """#.utf8))
        XCTAssertEqual(items[0].messageId, "msg_1")
        XCTAssertEqual(items[1].tool?.title, "Run the tests")
        XCTAssertEqual(items[1].role, .toolCall)
    }
}
