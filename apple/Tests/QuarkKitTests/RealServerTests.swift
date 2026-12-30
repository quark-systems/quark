import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
#if canImport(Glibc)
import Glibc
#elseif canImport(Darwin)
import Darwin
#endif
import XCTest
@testable import QuarkKit

/// A small HTTP server on 127.0.0.1 with a free port, plain sockets.
/// The delegate's `willPerformHTTPRedirection` only runs against a real
/// server, so these tests use one; `URLProtocol` fakes never ask it.
final class LocalServer: @unchecked Sendable {
    struct Request: Sendable {
        var method: String
        var path: String
        var headers: [String: String]
        var body: Data
    }
    struct Response: Sendable {
        var status: Int
        var headers: [String: String]
        var body: Data
        var delay: TimeInterval = 0
        init(_ status: Int, _ body: String = "", _ headers: [String: String] = [:], delay: TimeInterval = 0) {
            self.status = status
            self.headers = headers
            self.body = Data(body.utf8)
            self.delay = delay
        }
    }

    private let handler: @Sendable (Request) -> Response
    private var listenFD: Int32 = -1
    private var thread: Thread?
    private let lock = NSLock()
    private var running = false
    private var recorded: [Request] = []
    private var closedEarly = false

    var port: Int
    var requests: [Request] { lock.lock(); defer { lock.unlock() }; return recorded }
    /// Set when a client went away while the server was still waiting
    /// to answer (a cancelled request), seen by peeking the socket.
    var sawClosedConnection: Bool { lock.lock(); defer { lock.unlock() }; return closedEarly }
    var url: URL { URL(string: "http://127.0.0.1:\(port)")! }

