import Observation
import QuarkKit
import UIKit
import UserNotifications
import WidgetKit

/// Notifications on this device: asking for them, having each Quark send them, and
/// doing what their buttons say.
@MainActor
@Observable
final class Notifications: NSObject {
    /// Whether to offer them: a Quark here sends them, and the person has not been asked.
    private(set) var isOffered = false

    @ObservationIgnored weak var model: AppModel?
    @ObservationIgnored private var token: Data?
    /// The sign-ins that send, worked out anew each pass; `sends` asks whether
    /// one of the current ones is among them.
    @ObservationIgnored private var sendingSignIns: Set<PushSignIn> = []
    /// The Quark Clouds asked to notify this device since the app started.
    /// One that was out of reach is asked when its connection is next read.
    @ObservationIgnored private var askedCloud: Set<String> = []
    @ObservationIgnored private var sends = false
    @ObservationIgnored private var hasAsked = false
    @ObservationIgnored private var started = false
    /// Stand-ins for the two `UIApplication` calls, for tests: a model is made
    /// before `start()` runs, and tests count what would have been asked.
    @ObservationIgnored static var askOverride: (() -> Void)?
    @ObservationIgnored static var switchOffOverride: (() -> Void)?
    @ObservationIgnored private let center = UNUserNotificationCenter.current()
    @ObservationIgnored private lazy var registration = PushRegistration(
        signIns: { [weak self] in self?.model?.homes.map(\.signIn) ?? [] },
        knownKeys: { PushKey.signIns() },
        register: { [weak self] signIn in await self?.registerOne(signIn) ?? .unreachable },
        forgetKey: { PushKey.forget(for: $0) },
        forgetLegacy: { PushKey.forgetLegacy() },
        isLoaded: { [weak self] in self?.model?.isLoaded ?? false })
    private static let declined = "notifications-declined"

    #if DEBUG
    private let isSandbox = true
    #else
    private let isSandbox = false
    #endif

    /// Asks Apple where to reach this device, which shows the person nothing.
    func start() {
        started = true
        center.delegate = self
        syncRemoteRegistration()
    }

    /// Asks Apple, switches off, or does nothing, as `PushCleanup.remoteAction`
    /// says for what was read and whether Apple was already asked. Before
    /// `start()` it does nothing, so no `UIApplication.shared` is reached
    /// from making the model.
    func syncRemoteRegistration() {
        switch PushCleanup.remoteAction(isStarted: started, isLoaded: model?.isLoaded ?? false,
                                        hasHomes: !(model?.homes.isEmpty ?? true), hasAsked: hasAsked) {
        case .ask: askApple()
        case .switchOff:
            token = nil
            hasAsked = false
            if let switchOff = Self.switchOffOverride { switchOff() } else {
                UIApplication.shared.unregisterForRemoteNotifications()
            }
        case .nothing: break
        }
    }

    /// A connection was added: ask Apple again, so it hands this device a token.
    /// Holds to `start()` too: before it, the decision is made then instead.
    func registerAgain() {
        guard started else { return }
        askApple()
    }

    private func askApple() {
        hasAsked = true
        if let ask = Self.askOverride { ask() } else {
            UIApplication.shared.registerForRemoteNotifications()
        }
    }

    func reached(at token: Data) {
        self.token = token
        Task { await register() }
    }

    /// Tells every Quark Cloud signed in to, and every Quark at its own address, where this device is. Safe to
    /// repeat. One pass at a time: a call during a pass asks for one more pass.
    func register() async {
        guard let model, token != nil else { return }
        await registration.run()
        sends = !sendingSignIns.isDisjoint(with: Set(model.homes.map(\.signIn)))
        await look()
    }

    /// Whether this Quark Cloud has been asked since the app started.
    func askedCloud(_ control: String) -> Bool { askedCloud.contains(control) }

    /// One sign-in, with its own key. A Keychain failure makes no key and
    /// counts as unreachable, so a later pass tries again.
    private func registerOne(_ signIn: PushSignIn) async -> RegistrationOutcome {
        guard let token, let model else { return .unreachable }
        // Held: a sign-in at this address is in progress. Register nothing
        // there, and leave what was asked and what sends as they are, so
        // the key is not deleted either.
        if signIn.isCloud, model.heldAddresses.contains(signIn.control) { return .unreachable }
        guard let key = try? PushKey.own(for: signIn) else { return .unreachable }
        if signIn.isCloud {
            guard let registered = try? await model.registerCloud(control: signIn.control, token: token, sandbox: isSandbox, key: key.publicKey) else {
                askedCloud.remove(signIn.control)
                sendingSignIns.remove(signIn)
                return .unreachable
            }
            askedCloud.insert(signIn.control)
            if registered { sendingSignIns.insert(signIn) } else { sendingSignIns.remove(signIn) }
            return .registered
        }
        var outcome: RegistrationOutcome = .unreachable
        for home in model.homes where home.signIn == signIn {
            guard model.homes.contains(where: { $0.id == home.id }) else { continue }
            switch await model.registerDirect(home: home, token: token, sandbox: isSandbox, key: key.publicKey) {
            case let .registered(registeredSends):
                if registeredSends { sendingSignIns.insert(signIn) } else { sendingSignIns.remove(signIn) }
                outcome = .registered
            case .finalAnswer:
                sendingSignIns.remove(signIn)
                outcome = outcome == .registered ? outcome : .finalAnswer
            case .unreachable: sendingSignIns.remove(signIn)
            }
        }
        return outcome
    }

