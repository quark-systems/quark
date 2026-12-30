import XCTest
@testable import QuarkKit

final class QuarkAddressTests: XCTestCase {
    private func parse(_ typed: String) throws -> [String] { try QuarkAddress.parse(typed).map(\.absoluteString) }

    func testTakesAnAddressAsTheDesktopAppDoes() throws {
        XCTAssertEqual(try parse(" quark.example.com/ "), ["https://quark.example.com"])
        XCTAssertEqual(try parse("https://quark.example.com/one/?x=1#/p"), ["https://quark.example.com/one"])
        XCTAssertEqual(try parse("http://localhost:7380"), ["http://localhost:7380"])
        XCTAssertEqual(try parse("HTTP://Box.Tail1234.TS.NET:7381/"), ["http://box.tail1234.ts.net:7381"])
        XCTAssertEqual(URL(string: try parse("http://[::1]:7380").first!)?.port, 7380)
        // Neither was named: Tailscale serves both.
        XCTAssertEqual(try parse("box.tail1234.ts.net:7381"), ["https://box.tail1234.ts.net:7381", "http://box.tail1234.ts.net:7381"])
        for bad in ["http://quark.example.com", "http://ts.net", "http://tail1234.ts.net", "http://box.tail1234.ts.net.evil.com",
                    "http://boxts.net", "http://box", "http://100.100.1.2:7381"] {
            XCTAssertThrowsError(try parse(bad), bad) { XCTAssertEqual($0 as? QuarkAddress.Problem, .needsHTTPS, bad) }
        }
        for bad in ["", "ftp://quark.example.com", "https://me:pw@quark.example.com", "not an address"] {
            XCTAssertThrowsError(try parse(bad), bad) { XCTAssertEqual($0 as? QuarkAddress.Problem, .notAnAddress, bad) }
        }
    }

    private func signIns(_ web: FakeWeb) -> DeviceSignIns {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        return DeviceSignIns(store: ConnectionStore(dir: dir), secrets: FileSecrets(dir: dir), session: web.session)
    }

    private let health = #"{"status":"ok","version":"0.6.0","engine":"native","last_seq":4}"#

    func testFindsWhereAQuarkAnswers() async throws {
        let web = FakeWeb { [health] in $0.url.hasPrefix("https:") ? .fail(.cannotConnectToHost) : .json(health) }
        let found = try await QuarkAddress.find("box.tail1234.ts.net:7381", signIns: signIns(web))
        XCTAssertEqual(found.address.absoluteString, "http://box.tail1234.ts.net:7381")
        XCTAssertEqual(found.health.version, "0.6.0")
        XCTAssertNil(web.requests.last?.headers["authorization"])
    }

    func testARedirectOnTheSecondTryWinsOverNoAnswer() async {
        let web = FakeWeb { req in
            req.url.hasPrefix("https:") ? .fail(.cannotFindHost) : .redirect(to: "https://other.example:7381/")
        }
        do {
            _ = try await QuarkAddress.find("box.tail1234.ts.net:7381", signIns: signIns(web))
            XCTFail("find")
        } catch let problem as QuarkAddress.Problem {
            XCTAssertEqual(problem, .noAnswer("This address forwards to another one, and Quark doesn't follow that. Enter the final address."))
        } catch { XCTFail("unexpected \(error)") }
    }

    func testSaysWhatAnsweredInstead() async {
        func problem(_ answer: FakeWeb.Answer) async -> QuarkAddress.Problem? {
            let web = FakeWeb { _ in answer }
            do { _ = try await QuarkAddress.find("quark.example.com", signIns: signIns(web)) } catch { return error as? QuarkAddress.Problem }
            return nil
        }
        let page = await problem(.json("<html>"))
        XCTAssertEqual(page, .notQuark)
        let missing = await problem(.json("{}", 404))
        XCTAssertEqual(missing, .notQuark)
        let guarded = await problem(.json("{}", 401))
        XCTAssertEqual(guarded, .wantsSignIn)
        guard case .noAnswer = await problem(.fail(.cannotFindHost)) else { return XCTFail() }
    }
}
