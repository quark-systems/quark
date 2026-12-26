# Notifications on iPhone and iPad

The app (`ios/`) is told what needs its person even while it is closed. A runtime decides what to tell, seals it for each device, and Quark Cloud passes it to Apple. Neither Quark Cloud nor Apple can read it.

1. **The phone registers.** It makes an X25519 key pair, keeps the private key, and sends Quark Cloud its push token and public key: `POST /v1/me/devices` with the refresh token it holds. There is one device per sign-in. Signing out, or having a sign-in revoked, ends its notifications.
2. **The runtime decides.** `quarkd` (`crates/quarkd/src/push.rs`) follows its own event stream. What the [away policy](triggers.md) says to tell the person now goes to their devices; what it holds or silences doesn't.
3. **The runtime seals.** Each notification is encrypted to one device with HPKE (RFC 9180: X25519, HKDF-SHA256, ChaCha20-Poly1305, `info` = `quark push v1`), as `one-time key ‖ ciphertext` in base64url. `GET /v1/data-planes/{dp}/devices` lists its owner's devices and `POST /v1/data-planes/{dp}/push` takes the sealed messages, both with the runtime's own token.
4. **Quark Cloud sends** (`crates/quark-control/src/push.rs`), with the deployment's push key.
5. **The phone opens it.** If it can't, it shows "Quark needs you" and nothing more.

| What happened | How it arrives |
|---|---|
| A decision is asked | Time sensitive, with its options when there are at most four that fit a button, the recommended one first |
| A worker failed or is blocked | Normal |
| A worker is done, or a digest is due | Quiet |
| A decision is answered, anywhere | Silent: the phone takes the notification away |

A decision is announced once, and again only when its question or options change. While Quark Cloud doesn't answer, the runtime tries for a little over a minute; after that the notification is dropped, and the app shows the decision when it opens. Apple doesn't promise to deliver silent notifications, so the app also clears what is settled when it opens.

## What is protected

- The text, the options and the ids are sealed. Quark Cloud and Apple see how urgent a notification is, when it was sent and how long it is. The id that lets a later one replace an earlier one is a hash.
- The push key and push tokens are secrets. The key stays with Quark Cloud's other secrets; tokens are kept in its database. Neither is logged.
- Sealing doesn't protect against whoever controls your Quark Cloud: they could register a device of their own.

## Turning it on

Without a push key Quark Cloud works and sends no notifications. Each deployment has its own key, so one can be revoked without touching the others. In the Apple developer account that publishes the app, make a key for the Apple Push Notifications service limited to the app's bundle id. Then set:

| Setting | Meaning |
|---|---|
| `QUARK_CONTROL_APNS_KEY` | The text of the key's `.p8` file, injected as a secret |
| `QUARK_CONTROL_APNS_KEY_ID` | The key's id |
| `QUARK_CONTROL_APNS_TEAM` | The Apple developer team's id |
| `QUARK_CONTROL_APNS_APP` | The app's bundle id; `systems.quark.ios` unless you publish your own build |

On EKS, `eks.py --instance DIR push-key --key-file AuthKey_….p8 --key-id … --team …` stores them in Secrets Manager, and the next `deploy` uses them.
