import Foundation
import XCTest
@testable import QuarkKit

@MainActor
final class OutboxTests: XCTestCase {
    /// What each try is answered with, in order; then success.
    final class Script: @unchecked Sendable {
        private let lock = NSLock()
        private var errors: [Error]
        private(set) var tried: [String] = []
        init(_ errors: [Error] = []) { self.errors = errors }
        func deliver(_ o: Outgoing) throws {
            lock.lock(); defer { lock.unlock() }
            tried.append(o.text)
            if !errors.isEmpty { throw errors.removeFirst() }
        }
    }

    var file: URL!
    override func setUp() async throws {
        file = FileManager.default.temporaryDirectory.appendingPathComponent("quark-outbox-\(UUID().uuidString)/outbox.json")
    }
    override func tearDown() async throws { try? FileManager.default.removeItem(at: file.deletingLastPathComponent()) }

    func outbox(_ s: Script) -> Outbox { Outbox(file: file, pause: 0.01) { try s.deliver($0) } }

    func settle(_ box: Outbox, _ done: (Outbox) -> Bool) async throws {
        for _ in 0..<500 where !done(box) { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(done(box))
    }

    func testDeliversInOrderThroughAWake() async throws {
        let s = Script([QuarkError.waking(nil), URLError(.notConnectedToInternet), QuarkError.saving])
        let box = outbox(s)
        box.send(Outgoing(.coordinator(project: "p"), text: "one"))
        box.send(Outgoing(.coordinator(project: "p"), text: "two"))
        try await settle(box) { $0.items.isEmpty }
        XCTAssertEqual(s.tried, ["one", "one", "one", "one", "two"])
        XCTAssertFalse(box.isWaking)
    }

    func testAMessageThatMayHaveArrivedIsOnlySentAgainWhereThatIsSafe() async throws {
        let s = Script([URLError(.networkConnectionLost)])
        let box = outbox(s)
        box.send(Outgoing(.worker("w"), text: "go"))
        try await settle(box) { $0.items.first?.failure != nil }
        XCTAssertEqual(s.tried, ["go"])
        box.retry(box.items[0].id)
        try await settle(box) { $0.items.isEmpty }

        let safe = Script([URLError(.networkConnectionLost), URLError(.timedOut)])
        let other = outbox(safe)
        other.isRetrySafe = true
        other.send(Outgoing(.worker("w"), text: "go"))
        try await settle(other) { $0.items.isEmpty }
        XCTAssertEqual(safe.tried.count, 3)
    }

    func testARefusalStaysAndTheRestGoOn() async throws {
        let s = Script([QuarkError.status(409, "D-3 is already answered")])
        let box = outbox(s)
        box.send(Outgoing(.decision("d"), text: "Yes"))
        box.send(Outgoing(.coordinator(project: "p"), text: "hello"))
        try await settle(box) { $0.items.count == 1 }
        XCTAssertEqual(box.items.first?.failure, "D-3 is already answered")
        XCTAssertEqual(s.tried, ["Yes", "hello"])
        // A restart keeps it.
        XCTAssertEqual(outbox(Script()).items, box.items)
        box.discard(box.items[0].id)
        XCTAssertTrue(outbox(Script()).items.isEmpty)
    }
}
