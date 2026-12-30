import Foundation

/// Whose key a notification was sealed to: one Quark Cloud address, or one Quark
/// at its own address. A Quark Cloud's organizations share one key per address,
/// because the server keeps one device per sign-in while the app has one home
/// per organization. The app hands this to the notification extension through
/// the Keychain, never through the sealed text.
public struct PushSignIn: Hashable, Codable, Sendable, CustomStringConvertible {
    public var id: String

    public init(id: String) { self.id = id }

    public static func cloud(control: String) -> PushSignIn { PushSignIn(id: "cloud:\(control)") }

    public static func direct(control: String) -> PushSignIn { PushSignIn(id: "daemon:\(control)") }

    public var isCloud: Bool { id.hasPrefix("cloud:") }

    /// The address it is for: the Quark Cloud's, or the Quark's own.
    public var control: String { String(id.split(separator: ":", maxSplits: 1).last ?? "") }

    public var description: String { id }
}

/// The rules of the switch-over and of taking notifications away, without the
/// Keychain or the notification centre, so they can be tested anywhere.
public enum PushCleanup {
    /// Whether a direct Quark's answer says its registration is finished:
    /// 401 (including a sign-in it no longer knows), 403, 404 and 405. The
    /// server replaced what it held or keeps nothing for this device; a
    /// registration that only failed there is not this. Everything else,
    /// including 500, 501 and 503, is still out of reach.
    public static func isFinalAnswer(status: Int) -> Bool {
        switch status {
        case 401, 403, 404, 405: return true
        default: return false
        }
    }
    /// Keys kept for sign-ins no home uses any more.
    public static func unusedKeys(known: [PushSignIn], used: Set<PushSignIn>) -> [PushSignIn] {
        var seen = Set<PushSignIn>()
        return known.filter { !used.contains($0) && seen.insert($0).inserted }
    }

    /// Sign-ins to forget: removed ones no remaining home uses. A Quark Cloud
    /// key survives while another organization of that address remains.
    public static func signInsToForget(removed: [PushSignIn], remaining: [PushSignIn]) -> [PushSignIn] {
        var seen = Set<PushSignIn>()
        let remaining = Set(remaining)
        return removed.filter { !remaining.contains($0) && seen.insert($0).inserted }
    }

    /// Whether the old shared key may go: only once homes were read, and every
    /// sign-in they use has registered with its own key. With no homes left it
    /// goes too, once homes were read.
    public static func legacyMayGo(isLoaded: Bool, used: Set<PushSignIn>, registered: Set<PushSignIn>) -> Bool {
        guard isLoaded else { return false }
        return used.isEmpty || used.isSubset(of: registered)
    }

    /// Whether a delivered notification belongs to the sign-in being cleaned.
    /// When every home is gone, all of them go; otherwise a notification
    /// without a sign-in goes only if its Project was one the removed home
    /// knew, since the old key named no sign-in.
    public static func removalMatches(signIn: PushSignIn?, project: String, removed: Set<PushSignIn>,
                                      knownProjects: Set<String>, allGone: Bool) -> Bool {
        if allGone { return true }
        if let signIn { return removed.contains(signIn) }
        return knownProjects.contains(project)
    }

    /// The identifier of an "unsent" notice, naming its sign-in so two
    /// sign-ins about the same decision or Project do not replace each other.
    public static func unsentIdentifier(id: String?, project: String, signIn: PushSignIn?) -> String {
        "unsent-\(signIn?.id ?? "legacy")-\(id ?? project)"
    }

    /// Whether `keep` takes this delivered decision away: same Project and
    /// the decision no longer open, and the same sign-in. A delivered note
    /// without a sign-in (sealed to the old shared key) goes away as before:
    /// taking one away is harmless, answering is what needs the sign-in.
    public static func keepMatches(signIn: PushSignIn?, asked: PushSignIn, project: String, projects: Set<String>,
                                   id: String, open: Set<String>) -> Bool {
        (signIn == nil || signIn == asked) && projects.contains(project) && !open.contains(id)
    }

    /// Whether a silent clear takes this delivered notification away: same id,
    /// and, when the delivered one has a sign-in, only when the clear was
    /// opened with that sign-in's key. A delivered note without a sign-in
    /// goes by id, whichever key opened the clear.
    public static func clearedMatches(signIn: PushSignIn?, openedWith: PushSignIn?, id: String?, openedId: String) -> Bool {
        (signIn == nil || signIn == openedWith) && id == openedId
    }

