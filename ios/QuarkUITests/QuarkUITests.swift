import XCTest

/// Drives the app against ios/scripts/stub.mjs, which must be running on this machine and
/// freshly started: the tests answer its decisions.
@MainActor
final class QuarkUITests: XCTestCase {
    let cloud = "http://localhost:7399"
    var app: XCUIApplication!

    override func setUp() {
        super.setUp()
        continueAfterFailure = false
        app = XCUIApplication()
    }

    private func shot(_ name: String) {
        let a = XCTAttachment(screenshot: app.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
    }

    private func find(_ text: String) -> XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
    }

    private func see(_ text: String, _ seconds: TimeInterval = 15, line: UInt = #line) {
        let shown = find(text).waitForExistence(timeout: seconds)
        if !shown { shot("not shown: \(text)") }
        // The job's log has no pictures: say what was on screen instead.
        XCTAssertTrue(shown, "not shown: \(text). On screen:\n\(shown ? "" : app.debugDescription)", line: line)
    }

    /// Has the stub do something to its Quark. The first request of a test's own process can take
    /// long on a runner: wait past its timeout, so that a failure says why.
    private func stub(_ what: String) {
        let done = expectation(description: what)
        var request = URLRequest(url: URL(string: "\(cloud)/stub/\(what)")!)
        request.timeoutInterval = 45
        URLSession.shared.dataTask(with: request) { _, response, error in
            XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 204, "\(String(describing: error))")
            done.fulfill()
        }.resume()
        wait(for: [done], timeout: 60)
    }

    private func tab(_ name: String) { app.buttons[name].firstMatch.tap() }

    func test1AsksForAnAddress() {
        app.launch()
        see("Sign in to Quark Cloud")
        shot("01 Sign in")
        app.textFields.firstMatch.tap()
        app.textFields.firstMatch.typeText("http://quark.example.com\n")
        see("Enter your Quark Cloud's address")
    }

    // Not async: only then does a failure end the test.
    func test2AnswersChatsAndWakes() {
        app.launchEnvironment["QUARK_TEST_CLOUD"] = cloud
        app.launch()

        see("Get notified when something needs you")
        shot("01a Notifications offered")
        app.buttons["Not now"].firstMatch.tap()

        // A failed worker opens where it can be started again.
        see("Draw the small widget")
        shot("02a Needs you, all")
        find("Draw the small widget").tap()
        app.buttons["Relaunch"].firstMatch.tap()
        see("building again")
        shot("02b Relaunched")
        app.navigationBars.buttons.firstMatch.tap()
        XCTAssertTrue(find("Draw the small widget").waitForNonExistence(timeout: 10))

        // A PR with a failed check opens where it can be fixed.
        find("Keep the widget's pictures").tap()
        see("timed out")
        shot("02c PR")
        app.buttons["Ask its worker to fix it"].firstMatch.tap()
        see("Sent to its worker")
        shot("02d PR, asked")
        app.navigationBars.buttons.firstMatch.tap()
        XCTAssertTrue(find("Keep the widget's pictures").waitForNonExistence(timeout: 10))

        see("Index personal notes")
        see("From the Search team")
        shot("02 Needs you")

        // A decision, with its reasons.
        find("Index personal notes").tap()
        see("Nobody has asked for notes yet")
        shot("03 Decision")
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Shared only'")).firstMatch.tap()
        see("answered: Shared only")
        app.navigationBars.buttons.firstMatch.tap()
        XCTAssertTrue(find("Index personal notes").waitForNonExistence(timeout: 10))

        // Projects, and one of them.
        tab("Projects")
        see("Atlas Lead")
        shot("04 Projects")
        find("Orchard").tap()
        // The project opens on its coordinator; what the engine told it is in cards.
        see("The calendar now reads")
        see("2 updates")
        shot("05 Chat")
        find("2 steps").tap()
        see("Read the pull request")
        shot("05a Its steps")
        app.buttons["Done"].firstMatch.tap()
        for _ in 0..<6 where !(find("Harvest plan").exists && find("Harvest plan").isHittable) { app.swipeDown() }
        see("Harvest plan")
        see("Project memory updated")
        shot("06 Chat, cards")
        find("Harvest plan").tap()
        see("Both ship together")
        shot("06a Artifact")
        app.navigationBars.buttons.firstMatch.tap()
        app.descendants(matching: .any)["project-needs-you"].firstMatch.tap()
        see("Drop it now")
        shot("06b Needs you, over the project")
        app.buttons["Done"].firstMatch.tap()
        let box = app.descendants(matching: .any)["composer"].firstMatch
        box.tap()
        box.typeText("Merge the sorting one")
        app.buttons["Send"].tap()
        // The reply arrives over the live connection.
        see("I will tell you when it is done")
        shot("07 Chat, answered")
        app.segmentedControls.buttons["Activity"].tap()
        see("Opened a pull request")
        app.segmentedControls.buttons["Workers"].tap()
        see("Sort varieties")
        shot("08 Workers")
        find("Read the harvest calendar").tap()
        see("running the whole suite")
        shot("09 Worker")

        tab("Activity")
        see("Stopped: the build failed")
        shot("10 Activity")

        // Asleep: what was read stays, and an answer wakes it.
        stub("sleep")
        tab("Needs you")
        see("Quark is asleep")
        see("Keep the old import format")
        shot("11 Asleep")
        app.buttons["Yes, one more"].firstMatch.tap()
        see("You answered: Yes, one more")
        shot("12 Waking to send")
        XCTAssertTrue(find("Keep the old import format").waitForNonExistence(timeout: 30))
        XCTAssertTrue(find("Quark is asleep").waitForNonExistence(timeout: 15))
        shot("13 Awake again")
    }

    // A Quark at its own address, beside the Quark Cloud test 2 signed in to.
    func test3ConnectsToAnAddress() {
        app.launch()
        app.buttons["connection"].firstMatch.tap()
        app.buttons["Add connection"].firstMatch.tap()
        app.segmentedControls.buttons["Another address"].tap()
        see("Connect to your Quark")
        shot("14 Another address")
        let address = app.textFields["Address"].firstMatch
        address.tap()
        address.typeText("http://quark.example.com\n")
        see("Over Tailscale, http:// works")
        app.buttons["Cancel"].firstMatch.tap()

        app.buttons["connection"].firstMatch.tap()
        app.buttons["Add connection"].firstMatch.tap()
        app.segmentedControls.buttons["Another address"].tap()
        app.textFields["Name"].firstMatch.tap()
        app.textFields["Name"].firstMatch.typeText("Workshop")
        address.tap()
        address.typeText("\(cloud)/direct\n")
        // It asks who is calling.
        let code = app.textFields["Code"].firstMatch
        XCTAssertTrue(code.waitForExistence(timeout: 15))
        code.tap()
        code.typeText("WRNG-CODE\n")
        see("That code doesn't work")
        shot("14b Asks for a code")
        code.tap()
        code.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 9) + "BCDF-GHJK\n")
        see("Connection: Workshop")
        tab("Projects")
        find("Orchard").tap()
        see("The calendar now reads")
        let box = app.descendants(matching: .any)["composer"].firstMatch
        box.tap()
        box.typeText("Thanks")
        app.buttons["Send"].tap()
        // Over its live connection, with this device's own sign-in.
        see("Thanks")
        shot("15 Connected to an address")
        app.navigationBars.buttons.firstMatch.tap()

        // Signed out from another device: a new code brings it back, under the same name.
        stub("sign-out")
        see("is not signed in to this Quark")
        shot("15b Signed out")
        app.buttons["Sign in"].firstMatch.tap()
        see("Sign in again")
        XCTAssertTrue(code.waitForExistence(timeout: 15))
        code.tap()
        code.typeText("BCDF-GHJK\n")
        XCTAssertTrue(find("is not signed in to this Quark").waitForNonExistence(timeout: 15))
        see("Connection: Workshop")

        app.buttons["connection"].firstMatch.tap()
        see("Acme")
        shot("16 Connections")
        app.buttons["Remove Workshop"].firstMatch.tap()
        app.buttons["Remove"].firstMatch.tap()
        see("Connection: Acme")
    }
}
