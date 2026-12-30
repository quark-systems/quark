import Foundation

/// Who signed in at an address, compared with who was signed in before.
public enum SignInRelation: Equatable, Sendable {
    case same
    case other
}

/// The one question a sign-in at an address asks, decided without UIKit or
/// the network so it can be tested anywhere. The app follows the answer:
/// another person loses every replaced home, the same person keeps the
/// ones found again.
public enum SignInSwitch {
    public static func relation(existingUserIds: [String?], newUserId: String) -> SignInRelation {
        existingUserIds.first == newUserId ? .same : .other
    }
}
