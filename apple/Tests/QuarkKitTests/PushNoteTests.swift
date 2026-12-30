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

    func testUserInfoNamesTheSignInBesideTheNote() throws {
        let note = try PushNote.open(sealed, with: Curve25519.KeyAgreement.PrivateKey(rawRepresentation: XCTUnwrap(Data(base64url: key))))
        let signIn = PushSignIn.cloud(control: "https://cloud.example")
        let info = note.userInfo(signIn: signIn)
        XCTAssertEqual(PushNote(userInfo: info), note)
        XCTAssertEqual(PushNote.signIn(in: info), signIn)
        // Beside the note, not in it.
        XCTAssertFalse((info["quark-note"] as? String ?? "").contains("cloud.example"))
        XCTAssertNil(PushNote.signIn(in: note.userInfo))
    }

    func testOpenNamesTheSignInOfTheKeyThatOpenedIt() throws {
        // The known test key, saved as a sign-in's and as the old shared key.
        let raw = try XCTUnwrap(Data(base64url: key))
        let signIn = PushSignIn.direct(control: "https://quark-pxg-test.example")
        defer {
            PushKey.forget(for: signIn)
            PushKey.forgetLegacy()
        }
        try SharedKeychain.save(raw, service: PushKey.service, account: PushKey.account(for: signIn))
        let opened = try XCTUnwrap(PushKey.open(sealed))
        XCTAssertEqual(opened.note.id, "dec_1")
        XCTAssertEqual(opened.signIn, signIn)
        // The same key as the old shared one opens with no sign-in.
        PushKey.forget(for: signIn)
        try SharedKeychain.save(raw, service: PushKey.service, account: PushKey.legacyAccount)
        XCTAssertNil(PushKey.open(sealed)?.signIn)
    }

    func testOwnMakesOneKeyPerSignInAndForgetsIt() throws {
        let signIn = PushSignIn.direct(control: "https://quark-pxg-own.example")
        defer { PushKey.forget(for: signIn) }
        let first = try PushKey.own(for: signIn)
        XCTAssertEqual(try PushKey.own(for: signIn).rawRepresentation, first.rawRepresentation)
        XCTAssertEqual(PushKey.saved(for: signIn)?.rawRepresentation, first.rawRepresentation)
        PushKey.forget(for: signIn)
        XCTAssertNil(PushKey.saved(for: signIn))
    }
}
