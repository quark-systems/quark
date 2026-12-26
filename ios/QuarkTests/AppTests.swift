import QuarkKit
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
