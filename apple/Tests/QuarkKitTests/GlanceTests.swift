import XCTest
@testable import QuarkKit

final class GlanceTests: XCTestCase {
    private let day = Date(timeIntervalSince1970: 1_798_000_000)
    private let one = PushSignIn.direct(control: "https://one.example")
    private let two = PushSignIn.direct(control: "https://two.example")

    private func item(_ i: Int) -> AttentionItem {
        AttentionItem(key: "decision:dec_\(i)", kind: .decision, targetId: "dec_\(i)", title: "Ship it?", projectId: "prj_1", projectName: "Orchard", since: "")
    }

    private func row() -> Glance.Row {
        .init(id: "prj_1", name: "Orchard", tone: .busy, line: "1 busy", lastActive: nil, attention: 0)
    }

    private func note(_ id: String = "dec_1", project: String = "prj_1") -> PushNote {
        PushNote(about: .decision, id: id, project: project, title: "Orchard", body: "Ship it today?")
    }

    func testANotificationAddsWhatNeedsYouOnce() {
        var g = Glance(readAt: day, items: [], projects: [row()])
        g.add(note(), at: day, signIn: nil)
        g.add(note(), at: day, signIn: nil)
        g.add(PushNote(about: .worker, id: "t_1", project: "prj_1", title: "Orchard", body: "Finished"), at: day, signIn: nil)
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.items.first?.title, "Ship it today?")
        XCTAssertEqual(g.items.first?.sinceDate, day)
        XCTAssertEqual(g.projects.first?.tone, .needsYou)
        g.settle("dec_1")
        g.settle("dec_1")
        XCTAssertEqual(g.waiting, 0)
        XCTAssertEqual(g.items, [])
        XCTAssertEqual(g.projects, [row()])
    }

    func testCountsWhatItLeavesOut() {
        var g = Glance(readAt: day, items: (0..<20).map(item), projects: [])
        XCTAssertEqual(g.waiting, 20)
        XCTAssertEqual(g.items.count, Glance.most)
        g.add(note("dec_19"), at: day, signIn: nil)
        XCTAssertEqual(g.waiting, 20)
        g.settle("dec_19")
        XCTAssertEqual(g.waiting, 19)
    }

    func testALinkSaysWhereItLeads() {
        XCTAssertEqual(Glance.link(item(1)).absoluteString, "quark://open/inbox/dec_1?project=prj_1&title=Ship%20it?")
    }

    func testTwoSignInsWithTheSameIdDoNotMergeOrSettleEachOther() {
        var g = Glance(readAt: day, items: [], projects: [row()], signIn: one)
        g.add(note(), at: day, signIn: one)
        g.add(note(), at: day, signIn: two)
        XCTAssertEqual(g.waiting, 2)
        // Only the first sign-in read the rows.
        XCTAssertEqual(g.projects.first?.attention, 1)
        g.settle("dec_1", signIn: two)
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.projects.first?.attention, 1)
        XCTAssertEqual(g.items.count, 1)
        g.settle("dec_1", signIn: one)
        XCTAssertEqual(g.waiting, 0)
        XCTAssertEqual(g.items, [])
        XCTAssertEqual(g.projects, [row()])
        // Settling with no sign-in takes neither signed entry.
        g.add(note(), at: day, signIn: two)
        g.settle("dec_1")
        XCTAssertEqual(g.waiting, 1)
    }

    func testAnEntryWithoutASignInSettlesById() {
        var g = Glance(readAt: day, items: [], projects: [row()])
        g.add(note(), at: day, signIn: nil)
        g.settle("dec_1", signIn: one)
        XCTAssertEqual(g.waiting, 0)
        XCTAssertEqual(g.projects, [row()])
    }

    func testAnOlderSavedGlanceDecodesWithNoSignIn() throws {
        // As the present version writes it: a bare string for the waiting
        // thing's Project, and no sign-in anywhere. `readAt` is the plain
        // JSONEncoder's seconds since the reference date.
        let json = #"{"readAt":819692800,"items":[{"key":"decision:dec_1","kind":"decision","targetId":"dec_1","title":"Ship it?","projectId":"prj_1","projectName":"Orchard","since":""}],"projectOf":{"dec_1":"prj_1"},"projects":[{"id":"prj_1","name":"Orchard","tone":"busy","line":"1 busy","lastActive":null,"attention":1}]}"#
        var g = try JSONDecoder().decode(Glance.self, from: Data(json.utf8))
        XCTAssertNil(g.signIn)
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.items.first?.targetId, "dec_1")
        g.settle("dec_1")
        XCTAssertEqual(g.waiting, 0)
    }

    func testRemovingASignInTakesItsItemsAndLeavesTheOthers() {
        var g = Glance(readAt: day, items: [], projects: [row()], signIn: one)
        g.add(note("dec_1"), at: day, signIn: one)
        g.add(note("dec_2"), at: day, signIn: two)
        XCTAssertTrue(g.remove(signIns: [two], knownProjects: []))
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.items.map(\.targetId), ["dec_1"])
        XCTAssertEqual(g.projects.first?.tone, .needsYou)
        XCTAssertEqual(g.projects.first?.line, "Needs you")
        XCTAssertEqual(g.projects.first?.attention, 1)
    }

    func testRemovingTheSignInThatReadTheRowsTakesTheRows() {
        var g = Glance(readAt: day, items: [], projects: [row()], signIn: one)
        g.add(note("dec_2"), at: day, signIn: two)
        XCTAssertTrue(g.remove(signIns: [one], knownProjects: []))
        XCTAssertEqual(g.projects, [])
        XCTAssertNil(g.signIn)
        XCTAssertEqual(g.items.map(\.targetId), ["dec_2"])
    }

    func testRemovingTakesSignInLessEntriesForKnownProjects() {
        var g = Glance(readAt: day, items: [], projects: [row()])
        g.add(note("dec_1"), at: day, signIn: nil)
        g.add(note("dec_2", project: "prj_2"), at: day, signIn: nil)
        XCTAssertTrue(g.remove(signIns: [], knownProjects: ["prj_1"]))
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.items.map(\.targetId), ["dec_2"])
    }

    func testAddingWithASignInReplacesASignInLessEntry() throws {
        // As the present version writes it: no sign-in anywhere, one waiting
        // thing for dec_1 in prj_1, attention already counted.
        let json = #"{"readAt":819692800,"items":[{"key":"decision:dec_1","kind":"decision","targetId":"dec_1","title":"Ship it?","projectId":"prj_1","projectName":"Orchard","since":""}],"projectOf":{"dec_1":"prj_1"},"projects":[{"id":"prj_1","name":"Orchard","tone":"busy","line":"1 busy","lastActive":null,"attention":1}]}"#
        var g = try JSONDecoder().decode(Glance.self, from: Data(json.utf8))
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "Ship it today?"), at: day, signIn: one)
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.items.count, 1)
        XCTAssertTrue(g.items.first?.key.contains("daemon:https://one.example") ?? false)
        XCTAssertEqual(g.projects.first?.attention, 1)
        XCTAssertTrue(g.link(g.items[0]).absoluteString.contains("signIn=daemon:https://one.example"))
    }

    private func olderNeedsYou() throws -> Glance {
        // As the present version writes it, with the row already counting
        // the sign-in-less waiting thing.
        let json = #"{"readAt":819692800,"items":[{"key":"decision:dec_1","kind":"decision","targetId":"dec_1","title":"Ship it?","projectId":"prj_1","projectName":"Orchard","since":""}],"projectOf":{"dec_1":"prj_1"},"projects":[{"id":"prj_1","name":"Orchard","tone":"needs_you","line":"Needs you","lastActive":null,"attention":1}]}"#
        return try JSONDecoder().decode(Glance.self, from: Data(json.utf8))
    }

    func testAReplacedEntryStillLowersTheRowOnSettle() throws {
        var g = try olderNeedsYou()
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "Ship it today?"), at: day, signIn: one)
        XCTAssertEqual(g.waiting, 1)
        g.settle("dec_1", signIn: one)
        XCTAssertEqual(g.waiting, 0)
        XCTAssertEqual(g.items, [])
        XCTAssertEqual(g.projects.first?.attention, 0)
        XCTAssertNotEqual(g.projects.first?.tone, .needsYou)
    }

    func testAReplacedEntryStillLowersTheRowOnRemove() throws {
        var g = try olderNeedsYou()
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "Ship it today?"), at: day, signIn: one)
        XCTAssertTrue(g.remove(signIns: [one], knownProjects: []))
        XCTAssertEqual(g.waiting, 0)
        XCTAssertEqual(g.items, [])
        XCTAssertEqual(g.projects.first?.attention, 0)
        XCTAssertNotEqual(g.projects.first?.tone, .needsYou)
    }

    func testTheMarkSurvivesEncodingAndDecoding() throws {
        var g = try olderNeedsYou()
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "Ship it today?"), at: day, signIn: one)
        var roundTripped = try JSONDecoder().decode(Glance.self, from: JSONEncoder().encode(g))
        roundTripped.settle("dec_1", signIn: one)
        XCTAssertEqual(roundTripped.waiting, 0)
        XCTAssertEqual(roundTripped.projects.first?.attention, 0)
        XCTAssertNotEqual(roundTripped.projects.first?.tone, .needsYou)
    }

    func testAnEntryOfAnotherSignInThatNeverCountedLeavesTheRowAlone() {
        var g = Glance(readAt: day, items: [], projects: [.init(id: "prj_1", name: "Orchard", tone: .needsYou, line: "Needs you", lastActive: nil, attention: 1)], signIn: one)
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "from two"), at: day, signIn: two)
        XCTAssertEqual(g.projects.first?.attention, 1)
        g.settle("dec_1", signIn: two)
        XCTAssertEqual(g.waiting, 0)
        XCTAssertEqual(g.items, [])
        XCTAssertEqual(g.projects.first?.attention, 1)
        XCTAssertEqual(g.projects.first?.tone, .needsYou)
    }

    func testOneEntryOwnsItemsOfDifferentKindsWithTheSameId() {
        let items = [
            AttentionItem(key: "worker:t_1", kind: .worker, targetId: "t_1", title: "Worker", projectId: "prj_1", projectName: "Orchard", since: ""),
            AttentionItem(key: "pull_request:t_1", kind: .pullRequest, targetId: "t_1", title: "Pull request", projectId: "prj_1", projectName: "Orchard", since: ""),
        ]
        var g = Glance(readAt: day, items: items, projects: [row()], signIn: one)
        XCTAssertEqual(g.waiting, 1)
        XCTAssertEqual(g.items.count, 2)
        for item in g.items {
            XCTAssertTrue(g.link(item).absoluteString.contains("signIn=daemon:https://one.example"), item.key)
        }
        g.settle("t_1", signIn: one)
        XCTAssertEqual(g.items, [])
        XCTAssertEqual(g.waiting, 0)

        var removed = Glance(readAt: day, items: items, projects: [row()], signIn: one)
        XCTAssertTrue(removed.remove(signIns: [one], knownProjects: []))
        XCTAssertEqual(removed.items, [])
    }

    func testTwoSignInsKeepSeparateItemsForTheSameId() {
        var g = Glance(readAt: day, items: [], projects: [row()])
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "from two"), at: day, signIn: two)
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "from one"), at: day, signIn: one)
        XCTAssertEqual(g.waiting, 2)
        XCTAssertEqual(g.items.map(\.title), ["from two", "from one"])
        XCTAssertNotEqual(g.items[0].key, g.items[1].key)
        XCTAssertTrue(g.link(g.items[0]).absoluteString.contains("signIn=daemon:https://two.example"))
        XCTAssertTrue(g.link(g.items[1]).absoluteString.contains("signIn=daemon:https://one.example"))
        // Removing one sign-in leaves only the other's item.
        XCTAssertTrue(g.remove(signIns: [two], knownProjects: []))
        XCTAssertEqual(g.items.map(\.title), ["from one"])
        XCTAssertEqual(g.waiting, 1)
    }

    func testSettlingOneSignInLeavesTheOthersItem() {
        var g = Glance(readAt: day, items: [], projects: [row()])
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "from two"), at: day, signIn: two)
        g.add(PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "from one"), at: day, signIn: one)
        g.settle("dec_1", signIn: two)
        XCTAssertEqual(g.items.map(\.title), ["from one"])
        XCTAssertEqual(g.waiting, 1)
    }

    func testRemovingTakesRowsKnownToTheConnectionWhenNoSignInReadThem() {
        var g = Glance(readAt: day, items: [], projects: [row(), .init(id: "prj_2", name: "Other", tone: .idle, line: nil, lastActive: nil, attention: 0)])
        XCTAssertTrue(g.remove(signIns: [], knownProjects: ["prj_1"]))
        XCTAssertEqual(g.projects.map(\.id), ["prj_2"])
    }

    func testALinkCarriesTheSignInWhenItKnowsOne() {
        var g = Glance(readAt: day, items: [], projects: [row()], signIn: one)
        g.add(note(), at: day, signIn: one)
        XCTAssertEqual(g.link(g.items[0]).absoluteString,
                       "quark://open/inbox/dec_1?project=prj_1&title=Ship%20it%20today?&signIn=daemon:https://one.example")
        XCTAssertEqual(g.link(row()).absoluteString,
                       "quark://open/p/prj_1?project=prj_1&title=Orchard&signIn=daemon:https://one.example")
    }
}
