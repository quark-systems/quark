import XCTest
@testable import QuarkKit

final class GlanceTests: XCTestCase {
    private let day = Date(timeIntervalSince1970: 1_798_000_000)

    private func item(_ i: Int) -> AttentionItem {
        AttentionItem(key: "decision:dec_\(i)", kind: .decision, targetId: "dec_\(i)", title: "Ship it?", projectId: "prj_1", projectName: "Orchard", since: "")
    }

    func testANotificationAddsWhatNeedsYouOnce() {
        var g = Glance(readAt: day, items: [], projects: [.init(id: "prj_1", name: "Orchard", tone: .busy, line: "1 busy", lastActive: nil, attention: 0)])
        let note = PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "Ship it today?")
        g.add(note, at: day)
        g.add(note, at: day)
        g.add(PushNote(about: .worker, id: "t_1", project: "prj_1", title: "Orchard", body: "Finished"), at: day)
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.items.first?.title, "Ship it today?")
        XCTAssertEqual(g.items.first?.sinceDate, day)
        XCTAssertEqual(g.projects.first?.tone, .needsYou)
        g.settle("dec_1")
        g.settle("dec_1")
        XCTAssertEqual(g.waiting, 0)
        XCTAssertEqual(g.items, [])
    }

    func testCountsWhatItLeavesOut() {
        let g = Glance(readAt: day, items: (0..<20).map(item), projects: [])
        XCTAssertEqual(g.waiting, 20)
        XCTAssertEqual(g.items.count, Glance.most)
    }

    func testALinkSaysWhereItLeads() {
        XCTAssertEqual(Glance.link(item(1)).absoluteString, "quark://open/inbox/dec_1?project=prj_1&title=Ship%20it?")
    }
}
