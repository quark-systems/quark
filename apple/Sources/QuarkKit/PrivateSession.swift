import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

extension URLSession {
    /// The session every Quark request uses. `URLSession.shared` keeps replies in a file
    /// under `~/Library/Caches`, and Quark Cloud's hold sign-in tokens; this one writes
    /// nothing to disk and caches nothing. Made by `makeQuarkSession`, so the redirect
    /// rule in `Redirects.swift` holds whichever default made it. One shared session:
    /// connections are reused, and `URLSession` keeps its delegate.
    public static let quark: URLSession = makeQuarkSession()
}

/// Deletes the reply cache versions of QuarkBar before `URLSession.quark` left in
/// `caches/<bundle>`, tokens included. Call it before anything makes a request.
public func dropReplyCache(
    caches: URL? = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first,
    bundle: String? = Bundle.main.bundleIdentifier
) {
    guard let caches, let bundle, !bundle.isEmpty else { return }
    let dir = caches.appendingPathComponent(bundle, isDirectory: true)
    for name in ["Cache.db", "Cache.db-wal", "Cache.db-shm", "Cache.db-journal", "fsCachedData"] {
        try? FileManager.default.removeItem(at: dir.appendingPathComponent(name))
    }
}
