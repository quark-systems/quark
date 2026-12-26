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

final class TurnTests: XCTestCase {
    func testAnAgentsStepsFoldIntoOne() throws {
        let items = try JSONDecoder.quark.decode([TranscriptItem].self, from: Data(#"""
        [{"id":1,"role":"user","text":"Hi","is_error":false,"truncated":false},
         {"id":2,"role":"thinking","text":"Hm","is_error":false,"truncated":false},
         {"id":3,"role":"tool_call","text":"{}","tool":{"kind":"shell","title":"Run"},"is_error":false,"truncated":false},
         {"id":4,"role":"tool_result","text":"out","is_error":false,"truncated":false},
         {"id":5,"role":"tool_call","text":"{}","tool_name":"Read","is_error":false,"truncated":false},
         {"id":6,"role":"assistant","text":"Done","is_error":false,"truncated":false},
         {"id":7,"role":"assistant","text":"","is_error":false,"truncated":false}]
        """#.utf8))
        let turns = Turn.group(items)
        XCTAssertEqual(turns.map(\.id), [1, 2, 6])
        guard case let .steps(steps) = turns[1].kind else { return XCTFail() }
        XCTAssertEqual(steps.map(\.step), ["Hm", "Run", "Read"])
    }
}
