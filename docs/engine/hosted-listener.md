# Hosted listener: who may call it

`quarkd --hosted-listen <addr>` serves the web app and the `/v1` API to other
devices: your own Quark reached over a network such as Tailscale, or a hosted
workspace (one quarkd per person behind a sign-in gateway, such as quark8s).
The loopback guard does not cover it, so it checks every caller itself. With
nothing configured, each device signs in once with a code. Something else can
check instead:

| Setting | What quarkd does |
| --- | --- |
| none | Each device signs in with a code ([below](#sign-in-with-a-code)). |
| `--hosted-oidc-issuer <url>` and `--hosted-oidc-audience <client id>` | Every request must carry an ID token from that issuer for that audience. quarkd fetches the issuer's keys (`/.well-known/openid-configuration`, then `jwks_uri`), checks the signature, `iss`, `aud`, `exp` and `nbf` (60 s leeway), and removes the token header before the API sees the request. Missing token: `401 token_missing`; any failure: `401 token_invalid`. |
| `--hosted-oidc-header <name>` | Where the token is. Default `authorization` (`Bearer <token>`, what oauth2-proxy sends with `pass_authorization_header = true`); any other header carries the bare token (for example `x-forwarded-id-token`). |
| `--hosted-oidc-email <a,b>` | Also requires the token's `email` (case ignored; a token saying `email_verified: false` is refused) to be one of these: the workspace's owner. |
| `--hosted-trust-gateway` | No check in quarkd. The operator states that the gateway in front checks every caller and that nothing else can reach the listener. |
| `--hosted-allow-anyone-unsafe` | No check at all, with a warning at every start. Anyone who can reach the listener can use it, terminals included. Secrets stay refused ([credentials.md](credentials.md#where-they-are-kept)). |

## Sign in with a code

On the computer the Quark runs on:

```sh
quarkd pair                    # a code, its QR code and the address
quarkd devices                 # who is signed in
quarkd devices end "<name>"    # end one device's sign-in
```

The code works once, for 10 minutes. Enter it where the device asks: the page
a browser opens at the Quark's address, or in the desktop app when you add the
address as a connection (or open it, once added). In a terminal, run
`quarkd connections add <address>`; the QR code opens the desktop app with both
filled in. A signed-in device can let in another too: Connections, the Quark's
details, **Sign in a device**, where the signed-in devices are listed and can
be signed out. The device then has a
sign-in of its own, which lasts until it signs out or someone ends it. Ending
it refuses the device's next request and closes what it holds open.

The address `quarkd pair` prints is `--hosted-address`
(`QUARKD_HOSTED_ADDRESS`), or this machine's Tailscale name when `tailscale`
is installed and the listener is on it or behind `tailscale serve`. Without
either it prints the code alone.

The loopback listener (`--listen`) is as before: whoever is on the machine is
in, and can make codes. A `--hosted-listen` on `127.0.0.1` still asks for a
sign-in, since a proxy or tunnel may bring others to it. A hosted core
(`--role core`) is behind the control plane's token gate instead
([remote-core.md](remote-core.md#in-a-kubernetes-actor)).

### For clients

| Call | What it does |
| --- | --- |
| `POST /v1/paired-devices/codes` | A new code, for a signed-in device or a caller on the machine: `code`, `expires_at`, and with a known address `address`, `link` (`quark://pair?address=…&code=…`) and `qr`. |
| `POST /v1/paired-devices/pair` | Trades `{code, name, kind}` for the device's sign-in. The one call that needs none. Answers `token`, or for `kind: "browser"` an HttpOnly cookie. `400 wrong_code`; `429 too_many_codes` after 30 wrong ones in a minute. |
| `GET /v1/paired-devices` | The signed-in devices; `current` marks the caller. |
| `DELETE /v1/paired-devices/{id}` | Ends one, or the caller's own with `current`. |

Send the token as `Authorization: Bearer <token>`, or on a WebSocket as the
subprotocols `quark.v1` and `bearer.<token>`; never in a URL. A refused call
is `401` with `pairing_required` (no sign-in yet) or `device_signed_out` (it
was ended, or is unknown). `capabilities.pairing` in `/v1/health` says that
this Quark signs devices in this way. quarkd stores only hashes of codes and
tokens. The desktop app keeps its token in the Keychain, in the item of the
connection (`daemon:<address>`), which every Quark client of that computer
may use. On Linux it is in `~/.config/quark/dev-secrets.json`, which only that
user can read.

## The web app

`--web-dir` is read on every request, not once at start: rebuilding the app
under a running quarkd is picked up by the next load, with no restart. The
page is served only when it and every file it names are on disk — a build
deletes the folder before it fills it, so during that gap the listener
answers `503` with `Retry-After` and recovers by itself, rather than serving
a page that names files that are gone. The hosted marker is added to the
page as it is read. The page itself is never cached (`no-store`); a
successful answer for a file under `assets/` whose name ends in `-` plus
the build's eight-character hash may be cached for a year, and anything
else — including error answers — is revalidated.

The flags also read `QUARKD_HOSTED_OIDC_ISSUER`, `QUARKD_HOSTED_OIDC_AUDIENCE`,
`QUARKD_HOSTED_OIDC_HEADER`, `QUARKD_HOSTED_OIDC_EMAIL`,
`QUARKD_HOSTED_TRUST_GATEWAY`, `QUARKD_HOSTED_ADDRESS` and `QUARKD_HOSTED_ALLOW_ANYONE_UNSAFE`. An issuer
together with the trust flag, or OIDC options without an issuer, stop quarkd
at start.

Keys are fetched on the first token and again when a token names an unknown
`kid`, at most once a minute (a failed fetch counts), so a key rotation at the
issuer is picked up without a restart.

## quark8s

quark8s's workspace gateway verifies the ID token itself and strips
`Authorization` before the request reaches the workspace, and the Substrate
network policy only lets its router in. Run its quarkd with
`--hosted-trust-gateway` (`QUARKD_HOSTED_TRUST_GATEWAY=true`). To have quarkd
check as well, the gateway would forward the ID token (for example as
`X-Forwarded-Id-Token`) and quarkd would get `--hosted-oidc-issuer`,
`--hosted-oidc-audience`, `--hosted-oidc-header x-forwarded-id-token` and
`--hosted-oidc-email <owner>`.

## From the apps

The desktop app and the iPhone and iPad app add a hosted listener as *Another
address*: over `https`, or over plain `http` when it is a Tailscale name
(`http://<machine>.<tailnet>.ts.net:<port>`), since Tailscale encrypts that
traffic. Each asks for a code when the Quark does. On an iPhone or iPad, the
Camera app opens the QR code in Quark. On a Mac, the desktop app, QuarkBar and
the CLI share one sign-in per address.

Native clients cannot pass a browser sign-in proxy, so they don't reach a
hosted workspace behind one.
