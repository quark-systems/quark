import XCTest
@testable import QuarkKit

final class PushSignInTests: XCTestCase {
    let a = PushSignIn.cloud(control: "https://cloud.example")
    let b = PushSignIn.direct(control: "https://quark.example:7380")

    func testRemoteNotificationsSwitchOffOnlyWhenReadAndEmpty() {
        // Read and no connection left: switch off.
        XCTAssertEqual(PushCleanup.remoteAction(isStarted: true, isLoaded: true, hasHomes: false, hasAsked: true), .switchOff)
        // Read and connections left, already asked: nothing.
        XCTAssertEqual(PushCleanup.remoteAction(isStarted: true, isLoaded: true, hasHomes: true, hasAsked: true), .nothing)
        // Read and connections left, not yet asked: ask.
        XCTAssertEqual(PushCleanup.remoteAction(isStarted: true, isLoaded: true, hasHomes: true, hasAsked: false), .ask)
        // Not read yet (locked phone): ask, never switch off.
        XCTAssertEqual(PushCleanup.remoteAction(isStarted: true, isLoaded: false, hasHomes: false, hasAsked: false), .ask)
        XCTAssertEqual(PushCleanup.remoteAction(isStarted: true, isLoaded: false, hasHomes: false, hasAsked: true), .nothing)
    }

    func testNothingBeforeStartWhateverWasRead() {
        // The app may be made before there is a UIApplication: nothing is
        // asked or switched off, and nothing is marked asked.
        for isLoaded in [false, true] {
            for hasHomes in [false, true] {
                for hasAsked in [false, true] {
                    XCTAssertEqual(PushCleanup.remoteAction(isStarted: false, isLoaded: isLoaded, hasHomes: hasHomes, hasAsked: hasAsked), .nothing)
                }
            }
        }
        // Once started, read homes with connections and not asked: ask.
        XCTAssertEqual(PushCleanup.remoteAction(isStarted: true, isLoaded: true, hasHomes: true, hasAsked: false), .ask)
    }

    func testOnlyTheseAnswersAreFinal() {
        // A final answer replaced what the server held; the rest is still
        // out of reach, including 500, 501 and 503.
        for code in [401, 403, 404, 405] { XCTAssertTrue(PushCleanup.isFinalAnswer(status: code), "\(code)") }
        for code in [200, 500, 501, 503] { XCTAssertFalse(PushCleanup.isFinalAnswer(status: code), "\(code)") }
    }

    func testTwoOrganizationsOfOneCloudShareASignIn() {
        XCTAssertEqual(PushSignIn.cloud(control: "https://cloud.example"), a)
        XCTAssertNotEqual(a, b)
        XCTAssertTrue(a.isCloud)
        XCTAssertFalse(b.isCloud)
        XCTAssertEqual(a.control, "https://cloud.example")
        XCTAssertEqual(b.control, "https://quark.example:7380")
    }

    func testLegacyMayGoOnlyOnceEverySignInHasRegistered() {
        // Fails without the change: there is no switch-over rule.
        XCTAssertFalse(PushCleanup.legacyMayGo(isLoaded: true, used: [a, b], registered: [a]))
        XCTAssertTrue(PushCleanup.legacyMayGo(isLoaded: true, used: [a, b], registered: [a, b]))
    }

    func testNothingDeletedWhileNotLoaded() {
        // Fails without the change: a locked start would retire the old key.
        XCTAssertFalse(PushCleanup.legacyMayGo(isLoaded: false, used: [], registered: []))
        XCTAssertFalse(PushCleanup.legacyMayGo(isLoaded: false, used: [a], registered: [a]))
        XCTAssertEqual(PushCleanup.unusedKeys(known: [a], used: [a]), [])
    }

    func testLastHomeGoneTakesTheOldKeyToo() {
        // no homes left still retires the old key, once loaded.
        XCTAssertTrue(PushCleanup.legacyMayGo(isLoaded: true, used: [], registered: []))
        XCTAssertEqual(PushCleanup.signInsToForget(removed: [a, b], remaining: []), [a, b])
    }

