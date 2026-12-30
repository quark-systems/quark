import QuarkKit
import UserNotifications
import XCTest
@testable import Quark

final class ProseTests: XCTestCase {
    func testSplitsWhatAgentsWrite() {
        XCTAssertEqual(Prose.blocks("# Plan\nOne\ntwo\n\n```swift\nlet a = 1\n\n# not a heading\n```\n- one\n  * 2 - 1\n---"), [
            .heading("Plan"), .text("One\ntwo"), .code("let a = 1\n\n# not a heading"), .text("• one\n  • 2 - 1\n---"),
        ])
        // Still being written: the box shows what there is.
        XCTAssertEqual(Prose.blocks("```\nhalf"), [.code("half")])
        XCTAssertEqual(Prose.blocks("#tag"), [.text("#tag")])
        XCTAssertEqual(Prose.blocks(""), [])
    }
}

final class TalkRowTests: XCTestCase {
    func testUpdatesNobodyAnsweredShareARow() throws {
        let items = try JSONDecoder.quark.decode([TranscriptItem].self, from: Data(#"""
        [{"id":1,"role":"user","text":"Hi","ts":"2026-12-24T10:00:00Z","is_error":false,"truncated":false},
         {"id":2,"role":"assistant","text":"Hello","ts":"2026-12-24T10:00:05Z","is_error":false,"truncated":false},
         {"id":3,"role":"user","text":"Engine note: one","ts":"2026-12-24T10:01:00Z","is_error":false,"truncated":false},
         {"id":4,"role":"user","text":"Engine note: two","ts":"2026-12-24T10:02:00Z","is_error":false,"truncated":false},
         {"id":5,"role":"user","text":"Later","ts":"2026-12-24T12:30:00Z","is_error":false,"truncated":false}]
        """#.utf8))
        let rows = TalkRow.rows(Turn.group(items))
        XCTAssertEqual(rows.map(\.id), [1, 3, 5])
        guard case let .quiet(quiet) = rows[1].kind else { return XCTFail() }
        XCTAssertEqual(quiet.map(\.id), [3, 4])
        XCTAssertNil(rows[1].breakBefore)
        XCTAssertNotNil(rows[2].breakBefore)
    }

    func testTheDesktopAppsLinksOpenHere() {
        XCTAssertEqual(Place(link: "#/t/tsk_1", title: "Sort", project: "prj_1"), .worker(id: "tsk_1", title: "Sort", project: "prj_1"))
        XCTAssertEqual(Place(link: "#/p/prj_2/decisions/dec_1", title: "", project: "prj_1"), .decision("dec_1"))
        XCTAssertEqual(Place(link: "#/p/prj_2/a/plan", title: "Plan", project: "prj_1"), .artifact(slug: "plan", title: "Plan", project: "prj_2"))
        XCTAssertNil(Place(link: "#/hosts", title: "", project: "prj_1"))
    }
}

final class NotificationTests: XCTestCase {
    private func note(_ json: String) throws -> PushNote { try JSONDecoder().decode(PushNote.self, from: Data(json.utf8)) }

    func testADecisionsOptionsAreItsButtons() throws {
        let n = try note(#"{"about":"decision","id":"dec_1","project":"prj_1","title":"Orchard","body":"Ship it?","options":["Ship","Wait"],"recommended":true}"#)
        let c = try XCTUnwrap(n.category(for: .cloud(control: "https://cloud.example")))
        XCTAssertEqual(c.actions.map(\.title), ["Ship", "Wait", "Discuss"])
        // A locked phone answers nothing.
        XCTAssertTrue(c.actions.dropLast().allSatisfy { $0.options.contains(.authenticationRequired) })
        XCTAssertEqual(PushAction(c.actions[1].identifier, written: nil, note: n), .answer("Wait"))
        XCTAssertEqual(PushAction(c.actions[2].identifier, written: nil, note: n), .open)
        XCTAssertEqual(PushAction(UNNotificationDefaultActionIdentifier, written: nil, note: n), .open)
        XCTAssertNil(PushAction("option-7", written: nil, note: n))
        XCTAssertEqual(Place(n), .decision("dec_1"))
        XCTAssertNotEqual(c.identifier, try note(#"{"about":"decision","id":"dec_1","project":"p","options":["Ship"]}"#).category(for: .cloud(control: "https://cloud.example"))?.identifier)

        let content = UNMutableNotificationContent()
        n.fill(content, signIn: .cloud(control: "https://cloud.example"))
        XCTAssertEqual([content.title, content.body, content.categoryIdentifier], ["Orchard", "Ship it?", c.identifier])
        XCTAssertEqual(PushNote(userInfo: content.userInfo), n)
        // Without a sign-in there are no buttons to set.
        let unsigned = UNMutableNotificationContent()
        n.fill(unsigned)
        XCTAssertEqual(unsigned.categoryIdentifier, "")
    }

    func testAnOpenQuestionTakesTheirOwnWords() throws {
        let n = try note(#"{"about":"decision","id":"dec_1","project":"prj_1","body":"Which name?"}"#)
        let write = try XCTUnwrap(n.category(for: .cloud(control: "https://cloud.example"))?.actions.first as? UNTextInputNotificationAction)
        XCTAssertEqual(PushAction(write.identifier, written: " Fern ", note: n), .answer("Fern"))
        XCTAssertNil(PushAction(write.identifier, written: "  ", note: n))
    }

    func testANoteWithoutASignInOffersNoButtons() throws {
        // Opened with the old shared key: shown, but it answers nothing.
        let n = try note(#"{"about":"decision","id":"dec_1","project":"prj_1","body":"Ship it?","options":["Ship","Wait"]}"#)
        XCTAssertNil(n.category(for: nil))
        let failed = try note(#"{"about":"worker","id":"tsk_1","project":"prj_1","failed":true}"#)
        XCTAssertNil(failed.category(for: nil))
        // With a sign-in it comes with its buttons as before.
        XCTAssertNotNil(n.category(for: .cloud(control: "https://cloud.example")))
    }

    func testOnlyAFailedWorkerCanBeRelaunched() throws {
        let failed = try note(#"{"about":"worker","id":"tsk_1","project":"prj_1","failed":true}"#)
        XCTAssertEqual(try PushAction(XCTUnwrap(failed.category(for: .cloud(control: "https://cloud.example"))?.actions.first?.identifier), written: nil, note: failed), .relaunch)
        XCTAssertNil(try note(#"{"about":"worker","id":"tsk_1","project":"prj_1"}"#).category(for: .cloud(control: "https://cloud.example")))
        XCTAssertEqual(Place(try note(#"{"about":"digest","project":"prj_1"}"#)), .project("prj_1"))
    }
}

@MainActor
final class LockedStartTests: XCTestCase {
    func testAStartOnALockedPhoneKeepsItsConnections() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let list = dir.appending(path: "homes.json"), saved = Data(#"{"homes":[{"control":"https://workshop.example"}]}"#.utf8)
        try saved.write(to: list)
        // Stands in for the lock: there, but it can't be read.
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: list.path)
        let model = AppModel(files: Files(dir: dir))
        XCTAssertFalse(model.isLoaded)
        // Nothing is written over it either.
        model.forget([])
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: list.path)
        XCTAssertEqual(try Data(contentsOf: list), saved)

        model.load()
        XCTAssertTrue(model.isLoaded)
        XCTAssertEqual(model.homes.map(\.host), ["workshop.example"])
        XCTAssertEqual(model.live?.home.id, "daemon:https://workshop.example")
    }

    func testAFirstStartHasNone() {
        let model = AppModel(files: Files(dir: FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)))
        XCTAssertTrue(model.isLoaded)
        XCTAssertTrue(model.homes.isEmpty)
    }

    /// Both connections know prj_1 and the first is open: asking for it under
    /// the second sign-in shows the second and makes it the open one, and an
    /// unknown sign-in shows nothing. The cache JSON carries every required
    /// field: `Cache`'s decoding does not fall back to property defaults, so
    /// `states`, `decisions` and `activity` must be there too, and every
    /// Project needs `id`, `name` and `status`.
    func testShowAsksOnlyTheSignInsHomes() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let homes = #"{"homes":[{"control":"https://one.example"},{"control":"https://two.example"}],"current":"daemon:https://one.example"}"#
        try Data(homes.utf8).write(to: dir.appending(path: "homes.json"))
        let cache = #"{"projects":[{"id":"prj_1","name":"Orchard","status":"ready"}],"states":[],"decisions":[],"activity":[]}"#
        for control in ["https://one.example", "https://two.example"] {
            try Data(cache.utf8).write(to: dir.appending(path: Files.name("cache", Home(control: control))))
        }
        let model = AppModel(files: Files(dir: dir))
        XCTAssertTrue(model.isLoaded)
        XCTAssertEqual(model.live?.home.id, "daemon:https://one.example")
        let second = await model.show(project: "prj_1", opening: nil, signIn: .direct(control: "https://two.example"))
        XCTAssertNotNil(second)
        XCTAssertEqual(second?.home.id, "daemon:https://two.example")
        XCTAssertEqual(model.live?.home.id, "daemon:https://two.example")
        let unknown = await model.show(project: "prj_1", opening: nil, signIn: .cloud(control: "https://cloud.example"))
        XCTAssertNil(unknown)
    }

    /// A widget link naming a sign-in opens that connection, even when the
    /// open one also knows the Project; an unknown sign-in opens nothing.
    func testFollowCarriesTheSignIn() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let homes = #"{"homes":[{"control":"https://one.example"},{"control":"https://two.example"}],"current":"daemon:https://one.example"}"#
        try Data(homes.utf8).write(to: dir.appending(path: "homes.json"))
        let cache = #"{"projects":[{"id":"prj_1","name":"Orchard","status":"ready"}],"states":[],"decisions":[],"activity":[]}"#
        for control in ["https://one.example", "https://two.example"] {
            try Data(cache.utf8).write(to: dir.appending(path: Files.name("cache", Home(control: control))))
        }
        let model = AppModel(files: Files(dir: dir))
        XCTAssertEqual(model.live?.home.id, "daemon:https://one.example")
        let item = try JSONDecoder.quark.decode(AttentionItem.self, from: Data(#"{"key":"decision:dec_1","kind":"decision","target_id":"dec_1","title":"Ship it","project_id":"prj_1","project_name":"Orchard","since":""}"#.utf8))
        await model.follow(Glance.link(item, signIn: .direct(control: "https://two.example")))
        XCTAssertEqual(model.live?.home.id, "daemon:https://two.example")
        // An empty or unknown sign-in opens nothing.
        await model.follow(URL(string: "quark://open/inbox/dec_1?project=prj_1&title=Ship%20it&signIn=")!)
        XCTAssertEqual(model.live?.home.id, "daemon:https://two.example")
        await model.follow(Glance.link(item, signIn: .cloud(control: "https://cloud.example")))
        XCTAssertEqual(model.live?.home.id, "daemon:https://two.example")
    }

    /// After `end()`, a connection no longer writes what the widgets show.
    /// The seeded Glance goes through the Keychain, as the widgets read it.
    func testShareAfterEndLeavesTheSavedGlance() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try Data(#"{"homes":[{"control":"https://one.example"}],"current":"daemon:https://one.example"}"#.utf8)
            .write(to: dir.appending(path: "homes.json"))
        let model = AppModel(files: Files(dir: dir))
        let live = try XCTUnwrap(model.live)
        let seededItem = try JSONDecoder.quark.decode(AttentionItem.self, from: Data(#"{"key":"decision:dec_9","kind":"decision","target_id":"dec_9","title":"Kept?","project_id":"prj_1","project_name":"Orchard","since":""}"#.utf8))
        let seeded = Glance(readAt: Date(timeIntervalSince1970: 1_700_000_000), items: [seededItem], projects: [])
        XCTAssertTrue(seeded.save())
        live.end()
        XCTAssertTrue(live.ended)
        live.share()
        XCTAssertEqual(Glance.saved()?.items.map(\.targetId), ["dec_9"])
        Glance.forget()
    }

    /// `load()` runs while the model is made, before `start()`: it must not
    /// ask Apple, and `start()` asks then. The two `UIApplication` calls
    /// are counted through the stand-ins on `Notifications`.
    func testLoadBeforeStartDoesNotAskApple() throws {
        var asks = 0, switchesOff = 0
        Notifications.askOverride = { asks += 1 }
        Notifications.switchOffOverride = { switchesOff += 1 }
        defer { Notifications.askOverride = nil; Notifications.switchOffOverride = nil }
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try Data(#"{"homes":[{"control":"https://one.example"}],"current":"daemon:https://one.example"}"#.utf8)
            .write(to: dir.appending(path: "homes.json"))
        let model = AppModel(files: Files(dir: dir))
        XCTAssertTrue(model.isLoaded)
        XCTAssertEqual(asks, 0)
        XCTAssertEqual(switchesOff, 0)
        model.notifications.start()
        XCTAssertEqual(asks, 1)
        XCTAssertEqual(switchesOff, 0)
    }

    /// A replaced connection's late `onHomeChanged` writes nothing: the new
    /// connection under the same id keeps `homes` and homes.json as they are.
    func testAReplacedConnectionsHomeChangeWritesNothing() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try Data(#"{"homes":[{"control":"https://one.example"}],"current":"daemon:https://one.example"}"#.utf8)
            .write(to: dir.appending(path: "homes.json"))
        let model = AppModel(files: Files(dir: dir))
        let old = try XCTUnwrap(model.live)
        model.open(model.homes[0])
        XCTAssertNotIdentical(old, model.live)
        var changed = model.homes[0]
        changed.label = "Changed"
        old.onHomeChanged?(changed)
        XCTAssertNil(model.homes[0].label)
        let onDisk = try String(contentsOf: dir.appending(path: "homes.json"), encoding: .utf8)
        XCTAssertFalse(onDisk.contains("Changed"))
    }

    /// After `forget`, before any network, `homes.json` on disk no longer has
    /// the removed connection, even with a device id on it and an address out
    /// of reach.
    func testForgetWritesTheRemovalBeforeAnyNetwork() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let homes = #"{"homes":[{"control":"https://unreachable.example","device":"dev_1"},{"control":"https://two.example"}],"current":"daemon:https://unreachable.example"}"#
        try Data(homes.utf8).write(to: dir.appending(path: "homes.json"))
        let model = AppModel(files: Files(dir: dir))
        XCTAssertTrue(model.isLoaded)
        model.forget([model.homes[0]])
        let onDisk = try String(contentsOf: dir.appending(path: "homes.json"), encoding: .utf8)
        XCTAssertFalse(onDisk.contains("unreachable.example"))
        XCTAssertFalse(onDisk.contains("dev_1"))
        XCTAssertTrue(onDisk.contains("two.example"))
    }

    /// Signing out of a Quark Cloud whose address fails at once deletes the
    /// sign-in's key and leaves the other connection as the open one.
    func testSignOutWithoutANetworkDeletesTheKey() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        // A closed port on this machine: the logout fails at once.
        let homes = #"{"homes":[{"control":"http://127.0.0.1:9","org":{"id":"org_1","name":"Org"},"user":{"id":"usr_1","name":"Dana"}},{"control":"https://two.example"}],"current":"http://127.0.0.1:9|org_1"}"#
        try Data(homes.utf8).write(to: dir.appending(path: "homes.json"))
        let model = AppModel(files: Files(dir: dir))
        XCTAssertTrue(model.isLoaded)
        let gone = PushSignIn.cloud(control: "http://127.0.0.1:9")
        _ = try PushKey.own(for: gone)
        await model.signOut("http://127.0.0.1:9")
        XCTAssertNil(PushKey.saved(for: gone))
        XCTAssertEqual(model.homes.map(\.host), ["two.example"])
        XCTAssertEqual(model.live?.home.id, "daemon:https://two.example")
    }

    /// One home of the sign-in, an empty cache, another connection open:
    /// it is shown without looking for the Project.
    func testShowWithOneHomeOfTheSignInShowsIt() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let homes = #"{"homes":[{"control":"https://one.example"},{"control":"https://other.example"}],"current":"daemon:https://other.example"}"#
        try Data(homes.utf8).write(to: dir.appending(path: "homes.json"))
        let model = AppModel(files: Files(dir: dir))
        XCTAssertTrue(model.isLoaded)
        XCTAssertEqual(model.live?.home.id, "daemon:https://other.example")
        let shown = await model.show(project: "prj_new", opening: nil, signIn: .direct(control: "https://one.example"))
        XCTAssertEqual(shown?.home.id, "daemon:https://one.example")
        XCTAssertEqual(model.live?.home.id, "daemon:https://one.example")
    }
}

/// Drives `signIn` against a stand-in for Quark Cloud, with no server.
@MainActor
final class SignInSwitchAppTests: XCTestCase {
    final class Stub: URLProtocol {
        static var me: (String, Int) = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200)
        static var dataPlanesStatus = 200
        static var logoutHangs = false
        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func stopLoading() {}
        override func startLoading() {
            let path = request.url?.path ?? ""
            if Self.logoutHangs, path == "/v1/auth/logout" { return }
            let (body, status): (String, Int)
            if request.httpMethod == "POST", path == "/v1/auth/token" {
                (body, status) = (#"{"refresh_token":"rt","access_token":"at","expires_in":900}"#, 200)
            } else if request.httpMethod == "GET", path == "/v1/me" {
                (body, status) = Self.me
            } else if request.httpMethod == "GET", path.hasSuffix("/data-planes") {
                (body, status) = (#"{"data_planes":[{"id":"dp_1","name":"a","status":"active","address":"https://x/dp/dp_1","created_by":"u2"}]}"#, Self.dataPlanesStatus)
            } else if request.httpMethod == "GET", path.hasSuffix("/projects") {
                (body, status) = (#"{"projects":[]}"#, 200)
            } else {
                (body, status) = ("{}", 200)
            }
            let resp = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: ["content-type": "application/json"])!
            client?.urlProtocol(self, didReceive: resp, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: Data(body.utf8))
            client?.urlProtocolDidFinishLoading(self)
        }
    }

    func seed(_ dir: URL) throws {
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(#"{"homes":[{"control":"https://cloud.example","org":{"id":"o1","name":"Acme"},"user":{"id":"u1","name":"Dana"}}],"current":"https://cloud.example|o1"}"#.utf8)
            .write(to: dir.appending(path: "homes.json"))
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        try Data(#"{"projects":[{"id":"prj_1","name":"Orchard","status":"ready"}],"states":[],"decisions":[],"activity":[]}"#.utf8)
            .write(to: dir.appending(path: Files.name("cache", home)))
        let box = Outbox(file: dir.appending(path: Files.name("outbox", home)), pause: 60) { _ in throw URLError(.cannotConnectToHost) }
        _ = box.send(Outgoing(.coordinator(project: "prj_1"), text: "waiting"))
        box.stop()
    }

    /// The waiting item is still in the outbox file, not marked failed.
    func assertWaitingUnfailed(_ dir: URL, _ home: Home) throws {
        let data = try Data(contentsOf: dir.appending(path: Files.name("outbox", home)))
        let items = try JSONDecoder().decode([Outbox.Item].self, from: data)
        XCTAssertEqual(items.map(\.out.text), ["waiting"])
        XCTAssertNil(items.first?.failure)
    }

    func seedTwoOrgs(_ dir: URL) throws {
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(#"{"homes":[{"control":"https://cloud.example","org":{"id":"o1","name":"Acme"},"user":{"id":"u1","name":"Dana"}},{"control":"https://cloud.example","org":{"id":"o2","name":"Other"},"user":{"id":"u1","name":"Dana"}}],"current":"https://cloud.example|o1"}"#.utf8)
            .write(to: dir.appending(path: "homes.json"))
        for orgId in ["o1", "o2"] {
            let home = Home(control: "https://cloud.example", org: CloudOrg(id: orgId, name: orgId), user: CloudUser(id: "u1", name: "Dana"))
            try Data(#"{"projects":[{"id":"prj_1","name":"Orchard","status":"ready"}],"states":[],"decisions":[],"activity":[]}"#.utf8)
                .write(to: dir.appending(path: Files.name("cache", home)))
            let box = Outbox(file: dir.appending(path: Files.name("outbox", home)), pause: 60) { _ in throw URLError(.cannotConnectToHost) }
            _ = box.send(Outgoing(.coordinator(project: "prj_1"), text: "waiting"))
            box.stop()
        }
    }

    func model(_ dir: URL) -> AppModel {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [Stub.self]
        return AppModel(files: Files(dir: dir), session: URLSession(configuration: config))
    }

    func signIn(_ model: AppModel) async throws {
        try await model.signIn(address: "cloud.example") { start in
            let state = URLComponents(url: start, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "state" }?.value ?? ""
            return URL(string: "quark://signed-in?state=\(state)&code=one-time")!
        }
    }

    func testAnotherPersonAtTheSameAddressStartsWithNothingLeftOver() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        XCTAssertEqual(model.live?.projects.map(\.id), ["prj_1"])
        try await signIn(model)
        XCTAssertTrue(model.heldAddresses.isEmpty)
        XCTAssertEqual(model.homes.map(\.user?.id), ["u2"])
        XCTAssertEqual(model.live?.projects, [])
        XCTAssertTrue(model.live?.outbox.items.isEmpty ?? false)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u2", name: "Bo"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
    }

    func testTheSamePersonAgainKeepsCacheAndOutbox() async throws {
        Stub.me = (#"{"user":{"id":"u1","name":"Dana"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        try await signIn(model)
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.projects.map(\.id), ["prj_1"])
        XCTAssertEqual(model.live?.outbox.items.map(\.out.text), ["waiting"])
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
    }

    func testTheSamePersonWhoLostAnOrganizationKeepsTheOther() async throws {
        Stub.me = (#"{"user":{"id":"u1","name":"Dana"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seedTwoOrgs(dir)
        let model = model(dir)
        try await signIn(model)
        XCTAssertEqual(model.homes.map(\.id), ["https://cloud.example|o1"])
        XCTAssertEqual(model.live?.home.id, "https://cloud.example|o1")
        let kept = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", kept)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", kept)).path))
        let gone = Home(control: "https://cloud.example", org: CloudOrg(id: "o2", name: "Other"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", gone)).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", gone)).path))
    }

    func testAnotherPersonWithoutAnOrganizationChangesNothing() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        do { try await signIn(model); XCTFail("expected no organization") } catch {}
        // Another person without an organization: as a failed sign-in.
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.phase, .signedOut)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
        try assertWaitingUnfailed(dir, home)
    }

    func testAnotherPersonWithADifferentOrganizationOpensThatOne() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o2","name":"Other","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        try await signIn(model)
        XCTAssertEqual(model.homes.map(\.id), ["https://cloud.example|o2"])
        XCTAssertEqual(model.live?.home.id, "https://cloud.example|o2")
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
    }

    func testAnotherPersonWhoseDataPlanesFailKeepsTheFormerHomes() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 500
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        do { try await signIn(model); XCTFail("expected failure") } catch {}
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.phase, .signedOut)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
        try assertWaitingUnfailed(dir, home)
    }

    func testOpeningAnotherOrganizationWhileHeldSendsAndReadsNothing() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seedTwoOrgs(dir)
        let model = model(dir)
        model.heldAddresses.insert("https://cloud.example")
        model.open(model.homes[1])
        XCTAssertTrue(model.live?.isHeld ?? false)
        XCTAssertEqual(model.live?.home.id, "https://cloud.example|o2")
        XCTAssertNotEqual(model.live?.phase, .empty)
        XCTAssertTrue(model.live?.outbox.items.isEmpty ?? false)
        // Taken into the outbox, but held: it waits and is not sent.
        XCTAssertNotNil(model.live?.send(.coordinator(project: "prj_1"), "hello"))
        XCTAssertEqual(model.live?.outbox.items.map(\.out.text), ["waiting", "hello"])
        Stub.me = ("{}", 401)
        do { try await signIn(model); XCTFail("expected failure") } catch {}
        // The failure marks whichever connection at the address is open.
        XCTAssertEqual(model.live?.phase, .signedOut)
        XCTAssertTrue(model.heldAddresses.isEmpty)
    }

    func testFailureIsShownWhileTheLogoutStillHangs() async throws {
        Stub.me = ("{}", 401); Stub.dataPlanesStatus = 200; Stub.logoutHangs = true
        defer { Stub.logoutHangs = false }
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        do { try await signIn(model); XCTFail("expected failure") } catch {}
        XCTAssertEqual(model.live?.phase, .signedOut)
        XCTAssertTrue(model.heldAddresses.isEmpty)
        let signedIn = await model.cloud.isSignedIn("https://cloud.example")
        XCTAssertFalse(signedIn)
        try assertWaitingUnfailed(dir, Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana")))
    }

    func testAFailedCloudSignInLeavesADirectConnectionAlone() async throws {
        Stub.me = ("{}", 401); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(#"{"homes":[{"control":"https://direct.example"}],"current":"daemon:https://direct.example"}"#.utf8)
            .write(to: dir.appending(path: "homes.json"))
        let model = model(dir)
        do { try await signIn(model); XCTFail("expected failure") } catch {}
        XCTAssertEqual(model.homes.map(\.host), ["direct.example"])
        XCTAssertEqual(model.live?.home.id, "daemon:https://direct.example")
        XCTAssertNotEqual(model.live?.phase, .signedOut)
    }

    func testAuthenticateThrowingLeavesEverythingAsBefore() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        do {
            try await model.signIn(address: "cloud.example") { _ in throw CloudError.refused("cancelled") }
            XCTFail("expected failure")
        } catch {}
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertNotEqual(model.live?.phase, .signedOut)
        XCTAssertTrue(model.heldAddresses.isEmpty)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
    }

    func testFailureAfterTheSignInWasStoredKeepsTheFormerHomesAndFiles() async throws {
        Stub.me = ("{}", 401); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        do { try await signIn(model); XCTFail("expected failure") } catch {}
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.phase, .signedOut)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
        try assertWaitingUnfailed(dir, home)
        let signedIn = await model.cloud.isSignedIn("https://cloud.example")
        XCTAssertFalse(signedIn)
    }
}

final class WidgetLinkTests: XCTestCase {
    func testAWidgetOpensWhatItShows() throws {
        let row = Glance.Row(id: "prj_1", name: "Orchard", tone: .idle, line: nil, lastActive: nil, attention: 0)
        let link = try XCTUnwrap(URLComponents(url: Glance.link(row), resolvingAgainstBaseURL: false))
        XCTAssertEqual(Place(link: link.percentEncodedPath, title: "", project: "prj_1"), .project("prj_1"))
        let item = try JSONDecoder.quark.decode(AttentionItem.self, from: Data(#"""
        {"key":"worker:t_1","kind":"worker","target_id":"t_1","title":"Draw it","project_id":"prj_1","project_name":"Orchard","since":""}
        """#.utf8))
        let there = try XCTUnwrap(URLComponents(url: Glance.link(item), resolvingAgainstBaseURL: false))
        XCTAssertEqual(Place(link: there.percentEncodedPath, title: "Draw it", project: "prj_1"), .worker(id: "t_1", title: "Draw it", project: "prj_1"))
    }
}