    /// Deletes keys no home uses, and the old shared key once every sign-in
    /// has registered with its own. Never while homes could not be read.
    func cleanUpKeys() { registration.cleanUp() }

    /// A sign-in whose key must not carry over: another person at the same
    /// Quark Cloud address. The key goes now; the next registration makes a
    /// new one, and its delivered notifications go with it, as do unsigned
    /// ones whose Project the replaced homes knew.
    func replaceSignIn(_ signIn: PushSignIn, knownProjects: Set<String>) {
        registration.forget(signIn)
        removeDelivered { userInfo in
            guard let note = PushNote(userInfo: userInfo) else { return false }
            return PushCleanup.removalMatches(signIn: PushNote.signIn(in: userInfo), project: note.project,
                                              removed: [signIn], knownProjects: knownProjects, allGone: false)
        }
    }

    /// A sign-in ended on this device: its key goes, and its delivered
    /// notifications with it, with no network. With no homes left, the old
    /// shared key and every delivered notification go too.
    func forgot(removed: [PushSignIn], remaining: [PushSignIn], knownProjects: Set<String>, isLoaded: Bool) {
        let gone = PushCleanup.signInsToForget(removed: removed, remaining: remaining)
        for signIn in gone { registration.forget(signIn) }
        let allGone = remaining.isEmpty
        removeDelivered { userInfo in
            guard let note = PushNote(userInfo: userInfo) else { return false }
            return PushCleanup.removalMatches(signIn: PushNote.signIn(in: userInfo), project: note.project,
                                              removed: Set(gone), knownProjects: knownProjects, allGone: allGone)
        }
        if allGone, isLoaded { PushKey.forgetLegacy() }
    }

    private func removeDelivered(_ matches: @escaping @Sendable ([AnyHashable: Any]) -> Bool) {
        Task {
            let old = await center.deliveredNotifications().filter { matches($0.request.content.userInfo) }
            center.removeDeliveredNotifications(withIdentifiers: old.map(\.request.identifier))
        }
    }

    private func look() async {
        let status = await center.notificationSettings().authorizationStatus
        isOffered = sends && status == .notDetermined && !UserDefaults.standard.bool(forKey: Self.declined)
    }

    func turnOn() async {
        _ = try? await center.requestAuthorization(options: [.alert, .sound])
        await look()
    }

    func decline() {
        UserDefaults.standard.set(true, forKey: Self.declined)
        isOffered = false
    }

    /// Takes away what is settled: a silent notification that would have may never arrive.
    func keep(decisions open: Set<String>, projects: Set<String>, signIn: PushSignIn) async {
        let old = await center.deliveredNotifications().filter {
            guard let note = PushNote(userInfo: $0.request.content.userInfo), note.about == .decision, let id = note.id,
                  PushCleanup.keepMatches(signIn: PushNote.signIn(in: $0.request.content.userInfo), asked: signIn,
                                          project: note.project, projects: projects, id: id, open: open) else { return false }
            return true
        }
        center.removeDeliveredNotifications(withIdentifiers: old.map(\.request.identifier))
    }

    /// A silent one came: it names what to take away.
    func cleared(by userInfo: [AnyHashable: Any]) async {
        guard let sealed = userInfo[PushNote.sealedKey] as? String, let opened = PushKey.open(sealed),
              opened.note.about == .clear, let id = opened.note.id else { return }
        if var glance = Glance.saved() {
            glance.settle(id, signIn: opened.signIn)
            if glance.save() { WidgetCenter.shared.reloadAllTimelines() }
        }
        let old = await center.deliveredNotifications().filter {
            PushCleanup.clearedMatches(signIn: PushNote.signIn(in: $0.request.content.userInfo), openedWith: opened.signIn,
                                       id: PushNote(userInfo: $0.request.content.userInfo)?.id, openedId: id)
        }
        center.removeDeliveredNotifications(withIdentifiers: old.map(\.request.identifier))
    }

