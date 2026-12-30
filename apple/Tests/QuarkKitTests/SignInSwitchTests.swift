import XCTest
@testable import QuarkKit

final class SignInSwitchTests: XCTestCase {
    func testSamePersonWhenTheKeptHomeIsTheirs() {
        XCTAssertEqual(SignInSwitch.relation(existingUserIds: ["u1"], newUserId: "u1"), .same)
    }

    func testAnotherPersonWhenTheKeptHomeIsSomeonesElses() {
        XCTAssertEqual(SignInSwitch.relation(existingUserIds: ["u1"], newUserId: "u2"), .other)
    }

    func testAnotherPersonWhenNothingWasKept() {
        XCTAssertEqual(SignInSwitch.relation(existingUserIds: [], newUserId: "u1"), .other)
    }
}
