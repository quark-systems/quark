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
        live.endNow()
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
    override func setUp() async throws {
        Stub.recorded = []
        Stub.beforeMe = nil
        Stub.logoutHangs = false
        Stub.dataPlanesStatus = 200
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200)
    }

    final class Stub: URLProtocol {
        static var me: (String, Int) = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200)
        static var dataPlanesStatus = 200
        static var logoutHangs = false
        // Written on URLSession's threads, read on the main actor.
        private static let recordedLock = NSLock()
        private static var recordedStorage: [(path: String, authorization: String?)] = []
        static func record(_ path: String, _ authorization: String?) {
            recordedLock.lock(); recordedStorage.append((path, authorization)); recordedLock.unlock()
        }
        static var recorded: [(path: String, authorization: String?)] {
            get { recordedLock.lock(); defer { recordedLock.unlock() }; return recordedStorage }
            set { recordedLock.lock(); recordedStorage = newValue; recordedLock.unlock() }
        }
        /// Run on the main actor just before a `/v1/me` answer is sent.
        static var beforeMe: (@MainActor () -> Void)?
        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func stopLoading() {}
        override func startLoading() {
            let path = request.url?.path ?? ""
            Self.record(path, request.value(forHTTPHeaderField: "Authorization"))
            if Self.logoutHangs, path == "/v1/auth/logout" { return }
            let (body, status): (String, Int)
            if request.httpMethod == "POST", path == "/v1/auth/token" || path == "/v1/auth/refresh" {
                (body, status) = (#"{"refresh_token":"rt","access_token":"at","expires_in":900}"#, 200)
            } else if request.httpMethod == "GET", path == "/v1/me" {
                if let beforeMe = Self.beforeMe { DispatchQueue.main.sync { MainActor.assumeIsolated { beforeMe() } } }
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
        let runtime = try JSONDecoder().decode(CloudRuntime.self, from: Data(#"{"id":"dp_1","name":"a","status":"active","address":"https://x/dp/dp_1","createdBy":"u1"}"#.utf8))
        let homes = ["o1", "o2"].map { Home(control: "https://cloud.example", org: CloudOrg(id: $0, name: $0), user: CloudUser(id: "u1", name: "Dana"), runtime: runtime) }
        let saved = try JSONSerialization.data(withJSONObject: ["homes": try homes.map { try JSONSerialization.jsonObject(with: JSONEncoder().encode($0)) }, "current": "https://cloud.example|o1"])
        try saved.write(to: dir.appending(path: "homes.json"))
        for home in homes {
            try Data(#"{"projects":[{"id":"prj_1","name":"Orchard","status":"ready"}],"states":[],"decisions":[],"activity":[]}"#.utf8)
                .write(to: dir.appending(path: Files.name("cache", home)))
            let box = Outbox(file: dir.appending(path: Files.name("outbox", home)), pause: 60) { _ in throw URLError(.cannotConnectToHost) }
            _ = box.send(Outgoing(.coordinator(project: "prj_1"), text: "waiting"))
            box.stop()
        }
    }

    /// Waits until the sign-out's logout has been recorded, so a later
    /// test does not see it in the shared `recorded`.
    func waitForLogout() async throws {
        let deadline = Date().addingTimeInterval(5)
        while !Stub.recorded.contains(where: { $0.path == "/v1/auth/logout" }) {
            guard Date() < deadline else {
                XCTFail("logout not recorded: \(Stub.recorded.map(\.path))"); return
            }
            try await Task.sleep(for: .milliseconds(25))
        }
    }

    func model(_ dir: URL) -> AppModel {
        return AppModel(files: Files(dir: dir), session: makeQuarkSession(protocolClasses: [Stub.self]))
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
        do { try await signIn(model); XCTFail("expected no organization") }
        catch let error as CloudError {
            XCTAssertEqual(error, .status(404, "you are not in any organization yet. Open Quark Cloud in a browser first"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
        // Another person without an organization: as a failed sign-in.
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.phase, .signedOut)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
        try assertWaitingUnfailed(dir, home)
        try await waitForLogout()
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
        do { try await signIn(model); XCTFail("expected failure") }
        catch let error as CloudError {
            XCTAssertEqual(error, .status(500, "no reason given"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.phase, .signedOut)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
        try assertWaitingUnfailed(dir, home)
        try await waitForLogout()
    }

    func testOpeningAnotherOrganizationWhileHeldSendsAndReadsNothing() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        Stub.recorded = []
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seedTwoOrgs(dir)
        let model = model(dir)
        model.heldAddresses.insert("https://cloud.example")
        model.open(model.homes[1])
        XCTAssertTrue(model.live?.isHeld ?? false)
        XCTAssertEqual(model.live?.home.id, "https://cloud.example|o2")
        XCTAssertNotEqual(model.live?.phase, .empty)
        XCTAssertEqual(model.live?.outbox.items.map(\.out.text), ["waiting"])
        // Taken into the outbox, but held: it waits and is not sent.
        XCTAssertNotNil(model.live?.send(.coordinator(project: "prj_1"), "hello"))
        XCTAssertEqual(model.live?.outbox.items.map(\.out.text), ["waiting", "hello"])
        model.live?.start()
        try await Task.sleep(for: .milliseconds(400))
        // Started, with a runtime address: still no request while held.
        XCTAssertTrue(Stub.recorded.isEmpty, "recorded: \(Stub.recorded.map(\.path))")
        // A real sign-in during the foreign hold is refused and settles
        // nothing: the phase and the hold are as they were.
        var called = false
        do {
            try await model.signIn(address: "cloud.example") { _ in called = true; return URL(string: "quark://signed-in?state=x&code=one-time")! }
            XCTFail("expected refusal")
        } catch let error as AppModel.AlreadySigningIn {
            _ = error
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertFalse(called)
        XCTAssertNotEqual(model.live?.phase, .empty)
        XCTAssertTrue(model.heldAddresses.contains("https://cloud.example"))
        XCTAssertTrue(model.live?.isHeld ?? false)
        model.live?.stop()
        model.heldAddresses.remove("https://cloud.example")
    }

    func testOpeningAnotherOrganizationDuringASignIn() async throws {
        Stub.me = ("{}", 401); Stub.dataPlanesStatus = 200
        Stub.recorded = []
        defer { Stub.beforeMe = nil }
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seedTwoOrgs(dir)
        let model = model(dir)
        var opened = false
        Stub.beforeMe = { [weak model] in
            // `/v1/me` is asked twice (the session is renewed once); act
            // only on the first call.
            guard !opened, let model, model.homes.count > 1 else { return }
            opened = true
            model.open(model.homes[1])
            model.live?.start()
            XCTAssertTrue(model.live?.isHeld ?? false)
        }
        do { try await signIn(model); XCTFail("expected failure") } catch let error as CloudError {
            XCTAssertEqual(error, .status(401, "no reason given"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertTrue(opened)
        XCTAssertEqual(Stub.recorded.filter { $0.path == "/v1/me" }.count, 2)
        XCTAssertEqual(model.live?.home.id, "https://cloud.example|o2")
        XCTAssertEqual(model.live?.phase, .signedOut)
        XCTAssertTrue(model.heldAddresses.isEmpty)
        // Nothing was asked for the connection opened during the hold.
        XCTAssertFalse(Stub.recorded.contains { $0.path.hasSuffix("/data-planes") || $0.path.hasSuffix("/projects") || $0.path == "/v1/tokens" })
        try await waitForLogout()
        model.live?.stop()
    }

    func testFailureIsShownWhileTheLogoutStillHangs() async throws {
        Stub.me = ("{}", 401); Stub.dataPlanesStatus = 200; Stub.logoutHangs = true
        defer { Stub.logoutHangs = false }
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        do { try await signIn(model); XCTFail("expected failure") }
        catch let error as CloudError {
            XCTAssertEqual(error, .status(401, "no reason given"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertEqual(model.live?.phase, .signedOut)
        XCTAssertTrue(model.heldAddresses.isEmpty)
        let signedIn = await model.cloud.isSignedIn("https://cloud.example")
        XCTAssertFalse(signedIn)
        try assertWaitingUnfailed(dir, Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana")))
        try await waitForLogout()
    }

    func testRegistrationWhileHeldDeletesNoKeyAndRegistersNothing() async throws {
        Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        Stub.recorded = []
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        try await signIn(model)
        model.notifications.pretend()
        _ = try PushKey.own(for: .cloud(control: "https://cloud.example"))
        XCTAssertNotNil(PushKey.saved(for: .cloud(control: "https://cloud.example")))
        Stub.recorded = []
        model.heldAddresses.insert("https://cloud.example")
        await model.notifications.register()
        XCTAssertNotNil(PushKey.saved(for: .cloud(control: "https://cloud.example")))
        XCTAssertFalse(Stub.recorded.contains { $0.path == "/v1/me/devices" })
        model.heldAddresses.remove("https://cloud.example")
        await model.notifications.register()
        XCTAssertTrue(Stub.recorded.contains { $0.path == "/v1/me/devices" })
    }

    func testSamePersonWithNoOrganizationAndNoOtherConnectionSwitchesOff() async throws {
        var asks = 0, switchesOff = 0
        Notifications.askOverride = { asks += 1 }
        Notifications.switchOffOverride = { switchesOff += 1 }
        defer { Notifications.askOverride = nil; Notifications.switchOffOverride = nil }
        Stub.me = (#"{"user":{"id":"u1","name":"Dana"},"orgs":[]}"#, 200); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        model.notifications.start()
        XCTAssertEqual(asks, 1)
        XCTAssertEqual(switchesOff, 0)
        do { try await signIn(model); XCTFail("expected no organization") }
        catch let error as CloudError {
            XCTAssertEqual(error, .status(404, "you are not in any organization yet. Open Quark Cloud in a browser first"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertTrue(model.homes.isEmpty)
        XCTAssertTrue(model.heldAddresses.isEmpty)
        XCTAssertEqual(switchesOff, 1)
        // Not asked for again: no homes are left to register.
        XCTAssertEqual(asks, 1)
    }

    func testASignInWhileTheAddressIsHeldIsRefusedBeforeTheBrowser() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        model.heldAddresses.insert("https://cloud.example")
        if let live = model.live { await live.hold() }
        var called = false
        do {
            try await model.signIn(address: "cloud.example") { _ in called = true; return URL(string: "quark://signed-in?state=x&code=one-time")! }
            XCTFail("expected refusal")
        } catch let error as AppModel.AlreadySigningIn {
            _ = error
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertFalse(called)
        XCTAssertTrue(model.heldAddresses.contains("https://cloud.example"))
        XCTAssertTrue(model.live?.isHeld ?? false)
    }

    func testASignInWhoseHoldLandsWhileTheSheetRunsIsRefused() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        do {
            try await model.signIn(address: "cloud.example") { _ in
                model.heldAddresses.insert("https://cloud.example")
                if let live = model.live { await live.hold() }
                return URL(string: "quark://signed-in?state=x&code=one-time")!
            }
            XCTFail("expected refusal")
        } catch let error as AppModel.AlreadySigningIn {
            _ = error
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertTrue(model.heldAddresses.contains("https://cloud.example"))
        XCTAssertTrue(model.live?.isHeld ?? false)
    }

    func testASheetLeftOpenWhileAnotherSignInFinishes() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try seed(dir)
        let model = model(dir)
        // The inner sign-in finishes as u2 while the outer sheet is open;
        // the outer one then ends as u1, and nothing of u2 may be left.
        Stub.me = (#"{"user":{"id":"u1","name":"Dana"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200); Stub.dataPlanesStatus = 200
        try await model.signIn(address: "cloud.example") { start in
            Stub.me = (#"{"user":{"id":"u2","name":"Bo"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200)
            try await model.signIn(address: "cloud.example") { inner in
                let state = URLComponents(url: inner, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "state" }?.value ?? ""
                return URL(string: "quark://signed-in?state=\(state)&code=one-time")!
            }
            // u2 leaves something behind: a cache with a Project, and a
            // message waiting in the outbox.
            let u2Home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u2", name: "Bo"))
            try Data(#"{"projects":[{"id":"prj_u2","name":"U2's project","status":"ready"}],"states":[],"decisions":[],"activity":[]}"#.utf8)
                .write(to: dir.appending(path: Files.name("cache", u2Home)))
            XCTAssertNotNil(model.live?.send(.coordinator(project: "prj_u2"), "from u2"))
            XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", u2Home)).path))
            XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", u2Home)).path))
            Stub.me = (#"{"user":{"id":"u1","name":"Dana"},"orgs":[{"id":"o1","name":"Acme","role":"admin"}]}"#, 200)
            let state = URLComponents(url: start, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "state" }?.value ?? ""
            return URL(string: "quark://signed-in?state=\(state)&code=one-time")!
        }
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.home.user?.id, "u1")
        // u2's cache and outbox are gone, and nothing of u2 is shown.
        let u2Home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u2", name: "Bo"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", u2Home)).path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", u2Home)).path))
        XCTAssertEqual(model.live?.projects, [])
        XCTAssertTrue(model.live?.outbox.items.isEmpty ?? false)
        XCTAssertTrue(model.heldAddresses.isEmpty)
    }

    func testAFailedCloudSignInLeavesADirectConnectionAlone() async throws {
        Stub.me = ("{}", 401); Stub.dataPlanesStatus = 200
        let dir = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(#"{"homes":[{"control":"https://direct.example"}],"current":"daemon:https://direct.example"}"#.utf8)
            .write(to: dir.appending(path: "homes.json"))
        let model = model(dir)
        do { try await signIn(model); XCTFail("expected failure") }
        catch let error as CloudError {
            XCTAssertEqual(error, .status(401, "no reason given"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertEqual(model.homes.map(\.host), ["direct.example"])
        XCTAssertEqual(model.live?.home.id, "daemon:https://direct.example")
        XCTAssertNotEqual(model.live?.phase, .signedOut)
        try await waitForLogout()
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
        } catch let error as CloudError {
            XCTAssertEqual(error, .refused("cancelled"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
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
        do { try await signIn(model); XCTFail("expected failure") }
        catch let error as CloudError {
            XCTAssertEqual(error, .status(401, "no reason given"))
        } catch {
            XCTFail("wrong error: \(error)")
        }
        XCTAssertEqual(model.homes.map(\.user?.id), ["u1"])
        XCTAssertEqual(model.live?.phase, .signedOut)
        let home = Home(control: "https://cloud.example", org: CloudOrg(id: "o1", name: "Acme"), user: CloudUser(id: "u1", name: "Dana"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("cache", home)).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appending(path: Files.name("outbox", home)).path))
        try assertWaitingUnfailed(dir, home)
        let signedIn = await model.cloud.isSignedIn("https://cloud.example")
        XCTAssertFalse(signedIn)
        try await waitForLogout()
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

final class ClientNilPhaseTests: XCTestCase {
    func testUnusableAddressThenNone() {
        let unusable = LiveQuark.clientNilPhase(held: false, addressProblem: "can't be used",
                                                current: .connecting, shown: nil)
        XCTAssertEqual(unusable.phase, .offline("can't be used"))
        XCTAssertEqual(unusable.shown, "can't be used")
        // A later answer with no address drops the sentence.
        let next = LiveQuark.clientNilPhase(held: false, addressProblem: nil,
                                            current: unusable.phase, shown: unusable.shown)
        XCTAssertEqual(next.phase, .empty)
        XCTAssertNil(next.shown)
    }

    func testOtherOfflineTextStays() {
        let next = LiveQuark.clientNilPhase(held: false, addressProblem: nil,
                                            current: .offline("Quark did not answer"), shown: nil)
        XCTAssertEqual(next.phase, .offline("Quark did not answer"))
        XCTAssertTrue(LiveQuark.clientNilPhase(held: true, addressProblem: "can't be used",
                                            current: .offline("can't be used"), shown: "can't be used").phase == .connecting)
    }
}
