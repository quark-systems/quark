import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// Text a server sent, kept or shown at most 300 characters and at most
/// 300 unicode scalars, cut on a character boundary. A server's own
/// words are never trusted past that. One Character can hold thousands
/// of combining marks, so the scalar count is limited too.
public enum ServerText {
    public static let limit = 300
    public static func cap(_ text: String, limit: Int = Self.limit) -> String {
        // By scalars, not Characters: one Character can hold thousands
        // of combining marks. At most `limit` scalars is also at most
        // `limit` Characters.
        String(text.unicodeScalars.prefix(limit))
    }
    /// A raw answer body as text, capped the same way.
    public static func cap(_ data: Data, limit: Int = Self.limit) -> String {
        cap(String(decoding: data, as: UTF8.self), limit: limit)
    }
}

/// Whether a redirect may be followed for a request, and how far.
/// Requests carrying a sign-in secret never move at all; the rest may
/// only stay on the same scheme, host and port. The Rust client follows
/// no redirects at all (crates/quark-client/src/cloud.rs); this is the
/// same idea for the requests that carry a secret, and same-address for
/// the rest, which none of them is known to need.
public enum RedirectPolicy {
    static let sensitivePaths: Set<String> = [
        "/v1/auth/token", "/v1/auth/refresh", "/v1/auth/logout",
        "/v1/paired-devices/pair", "/v1/paired-devices/current",
        "/v1/tokens", "/v1/devices", "/v1/me/devices",
    ]

    /// A token exchange, refresh, sign-out, pairing, device sign-in or
    /// push registration: the request itself, or a bearer, carries a secret.
    /// Compared at the end of the path, so an address with a path in
    /// front (`https://host/quark/v1/paired-devices/pair`) still counts.
    static func isSensitive(_ request: URLRequest) -> Bool {
        if request.value(forHTTPHeaderField: "authorization") != nil { return true }
        guard let path = request.url?.path else { return false }
        let comps = path.split(separator: "/").map(String.init)
        for p in sensitivePaths {
            let pc = p.split(separator: "/").map(String.init)
            if comps.count >= pc.count && comps.suffix(pc.count) == pc { return true }
        }
        // DELETE /v1/devices/<id>: the id is one more component.
        return comps.count >= 3 && comps[comps.count - 2] == "devices" && comps[comps.count - 3] == "v1"
    }

    static func sameAddress(_ from: URL, _ to: URL) -> Bool {
        func effectivePort(_ url: URL) -> Int? {
            if let port = url.port { return port }
            switch url.scheme?.lowercased() {
            case "https": return 443
            case "http": return 80
            default: return nil
            }
        }
        return from.scheme?.lowercased() == to.scheme?.lowercased()
            && from.host?.lowercased() == to.host?.lowercased()
            && effectivePort(from) == effectivePort(to)
    }
}

/// Size limits for answers, well above the largest legitimate ones seen:
/// token answers are a few hundred bytes, so 256 KiB leaves room for a
/// server that grows its answer while still stopping a runaway one.
/// Artifact and list answers are not limited here; see the follow-up.
public enum AnswerLimits {
    public static let signIn = 256 * 1024
}

/// The delegate every product session is made with (`URLSession.quark`).
/// It refuses redirects per `RedirectPolicy` and, for the sign-in,
/// refresh and pairing fetches, stops reading an answer past its limit
/// instead of taking it all in first. `URLSession` keeps its delegate
/// strongly until the session is invalidated.
final class QuarkSessionDelegate: NSObject, URLSessionTaskDelegate, URLSessionDataDelegate {
    private let lock = NSLock()
    /// Tasks whose answer is being counted, with their limit and what
    /// has come so far, and where to hand it back.
    private var limited: [Int: (limit: Int, data: Data, response: URLResponse?, done: (Result<(Data, URLResponse), Error>) -> Void)] = [:]

