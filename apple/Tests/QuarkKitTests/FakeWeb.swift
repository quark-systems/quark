import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
@testable import QuarkKit

/// Answers a session's requests from a closure and keeps what was asked.
final class FakeWeb: @unchecked Sendable {
    struct Request {
        var method: String
        var url: String
        var path: String
        var headers: [String: String]
        var body: Data
        var json: [String: Any] { (try? JSONSerialization.jsonObject(with: body) as? [String: Any]) ?? [:] }
    }

    enum Answer {
        case json(String, Int = 200, [String: String] = [:])
        case fail(URLError.Code)
        /// A 3xx answer pointing at `to`, handed over as an ordinary
        /// answer: a `URLProtocol` fake never asks the session's
        /// redirect delegate, so the fetch refuses it. Real servers
        /// exercise the delegate (RealServerTests).
        case redirect(to: String, status: Int = 302)
    }

    private static let lock = NSLock()
    /// The one made last: tests run one at a time.
    nonisolated(unsafe) private static var current: FakeWeb?

    let session: URLSession
    private let answer: (Request) -> Answer
    private var seen: [Request] = []
    var requests: [Request] { Self.lock.lock(); defer { Self.lock.unlock() }; return seen }

    init(_ answer: @escaping (Request) -> Answer) {
        self.answer = answer
        session = makeQuarkSession(protocolClasses: [Wire.self])
        Self.lock.lock()
        Self.current = self
        Self.lock.unlock()
    }

    final class Wire: URLProtocol {
        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func stopLoading() {}

        override func startLoading() {
            var body = request.httpBody ?? Data()
            if let stream = request.httpBodyStream {
                stream.open()
                var buf = [UInt8](repeating: 0, count: 4096)
                while case let n = stream.read(&buf, maxLength: buf.count), n > 0 { body.append(buf, count: n) }
                stream.close()
            }
            let headers = Dictionary((request.allHTTPHeaderFields ?? [:]).map { ($0.key.lowercased(), $0.value) }, uniquingKeysWith: { $1 })
            let req = Request(method: request.httpMethod ?? "", url: request.url!.absoluteString, path: request.url!.path, headers: headers, body: body)
            FakeWeb.lock.lock()
            let web = FakeWeb.current
            web?.seen.append(req)
            FakeWeb.lock.unlock()
            switch web?.answer(req) ?? .fail(.cannotFindHost) {
            case let .json(text, status, extra):
                let r = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: extra.merging(["content-type": "application/json"]) { a, _ in a })!
                client?.urlProtocol(self, didReceive: r, cacheStoragePolicy: .notAllowed)
                client?.urlProtocol(self, didLoad: Data(text.utf8))
                client?.urlProtocolDidFinishLoading(self)
            case let .fail(code):
                client?.urlProtocol(self, didFailWithError: URLError(code))
            case let .redirect(to, status):
                let r = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: ["location": to])!
                client?.urlProtocol(self, didReceive: r, cacheStoragePolicy: .notAllowed)
                client?.urlProtocolDidFinishLoading(self)
            }
        }
    }
}
