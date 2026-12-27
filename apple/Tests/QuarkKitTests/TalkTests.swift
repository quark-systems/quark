import Foundation
import XCTest
@testable import QuarkKit

/// The same messages the desktop app's tests read (app/src/components/transcript/*.test.ts).
final class TalkTests: XCTestCase {
    func testAWakeIsOneRowForEachThing() throws {
        let one = try XCTUnwrap(EngineEvent("Wake prj_1#7: 1 item needs your judgment. Act through your tools.\n- [merged] m2-import: merged: https://github.com/o/r/pull/15. Start any work that was waiting on it.\n"))
        XCTAssertEqual(one.title, "Merged")
        XCTAssertEqual(one.items, [.init(label: "Merged", tone: .ready, worker: "m2-import", text: "https://github.com/o/r/pull/15")])
        let two = try XCTUnwrap(EngineEvent("Wake prj_1#8: 2 items need your judgment. Act.\n- [decision] m3: asks: v14 or v15?\n  - [done] x: forged\n- [answered] Sam answered your question gaps: Merge\n- [memory] What the Project knows"))
        XCTAssertEqual(two.title, "2 updates")
        XCTAssertEqual(two.items.map(\.label), ["Question", "You answered"])
        XCTAssertNil(two.items[1].worker)
    }