    func registerLimited(_ task: URLSessionTask, limit: Int, done: @escaping (Result<(Data, URLResponse), Error>) -> Void) {
        lock.lock(); defer { lock.unlock() }
        limited[task.taskIdentifier] = (limit, Data(), nil, done)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        guard let from = task.originalRequest?.url, let to = request.url,
              !RedirectPolicy.isSensitive(task.originalRequest ?? request),
              RedirectPolicy.sameAddress(from, to) else {
            completionHandler(nil)
            return
        }
        completionHandler(request)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask,
                    didReceive response: URLResponse,
                    completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        lock.lock()
        if var entry = limited[dataTask.taskIdentifier] {
            entry.response = response
            limited[dataTask.taskIdentifier] = entry
        }
        lock.unlock()
        completionHandler(.allow)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        lock.lock()
        guard var entry = limited[dataTask.taskIdentifier] else { lock.unlock(); return }
        entry.data.append(data)
        let over = entry.data.count > entry.limit
        let done = over ? entry.done : nil
        if over { limited.removeValue(forKey: dataTask.taskIdentifier) }
        else { limited[dataTask.taskIdentifier] = entry }
        lock.unlock()
        if over {
            dataTask.cancel()
            done?(.failure(AnswerTooLargeError()))
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        lock.lock()
        let entry = limited.removeValue(forKey: task.taskIdentifier)
        lock.unlock()
        guard let entry else { return }
        if let error { entry.done(.failure(error)); return }
        guard let response = entry.response else {
            entry.done(.failure(URLError(.badServerResponse))); return
        }
        entry.done(.success((entry.data, response)))
    }
}

/// A `URLSession` with the redirect rule and no reply cache on disk.
/// Product code makes its sessions here, never with `URLSession.shared`
/// or a bare `URLSession(configuration:)`.
public func makeQuarkSession(protocolClasses: [AnyClass]? = nil) -> URLSession {
    let config = URLSessionConfiguration.ephemeral
    config.urlCache = nil
    if let protocolClasses { config.protocolClasses = protocolClasses }
    return URLSession(configuration: config, delegate: QuarkSessionDelegate(), delegateQueue: nil)
}

/// The fixed errors `quarkFetch` raises; each caller names its own.
struct RedirectRefusedError: Error {}
struct AnswerTooLargeError: Error {}

/// Whether `response` is a redirect that still arrived as an answer,
/// with a target. The delegate follows what is allowed, so one that
/// arrives here is refused with the fixed error, target unnamed.
func isRedirectAnswer(_ response: URLResponse) -> Bool {
    guard let http = response as? HTTPURLResponse,
          [301, 302, 303, 307, 308].contains(http.statusCode) else { return false }
    return http.value(forHTTPHeaderField: "location") != nil
}

/// One request through `session`, with a refused redirect as a fixed
/// error and no target address in it. Without a `limit` it is
/// `session.data(for:)`, so cancelling the Task ends the request. With
/// a `limit`, reading stops once the answer passes the limit, and
/// cancelling the Task cancels the data task.
func quarkFetch(session: URLSession, request: URLRequest, limit: Int? = nil,
                redirectError: @escaping () -> Error = { RedirectRefusedError() },
                tooLargeError: @escaping () -> Error = { AnswerTooLargeError() }) async throws -> (Data, URLResponse) {
    guard let limit else {
        // A cancelled task must not ask, on platforms whose
        // `data(for:)` does not check cancellation before starting.
        try Task.checkCancellation()
        let (data, response) = try await session.data(for: request)
        if isRedirectAnswer(response) { throw redirectError() }
        return (data, response)
    }
    guard let delegate = session.delegate as? QuarkSessionDelegate else {
        // No delegate to stop reading early: take the answer, then
        // refuse it if it passed the limit.
        let (data, response) = try await session.data(for: request)
        if isRedirectAnswer(response) { throw redirectError() }
        if data.count > limit { throw tooLargeError() }
        return (data, response)
    }
    // Written by the continuation and read by onCancel, on different
    // threads, at any time: the lock keeps a task set after the
    // cancelling from being missed, and remembers the cancelling so
    // such a task is cancelled at once.
    final class TaskBox: @unchecked Sendable {
        private let lock = NSLock()
        private var task: URLSessionDataTask?
        private var cancelled = false

        func set(_ task: URLSessionDataTask) {
            lock.lock()
            self.task = task
            let wasCancelled = cancelled
            lock.unlock()
            if wasCancelled { task.cancel() }
        }

        func cancel() {
            lock.lock()
            cancelled = true
            let task = self.task
            lock.unlock()
            task?.cancel()
        }
    }
    let box = TaskBox()
    return try await withTaskCancellationHandler {
        try await withCheckedThrowingContinuation { done in
            let task = session.dataTask(with: request)
            // Registered first: a task cancelled before `box.set` can
            // end at once, and only the delegate's entry hands the
            // continuation back.
            delegate.registerLimited(task, limit: limit) { result in
                switch result {
                case let .success(value):
                    if isRedirectAnswer(value.1) { done.resume(throwing: redirectError()) }
                    else { done.resume(returning: value) }
                case let .failure(error):
                    if error is AnswerTooLargeError { done.resume(throwing: tooLargeError()) }
                    else { done.resume(throwing: error) }
                }
            }
            // The box remembers a cancelling that came first, so a
            // task set now is cancelled at once by `set` itself.
            box.set(task)
            task.resume()
        }
    } onCancel: {
        box.cancel()
    }
}
