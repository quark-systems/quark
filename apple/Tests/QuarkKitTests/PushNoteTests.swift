import CryptoKit
import XCTest
@testable import QuarkKit

final class PushNoteTests: XCTestCase {
    /// A test key, and what quarkd's `push.rs` sealed to it.
    let key = "iFVimhseaQglMtybranyTvRqHletKKnlmB8etokUbgc"
    let sealed = "Lm7XwFbJTPCl1X2fC9zAhRg57S4P-dSAUSKI0kpjmDyBueoQWf7fdwJaHPRw4-Qxjg16tS4_xUe-uvh7o5hpbgS1qXcd3xhkpx_KPYl9ELkPwUx1hJdkt9dYkcyDr0bzU7DizRyjgXk8FHnxr3cV08z-IBKhMQjlB8_XaFzn5PbiRMKhzMimT-PmoN79wOkE3rzjtxqwlQ8yf4AS4rhhwf8SraI0ulHSCVzwwjGiA5PAoxSiWFOhinsR"

    func testOpensWhatQuarkSealed() throws {
        let own = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: XCTUnwrap(Data(base64url: key)))
        let note = try PushNote.open(sealed, with: own)
        XCTAssertEqual(note, PushNote(about: .decision, id: "dec_1", project: "prj_1", title: "Orchard", body: "Ship it today?",
                                      options: ["Ship", "Wait"], recommended: true, failed: nil))
        XCTAssertEqual(PushNote(userInfo: note.userInfo), note)
    }

    func testNobodyElseOpensIt() {
        XCTAssertThrowsError(try PushNote.open(sealed, with: Curve25519.KeyAgreement.PrivateKey()))
        XCTAssertThrowsError(try PushNote.open("AAAA", with: Curve25519.KeyAgreement.PrivateKey()))
        XCTAssertNil(PushNote(userInfo: ["quark": sealed]))
    }
}
