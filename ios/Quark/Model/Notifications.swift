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
    @ObservationIgnored private var sends = false
    @ObservationIgnored private let center = UNUserNotificationCenter.current()
    private static let declined = "notifications-declined"

    #if DEBUG
    private let isSandbox = true
    #else
    private let isSandbox = false
    #endif

    /// Asks Apple where to reach this device, which shows the person nothing.
    func start() {
        center.delegate = self
        UIApplication.shared.registerForRemoteNotifications()
    }

    func reached(at token: Data) {
        self.token = token
        Task { await register() }
    }

    /// Tells every Quark Cloud signed in to, and every Quark at its own address, where this device is. Safe to repeat.
    func register() async {
        guard let token, let model, let key = try? PushKey.own() else { return }
        sends = await model.register(token: token, sandbox: isSandbox, key: key.publicKey)
        await look()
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
    func keep(decisions open: Set<String>, projects: Set<String>) async {
        let old = await center.deliveredNotifications().filter {
            guard let note = PushNote(userInfo: $0.request.content.userInfo), note.about == .decision, let id = note.id else { return false }
            // One of another connection's is not this one's to judge.
            return projects.contains(note.project) && !open.contains(id)
        }
        center.removeDeliveredNotifications(withIdentifiers: old.map(\.request.identifier))
    }

    /// A silent one came: it names what to take away.
    func cleared(by userInfo: [AnyHashable: Any]) async {
        guard let sealed = userInfo[PushNote.sealedKey] as? String, let key = PushKey.saved(),
              let note = try? PushNote.open(sealed, with: key), note.about == .clear, let id = note.id else { return }
        if var glance = Glance.saved() {
            glance.settle(id)
            if glance.save() { WidgetCenter.shared.reloadAllTimelines() }
        }
        let old = await center.deliveredNotifications().filter { PushNote(userInfo: $0.request.content.userInfo)?.id == id }
        center.removeDeliveredNotifications(withIdentifiers: old.map(\.request.identifier))
    }

    private func act(_ action: PushAction, on note: PushNote) async {
        guard let model else { return }
        // iOS gives about 30 seconds; this Quark may need longer to wake.
        let until = Date().addingTimeInterval(22)
        let place = action == .open ? Place(note) : nil
        await model.inBackground {
            let live = await Self.within(until) { await model.show(project: note.project, opening: place) } ?? nil
            guard action != .open, let id = note.id else { return }
            guard let live else { return await sayUnsent(action, note, isKept: false) }
            var arrived = false
            switch action {
            case let .answer(text):
                guard let sent = live.send(.decision(id), text) else { return }
                arrived = await live.arrives(sent, within: until.timeIntervalSinceNow)
            case .relaunch:
                arrived = await Self.within(until) { try await live.client.relaunch(worker: id) } != nil
            case .open: return
            }
            if !arrived { await sayUnsent(action, note, isKept: action != .relaunch) }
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

    /// Tells the person that it did not arrive. `isKept`: it waits in the app, and goes when that opens.
    private func sayUnsent(_ action: PushAction, _ note: PushNote, isKept: Bool) async {
        let content = UNMutableNotificationContent()
        note.fill(content)
        content.categoryIdentifier = ""
        content.title = action == .relaunch ? "Not relaunched yet" : "Your answer is not sent yet"
        content.body = "Quark did not answer in time. Open the app to \(isKept ? "send it" : "try again")."
        content.sound = .default
        try? await center.add(UNNotificationRequest(identifier: "unsent-\(note.id ?? note.project)", content: content, trigger: nil))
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
        await act(action, on: note)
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