    /// The shown connection after waiting for the network: it must still be
    /// the asked sign-in. A nil ask (widgets, old notifications) keeps the
    /// Project-only behaviour.
    public static func shownMatches(liveSignIn: PushSignIn?, asked: PushSignIn?) -> Bool {
        asked == nil || liveSignIn == asked
    }

    /// What to ask Apple about remote notifications: nothing before `start()`;
    /// ask when homes could not be read yet (a locked phone) or when they
    /// were read, there are connections, and Apple has not been asked this
    /// launch; switch off when homes were read and no connection is left;
    /// nothing otherwise.
    public enum RemoteAction: Sendable {
        case ask, switchOff, nothing
    }

    public static func remoteAction(isStarted: Bool, isLoaded: Bool, hasHomes: Bool, hasAsked: Bool) -> RemoteAction {
        // Before `start()` the app may not have a `UIApplication` yet: ask
        // and switch off only once it has run.
        guard isStarted else { return .nothing }
        if isLoaded && !hasHomes { return .switchOff }
        if hasAsked { return .nothing }
        return .ask
    }
}

/// What registering one sign-in came back with.
public enum RegistrationOutcome: Sendable {
    case registered
    /// It answered, but sends none. Still registered: it replaced what it held.
    case finalAnswer
    /// Out of reach, or a temporary answer. The old key keeps waiting.
    case unreachable
}

/// Registers each sign-in with its own key, one pass at a time. Everything it
/// needs comes in as closures, so the pass can be tested without the Keychain
/// or the network: `signIns` is the current homes', `knownKeys` every key
/// saved, `register` tells one sign-in, `forgetKey` deletes one key,
/// `forgetLegacy` deletes the old shared key, and `isLoaded` says homes were
/// read.
@MainActor
public final class PushRegistration {
    private let signIns: @MainActor () -> [PushSignIn]
    private let knownKeys: @MainActor () -> [PushSignIn]
    private let register: @MainActor (PushSignIn) async -> RegistrationOutcome
    private let forgetKey: @MainActor (PushSignIn) -> Void
    private let forgetLegacy: @MainActor () -> Void
    private let isLoaded: @MainActor () -> Bool

    private var running = false
    private var runAgain = false
    public private(set) var registered: Set<PushSignIn> = []

    public init(signIns: @escaping @MainActor () -> [PushSignIn], knownKeys: @escaping @MainActor () -> [PushSignIn],
                register: @escaping @MainActor (PushSignIn) async -> RegistrationOutcome,
                forgetKey: @escaping @MainActor (PushSignIn) -> Void, forgetLegacy: @escaping @MainActor () -> Void,
                isLoaded: @escaping @MainActor () -> Bool) {
        self.signIns = signIns
        self.knownKeys = knownKeys
        self.register = register
        self.forgetKey = forgetKey
        self.forgetLegacy = forgetLegacy
        self.isLoaded = isLoaded
    }

    /// One pass at a time: a call during a pass asks for one more pass.
    public func run() async {
        if running { runAgain = true; return }
        running = true
        defer { running = false }
        repeat {
            runAgain = false
            await pass()
        } while runAgain
    }

    private func pass() async {
        // Each sign-in once, in a fixed order, however many homes use it.
        for signIn in Set(signIns()).sorted(by: { $0.id < $1.id }) {
            // A pass that began before a removal must not make the deleted
            // key again.
            guard signIns().contains(signIn) else { continue }
            let outcome = await register(signIn)
            // Removed while registering: not registered, or the old key
            // could go too early when it signs in again.
            guard signIns().contains(signIn) else { continue }
            switch outcome {
            case .registered, .finalAnswer: registered.insert(signIn)
            case .unreachable: registered.remove(signIn)
            }
        }
        cleanUp()
    }

    /// Deletes keys no home uses, and the old shared key once every sign-in
    /// has registered with its own. Never while homes could not be read.
    public func cleanUp() {
        guard isLoaded() else { return }
        let used = Set(signIns())
        for signIn in PushCleanup.unusedKeys(known: knownKeys(), used: used) {
            forgetKey(signIn)
            registered.remove(signIn)
        }
        if PushCleanup.legacyMayGo(isLoaded: true, used: used, registered: registered) {
            forgetLegacy()
        }
    }

    /// A sign-in ended: its key goes now, and the next pass makes a new one
    /// only if a home still uses the sign-in.
    public func forget(_ signIn: PushSignIn) {
        forgetKey(signIn)
        registered.remove(signIn)
    }
}