    init(_ handler: @escaping @Sendable (Request) -> Response) throws {
        self.handler = handler
        #if canImport(Glibc)
        let fd = socket(AF_INET, Int32(SOCK_STREAM.rawValue), 0)
        #else
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        #endif
        guard fd >= 0 else { throw URLError(.cannotConnectToHost) }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = 0
        // 127.0.0.1, in network byte order. `htonl` is a C macro on
        // Darwin and does not exist in Swift there.
        addr.sin_addr.s_addr = UInt32(0x7f00_0001).bigEndian
        let bound = withUnsafePointer(to: &addr) {
            bind(fd, UnsafeRawPointer($0).assumingMemoryBound(to: sockaddr.self), socklen_t(MemoryLayout<sockaddr_in>.size))
        }
        guard bound == 0 else { close(fd); throw URLError(.cannotConnectToHost) }
        var timeout = timeval(tv_sec: 0, tv_usec: 200_000)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))
        var boundAddr = sockaddr_in()
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        let gotName = withUnsafeMutablePointer(to: &boundAddr) { p in
            getsockname(fd, UnsafeMutableRawPointer(p).assumingMemoryBound(to: sockaddr.self), &len)
        }
        guard gotName == 0 else { close(fd); throw URLError(.cannotConnectToHost) }
        port = Int(UInt16(bigEndian: boundAddr.sin_port))
        guard listen(fd, Int32(16)) == 0 else { close(fd); throw URLError(.cannotConnectToHost) }
        listenFD = fd
        running = true
        let t = Thread { [weak self] in self?.serve() }
        thread = t
        t.start()
    }

    func stop() {
        lock.lock()
        let wasRunning = running
        running = false
        lock.unlock()
        guard wasRunning else { return }
        if listenFD >= 0 {
            #if canImport(Glibc)
            shutdown(listenFD, Int32(SHUT_RDWR))
            #else
            shutdown(listenFD, SHUT_RDWR)
            #endif
            close(listenFD); listenFD = -1
        }
        var waited = 0
        while thread?.isFinished == false, waited < 50 { Thread.sleep(forTimeInterval: 0.1); waited += 1 }
    }

    private func isRunning() -> Bool { lock.lock(); defer { lock.unlock() }; return running }

    private func serve() {
        while isRunning() {
            let client = accept(listenFD, nil, nil)
            guard client >= 0 else { continue }
            handle(client)
            close(client)
        }
    }

    private func handle(_ client: Int32) {
        #if canImport(Darwin)
        // Writing to a client that has gone away must not kill the
        // whole test process with SIGPIPE.
        var one: Int32 = 1
        setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        #endif
        // Read the head and body with a generous timeout: a slow
        // client may take a while between connecting and sending.
        // Accepted sockets inherit the listen socket's receive
        // timeout, so set this one first.
        var readTimeout = timeval(tv_sec: 5, tv_usec: 0)
        setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &readTimeout, socklen_t(MemoryLayout<timeval>.size))
        var data = Data()
        var buf = [UInt8](repeating: 0, count: 4096)
        while data.range(of: Data([0x0d, 0x0a, 0x0d, 0x0a])) == nil {
            let n = recv(client, &buf, buf.count, 0)
            guard n > 0 else { return }
            data.append(contentsOf: buf.prefix(n))
        }
        let head = String(decoding: data.prefix(data.range(of: Data([0x0d, 0x0a, 0x0d, 0x0a]))!.lowerBound), as: UTF8.self)
        let lines = head.components(separatedBy: "\r\n")
        guard let first = lines.first?.split(separator: " ").map(String.init), first.count >= 2 else { return }
        var headers: [String: String] = [:]
        for line in lines.dropFirst() {
            let parts = line.split(separator: ":", maxSplits: 1).map(String.init)
            if parts.count == 2 { headers[parts[0].trimmingCharacters(in: .whitespaces).lowercased()] = parts[1].trimmingCharacters(in: .whitespaces) }
        }
        var body = data.suffix(from: data.range(of: Data([0x0d, 0x0a, 0x0d, 0x0a]))!.upperBound)
        let want = Int(headers["content-length"] ?? "0") ?? 0
        while body.count < want {
            let n = recv(client, &buf, buf.count, 0)
            guard n > 0 else { break }
            body.append(contentsOf: buf.prefix(n))
        }
        let request = Request(method: first[0], path: first[1], headers: headers, body: Data(body.prefix(want)))
        lock.lock(); recorded.append(request); lock.unlock()
        let response = handler(request)
        // Wait in steps, peeking: a client that cancelled closes the
        // socket, and the server sees it instead of answering nobody.
        // Only now, with the head and body read, give the peek its
        // short timeout so it steps instead of blocking; a timeout
        // (peek returns -1) is not mistaken for a closed connection:
        // only 0 means closed.
        var peekTimeout = timeval(tv_sec: 0, tv_usec: 100_000)
        setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &peekTimeout, socklen_t(MemoryLayout<timeval>.size))
        var waited = 0.0
        while waited < response.delay {
            Thread.sleep(forTimeInterval: 0.1)
            waited += 0.1
            if !isRunning() { return }
            var peekBuf: UInt8 = 0
            if recv(client, &peekBuf, 1, Int32(MSG_PEEK)) == 0 {
                lock.lock(); closedEarly = true; lock.unlock()
                return
            }
        }
        var out = "HTTP/1.1 \(response.status) X\r\ncontent-length: \(response.body.count)\r\nconnection: close\r\n"
        for (k, v) in response.headers { out += "\(k): \(v)\r\n" }
        out += "\r\n"
        var outData = Data(out.utf8) + response.body
        #if canImport(Glibc)
        let flags = Int32(MSG_NOSIGNAL)
        #else
        let flags: Int32 = 0
        #endif
        // `send` may write only a part: keep going until all is out
        // or it fails.
        var sent = 0
        outData.withUnsafeBytes { ptr in
            while sent < outData.count {
                let n = send(client, ptr.baseAddress! + sent, outData.count - sent, flags)
                if n <= 0 { break }
                sent += n
            }
        }
    }
}

final class RealServerTests: XCTestCase {
    private let health = #"{"status":"ok","version":"0.6.0","engine":"native","last_seq":4}"#

