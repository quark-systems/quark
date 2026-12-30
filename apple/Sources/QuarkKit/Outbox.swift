import Foundation
import Observation

/// Answers and messages waiting to reach a Quark, kept on disk until they do. They go out in
/// order, wake a sleeping Quark, and are tried again when the network comes back. One that
/// can't be delivered stays, saying why: it is never lost silently.
@MainActor
@Observable
public final class Outbox {
    public struct Item: Codable, Equatable, Identifiable, Sendable {
        public var out: Outgoing
        /// Why it stopped being tried; nil while it is on its way.
        public var failure: String?
        public var id: String { out.id }
    }

    public private(set) var items: [Item] = []
    /// Whether Quark is being woken for the first of them.
    public private(set) var isWaking = false

    /// Called when one arrives.
    @ObservationIgnored public var onDelivered: ((Outgoing) -> Void)?

    @ObservationIgnored private let file: URL
    @ObservationIgnored private let deliver: @Sendable (Outgoing) async throws -> Void
    /// Whether quarkd takes the same message twice as one.
    @ObservationIgnored public var isRetrySafe = false
    @ObservationIgnored private let pause: Double
    @ObservationIgnored private var run: Task<Void, Never>?
    @ObservationIgnored private var nap: Task<Void, Never>?
    /// Ended for good. After it, nothing is sent and nothing is written, except
    /// settling the delivery that was already under way when it ended.
    @ObservationIgnored private(set) var ended = false

    public init(file: URL, pause: Double = 3, deliver: @escaping @Sendable (Outgoing) async throws -> Void) {
        self.file = file
        self.pause = pause
        self.deliver = deliver
        if let data = try? Data(contentsOf: file), let saved = try? JSONDecoder().decode([Item].self, from: data) { items = saved }
    }

    /// Whether it took the message. After `end()` it takes nothing and
    /// writes nothing.
    public func send(_ out: Outgoing) -> Bool {
        guard !ended else { return false }
        items.append(Item(out: out))
        save()
        resume()
        return true
    }

    /// Tries again one that failed.
    public func retry(_ id: String) {
        guard !ended else { return }
        guard let i = items.firstIndex(where: { $0.id == id }) else { return }
        items[i].failure = nil
        save()
        resume()
    }

    public func discard(_ id: String) {
        guard !ended else { return }
        items.removeAll { $0.id == id }
        save()
    }

    /// Goes on now: the app opened or the network came back.
    public func resume() {
        guard !ended else { return }
        nap?.cancel()
        guard run == nil else { return }
        run = Task { [weak self] in
            while let self, !self.ended, !Task.isCancelled, let next = self.items.first(where: { $0.failure == nil }) {
                await self.attempt(next.out)
            }
            self?.isWaking = false
            self?.run = nil
        }
    }

    public func stop() {
        run?.cancel()
        nap?.cancel()
    }

    /// Ends it for good, waiting at most `limit` seconds for a delivery
    /// already under way to settle its own item, then starts nothing again.
    /// Only the same person again waits: a hanging request must not hold a
    /// sign-in. The item keeps its id, so quarkd takes it as one.
    public func end(limit: TimeInterval = 10) async {
        guard !ended else { return }
        ended = true
        nap?.cancel()
        let started = Date()
        while run != nil, !Task.isCancelled, Date().timeIntervalSince(started) < limit {
            try? await Task.sleep(for: .milliseconds(50))
        }
    }

    /// Ends it for good without waiting: a delivery already under way
    /// settles only its own id in the file, when the file still has it.
    public func endNow() {
        ended = true
        nap?.cancel()
    }

    private func attempt(_ out: Outgoing) async {
        do {
            try await deliver(out)
            isWaking = false
            items.removeAll { $0.id == out.id }
            if ended {
                // Settling after `end()`: read the file as it is now, take
                // out only this id, and write it back. Without a file, or
                // without this id in it, write nothing, and never make a
                // file: the next connection may already have read it.
                if let data = try? Data(contentsOf: file), var saved = try? JSONDecoder().decode([Item].self, from: data),
                   saved.contains(where: { $0.id == out.id }) {
                    saved.removeAll { $0.id == out.id }
                    if saved.isEmpty {
                        try? FileManager.default.removeItem(at: file)
                    } else if let data = try? JSONEncoder().encode(saved) {
                        try? data.write(to: file, options: .private)
                    }
                }
            } else {
                save()
            }
            onDelivered?(out)
        } catch {
            // After `end()`, leave the file as it was: the item is still
            // there, waiting, for the next connection to the same person.
            if ended || Task.isCancelled { return }
            isWaking = if case QuarkError.waking = error { true } else { false }
            switch verdict(error, out) {
            case .again:
                // A stopped wait ends early (`resume`), then it is tried again.
                let wait = Task { [pause] in _ = try? await Task.sleep(nanoseconds: UInt64(pause * 1_000_000_000)) }
                nap = wait
                await withTaskCancellationHandler { await wait.value } onCancel: { wait.cancel() }
                nap = nil
            case let .stop(why):
                if let i = items.firstIndex(where: { $0.id == out.id }) { items[i].failure = why }
                save()
            }
        }
    }

    private enum Verdict { case again, stop(String) }

    private func verdict(_ error: Error, _ out: Outgoing) -> Verdict {
        if let e = error as? QuarkError {
            // The gateway refused before passing it on, so nothing arrived.
            switch e {
            case .asleep, .waking, .saving: return .again
            case .status(429, _): return .again
            case let .status(code, _) where code >= 500 || code == 408: return ambiguous(out)
            case let .status(_, message): return .stop(message)
            case .needsCode: return .stop(e.localizedDescription)
            case .redirectRefused: return .stop(e.localizedDescription)
            // The answer arrived and was too large: the request had
            // arrived, so whether it was taken is not known.
            case .answerTooLarge: return ambiguous(out)
            case .notHTTP: return ambiguous(out)
            }
        }
        if let e = error as? URLError {
            // These fail before anything is sent.
            let unsent: [URLError.Code] = [.notConnectedToInternet, .cannotFindHost, .cannotConnectToHost, .dnsLookupFailed,
                                           .internationalRoamingOff, .dataNotAllowed, .secureConnectionFailed]
            return unsent.contains(e.code) ? .again : ambiguous(out)
        }
        if let e = error as? CloudError {
            if case let .status(code, _) = e, code >= 500 || code == 429 { return .again }
            return .stop(e.localizedDescription)
        }
        return ambiguous(out)
    }

    /// It may or may not have arrived. An answer can't count twice; a message could.
    private func ambiguous(_ out: Outgoing) -> Verdict {
        isRetrySafe || out.isAnswer ? .again : .stop("The connection dropped, so it may not have arrived. Check the conversation before sending it again.")
    }

    private func save() {
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        guard let data = try? JSONEncoder().encode(items) else { return }
        try? data.write(to: file, options: .private)
    }
}

extension Outgoing {
    var isAnswer: Bool { if case .decision = target { return true } else { return false } }
}

extension Data.WritingOptions {
    /// Written whole, and unreadable while the phone is locked.
    public static var `private`: Data.WritingOptions {
        #if os(iOS)
        return [.atomic, .completeFileProtection]
        #else
        return [.atomic]
        #endif
    }
}