    func testSignInsToForgetKeepsACloudKeyWhileAnotherOrgRemains() {
        // the same control under another org keeps it.
        let otherOrg = PushSignIn.cloud(control: "https://cloud.example")
        XCTAssertEqual(PushCleanup.signInsToForget(removed: [a], remaining: [otherOrg]), [])
        XCTAssertEqual(PushCleanup.signInsToForget(removed: [a, b], remaining: [otherOrg]), [b])
    }

    func testRemovalTakesUnsignedNotesOfTheRemovedHomesProjects() {
        // a note without a sign-in goes only for Projects the
        // removed home knew.
        XCTAssertTrue(PushCleanup.removalMatches(signIn: nil, project: "prj_1", removed: [a],
                                                 knownProjects: ["prj_1"], allGone: false))
        XCTAssertFalse(PushCleanup.removalMatches(signIn: nil, project: "prj_9", removed: [a],
                                                  knownProjects: ["prj_1"], allGone: false))
        XCTAssertTrue(PushCleanup.removalMatches(signIn: nil, project: "prj_9", removed: [a],
                                                 knownProjects: [], allGone: true))
        XCTAssertFalse(PushCleanup.removalMatches(signIn: b, project: "prj_1", removed: [a],
                                                  knownProjects: ["prj_1"], allGone: false))
    }

    func testShowRechecksTheSignInAfterWaiting() {
        // the open connection may have changed meanwhile.
        XCTAssertTrue(PushCleanup.shownMatches(liveSignIn: a, asked: a))
        XCTAssertFalse(PushCleanup.shownMatches(liveSignIn: b, asked: a))
        XCTAssertTrue(PushCleanup.shownMatches(liveSignIn: b, asked: nil))
    }

    func testKeepAndClearedCompareTheSignInToo() {
        XCTAssertTrue(PushCleanup.keepMatches(signIn: a, asked: a, project: "prj_1", projects: ["prj_1"], id: "dec_1", open: []))
        XCTAssertFalse(PushCleanup.keepMatches(signIn: b, asked: a, project: "prj_1", projects: ["prj_1"], id: "dec_1", open: []))
        // Without a sign-in, settled still goes away; another sign-in's stays.
        XCTAssertTrue(PushCleanup.keepMatches(signIn: nil, asked: a, project: "prj_1", projects: ["prj_1"], id: "dec_1", open: []))
        XCTAssertTrue(PushCleanup.clearedMatches(signIn: nil, openedWith: a, id: "dec_1", openedId: "dec_1"))
        XCTAssertTrue(PushCleanup.clearedMatches(signIn: nil, openedWith: nil, id: "dec_1", openedId: "dec_1"))
        XCTAssertFalse(PushCleanup.clearedMatches(signIn: b, openedWith: nil, id: "dec_1", openedId: "dec_1"))
        XCTAssertFalse(PushCleanup.clearedMatches(signIn: b, openedWith: a, id: "dec_1", openedId: "dec_1"))
        XCTAssertTrue(PushCleanup.clearedMatches(signIn: a, openedWith: a, id: "dec_1", openedId: "dec_1"))
    }

    func testUnsentIdentifiersNameTheSignIn() {
        XCTAssertEqual(PushCleanup.unsentIdentifier(id: "dec_1", project: "prj_1", signIn: a),
                       PushCleanup.unsentIdentifier(id: "dec_1", project: "prj_1", signIn: a))
        XCTAssertNotEqual(PushCleanup.unsentIdentifier(id: "dec_1", project: "prj_1", signIn: a),
                          PushCleanup.unsentIdentifier(id: "dec_1", project: "prj_1", signIn: b))
        XCTAssertNotEqual(PushCleanup.unsentIdentifier(id: "dec_1", project: "prj_1", signIn: a),
                          PushCleanup.unsentIdentifier(id: "dec_1", project: "prj_1", signIn: nil))
    }

    func testUnusedKeysListsOnlyWhatNoHomeUses() {
        // keys without a home go, once homes were read.
        XCTAssertEqual(PushCleanup.unusedKeys(known: [a, b, a], used: [b]), [a])
        XCTAssertEqual(PushCleanup.unusedKeys(known: [], used: [a]), [])
    }
}
