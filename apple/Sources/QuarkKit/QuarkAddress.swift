import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// The address of a Quark someone runs themselves, reached without Quark Cloud: what the
/// desktop app adds as "Another address" (app/src/connections.ts, `parseAddress`).
public enum QuarkAddress {
    public enum Problem: Error, Equatable, LocalizedError {
        case notAnAddress
        case needsHTTPS
        case notQuark
        /// It signs devices in with a code (`DeviceSignIns`).
        case needsCode(URL)
        /// Something in front of it asks who is calling.
        case wantsSignIn
        case noAnswer(String)

        public var errorDescription: String? {
            switch self {
            case .notAnAddress: return "Enter the address of your Quark, such as https://quark.example.com."
            case .needsHTTPS: return "Use https:// here. Over Tailscale, http:// works with the machine's full name, ending in .ts.net."
            case .notQuark: return "Something other than Quark answered. If this is a Quark Cloud, choose Quark Cloud above."
            case .needsCode: return "This Quark asks for a code to sign in."
            case .wantsSignIn: return "That address asks for a sign-in this app can't give."
            case let .noAnswer(why): return why
            }
        }
    }

    /// Whether `host` is a machine's full name on a Tailscale network,
    /// `<machine>.<tailnet>.ts.net`. Tailscale encrypts what goes there, so plain http is safe.
    /// Its short name or 100.x address can't be told from another network's, so those don't count.
    public static func isOnTailnet(_ host: String) -> Bool {
        let parts = host.lowercased().split(separator: ".", omittingEmptySubsequences: false)
        return parts.count == 4 && parts.suffix(2) == ["ts", "net"] && !parts.contains("")
    }

    /// The addresses `typed` may mean, the likeliest first. Plain http is only for this
    /// device and a Tailscale name.
    public static func parse(_ typed: String) throws -> [URL] {
        let text = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { throw Problem.notAnAddress }
        guard text.contains("://") else {
            let url = try one("https://" + text)
            // Tailscale serves either, and people leave out which.
            return isOnTailnet(url.host ?? "") ? [url, try one("http://" + text)] : [url]
        }
        return [try one(text)]
    }

    /// An address Quark Cloud named for a Cluster, checked as a typed one
    /// is, but with no Tailscale exception: plain http only on this
    /// machine, https elsewhere, and no name or password in it. Nil when
    /// it fails; the caller shows it as unusable and sends nothing there.
    public static func cloudAddress(_ text: String) -> URL? {
        try? one(text, allowTailnet: false)
    }

    private static func one(_ text: String, allowTailnet: Bool = true) throws -> URL {
        guard var c = URLComponents(string: text), let scheme = c.scheme?.lowercased(), let host = c.host?.lowercased(), !host.isEmpty,
              c.user == nil, c.password == nil, scheme == "https" || scheme == "http" else { throw Problem.notAnAddress }
        // Foundation has returned both "::1" and "[::1]" for the host.
        let isHere = host == "localhost" || host.hasSuffix(".localhost") || host == "127.0.0.1" || host == "::1" || host == "[::1]"
        guard scheme == "https" || isHere || (allowTailnet && isOnTailnet(host)) else { throw Problem.needsHTTPS }
        c.scheme = scheme
        c.host = host
        c.query = nil
        c.fragment = nil
        while c.path.hasSuffix("/") { c.path.removeLast() }
        guard let url = c.url else { throw Problem.notAnAddress }
        return url
    }

    /// The address in `typed` where a Quark answers, and what it said.
    public static func find(_ typed: String, signIns: DeviceSignIns) async throws -> (address: URL, health: Health) {
        var problem: Problem?
        for url in try parse(typed) {
            do {
                return (url, try await signIns.client(url).health(timeout: 10))
            } catch QuarkError.needsCode {
                throw Problem.needsCode(url)
            } catch let QuarkError.status(code, _) {
                problem = code == 401 || code == 403 ? .wantsSignIn : .notQuark
            } catch QuarkError.redirectRefused {
                // Always: a redirect on the last try says more than a
                // plain "no answer" left by an earlier try.
                problem = .noAnswer(QuarkError.redirectRefused.localizedDescription)
            } catch is DecodingError {
                problem = .notQuark
            } catch {
                try Task.checkCancellation()
                // What answered on one says more than what did not on the other.
                if problem == nil { problem = .noAnswer(error.localizedDescription) }
            }
        }
        throw problem ?? .notAnAddress
    }
}
