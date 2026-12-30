# Notifications on iPhone and iPad

The app (`ios/`) is told what needs its person even while it is closed. A runtime decides what to tell, seals it for each device, and Quark Cloud passes it to Apple. Neither Quark Cloud nor Apple can read it. A Quark reached at its own address can do the same without Quark Cloud ([below](#a-quark-at-its-own-address)).

1. **The phone registers.** It makes one X25519 key pair per sign-in, keeps the private keys in the shared Keychain, and sends each Quark Cloud its push token and public key: `POST /v1/me/devices` with the refresh token it holds. A Quark Cloud has one key per address, shared by its organizations, because the server keeps one device per sign-in; a Quark at its own address has one key per connection. Signing out, or having a sign-in revoked, ends its notifications and deletes its key.
2. **The runtime decides.** `quarkd` (`crates/quarkd/src/push.rs`) follows its own event stream. What the [away policy](triggers.md) says to tell the person now goes to their devices; what it holds or silences doesn't.
3. **The runtime seals.** Each notification is encrypted to one device with HPKE (RFC 9180: X25519, HKDF-SHA256, ChaCha20-Poly1305, `info` = `quark push v1`), as `one-time key ‖ ciphertext` in base64url. `GET /v1/data-planes/{dp}/devices` lists its owner's devices and `POST /v1/data-planes/{dp}/push` takes the sealed messages, both with the runtime's own token.
4. **Quark Cloud sends** (`crates/quark-control/src/push.rs`, `crates/quark-apns`), with the deployment's push key.
5. **The phone opens it.** If it can't, it shows "Quark needs you" and nothing more.

The key earlier versions shared between connections stays until every sign-in has registered with its own, then the app deletes it. Registering again with the same push token replaces the key the server held, so a Quark out of reach still seals to that key until the app registers with it again. A note opened with it names no sign-in, so it offers no answer. One Quark reached at two addresses gets the answers through the one registered last. When the server could not be told of a sign-out, "Quark needs you" can still appear, without any text, until it learns of it.

| What happened | How it arrives |
|---|---|
| A decision is asked | Time sensitive, with its options when there are at most four that fit a button, the recommended one first |
| A worker failed or is blocked | Normal |
| A worker is done, or a digest is due | Quiet |
| A decision is answered, anywhere | Silent: the phone takes the notification away |

A decision is announced once, and again only when its question or options change. While Quark Cloud doesn't answer, the runtime tries for a little over a minute; after that the notification is dropped, and the app shows the decision when it opens. Apple doesn't promise to deliver silent notifications, so the app also clears what is settled when it opens.

## A Quark at its own address

A `quarkd` with a push key of its own sends to Apple itself (`crates/quarkd/src/own_push.rs`). The app registers with `POST /v1/devices` each time it starts, and again when a Quark that was out of reach answers. Notifications arrive wherever the phone is; answering one needs the phone to reach that Quark, for example with Tailscale on.

Store the key's `.p8` file where only the user `quarkd` runs as can read it (`chmod 600`), and start `quarkd` with:

| Flag | Variable | Meaning |
|---|---|---|
| `--apns-key-file` | `QUARKD_APNS_KEY_FILE` | The key's `.p8` file |
| `--apns-key-id` | `QUARKD_APNS_KEY_ID` | The key's id |
| `--apns-team` | `QUARKD_APNS_TEAM` | The Apple developer team's id |
| `--apns-app` | `QUARKD_APNS_APP` | The app's bundle id; `systems.quark.ios` unless you publish your own build |

The key is read at start. If it can't be used, `quarkd` logs why and runs without notifications. A runtime of Quark Cloud's ignores these.

`GET /v1/devices` lists the devices, and `DELETE /v1/devices/{id}` ends one's notifications. Removing the connection in the app does that too, when that Quark can be reached. A device whose app was removed is dropped when Apple says so, and one that registered with its [own sign-in](hosted-listener.md) when that sign-in ends. `quarkd` keeps the 20 devices seen last.

Whoever is signed in to that Quark's [hosted listener](hosted-listener.md) can register a device, as they can read everything else there.

## What is protected

- The text, the options and the ids are sealed. Quark Cloud and Apple see how urgent a notification is, when it was sent and how long it is. The id that lets a later one replace an earlier one is a hash.
- The push key and push tokens are secrets. The key stays with Quark Cloud's other secrets, or in the file you gave `quarkd`; tokens are kept in its database. Agents run as the same user as `quarkd` and can read what it can. Neither is logged.
- A notification belongs to the connection it came from: the key that opens it names the sign-in, and an answer or a Relaunch goes only to homes of that sign-in, the Project id deciding among the organizations of one Quark Cloud. A sign-in's notifications go with it when the sign-in ends on this device.
- The widgets show only connections that are signed in. The app leaves the widgets a `Glance` naming the sign-in it was read from, and the notification extension adds what arrives under the sign-in of the key that opened it; removing a connection takes its waiting things out of the `Glance`, and a widget link names its sign-in. When no connection is left, the app switches remote notifications off and asks Apple again when a connection is added.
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
