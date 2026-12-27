#if canImport(Network)
import CryptoKit
import Foundation
import Network
import XCTest
@testable import QuarkKit

final class EventFollowerTests: XCTestCase {
    var pace: EventFollower.Pace {
        var p = EventFollower.Pace()
        p.check = 0.2
        p.grace = 0.1
        p.maxBackoff = 0.2
        return p
    }

    /// Reads signals until `done`, or fails after 10 seconds.
    func read(_ follower: EventFollower, until done: @escaping @Sendable ([StreamSignal]) -> Bool,
              then: @escaping @Sendable (StreamSignal) async -> Void = { _ in }) async throws -> [StreamSignal] {
        try await withThrowingTaskGroup(of: [StreamSignal]?.self) { group in
            group.addTask {
                var got: [StreamSignal] = []
                for await s in follower.signals() {
                    got.append(s)
                    if done(got) { break }
                    await then(s)
                }
                return got
            }
            group.addTask {
                try? await Task.sleep(nanoseconds: 10_000_000_000)
                return nil
            }
            let first = try await group.next() ?? nil
            group.cancelAll()
            return try XCTUnwrap(first, "timed out")
        }
    }

    static func seqs(_ s: [StreamSignal]) -> [Int64] {
        s.compactMap { if case let .event(e) = $0 { return e.seq } else { return nil } }
    }

    func testFollowsWithTheTokenInAHeader() async throws {
        let server = try await EventServer(head: 4)
        let follower = EventFollower(client: QuarkClient(base: server.base, bearer: { "secret" }), pace: pace)
        let got = try await read(follower, until: { Self.seqs($0) == [5, 6] }) { s in
            if case .connected = s { server.emit(2) }
        }
        XCTAssertEqual(Self.seqs(got), [5, 6])
        XCTAssertEqual(server.upgrades.first?.authorization, "Bearer secret")
        XCTAssertEqual(server.upgrades.first?.target, "/v1/events?cursor=4")
    }

    /// The socket stays open but brings nothing: only the health check can tell.
    func testLeavesASocketThatWentQuiet() async throws {
        let server = try await EventServer(head: 0)
        server.isDeaf = true
        let follower = EventFollower(client: QuarkClient(base: server.base), pace: pace)
        let got = try await read(follower, until: { Self.seqs($0) == [1] }) { s in
            if case .connected = s { server.emit(1) }
            if case .disconnected = s { server.isDeaf = false }
        }
        XCTAssertTrue(got.contains(.disconnected("The connection went quiet")))
        XCTAssertEqual(server.upgrades.map(\.target), ["/v1/events?cursor=0", "/v1/events?cursor=0"])
    }

    func testStartsOverWhenQuarkWentBack() async throws {
        let server = try await EventServer(head: 3)
        let follower = EventFollower(client: QuarkClient(base: server.base), from: 9, pace: pace)
        let got = try await read(follower, until: { $0.count == 2 })
        guard case .restarted = got[0], case .connected = got[1] else { return XCTFail("\(got)") }
    }

    func testStopsWhenQuarkSleeps() async throws {
        let server = try await EventServer(head: 3)
        let follower = EventFollower(client: QuarkClient(base: server.base), pace: pace)
        let got = try await read(follower, until: { $0.last == .asleep }) { s in
            if case .connected = s { server.isAsleep = true }
        }
        XCTAssertEqual(got.last, .asleep)
    }
}

/// Just enough of quarkd over TCP: `/v1/health` and the event stream.
final class EventServer: @unchecked Sendable {
    struct Upgrade { var target: String; var authorization: String? }

    private let listener: NWListener
    private let queue = DispatchQueue(label: "event-server")
    private var head: Int64
    private var deaf = false
    private var asleep = false
    private var sockets: [(NWConnection, sent: Int64)] = []
    private var seen: [Upgrade] = []
    let base: URL

    /// Sockets open but get no events.
    var isDeaf: Bool { get { queue.sync { deaf } } set { queue.sync { deaf = newValue } } }
    var isAsleep: Bool { get { queue.sync { asleep } } set { queue.sync { asleep = newValue } } }
    var upgrades: [Upgrade] { queue.sync { seen } }

    init(head: Int64) async throws {
        self.head = head
        let listener = try NWListener(using: .tcp, on: .any)
        self.listener = listener
        let queue = self.queue
        let port: UInt16 = try await withCheckedThrowingContinuation { cont in
            listener.stateUpdateHandler = { state in
                switch state {
                case .ready:
                    listener.stateUpdateHandler = nil
                    cont.resume(returning: listener.port!.rawValue)
                case let .failed(e):
                    listener.stateUpdateHandler = nil
                    cont.resume(throwing: e)
                default: break
                }
            }
            // Set before start, replaced below once `self` exists.
            listener.newConnectionHandler = { $0.cancel() }
            listener.start(queue: queue)
        }
        base = URL(string: "http://127.0.0.1:\(port)")!
        queue.sync { listener.newConnectionHandler = { [weak self] c in self?.accept(c) } }
    }

    deinit { listener.cancel() }

    func emit(_ n: Int64) {
        queue.sync {
            head += n
            flush()
        }
    }

    private func flush() {
        guard !deaf else { return }
        for i in sockets.indices {
            while sockets[i].sent < head {
                sockets[i].sent += 1
                // Under 126 bytes, so one length byte.
                let text = #"{"seq":\#(sockets[i].sent),"project_id":null,"type":"task.event","ts":"2026-12-24T10:00:00Z","payload":{}}"#
                sockets[i].0.send(content: Data([0x81, UInt8(text.utf8.count)]) + Data(text.utf8), completion: .idempotent)
            }
        }
    }

    private func accept(_ c: NWConnection) {
        c.start(queue: queue)
        c.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, _, _ in
            guard let self, let data else { return c.cancel() }
            let lines = String(decoding: data, as: UTF8.self).components(separatedBy: "\r\n")
            let target = lines[0].split(separator: " ").dropFirst().first.map(String.init) ?? ""
            func header(_ name: String) -> String? {
                lines.first { $0.lowercased().hasPrefix(name + ":") }.map { String($0.dropFirst(name.count + 1)).trimmingCharacters(in: .whitespaces) }
            }
            if target.hasPrefix("/v1/events"), let key = header("sec-websocket-key") {
                self.seen.append(Upgrade(target: target, authorization: header("authorization")))
                let accept = Data(Insecure.SHA1.hash(data: Data((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").utf8))).base64EncodedString()
                c.send(content: Data("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: \(accept)\r\n\r\n".utf8), completion: .idempotent)
                let cursor = target.split(separator: "=").last.flatMap { Int64($0) } ?? self.head
                self.sockets.append((c, sent: cursor))
                self.flush()
                return
            }
            let body = self.asleep ? "{}" : #"{"status":"ok","version":"1","engine":"native","last_seq":\#(self.head),"instance_id":"i"}"#
            let status = self.asleep ? "503 Service Unavailable\r\nX-Quark-Workspace-Asleep: 1" : "200 OK"
            c.send(content: Data("HTTP/1.1 \(status)\r\nContent-Type: application/json\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)".utf8),
                   completion: .contentProcessed { _ in c.cancel() })
        }
    }
}
#endif
