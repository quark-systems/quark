import QuarkKit
import UserNotifications
import WidgetKit

/// Opens a sealed notification before it is shown. What can't be opened stays as Apple got it:
/// "Quark needs you", and nothing more.
final class NotificationService: UNNotificationServiceExtension {
    private var finish: (() -> Void)?

    override func didReceive(_ request: UNNotificationRequest, withContentHandler show: @escaping (UNNotificationContent) -> Void) {
        guard let content = request.content.mutableCopy() as? UNMutableNotificationContent,
              let sealed = content.userInfo[PushNote.sealedKey] as? String,
              let opened = PushKey.open(sealed) else { return show(request.content) }
        let (note, signIn) = opened
        note.fill(content, signIn: signIn)
        if var glance = Glance.saved() {
            glance.add(note, at: Date(), signIn: signIn)
            if glance.save() { WidgetCenter.shared.reloadAllTimelines() }
        }
        finish = { show(content) }
        guard let category = note.category(for: signIn) else { return done() }
        // Its options are its own, so its buttons are set as it comes.
        let center = UNUserNotificationCenter.current()
        center.getNotificationCategories { known in
            center.setNotificationCategories(known.filter { $0.identifier != category.identifier }.union([category]))
            // Read back: only then are they in place.
            center.getNotificationCategories { [weak self] _ in self?.done() }
        }
    }

    override func serviceExtensionTimeWillExpire() { done() }

    private func done() {
        let f = finish
        finish = nil
        f?()
    }
}
