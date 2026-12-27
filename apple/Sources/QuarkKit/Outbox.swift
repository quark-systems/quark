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

    public init(file: URL, pause: Double = 3, deliver: @escaping @Sendable (Outgoing) async throws -> Void) {
        self.file = file
        self.pause = pause
        self.deliver = deliver
        if let data = try? Data(contentsOf: file), let saved = try? JSONDecoder().decode([Item].self, from: data) { items = saved }
    }

    public func send(_ out: Outgoing) {
        items.append(Item(out: out))
        save()
        resume()
    }

    /// Tries again one that failed.
    public func retry(_ id: String) {
        guard let i = items.firstIndex(where: { $0.id == id }) else { return }
        items[i].failure = nil
        save()
        resume()
    }

    public func discard(_ id: String) {
        items.removeAll { $0.id == id }
        save()
    }

    /// Goes on now: the app opened or the network came back.
    public func resume() {
        nap?.cancel()
        guard run == nil else { return }
        run = Task { [weak self] in
            while let self, !Task.isCancelled, let next = self.items.first(where: { $0.failure == nil }) {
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

    private func attempt(_ out: Outgoing) async {
        do {
            try await deliver(out)
            isWaking = false
            items.removeAll { $0.id == out.id }
            save()
            onDelivered?(out)
        } catch {
            if Task.isCancelled { return }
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
