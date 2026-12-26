import Foundation

/// One running copy of QuarkBar. Copies share a bundle id but not a path (the one inside
/// Quark.app, a build from source in mac/dist), so macOS runs them side by side: it only
/// folds a second launch into the running app when both are the same bundle.
public struct BarInstance: Equatable {
    public var pid: Int32
    /// CFBundleVersion, which grows with every build (mac/scripts/package.sh).
    public var build: Int
    public var launched: Date?

    public init(pid: Int32, build: Int, launched: Date?) {
        self.pid = pid
        self.build = build
        self.launched = launched
    }

    /// Whether this copy stays when both run: the newer build, then the one that was
    /// running first. Never true both ways, so two copies opened at the same moment (two
    /// login items) don't both quit.
    public func outranks(_ other: BarInstance) -> Bool {
        if build != other.build { return build > other.build }
        let mine = launched ?? .distantPast, theirs = other.launched ?? .distantPast
        if mine != theirs { return mine < theirs }
        return pid < other.pid
    }
}