    private func dir() -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("quark-real-\(UUID().uuidString)")
    }

    func testRedirectToAnotherPortIsRefused() async throws {
        let other = try LocalServer { _ in .init(200, self.health) }
        defer { other.stop() }
        let first = try LocalServer { _ in .init(302, "", ["location": "\(other.url)/v1/health"]) }
        defer { first.stop() }
        do { _ = try await QuarkClient(base: first.url).health(); XCTFail("health") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(other.requests.count, 0, "the second server must never be asked")
        XCTAssertEqual(first.requests.count, 1)
    }

    func testRedirectOnTheSameAddressIsFollowed() async throws {
        let server = try LocalServer { req in
            req.path.contains("again") ? .init(200, self.health) : .init(302, "", ["location": "/v1/health?again=1"])
        }
        defer { server.stop() }
        let got = try await QuarkClient(base: server.url).health()
        XCTAssertEqual(got.version, "0.6.0")
        XCTAssertEqual(server.requests.count, 2)
    }

    func testRedirectWithABearerIsRefused() async throws {
        let server = try LocalServer { _ in .init(302, "", ["location": "/v1/health?again=1"]) }
        defer { server.stop() }
        let client = QuarkClient(base: server.url, bearer: { "fake-token" })
        do { _ = try await client.health(); XCTFail("health") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(server.requests.count, 1)
    }

    func testRefreshRedirectIsRefused() async throws {
        let d = dir()
        let other = try LocalServer { _ in .init(200, #"{"refresh_token":"rt","access_token":"at","expires_in":900}"#) }
        defer { other.stop() }
        let first = try LocalServer { _ in .init(302, "", ["location": "\(other.url)/v1/auth/refresh"]) }
        defer { first.stop() }
        let control = first.url.absoluteString
        try FileSecrets(dir: d).set(ConnectionStore.cloudAccount(control), "rt_fake")
        let cloud = QuarkCloud(store: ConnectionStore(dir: d), secrets: FileSecrets(dir: d))
        do { _ = try await cloud.sessionToken(control); XCTFail("refresh") }
        catch { XCTAssertEqual(error as? CloudError, .redirectRefused) }
        XCTAssertEqual(other.requests.count, 0)
    }

    func testPairingRedirect307WithABodyIsRefused() async throws {
        let other = try LocalServer { _ in .init(200, #"{"token":"fake"}"#) }
        defer { other.stop() }
        let first = try LocalServer { _ in .init(307, "", ["location": "\(other.url)/v1/paired-devices/pair"]) }
        defer { first.stop() }
        let d = dir()
        let signIns = DeviceSignIns(store: ConnectionStore(dir: d), secrets: FileSecrets(dir: d))
        do { try await signIns.pair(first.url, code: "fake-code", name: "Test", kind: "phone"); XCTFail("pair") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(other.requests.count, 0)
        XCTAssertEqual(first.requests.first?.body.isEmpty, false, "the 307 carried the code")
    }

    func testPairingUnderAPathPrefixIsStillSensitive() async throws {
        let other = try LocalServer { _ in .init(200, #"{"token":"fake"}"#) }
        defer { other.stop() }
        let first = try LocalServer { req in
            req.path == "/quark/v1/paired-devices/pair" ? .init(302, "", ["location": "\(other.url)/quark/v1/paired-devices/pair"]) : .init(404)
        }
        defer { first.stop() }
        let d = dir()
        let signIns = DeviceSignIns(store: ConnectionStore(dir: d), secrets: FileSecrets(dir: d))
        do { try await signIns.pair(first.url.appendingPathComponent("quark"), code: "fake-code", name: "Test", kind: "phone"); XCTFail("pair") }
        catch { XCTAssertEqual(error as? QuarkError, .redirectRefused) }
        XCTAssertEqual(other.requests.count, 0)
    }

    /// Cancelling must end the request in under 2 s while the server
    /// would otherwise wait 20 s: the elapsed time is measured from
    /// the cancel, and the server must see the connection closed.
    private func assertCancelledPromptly(_ server: LocalServer, _ task: Task<Void, Never>) async {
        try? await Task.sleep(nanoseconds: 200_000_000)
        let start = Date()
        task.cancel()
        await task.value
        XCTAssertLessThan(Date().timeIntervalSince(start), 2)
        let deadline = Date().addingTimeInterval(2)
        while !server.sawClosedConnection && Date() < deadline {
            try? await Task.sleep(nanoseconds: 100_000_000)
        }
        XCTAssertTrue(server.sawClosedConnection, "the server should see the connection closed")
    }

    func testCancellingAPlainRequestEndsItPromptly() async throws {
        let server = try LocalServer { _ in .init(200, self.health, delay: 20) }
        defer { server.stop() }
        let task = Task { _ = try? await QuarkClient(base: server.url).health() }
        await assertCancelledPromptly(server, task)
    }

    func testCancellingALimitedRequestEndsItPromptly() async throws {
        let server = try LocalServer { _ in .init(200, #"{"refresh_token":"rt","access_token":"at","expires_in":900}"#, delay: 20) }
        defer { server.stop() }
        let cloud = QuarkCloud(store: ConnectionStore(dir: dir()), secrets: FileSecrets(dir: dir()))
        let signIn = try CloudSignIn(address: server.url.absoluteString)
        let task = Task { _ = try? await cloud.finish(signIn, callback: URL(string: "quark://signed-in?state=\(signIn.state)&code=fake")!) }
        await assertCancelledPromptly(server, task)
    }

    /// Holds a task at the gate until the test cancels it, so the
    /// request only starts on an already-cancelled task.
    /// Remembers being opened: an `open()` before `wait()` is not lost.
    final class Gate: @unchecked Sendable {
        private let lock = NSLock()
        private var cont: CheckedContinuation<Void, Never>?
        private var opened = false
        func wait() async {
            await withCheckedContinuation { c in
                lock.lock()
                if opened { lock.unlock(); c.resume(); return }
                cont = c
                lock.unlock()
            }
        }
        func open() {
            lock.lock(); opened = true; let c = cont; cont = nil; lock.unlock()
            c?.resume()
        }
    }

    func testCancellingBeforeAPlainRequestStartsAsksNothing() async throws {
        let server = try LocalServer { _ in .init(200, self.health) }
        defer { server.stop() }
        let gate = Gate()
        let task = Task { await gate.wait(); _ = try? await QuarkClient(base: server.url).health() }
        task.cancel()
        gate.open()
        await task.value
        XCTAssertEqual(server.requests.count, 0, "a cancelled task must not ask")
    }

    func testCancellingBeforeALimitedRequestStartsAsksNothing() async throws {
        let server = try LocalServer { _ in .init(200, #"{"refresh_token":"rt","access_token":"at","expires_in":900}"#) }
        defer { server.stop() }
        let gate = Gate()
        let task = Task {
            await gate.wait()
            var req = URLRequest(url: server.url.appendingPathComponent("v1/auth/refresh"))
            req.httpMethod = "POST"
            _ = try? await quarkFetch(session: makeQuarkSession(), request: req, limit: AnswerLimits.signIn)
        }
        task.cancel()
        gate.open()
        await task.value
        XCTAssertEqual(server.requests.count, 0, "a cancelled task must not ask")
    }

    /// Ends the waiting after 5 s with a failure naming the
    /// iteration, without waiting for the loser: a task group would
    /// wait for all its children.
    private func bounded(_ i: Int, _ body: @escaping () async -> Void) async {
        final class Done: @unchecked Sendable {
            private let lock = NSLock()
            private var isSet = false
            func set() { lock.lock(); isSet = true; lock.unlock() }
            func check() -> Bool { lock.lock(); defer { lock.unlock() }; return isSet }
        }
        let done = Done()
        let task = Task { await body(); done.set() }
        let start = Date()
        while !done.check() && Date().timeIntervalSince(start) < 5 {
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
        if !done.check() {
            task.cancel()
            XCTFail("iteration \(i) did not end within 5 s")
        }
    }

    /// Cancelling a limited request before it starts, and at the
    /// moment it starts, must end it at once, every time: the data
    /// task is registered before the box takes it, so an early end
    /// still hands the continuation back.
    func testCancellingALimitedRequestAroundItsStartEndsPromptly() async throws {
        let server = try LocalServer { _ in .init(200, #"{"refresh_token":"rt","access_token":"at","expires_in":900}"#, delay: 20) }
        defer { server.stop() }
        var req = URLRequest(url: server.url.appendingPathComponent("v1/auth/refresh"))
        req.httpMethod = "POST"
        for i in 0..<200 {
            await bounded(i) {
                if i % 2 == 0 {
                    // Cancelled before the request is made.
                    let gate = Gate()
                    let inner = Task { await gate.wait(); _ = try? await quarkFetch(session: makeQuarkSession(), request: req, limit: AnswerLimits.signIn) }
                    inner.cancel()
                    gate.open()
                    await inner.value
                } else {
                    // Cancelled at the moment it starts.
                    let inner = Task { _ = try? await quarkFetch(session: makeQuarkSession(), request: req, limit: AnswerLimits.signIn) }
                    if i % 3 == 1 { try? await Task.sleep(nanoseconds: 1_000_000) }
                    else if i % 3 == 2 { try? await Task.sleep(nanoseconds: 2_000_000) }
                    inner.cancel()
                    await inner.value
                }
            }
        }
    }

    func testALimitIsCheckedAfterwardsWithoutADelegate() async throws {
        let big = #"{"refresh_token":"rt","access_token":"at","expires_in":900,"pad":"\#(String(repeating: "z", count: AnswerLimits.signIn + 1))"}"#
        let server = try LocalServer { _ in .init(200, big) }
        defer { server.stop() }
        let config = URLSessionConfiguration.ephemeral
        let cloud = QuarkCloud(store: ConnectionStore(dir: dir()), secrets: FileSecrets(dir: dir()), session: URLSession(configuration: config))
        let signIn = try CloudSignIn(address: server.url.absoluteString)
        do {
            try await cloud.finish(signIn, callback: URL(string: "quark://signed-in?state=\(signIn.state)&code=fake")!)
            XCTFail("finish")
        } catch { XCTAssertEqual(error as? CloudError, .answerTooLarge) }
    }
}
