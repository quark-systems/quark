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

    /// A delivery that waits until `release()`: `isStarted` once it is under
    /// way, and `texts` what has arrived.
    final class Gate: @unchecked Sendable {
        private let lock = NSLock()
        private var resume: (() -> Void)?
        private var released = false
        private var started = false
        private var delivered: [String] = []
        var isStarted: Bool { lock.lock(); defer { lock.unlock() }; return started }
        var texts: [String] { lock.lock(); defer { lock.unlock() }; return delivered }
        func wait() async { await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
            lock.lock(); started = true
            if released { lock.unlock(); c.resume(); return }
            resume = { c.resume() }; lock.unlock()
        } }
        func release() { lock.lock(); released = true; let r = resume; resume = nil; lock.unlock(); r?() }
        func record(_ text: String) { lock.lock(); delivered.append(text); lock.unlock() }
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

    /// A delivery under way when `end()` is called settles its own item:
    /// it is told once, the file is gone, and nothing else is sent.
    func testEndSettlesTheDeliveryUnderWay() async throws {
        let gate = Gate()
        var told: [String] = []
        let box = Outbox(file: file, pause: 0.01) { out in
            await gate.wait(); gate.record(out.text)
        }
        box.onDelivered = { told.append($0.text) }
        box.send(Outgoing(.coordinator(project: "p"), text: "one"))
        for _ in 0..<500 where !gate.isStarted { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(gate.isStarted)
        let ending = Task { await box.end() }
        try await Task.sleep(nanoseconds: 50_000_000)
        gate.release()
        await ending.value
        XCTAssertEqual(told, ["one"])
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertTrue(box.items.isEmpty)
        // After the end, nothing is sent or written.
        box.send(Outgoing(.coordinator(project: "p"), text: "two"))
        box.resume()
        box.retry("one")
        box.discard("one")
        try await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertEqual(gate.texts, ["one"])
        XCTAssertEqual(told, ["one"])
    }

    /// The same person again: a delivery under way during the change arrives
    /// exactly once, and what waited behind it still goes out from the file.
    func testEndKeepsWhatWaitedForTheNextConnection() async throws {
        let gate = Gate()
        let first = Outbox(file: file, pause: 0.01) { out in await gate.wait(); gate.record(out.text) }
        first.send(Outgoing(.coordinator(project: "p"), text: "one"))
        first.send(Outgoing(.coordinator(project: "p"), text: "two"))
        for _ in 0..<500 where !gate.isStarted { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(gate.isStarted)
        let ending = Task { await first.end() }
        try await Task.sleep(nanoseconds: 50_000_000)
        gate.release()
        await ending.value
        XCTAssertEqual(gate.texts, ["one"])
        let second = outbox(Script())
        XCTAssertEqual(second.items.map(\.out.text), ["two"])
        second.resume()
        try await settle(second) { $0.items.isEmpty }
    }

    /// A delivery that hangs far longer than the limit: `end()` returns
    /// about at the limit, the item is still in the file, and when the
    /// delivery succeeds late only its own id goes.
    func testEndReturnsAtTheLimitWhileADeliveryHangs() async throws {
        let gate = Gate()
        let box = Outbox(file: file, pause: 0.01) { _ in await gate.wait() }
        box.send(Outgoing(.coordinator(project: "p"), text: "one"))
        box.send(Outgoing(.coordinator(project: "p"), text: "two"))
        for _ in 0..<500 where !gate.isStarted { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(gate.isStarted)
        let started = Date()
        await box.end(limit: 0.2)
        let elapsed = Date().timeIntervalSince(started)
        XCTAssertGreaterThan(elapsed, 0.1)
        XCTAssertLessThan(elapsed, 2)
        XCTAssertEqual(outbox(Script()).items.map(\.out.text), ["one", "two"])
        gate.release()
        try await settle(box) { $0.items.count == 1 }
        XCTAssertEqual(outbox(Script()).items.map(\.out.text), ["two"])
    }

    /// After `endNow()`, a late success writes nothing when the file is gone.
    func testEndNowLateSuccessWritesNothingWhenTheFileIsGone() async throws {
        let gate = Gate()
        let box = Outbox(file: file, pause: 0.01) { _ in await gate.wait() }
        box.send(Outgoing(.coordinator(project: "p"), text: "one"))
        box.send(Outgoing(.coordinator(project: "p"), text: "two"))
        for _ in 0..<500 where !gate.isStarted { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(gate.isStarted)
        box.endNow()
        try? FileManager.default.removeItem(at: file)
        gate.release()
        try await settle(box) { $0.items.count == 1 }
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertEqual(box.items.map(\.out.text), ["two"])
    }

    /// After `endNow()`, a late success takes out only its own id from the
    /// file as it is now: an item a new connection added stays.
    func testEndNowLateSuccessKeepsWhatANewConnectionAdded() async throws {
        let gate = Gate()
        let old = Outbox(file: file, pause: 0.01) { _ in await gate.wait() }
        old.send(Outgoing(.coordinator(project: "p"), text: "one"))
        for _ in 0..<500 where !gate.isStarted { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(gate.isStarted)
        old.endNow()
        // A new connection on the same file has written its own waiting item.
        let freshItem = Outbox.Item(out: Outgoing(.coordinator(project: "p"), text: "new"))
        try JSONEncoder().encode([freshItem]).write(to: file)
        gate.release()
        try await settle(old) { $0.items.isEmpty }
        XCTAssertEqual(outbox(Script()).items.map(\.out.text), ["new"])
    }

    func testSendAfterEndSaysNoAndWritesNothing() async throws {
        let box = outbox(Script())
        box.endNow()
        XCTAssertFalse(box.send(Outgoing(.coordinator(project: "p"), text: "one")))
        XCTAssertTrue(box.items.isEmpty)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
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
