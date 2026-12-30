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
