import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import XCTest
@testable import QuarkKit

final class QuarkKitTests: XCTestCase {
    func fixture(_ name: String) throws -> Data {
        let url = try XCTUnwrap(Bundle.module.url(forResource: name, withExtension: "json", subdirectory: "Fixtures"))
        return try Data(contentsOf: url)
    }

    func testDecodesAccounts() throws {
        let accounts = try JSONDecoder.quark.decode([Account].self, from: fixture("accounts"))
        XCTAssertEqual(accounts.count, 3)
        let claude = accounts[0]
        XCTAssertTrue(claude.default)
        XCTAssertEqual(claude.activeTasks, 2)
        XCTAssertEqual(claude.quota.state, .known)
        XCTAssertEqual(claude.shownRemaining, 38)
        XCTAssertEqual(claude.quota.windows.map(\.label), ["session", "week"])
        XCTAssertNotNil(claude.quota.windows[1].resetsAt, "fractional seconds parse")
        XCTAssertEqual(accounts[1].health.state, .notConfigured)
        XCTAssertNil(accounts[1].shownRemaining)
        XCTAssertEqual(accounts[1].quotaNote, "bob quota reader failed")
        // Values a newer quarkd might send decode as unknown.
        XCTAssertEqual(accounts[2].health.state, .unknown)
        XCTAssertEqual(accounts[2].quota.state, .unknown)
        XCTAssertEqual(lowestRemaining(accounts), 38)
        // Disabled accounts are left out; a quarkd without the field means enabled.
        XCTAssertEqual(accounts.map(\.isEnabled), [true, false, true])
    }

    func testDecodesActivity() throws {
        let page = try JSONDecoder.quark.decode(ActivityPage.self, from: fixture("activity"))
        XCTAssertEqual(page.head, 44)
        XCTAssertTrue(page.more)
        XCTAssertEqual(page.entries.map(\.kind), [.decisionOpened, .prOpened, .taskStarted, .unknown])
        XCTAssertEqual(page.entries.map(\.status), [.needsYou, .ok, .running, .unknown])
        XCTAssertNotNil(page.entries[0].atDate, "fractional seconds parse")
        XCTAssertEqual(page.entries[3].actor.kind, .unknown)
        XCTAssertNil(page.entries[2].refs)
        // Each moment opens where it is about.
        XCTAssertEqual(DeskLink(page.entries[0]).path, "inbox/dec_1")
        XCTAssertEqual(DeskLink(page.entries[1]).path, "pr/pr_9")
        XCTAssertEqual(DeskLink(page.entries[2]).path, "t/tsk_2")
        XCTAssertEqual(DeskLink(page.entries[3]).path, "p/prj_2")
    }