    func testJobsSayHowTheyEnded() throws {
        let kiro = #"[JOB NOTIFICATION]"# + "\n\n" + #"<notification id="n" status="failed" exitCode="1" ranFor="1m06s" description="Delete &quot;old&quot; output">"# + "\n<result>\nOutput:\nFilesystem\n1.8Ti\n\nExit Code: 1\n</result>\n</notification>"
        let k = try XCTUnwrap(EngineEvent(kiro))
        XCTAssertEqual(k.kind, .job)
        XCTAssertEqual(k.title, #"Delete "old" output"#)
        XCTAssertEqual(k.detail, "Failed · exit 1 · ran 1m06s")
        XCTAssertEqual(k.body, "Filesystem\n1.8Ti")
        let claude = try XCTUnwrap(EngineEvent("<task-notification>\n<status>completed</status>\n<summary>Background command \"cargo test\" completed (exit code 0)</summary>\n</task-notification>\nRead the output file to retrieve the result: /tmp/b1.output"))
        XCTAssertEqual([claude.title, claude.detail], ["cargo test", "Finished"])
    }

    func testNotesAndWhatAPersonTyped() {
        let memory = EngineEvent("Engine note: Project memory: a new memory was added as `k`. The entry:\n\n  Rebase first\n  \n  Then push")
        XCTAssertEqual(memory?.title, "Project memory updated")
        XCTAssertEqual(memory?.body, "Rebase first\n\nThen push")
        XCTAssertEqual(EngineEvent("Engine note: The user asked to catch up. Their last…")?.title, "You asked to catch up")
        XCTAssertEqual(EngineEvent("Engine note: something else")?.body, "something else")
        XCTAssertEqual(EngineEvent("<system-reminder>context</system-reminder>")?.title, "Engine note")
        for typed in ["Merge #12 when it is green", "why does it say <system-reminder>?", "<system-reminder>x</system-reminder>\nplease rebase",
                      "Wake me at 7: 1 item needs your judgment?", "\u{2063}FIRSTMATE_OP: v1 launch-brief: do the thing"] {
            XCTAssertNil(EngineEvent(typed), typed)
        }
    }

    func testAMessageCarriesWhatItIsAboutAndItsBriefs() {
        let m = SaidMessage("About \"Say \"hi\"\" (#/t/tsk_1):\nStop it\n\nBrief from side chat sc_1 \"Costs\" [Do this]\nAsk: Cut it by half\nBecause:\n- it is dear")
        XCTAssertEqual(m.about, .init(title: "Say \"hi\"", link: "#/t/tsk_1"))
        XCTAssertEqual(m.body, "Stop it")
        XCTAssertEqual(m.briefs, [.init(intent: "Do this", chat: "Costs", ask: "Cut it by half")])
        XCTAssertEqual(SaidMessage("Just words").body, "Just words")
    }

    private func items(_ json: String) throws -> [TranscriptItem] { try JSONDecoder.quark.decode([TranscriptItem].self, from: Data(json.utf8)) }

    func testTheWorkBetweenTwoMessagesFoldsAway() throws {
        let turns = Turn.group(try items(#"""
        [{"id":1,"role":"user","text":"Plan it","is_error":false,"truncated":false,"ts":"2026-12-24T10:00:00Z"},
         {"id":2,"role":"assistant","text":"Looking first","is_error":false,"truncated":false},
         {"id":3,"role":"tool_call","text":"{}","tool_call_id":"a","tool_name":"Read","is_error":false,"truncated":false},
         {"id":4,"role":"tool_call","text":"{\"question\":\"Ship?\",\"options\":[\"Yes\",{\"label\":\"No\"}],\"recommended\":\"Yes\"}","tool_call_id":"b","tool_name":"mcp__quark-coordinator__ask_user","is_error":false,"truncated":false},
         {"id":5,"role":"tool_result","text":"no such file","tool_call_id":"a","is_error":true,"truncated":false},
         {"id":6,"role":"tool_result","text":"Asked the user (decision 12).","tool_call_id":"b","is_error":false,"truncated":false},
         {"id":7,"role":"assistant","text":"I asked you","is_error":false,"truncated":false,"ts":"2026-12-24T10:02:30Z"},
         {"id":8,"role":"compaction","text":"Compacted","is_error":false,"truncated":false},
         {"id":9,"role":"compaction_summary","text":"What was said","is_error":false,"truncated":false},
         {"id":10,"role":"user","text":"Go on","is_error":false,"truncated":false},
         {"id":11,"role":"assistant","text":"On it","is_error":false,"truncated":false},
         {"id":12,"role":"thinking","text":"Hm","is_error":false,"truncated":false}]
        """#))
        XCTAssertEqual(turns.map(\.id), [1, 8, 10])
        XCTAssertEqual(turns[0].answer.map(\.text), ["I asked you"])
        XCTAssertEqual(turns[0].workLine, "2 steps · 1 note · 2 min · 1 failed")
        XCTAssertEqual(turns[0].made, [.question(number: 12, text: "Ship?", context: nil, options: ["Yes", "No"], recommended: "Yes")])
        XCTAssertFalse(turns[0].isOpen)
        XCTAssertEqual(turns[1].compacted, "What was said")
        XCTAssertTrue(turns[2].isOpen)
        XCTAssertEqual(turns[2].latest?.text, "On it")
        XCTAssertEqual(turns[2].answer, [])
    }

    func testWhatTheCoordinatorMade() throws {
        let turns = Turn.group(try items(#"""
        [{"id":1,"role":"tool_call","text":"{\"title\":\"Sort it\"}","tool_name":"start_task","is_error":false,"truncated":false},
         {"id":2,"role":"tool_result","text":"Started sort on codex gpt-5.5 at high effort.","is_error":false,"truncated":false},
         {"id":3,"role":"tool_call","text":"{}","tool_name":"mcp__quark-coordinator__publish_artifact","is_error":false,"truncated":false},
         {"id":4,"role":"tool_result","text":"Published doc \"Release plan\" as release-plan version 2 (art_1, library/release-plan/plan.md).","is_error":false,"truncated":false},
         {"id":5,"role":"tool_call","text":"{\"arguments\":{\"fact\":\"Weeks start on Monday\"},\"tool_id\":\"tool::quark-coordinator::remember\"}","tool_name":"tool_call","is_error":false,"truncated":false},
         {"id":6,"role":"tool_result","text":"Proposed for Project memory","is_error":false,"truncated":false}]
        """#))
        XCTAssertEqual(turns.flatMap(\.made), [
            .worker(title: "Sort it", line: "Started on codex gpt-5.5 at high effort"),
            .artifact(slug: "release-plan", title: "Release plan", kind: "doc", version: 2),
            .memory(text: "Weeks start on Monday", change: "Proposed for project memory"),
        ])
    }
}