    private func act(_ action: PushAction, on note: PushNote, signIn: PushSignIn?) async {
        // No sign-in: nothing was sent, and the person is told at once,
        // without waiting for the network or changing the open connection.
        if action != .open, signIn == nil { await sayUnsigned(action, note); return }
        guard let model else { return }
        // iOS gives about 30 seconds; this Quark may need longer to wake.
        let until = Date().addingTimeInterval(22)
        let place = action == .open ? Place(note) : nil
        await model.inBackground {
            let live = await Self.within(until) { await model.show(project: note.project, opening: place, signIn: signIn) } ?? nil
            // No sign-in: it opens the app only. An answer or a Relaunch goes
            // only to the sign-in it came from, so the person is told.
            guard action != .open, let id = note.id else { return }
            guard let live else { return await sayUnsent(action, note, signIn: signIn, isKept: false) }
            var arrived = false
            switch action {
            case let .answer(text):
                guard let sent = live.send(.decision(id), text) else {
                    await sayUnsent(action, note, signIn: signIn, isKept: false); return
                }
                arrived = await live.arrives(sent, within: until.timeIntervalSinceNow)
            case .relaunch:
                arrived = await Self.within(until) { try await live.client.relaunch(worker: id) } != nil
            case .open: return
            }
            if !arrived { await sayUnsent(action, note, signIn: signIn, isKept: action != .relaunch) }
        }
    }

    #if DEBUG
    /// The simulator has no address at Apple: UI tests make one up.
    func pretend() {
        UserDefaults.standard.removeObject(forKey: Self.declined)
        token = Data(repeating: 0xAB, count: 32)
    }
    #endif

    /// What `work` gives, or nil when it fails or takes past `until`.
    private static func within<T: Sendable>(_ until: Date, _ work: @escaping @Sendable () async throws -> T) async -> T? {
        await withTaskGroup(of: T?.self) { group in
            group.addTask { try? await work() }
            group.addTask { try? await Task.sleep(for: .seconds(max(0, until.timeIntervalSinceNow))); return nil }
            let first = await group.next() ?? nil
            group.cancelAll()
            return first
        }
    }

    /// A note without a sign-in: nothing was sent. The person is told, and
    /// tapping it opens the app at the decision or worker, as `.open` does.
    private func sayUnsigned(_ action: PushAction, _ note: PushNote) async {
        let content = UNMutableNotificationContent()
        note.fill(content)
        content.categoryIdentifier = ""
        content.title = action == .relaunch ? "Not relaunched" : "Your answer is not sent"
        content.body = action == .relaunch ? "Open the app to try again." : "Open the app to answer."
        content.sound = .default
        try? await center.add(UNNotificationRequest(identifier: PushCleanup.unsentIdentifier(id: note.id, project: note.project, signIn: nil), content: content, trigger: nil))
    }

    /// Tells the person that it did not arrive. `isKept`: it waits in the app, and goes when that opens.
    private func sayUnsent(_ action: PushAction, _ note: PushNote, signIn: PushSignIn?, isKept: Bool) async {
        let content = UNMutableNotificationContent()
        note.fill(content, signIn: signIn)
        content.categoryIdentifier = ""
        content.title = action == .relaunch ? "Not relaunched yet" : "Your answer is not sent yet"
        content.body = "Quark did not answer in time. Open the app to \(isKept ? "send it" : "try again")."
        content.sound = .default
        try? await center.add(UNNotificationRequest(identifier: PushCleanup.unsentIdentifier(id: note.id, project: note.project, signIn: signIn), content: content, trigger: nil))
    }
}

extension Notifications: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        // The app is open and current: it shows, without a sound.
        [.banner, .list]
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        guard let note = PushNote(userInfo: response.notification.request.content.userInfo),
              let action = PushAction(response.actionIdentifier, written: (response as? UNTextInputNotificationResponse)?.userText, note: note) else { return }
        await act(action, on: note, signIn: PushNote.signIn(in: response.notification.request.content.userInfo))
    }
}

/// What only an app delegate hears.
final class AppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        AppModel.shared.notifications.start()
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken token: Data) {
        AppModel.shared.notifications.reached(at: token)
    }

    func application(_ application: UIApplication, didReceiveRemoteNotification userInfo: [AnyHashable: Any]) async -> UIBackgroundFetchResult {
        await AppModel.shared.notifications.cleared(by: userInfo)
        return .newData
    }
}

extension Place {
    /// Where what a notification says is dealt with.
    init(_ note: PushNote) {
        switch (note.about, note.id) {
        case let (.decision, id?): self = .decision(id)
        case let (.worker, id?): self = .worker(id: id, title: "Worker", project: note.project)
        default: self = .project(note.project)
        }
    }
}