    func testHealthContract() throws {
        func health(_ json: String) throws -> Health {
            try JSONDecoder.quark.decode(Health.self, from: Data(json.utf8))
        }
        let base = #"{"status":"ok","version":"0.1.0","engine":"native","last_seq":1"#
        // A daemon from before api_version: contract 1, no features.
        let old = try health(base + "}")
        XCTAssertNil(old.apiMismatch)
        XCTAssertFalse(old.has("compat"))
        let current = try health(base + #","api_version":1,"api_min":1,"features":["compat"]}"#)
        XCTAssertNil(current.apiMismatch)
        XCTAssertTrue(current.has("compat"))
        // Newer, still serving ours.
        XCTAssertNil(try health(base + #","api_version":2,"api_min":1}"#).apiMismatch)
        // Newer, dropped ours.
        XCTAssertEqual(
            try health(base + #","api_version":3,"api_min":2}"#).apiMismatch,
            "quarkd 0.1.0 is newer than this QuarkBar. Update Quark.")
    }

    func testDecodesHosts() throws {
        let view = try JSONDecoder.quark.decode(HostsView.self, from: fixture("hosts"))
        XCTAssertEqual(view.hosts.map(\.runtime), [.local, .privateCloud])
        let local = view.hosts[0]
        XCTAssertEqual(local.health.status, .healthy)
        XCTAssertEqual(local.latest?.cpu, 0.31)
        XCTAssertEqual(local.worktrees?.inUse, 2)
        XCTAssertEqual(local.projects.first?.projectName, "Quark")
        XCTAssertEqual(view.hosts[1].health.status, .unreachable)
        XCTAssertNil(view.hosts[1].latest)
    }

    func testDecodesStatus() throws {
        let status = try JSONDecoder.quark.decode(StatusView.self, from: fixture("status"))
        XCTAssertEqual(status.attention.map(\.kind), [.pullRequest, .decision, .unknown])
        XCTAssertNil(status.attention[2].sinceDate)
        XCTAssertNotNil(status.attention[0].sinceDate)
        XCTAssertEqual(status.counts.needsYou, 1)
        let p = try XCTUnwrap(status.projects.first)
        XCTAssertEqual(p.failingPullRequests, 1)
        XCTAssertEqual(p.workers.first?.tone, .busy)
        XCTAssertEqual(p.workers.first?.note, "building QuarkKit")
    }

    func testDecodesHealthAndEvent() throws {
        let health = try JSONDecoder.quark.decode(Health.self, from: Data(#"{"status":"ok","version":"0.1.0","engine":"native","last_seq":42}"#.utf8))
        XCTAssertEqual(health.lastSeq, 42)
        let event = try JSONDecoder.quark.decode(Event.self, from: Data(#"{"seq":43,"project_id":null,"type":"account.quota_changed","ts":"2026-10-26T22:00:00Z","payload":{"x":1}}"#.utf8))
        XCTAssertEqual(event.type, "account.quota_changed")
        XCTAssertNil(event.notice)
        let notice = try JSONDecoder.quark.decode(Event.self, from: Data(#"{"seq":44,"project_id":"prj_1","type":"notice.posted","ts":"2026-10-26T22:00:00Z","payload":{"project_id":"prj_1","kind":"now","text":"menubar-app: done: PR is green","task_id":"tsk_1","occasion":"done"}}"#.utf8))
        XCTAssertEqual(notice.notice?.occasion, "done")
        XCTAssertEqual(notice.notice?.taskId, "tsk_1")
    }

    func testFormat() {
        let now = Date(timeIntervalSince1970: 1_000_000)
        XCTAssertEqual(Format.resets(now.addingTimeInterval(2 * 3600 + 14 * 60), now: now), "resets in 2h 14m")
        XCTAssertEqual(Format.resets(now.addingTimeInterval(3 * 86_400 + 4 * 3600 + 5), now: now), "resets in 3d 4h")
        XCTAssertEqual(Format.resets(now.addingTimeInterval(20), now: now), "resets in 1m")
        XCTAssertEqual(Format.resets(now.addingTimeInterval(-5), now: now), "resets now")
        XCTAssertEqual(Format.percent(37.6), "38%")
        let month = QuotaWindow(id: "monthly", label: "month", used: 435.5, limit: 1500, unit: "Bobcoins")
        XCTAssertEqual(Format.usage(month), "435.5 of 1,500 Bobcoins used")
        let over = QuotaWindow(id: "monthly", label: "month", used: 1100, limit: 1000, unit: "credits", overage: 100)
        XCTAssertEqual(Format.usage(over), "1,100 of 1,000 credits used, 100 over (overage)")
        XCTAssertNil(Format.usage(QuotaWindow(id: "weekly", label: "week", percentRemaining: 40)))
        XCTAssertEqual(Format.checked(now.addingTimeInterval(-180), now: now), "checked 3m ago")
    }

    func testDeskLinks() throws {
        let status = try JSONDecoder.quark.decode(StatusView.self, from: fixture("status"))
        XCTAssertEqual(DeskLink(status.attention[0]).url.absoluteString, "quark://open/pr/pr_1")
        XCTAssertEqual(DeskLink(status.attention[1]).path, "inbox/dec_1")
        XCTAssertEqual(DeskLink.worker("a/b").path, "t/a%2Fb")
        XCTAssertEqual(DeskLink.home.url.absoluteString, "quark://open/")
        XCTAssertEqual(DeskLink.hosts.barURL.absoluteString, "quarkbar://open/hosts")
        XCTAssertEqual(DeskLink.deskURL(fromBar: DeskLink.worker("a/b").barURL)?.absoluteString, "quark://open/t/a%2Fb")
        XCTAssertNil(DeskLink.deskURL(fromBar: DeskLink.home.url))
    }

    func testDecodesUpdate() throws {
        let json = #"{"state":"ready","current_version":"0.2.0","offer":{"version":"0.3.0","replaces_pulled":false},"can_roll_back":false,"settings":{"channel":"stable","check":true,"auto_download":true,"install_when_idle":false}}"#
        let u = try JSONDecoder.quark.decode(UpdateStatus.self, from: Data(json.utf8))
        XCTAssertEqual(u.state, .ready)
        XCTAssertEqual(u.offer?.version, "0.3.0")
        XCTAssertEqual(u.menuLine, "Quark 0.3.0 is ready to install")
        // A state from a newer quarkd decodes as unknown.
        let newer = try JSONDecoder.quark.decode(UpdateStatus.self, from: Data(#"{"state":"staging","current_version":"0.2.0"}"#.utf8))
        XCTAssertEqual(newer.state, .unknown)
        XCTAssertNil(newer.menuLine)
        let undone = UpdateStatus(
            state: .upToDate, currentVersion: "0.2.0",
            lastInstall: .init(from: "0.2.0", to: "0.3.0", rollback: false, phase: "rolled_back", startedAt: "t", error: "timeout"))
        XCTAssertEqual(undone.menuLine, "Quark 0.3.0 didn't start; back on 0.2.0")
        XCTAssertEqual(DeskLink.checkForUpdates.url.absoluteString, "quark://open/updates/check")
    }

    func testClientURLs() {
        let client = QuarkClient(base: URL(string: "http://127.0.0.1:7380")!)
        XCTAssertEqual(client.eventsURL(cursor: 7).absoluteString, "ws://127.0.0.1:7380/v1/events?cursor=7")
        XCTAssertEqual(QuarkClient.configuredBase(["QUARK_DAEMON": "http://10.0.0.2:9000"]).absoluteString, "http://10.0.0.2:9000")
        XCTAssertEqual(QuarkClient.configuredBase([:]), QuarkClient.defaultBase)
    }

    func testHidesHiddenProjectsAndGroupsByCollection() throws {
        func project(_ id: String, _ name: String, hidden: Bool? = nil, needsYou: Int = 0) -> String {
            let h = hidden.map { #","hidden":\#($0)"# } ?? ""
            return #"{"id":"\#(id)","name":"\#(name)","status":"ready","status_detail":null,"attention":\#(needsYou),"open_decisions":0,"open_pull_requests":0,"failing_pull_requests":0,"counts":{"busy":1,"needs_you":\#(needsYou),"ready":0,"failed":0,"parked":0,"idle":0},"workers":[],"last_activity":"2026-11-19T10:00:00Z"\#(h)}"#
        }
        let json = #"{"attention":[{"key":"decision:d1","kind":"decision","target_id":"d1","title":"Q","project_id":"h","project_name":"Secret","since":""}],"counts":{"busy":4,"needs_you":1,"ready":0,"failed":0,"parked":0,"idle":0},"projects":["#
            + [project("a", "Alpha"), project("b", "Beta", hidden: false), project("h", "Secret", hidden: true, needsYou: 1), project("c", "Gamma")].joined(separator: ",")
            + "]}"
        let full = try JSONDecoder.quark.decode(StatusView.self, from: Data(json.utf8))
        XCTAssertEqual(full.hiddenIds, ["h"])
        let status = full.withoutHidden()
        XCTAssertEqual(status.projects.map(\.id), ["a", "b", "c"])
        XCTAssertTrue(status.attention.isEmpty)
        XCTAssertEqual(status.counts.busy, 3)
        XCTAssertEqual(status.counts.needsYou, 0)

        let prefs = try JSONDecoder.quark.decode(Preferences.self, from: Data(#"{"group_by_collection":true}"#.utf8))
        XCTAssertEqual(prefs.groupByCollection, true)
        let collections = try JSONDecoder.quark.decode([ProjectCollection].self, from: Data(#"""
            [{"id":"c2","name":"Work","position":2,"collapsed":true,"projects":["c","a"],"created_at":"t","updated_at":"t"},
             {"id":"c1","name":"Home","position":1,"collapsed":false,"projects":["h","a"],"created_at":"t","updated_at":"t"},
             {"id":"c3","name":"Empty","position":3,"projects":["h"],"created_at":"t","updated_at":"t"}]
            """#.utf8))
        let sections = projectSections(status.projects, collections: collections, grouped: true)
        // In position order, each in its own order; a project in two appears under both; a
        // collection holding only hidden projects is left out; the rest fall into Ungrouped.
        XCTAssertEqual(sections.map(\.name), ["Home", "Work", "Ungrouped"])
        XCTAssertEqual(sections.map { $0.projects.map(\.id) }, [["a"], ["c", "a"], ["b"]])
        XCTAssertEqual(sections.map(\.collapsed), [false, true, false])
        // Grouping off, or no collections: one flat list.
        XCTAssertEqual(projectSections(status.projects, collections: collections, grouped: false).map(\.name), [nil])
        XCTAssertEqual(projectSections(status.projects, collections: [], grouped: true).first?.projects.count, 3)
    }

    func testRepliesAreNotKeptOnDisk() throws {
        XCTAssertNil(URLSession.quark.configuration.urlCache)
        let caches = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: caches) }
        let dir = caches.appendingPathComponent("a.bar")
        try FileManager.default.createDirectory(at: dir.appendingPathComponent("fsCachedData"), withIntermediateDirectories: true)
        for name in ["Cache.db", "Cache.db-wal", "fsCachedData/1", "other"] {
            try Data("x".utf8).write(to: dir.appendingPathComponent(name))
        }
        dropReplyCache(caches: caches, bundle: "a.bar")
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: dir.path), ["other"])
    }

    func testOneBarStays() {
        let t = Date(timeIntervalSince1970: 1000)
        func bar(_ pid: Int32, build: Int, at launched: Date?) -> BarInstance {
            BarInstance(pid: pid, build: build, launched: launched)
        }
        // The newer build stays, whichever opened first.
        XCTAssertTrue(bar(2, build: 375, at: t + 60).outranks(bar(1, build: 372, at: t)))
        XCTAssertFalse(bar(2, build: 372, at: t + 60).outranks(bar(1, build: 375, at: t)))
        // The same build: the one already running stays.
        XCTAssertTrue(bar(2, build: 372, at: t).outranks(bar(1, build: 372, at: t + 60)))
        // Exactly one of any two stays, also when launched together or with no launch date.
        for (a, b) in [(bar(1, build: 1, at: t), bar(2, build: 1, at: t)),
                       (bar(1, build: 1, at: nil), bar(2, build: 1, at: nil)),
                       (bar(1, build: 1, at: nil), bar(2, build: 1, at: t))] {
            XCTAssertNotEqual(a.outranks(b), b.outranks(a))
        }
    }
}
