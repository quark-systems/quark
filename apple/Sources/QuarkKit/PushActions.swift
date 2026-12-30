#if canImport(CryptoKit) && canImport(UserNotifications)
import CryptoKit
import Foundation
import UserNotifications

/// What a notification's buttons ask for.
public enum PushAction: Equatable, Sendable {
    /// Sends an answer, in the words of an option or the person's own.
    case answer(String)
    case relaunch
    /// Opens the app where it can be dealt with.
    case open

    static let option = "option-", write = "write", again = "relaunch", discuss = "discuss"

    /// `written` is what the person typed, for an answer in their own words.
    public init?(_ identifier: String, written: String?, note: PushNote) {
        switch identifier {
        case UNNotificationDefaultActionIdentifier, Self.discuss: self = .open
        case Self.again: self = .relaunch
        case Self.write:
            guard let text = written?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else { return nil }
            self = .answer(text)
        case let id where id.hasPrefix(Self.option):
            guard let i = Int(id.dropFirst(Self.option.count)), let options = note.options, options.indices.contains(i) else { return nil }
            self = .answer(options[i])
        default: return nil
        }
    }
}

extension PushNote {
    /// The buttons it comes with; nil for none. A note with no sign-in offers
    /// none: it opens the app, and answers nothing. Each needs the device
    /// unlocked: a locked phone in someone else's hand answers nothing.
    public func category(for signIn: PushSignIn?) -> UNNotificationCategory? {
        guard signIn != nil else { return nil }
        let discuss = UNNotificationAction(identifier: PushAction.discuss, title: "Discuss", options: [.foreground])
        var actions: [UNNotificationAction]
        switch about {
        case .decision:
            if let options, !options.isEmpty {
                actions = options.enumerated().map { i, label in
                    UNNotificationAction(identifier: "\(PushAction.option)\(i)", title: label, options: [.authenticationRequired],
                                         icon: i == 0 && recommended == true ? UNNotificationActionIcon(systemImageName: "star.fill") : nil)
                }
            } else {
                actions = [UNTextInputNotificationAction(identifier: PushAction.write, title: "Answer", options: [.authenticationRequired],
                                                         textInputButtonTitle: "Send", textInputPlaceholder: "Your answer")]
            }
            actions.append(discuss)
        case .worker where failed == true:
            actions = [UNNotificationAction(identifier: PushAction.again, title: "Relaunch", options: [.authenticationRequired])]
        default: return nil
        }
        // The same buttons are the same category: iOS keeps every one that was ever set.
        let labels = actions.map { "\($0.identifier)\u{0}\($0.title)" }.joined(separator: "\u{0}") + "\(recommended == true)"
        let id = SHA256.hash(data: Data(labels.utf8)).prefix(12).map { String(format: "%02x", $0) }.joined()
        return UNNotificationCategory(identifier: id, actions: actions, intentIdentifiers: [])
    }

    /// Puts what it says on a notification.
    public func fill(_ content: UNMutableNotificationContent, signIn: PushSignIn? = nil) {
        content.title = title ?? "Quark"
        content.body = body ?? ""
        content.threadIdentifier = project
        content.userInfo = userInfo(signIn: signIn)
        if let category = category(for: signIn) { content.categoryIdentifier = category.identifier }
    }
}
#endif
