import XCTest
@testable import QuarkKit

@MainActor
final class PushRegistrationTests: XCTestCase {
    let a = PushSignIn.cloud(control: "https://cloud.example")
    let b = PushSignIn.direct(control: "https://quark.example:7380")

    private func make(signIns: @escaping () -> [PushSignIn], knownKeys: @escaping () -> [PushSignIn],
                      register: @escaping (PushSignIn) async -> RegistrationOutcome,
                      isLoaded: @escaping () -> Bool = { true }) -> (PushRegistration, forgetKey: () -> [PushSignIn], forgetLegacy: () -> Bool) {
        var forgotten: [PushSignIn] = []
        var legacyForgotten = false
        let registration = PushRegistration(
            signIns: signIns, knownKeys: knownKeys, register: register,
            forgetKey: { forgotten.append($0) }, forgetLegacy: { legacyForgotten = true }, isLoaded: isLoaded)
        return (registration, { forgotten }, { legacyForgotten })
    }

    func testRegistersEachSignInAndRetiresTheOldKey() async {
        let first = a, second = b
        let current = [first, second]
        let (registration, _, legacyForgotten) = make(signIns: { current }, knownKeys: { current },
                                                      register: { _ in .registered })
        await registration.run()
        XCTAssertEqual(registration.registered, [a, b])
        XCTAssertTrue(legacyForgotten())
    }

    func testAnotherPersonAtTheSameAddressGetsANewKey() async {
        // replacing the sign-in forgets the key, so the next
        // pass registers it again instead of keeping the former person's.
        var calls = 0
        let first = a
        let (registration, forgotten, _) = make(signIns: { [first] }, knownKeys: { [first] },
                                                register: { _ in calls += 1; return .registered })
        await registration.run()
        registration.forget(a)
        XCTAssertEqual(forgotten(), [a])
        XCTAssertTrue(registration.registered.isEmpty)
        await registration.run()
        XCTAssertEqual(calls, 2)
        XCTAssertEqual(registration.registered, [a])
    }

    func testAPassAgainstARemovalDoesNotRegisterTheRemovedSignIn() async {
        // a pass that began before a removal must not register
        // the removed sign-in again.
        let first = a, second = b
        var current = [first, second]
        var registeredCalls: [PushSignIn] = []
        let (registration, _, _) = make(signIns: { current }, knownKeys: { current },
                                        register: { signIn in
                                            registeredCalls.append(signIn)
                                            if signIn == first { current = [first] }
                                            return .registered
                                        })
        await registration.run()
        XCTAssertEqual(registeredCalls, [a])
        XCTAssertEqual(registration.registered, [a])
    }

    func testACallDuringAPassAsksForOneMorePass() async {
        // one pass at a time, a call during a pass runs again.
        let first = a
        let current = [first]
        var calls = 0, inFlight = 0, mostInFlight = 0
        let (registration, _, _) = make(signIns: { current }, knownKeys: { current },
                                        register: { _ in
                                            calls += 1
                                            inFlight += 1
                                            mostInFlight = max(mostInFlight, inFlight)
                                            try? await Task.sleep(for: .milliseconds(300))
                                            inFlight -= 1
                                            return .registered
                                        })
        let pass = Task { await registration.run() }
        // Let the first pass get going, then ask again while it is still going.
        try? await Task.sleep(for: .milliseconds(50))
        await registration.run()
        await pass.value
        XCTAssertEqual(calls, 2)
        XCTAssertEqual(mostInFlight, 1)
    }

    func testAFailingRegisterMakesNoKeyAndKeepsTheOldOne() async {
        // At the pass level: a failure is not registered and
        // does not retire the old key, so a later pass tries again.
        let first = a
        let current = [first]
        let (registration, _, legacyForgotten) = make(signIns: { current }, knownKeys: { current },
                                                      register: { _ in .unreachable })
        await registration.run()
        XCTAssertTrue(registration.registered.isEmpty)
        XCTAssertFalse(legacyForgotten())
        await registration.run()
        XCTAssertTrue(registration.registered.isEmpty)
    }

    func testNothingIsCleanedWhileNotLoaded() async {
        // keys without a home go only once homes were read.
        let first = a, second = b
        let current = [first]
        let (registration, forgotten, legacyForgotten) = make(signIns: { current }, knownKeys: { [first, second] },
                                                              register: { _ in .registered }, isLoaded: { false })
        await registration.run()
        XCTAssertEqual(forgotten(), [])
        XCTAssertFalse(legacyForgotten())
    }

    func testTwoHomesOfOneSignInRegisterOnce() async {
        // A Quark Cloud once per organization: the pass takes each sign-in once.
        let first = a
        var calls = 0
        let (registration, _, _) = make(signIns: { [first, first] }, knownKeys: { [first] },
                                        register: { _ in calls += 1; return .registered })
        await registration.run()
        XCTAssertEqual(calls, 1)
        XCTAssertEqual(registration.registered, [a])
    }

    func testRemovedDuringItsOwnRegistrationIsNotRegistered() async {
        // Removed while registering: it stays out of `registered`, or the
        // old key could go too early when it signs in again.
        let first = a
        var current = [first]
        let (registration, _, _) = make(signIns: { current }, knownKeys: { current },
                                        register: { _ in current = []; return .registered })
        await registration.run()
        XCTAssertTrue(registration.registered.isEmpty)
    }

    func testFinalAnswerCountsAndOutOfReachDoesNot() async {
        // a final answer registers; out of reach does not.
        let first = a, second = b
        let current = [first, second]
        let (registration, _, _) = make(signIns: { current }, knownKeys: { current },
                                        register: { $0 == first ? .finalAnswer : .unreachable })
        await registration.run()
        XCTAssertEqual(registration.registered, [a])
    }
}
