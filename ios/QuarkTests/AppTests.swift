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
        let c = try XCTUnwrap(n.category)
        XCTAssertEqual(c.actions.map(\.title), ["Ship", "Wait", "Discuss"])
        // A locked phone answers nothing.
        XCTAssertTrue(c.actions.dropLast().allSatisfy { $0.options.contains(.authenticationRequired) })
        XCTAssertEqual(PushAction(c.actions[1].identifier, written: nil, note: n), .answer("Wait"))
        XCTAssertEqual(PushAction(c.actions[2].identifier, written: nil, note: n), .open)
        XCTAssertEqual(PushAction(UNNotificationDefaultActionIdentifier, written: nil, note: n), .open)
        XCTAssertNil(PushAction("option-7", written: nil, note: n))
        XCTAssertEqual(Place(n), .decision("dec_1"))
        XCTAssertNotEqual(c.identifier, try note(#"{"about":"decision","id":"dec_1","project":"p","options":["Ship"]}"#).category?.identifier)

        let content = UNMutableNotificationContent()
        n.fill(content)
        XCTAssertEqual([content.title, content.body, content.categoryIdentifier], ["Orchard", "Ship it?", c.identifier])
        XCTAssertEqual(PushNote(userInfo: content.userInfo), n)
    }

    func testAnOpenQuestionTakesTheirOwnWords() throws {
        let n = try note(#"{"about":"decision","id":"dec_1","project":"prj_1","body":"Which name?"}"#)
        let write = try XCTUnwrap(n.category?.actions.first as? UNTextInputNotificationAction)
        XCTAssertEqual(PushAction(write.identifier, written: " Fern ", note: n), .answer("Fern"))
        XCTAssertNil(PushAction(write.identifier, written: "  ", note: n))
    }

    func testOnlyAFailedWorkerCanBeRelaunched() throws {
        let failed = try note(#"{"about":"worker","id":"tsk_1","project":"prj_1","failed":true}"#)
        XCTAssertEqual(try PushAction(XCTUnwrap(failed.category?.actions.first?.identifier), written: nil, note: failed), .relaunch)
        XCTAssertNil(try note(#"{"about":"worker","id":"tsk_1","project":"prj_1"}"#).category)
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
