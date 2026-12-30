# Quark for iPhone and iPad

A SwiftUI app (iOS and iPadOS 26) for the moments Quark needs you: answer decisions, talk to a
project's coordinator, watch its workers. It signs in to Quark Cloud, or connects to a Quark at its own address, and is a client only:
every fact and action goes through quarkd's `/v1` API (`api/openapi.json`) and Quark Cloud's own.
Setting up projects, agents and dispatch stays on a computer.

## Build

Open `ios/Quark.xcodeproj` in Xcode 26 or later and run the `Quark` scheme. The client code is
the shared package in [`apple/`](../apple), which QuarkBar uses too.

The UI tests drive the app against a made-up Quark Cloud, which must be running and fresh:

```sh
node ios/scripts/stub.mjs &
xcodebuild test -project ios/Quark.xcodeproj -scheme Quark -destination 'platform=iOS Simulator,name=iPhone 17'
```

CI (`.github/workflows/ios.yml`) runs them on an iPhone and an iPad and keeps the screenshots.
`.github/workflows/ios-testflight.yml` sends a build to TestFlight
([releasing](../docs/development/releasing.md)).

## How it works

- **Sign-in.** The system's sign-in sheet opens `/v1/auth/github/start` with PKCE and comes back
  to `quark://signed-in`. The refresh token is in the Keychain, on this device only.
- **Another address.** A Quark someone runs themselves (`quarkd --hosted-listen`), signed in to
  with a code from `quarkd pair` or from a device already signed in ([hosted
  listener](../docs/engine/hosted-listener.md)); one that checks no caller asks for none. The
  Camera app opens the code's QR code here (`quark://pair`, `PairLink`), and nothing is sent
  before the person agrees. The token is in the Keychain, on this device only (`DeviceSignIns`);
  removing the connection ends it there too. The address is `https`, or `http` with a Tailscale
  machine's full name (`QuarkAddress`); App Transport Security in `Quark-Info.plist` allows the
  same. Plain http to a `.ts.net` name relies on Tailscale encrypting the traffic between
  the devices, so it holds only while the name is resolved by Tailscale and the device is
  in the tailnet. A connection is one or the other (`Home.isDirect`).
- **Tokens** travel in headers, never in a URL. Requests use `URLSession.quark`, which keeps
  nothing on disk.
- **Live updates.** One WebSocket on `/v1/events` while the app is on screen. `EventFollower`
  compares it with `/v1/health` and reconnects when it went quiet.
- **Sleep.** Reading never wakes a sleeping Quark; its Projects' states come from Quark Cloud
  meanwhile. **Wake**, an answer and a message do. The app says it is in use only while it is on
  screen and was touched in the last 10 minutes.
- **Conversations.** `Turn` (QuarkKit) folds what an agent did between two messages into one line, which opens over
  the conversation. `EngineEvent` and `Made` read what the engine sent and what the coordinator made, as the desktop
  app's `components/transcript` does; a new kind of engine message needs both.
- **Sending.** `Outbox` keeps answers and messages on disk until they arrive, sending each with an
  `Idempotency-Key`. What can't be delivered stays, with the reason.
- **Notifications** come from Quark Cloud, or from a Quark at its own address that has a push key. The app registers
  this device's push token with one public key per sign-in (`Notifications`), and the key that opens a notification
  names the sign-in it belongs to, so an answer goes only there.
  `QuarkNotifications`, an extension, opens what a Quark sealed to that key and sets its buttons; the two share the keys
  through a Keychain group, so only a build your team signed shows more than "Quark needs you". An answer that could not
  be sent in the time iOS gives waits in the app, and a notification says so. See
  [Notifications on iPhone and iPad](../docs/engine/push.md).
- **Widgets.** `QuarkWidgets`: Needs you (Home Screen and Lock Screen) and Projects. Only the app renews its sign-in, so
  a widget reads nothing itself: the app leaves it a `Glance` (QuarkKit) in the shared Keychain group each time it reads,
  and `QuarkNotifications` adds what arrives while the app is closed. A `Glance` names the sign-in it was read from, so
  the widgets show only connections that are signed in: removing a connection takes its waiting things out of the
  `Glance`, and a widget link names its sign-in, so the app opens the connection it came from. Once a `Glance` is an
  hour old the widget says so. The views are QuarkBar's own (QuarkUI).
- What was last read is kept on the device, unreadable while it is locked, and so is the list of connections. A silent
  notification can start the app then: it reads them once the device is unlocked (`AppModel.load`). Signing in as
  another person at the same Quark Cloud removes the former person's kept cache and waiting answers and messages,
  so the new person starts with nothing left over; signing in again as the same person keeps them.

## Layout

- `Quark/Model`: the connections (`AppModel`) and one connection as shown (`LiveQuark`).
- `Quark/Views`: the screens.
- `QuarkNotifications`: the notification extension.
- `QuarkWidgets`: the widgets.
- `QuarkTests`, `QuarkUITests`, `scripts/stub.mjs`: the tests and the made-up Quark Cloud.
