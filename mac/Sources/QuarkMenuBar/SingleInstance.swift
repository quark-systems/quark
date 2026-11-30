import AppKit
import QuarkKit

/// Keeps one QuarkBar running per login. A second copy starts when Quark.app opens the
/// QuarkBar inside it, or when a notification is clicked (macOS brings the installed copy
/// to the front), while a build from source runs.
@MainActor
enum SingleInstance {
    /// False when this copy should quit because another one stays. Otherwise asks the
    /// copies this one outranks to quit, and returns true.
    static func claim() -> Bool {
        // `swift run` has no bundle id: nothing to compare, and it runs beside the app.
        guard let id = Bundle.main.bundleIdentifier else { return true }
        let me = instance(of: .current)
        let others = NSRunningApplication.runningApplications(withBundleIdentifier: id)
            .filter { $0.processIdentifier != me.pid && !$0.isTerminated }
        if let stays = others.first(where: { instance(of: $0).outranks(me) }) {
            NSLog("QuarkBar is already running from %@; quitting", stays.bundleURL?.path ?? "another app")
            return false
        }
        for other in others { quit(other) }
        return true
    }

    private static func instance(of app: NSRunningApplication) -> BarInstance {
        let info = app.bundleURL.map { $0.appendingPathComponent("Contents/Info.plist") }
            .flatMap { NSDictionary(contentsOf: $0) }
        // Our own build comes from the running bundle: the one on disk may have been replaced.
        let version = app == .current ? Bundle.main.infoDictionary?["CFBundleVersion"] : info?["CFBundleVersion"]
        let build = (version as? String).flatMap(Int.init) ?? 0
        return BarInstance(pid: app.processIdentifier, build: build, launched: app.launchDate)
    }

    private static func quit(_ app: NSRunningApplication) {
        NSLog("quitting the older QuarkBar at %@", app.bundleURL?.path ?? "?")
        app.terminate()
        Task {
            try? await Task.sleep(nanoseconds: 3_000_000_000)
            if !app.isTerminated { app.forceTerminate() }
        }
    }
}
