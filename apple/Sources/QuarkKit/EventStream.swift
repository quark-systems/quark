import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// What following the event stream turns up.
public enum StreamSignal: Equatable, Sendable {
    /// Connected; events after the last one seen follow. Read again what they may have changed.
    case connected(Health)
    /// quarkd went back in time or is another one: forget what was read and start over.
    case restarted(Health)
    case event(Event)
    /// Not connected; it keeps trying. Holds why, for people.
    case disconnected(String)
    /// This Quark sleeps. The stream ends here; follow again once it is awake.
    case asleep
    /// The sign-in is no longer accepted. The stream ends here.
    case signedOut
}

/// Follows quarkd's event stream (`GET /v1/events`, WebSocket), reconnecting with the last
/// seen `seq` so no event is missed or repeated.
///
/// A socket can die without either side hearing of it, so while one is open its last event
/// is compared with `GET /v1/health` every 20 seconds and on `check()`, as the desktop app
/// does (app/src/store.ts, `checkStream`).
public actor EventFollower {
    /// The waits, in seconds; tests shorten them.
    public struct Pace: Sendable {
        public var check: Double = 20
        /// How long events the health check knows of may take to arrive.
        public var grace: Double = 5
        /// The longest wait between two tries to connect.
        public var maxBackoff: Double = 30
        public init() {}
    }

    let client: QuarkClient
    let pace: Pace
    private var cursor: Int64?
    private var instance: String?
    private var socket: URLSessionWebSocketTask?
    private var missed = 0
    /// Why the open socket was left, when a check decided it.
    private var verdict: StreamSignal?
    private var retry: Task<Void, Never>?

    public init(client: QuarkClient, from cursor: Int64? = nil, pace: Pace = Pace()) {
        self.client = client
        self.cursor = cursor
        self.pace = pace
    }

    /// The signals, until the consuming task is cancelled, this Quark sleeps or signs out.
    public nonisolated func signals() -> AsyncStream<StreamSignal> {
        AsyncStream { continuation in
            let task = Task {
                await self.run(continuation)
                continuation.finish()
            }
            continuation.onTermination = { why in
                guard case .cancelled = why else { return }
                task.cancel()
                Task { await self.drop() }
            }
        }
    }

    /// Finds out now whether the stream still works: the app came to the front, or the
    /// network changed.
    public func check() async {
        if let socket { await check(socket) } else { retry?.cancel() }
    }

    private func drop() {
        socket?.cancel(with: .goingAway, reason: nil)
    }

    private func run(_ out: AsyncStream<StreamSignal>.Continuation) async {
        var delay = 1.0
        while !Task.isCancelled {
            do {
                let health = try await client.health(timeout: 15)
                if let end = begin(health) { out.yield(end) }
                let request = try await client.eventsRequest(cursor: cursor)
                if Task.isCancelled { return }
                out.yield(.connected(health))
                if try await follow(request, out) { delay = 1 }
                if let end = verdict, end == .asleep || end == .signedOut { out.yield(end); return }
                out.yield(verdict ?? .disconnected("Lost the connection"))
            } catch QuarkError.asleep {
                out.yield(.asleep)
                return
            } catch QuarkError.status(401, _), QuarkError.needsCode, CloudError.signedOut, CloudError.notSignedIn {
                out.yield(.signedOut)
                return
            } catch {
                if Task.isCancelled { return }
                if case QuarkError.saving = error { delay = 1 }
                out.yield(.disconnected(error.localizedDescription))
            }
            // Down or restarting: back off. `check()` cuts the wait short.
            let wait = Task { [delay] in _ = try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000)) }
            retry = wait
            await withTaskCancellationHandler { await wait.value } onCancel: { wait.cancel() }
            retry = nil
            delay = min(delay * 2, pace.maxBackoff)
        }
    }

    /// Takes a health answer before connecting; `.restarted` when the last event seen means nothing to it.
    private func begin(_ health: Health) -> StreamSignal? {
        defer { instance = health.instanceId ?? instance }
        guard let seen = cursor else {
            cursor = health.lastSeq
            return nil
        }
        let other = instance != nil && health.instanceId != nil && instance != health.instanceId
        guard other || health.lastSeq < seen else { return nil }
        cursor = health.lastSeq
        return .restarted(health)
    }

    /// Reads one socket to its end. True when it brought anything.
    private func follow(_ request: URLRequest, _ out: AsyncStream<StreamSignal>.Continuation) async throws -> Bool {
        let socket = client.session.webSocketTask(with: request)
        // One event can carry a long transcript entry; the default is 1 MiB.
        socket.maximumMessageSize = 16 << 20
        self.socket = socket
        verdict = nil
        missed = 0
        socket.resume()
        let every = UInt64(pace.check * 1_000_000_000)
        let watch = Task {
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: every)
                if !Task.isCancelled { await self.check(socket) }
            }
        }
        defer {
            watch.cancel()
            socket.cancel(with: .goingAway, reason: nil)
            self.socket = nil
        }
        var any = false
        while !Task.isCancelled {
            let message: URLSessionWebSocketTask.Message
            do { message = try await socket.receive() } catch { break }
            let data: Data
            switch message {
            case let .string(s): data = Data(s.utf8)
            case let .data(d): data = d
            @unknown default: continue
            }
            any = true
            guard let event = try? JSONDecoder.quark.decode(Event.self, from: data) else { continue }
            cursor = event.seq
            out.yield(.event(event))
        }
        return any
    }

    private func check(_ socket: URLSessionWebSocketTask) async {
        func current() -> Bool { self.socket === socket && verdict == nil }
        let before = cursor ?? 0
        let health: Health
        do {
            health = try await client.health(timeout: 15)
        } catch {
            guard current() else { return }
            switch error {
            case QuarkError.asleep: leave(socket, .asleep)
            case QuarkError.status(401, _), QuarkError.needsCode, CloudError.signedOut, CloudError.notSignedIn: leave(socket, .signedOut)
            case QuarkError.saving: leave(socket, .disconnected("Quark is saving a snapshot"))
            default:
                // One slow answer proves nothing; two in a row and the stream is no better off.
                missed += 1
                if cursor == before, missed >= 2 { leave(socket, .disconnected("Quark did not answer")) }
            }
            return
        }
        guard current() else { return }
        missed = 0
        let other = instance != nil && health.instanceId != nil && instance != health.instanceId
        if other || health.lastSeq < before {
            // The next connect sees the same and says `.restarted`.
            leave(socket, .disconnected("Quark restarted"))
            return
        }
        guard health.lastSeq > before else { return }
        try? await Task.sleep(nanoseconds: UInt64(pace.grace * 1_000_000_000))
        if current(), cursor == before { leave(socket, .disconnected("The connection went quiet")) }
    }

    private func leave(_ socket: URLSessionWebSocketTask, _ why: StreamSignal) {
        verdict = why
        socket.cancel(with: .goingAway, reason: nil)
    }
}

/// The events alone, for a client of a Quark that never sleeps (QuarkBar and its quarkd).
/// Ends when the consuming task is cancelled.
public func quarkEvents(_ client: QuarkClient, from cursor: Int64? = nil) -> AsyncStream<Event> {
    AsyncStream { continuation in
        let task = Task {
            let follower = EventFollower(client: client, from: cursor)
            while !Task.isCancelled {
                for await signal in follower.signals() {
                    if case let .event(event) = signal { continuation.yield(event) }
                }
                try? await Task.sleep(nanoseconds: 30 * 1_000_000_000)
            }
            continuation.finish()
        }
        continuation.onTermination = { _ in task.cancel() }
    }
}
