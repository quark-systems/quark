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
| `--hosted-trust-gateway` | No check in quarkd. The operator states that the gateway in front checks every caller and that nothing else can reach the listener. With `--hosted-gateway-key` it still means "check the note" (below), never "trust without a check". |
| `--hosted-gateway-key <kid>:<x>` (repeatable) and `--hosted-gateway-identity-file <path>` | quarkd requires a signed identity note from the gateway on each request that needs a sign-in, removes it before the API sees the request, and knows the person it names (`Person` with proof `gateway`). Keys alone turn this on; the identity file alone (as the workspace entrypoint always passes it) turns nothing on; keys without the file stop the start. |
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
`QUARKD_HOSTED_TRUST_GATEWAY`, `QUARKD_HOSTED_GATEWAY_KEY`,
`QUARKD_HOSTED_GATEWAY_IDENTITY_FILE`, `QUARKD_HOSTED_ADDRESS` and
`QUARKD_HOSTED_ALLOW_ANYONE_UNSAFE`. An issuer together with the trust flag,
OIDC options without an issuer, or gateway keys without the identity file,
stop quarkd at start.

Keys are fetched on the first token and again when a token names an unknown
`kid`, at most once a minute (a failed fetch counts), so a key rotation at the
issuer is picked up without a restart.

## Gateway identity notes

When `--hosted-gateway-key` is set, the gateway in front signs a short-lived
note for each request it forwards, and quarkd checks it instead of trusting
the gateway's word. The note travels in one fixed header,
`X-Quark-Gateway-Identity`, as a compact JWS with its own type
(`typ: quark-gateway-identity`, kind `gateway`) so it can never be used as
an ID token or another Quark token. It names the sign-in service's issuer
exactly as the verified ID token names it, the person's permanent id
(`sub`) exactly as the token carries it, a display name, an email only when
the ID token verified it, this workspace only (`aud`), and a 60-second
lifetime (`iat`/`nbf`/`exp`, 30 seconds of clock skew allowed). quarkd
checks the signature against the configured public keys by `kid`, the type,
kind, audience, times and an https issuer (plain http only on loopback, in
tests), removes the header before the API sees the request, and puts a
`Person` with proof `gateway` on the request. Two copies of the header on
one request are refused. The note is never stored, logged or passed on.

The gateway issues a note only when ID-token checking is enforced
(`ID_TOKEN_ENFORCE`) and has passed for that request, and only when it has
a signing key (`GATEWAY_IDENTITY_SIGNING_KEY_FILE` or
`GATEWAY_IDENTITY_SIGNING_KEY_ID`, in `<kid>.<base64url seed>` form). With a
key set but enforcement off, the gateway logs a warning at start and signs
nothing. The private key never reaches a workspace; only public keys are
configured on quarkd. Rotation keeps two public keys valid at once: publish
the new key to every workspace first, then switch gateways to signing with
it, then drop the old key.

A workspace's name for the audience is never taken from a request or from
the note. The gateway pushes it through the workspace's pairing endpoint
(`POST /gateway-identity`, the same router-only reachability as
`/authorized-keys`) into `~/.local/state/workspace/gateway-identity`
(mode 0600, written atomically), which the entrypoint passes to quarkd with
`--hosted-gateway-identity-file`. quarkd reads the file on each request;
while keys are set and the file is missing or malformed it answers `503
gateway_identity_not_configured`, marked with an
`X-Quark-Gateway-Identity-Not-Configured` response header, so the gateway
forgets its confirmation and pushes again on the next request — a file
lost any other way recovers the same way, without a gateway restart. The
gateway pushes the name after provisioning and re-pushes it synchronously —
holding the request with the "not ready" page if the push fails — before
the first request this replica has not confirmed for that workspace, extra
workspaces included, and forgets what it has pushed on provision, deletion
and upgrade. An upgrade (`Upgrade`, and `scripts/workspace.py migrate`)
repoints the *same* actor at a new template, so forgetting on upgrade
matters: the confirmation is keyed by workspace name, not by a new actor
ref. A `404` from the pairing endpoint (an image without it) is remembered
only for about a minute and is not retried, so the same actor on a newer
image is re-checked instead of being locked out. The file is in the durable
home, outside the state copies, so a restore or a migration cannot bring
back another workspace's name; the next request re-pushes the right one.
The name is the person's permanent registry id (`ws.User`, created once per
person and never reassigned), or that id plus `#` and the extra workspace's
name.

`GET /v1/health` and tracker webhooks (`POST /v1/hooks/issues/*`) need no
note. Long-lived connections (the event stream, terminals) keep the person
verified when they were opened and are checked again only when they
reconnect: ending someone's sign-in does not close what they already have
open. The note proves who is calling to quarkd; it does not protect a
workspace from its own agents, which run as the same user and can change
the identity file (and quarkd's own data) just as they can change anything
else in the workspace.

The workspace's web server (`workspace-web`, port 8080) routes `/code` to
the editor and everything else to quarkd; it removes the identity header
before the editor sees it, so the note reaches quarkd only.

## quark8s

quark8s's workspace gateway verifies the ID token itself and strips
`Authorization` before the request reaches the workspace, and the Substrate
network policy only lets its router in. Run its quarkd with
`--hosted-trust-gateway` (`QUARKD_HOSTED_TRUST_GATEWAY=true`). To have
quarkd know who is behind a request, set `--hosted-gateway-key` on each
workspace's quarkd with the gateway's public keys (the entrypoint already
passes `--hosted-gateway-identity-file`) and configure the gateway's
signing key. Turning this on needs both sides, in this order: first the
gateway (signing, with `ID_TOKEN_ENFORCE` on — after reading its
shadow-mode failures first), then the workspaces one at a time; old
workspaces ignore the extra header, but a workspace in gateway-key mode
behind a gateway that does not sign refuses everyone. When a workspace is
in gateway-key mode, callers who do not come through the gateway — native
or desktop clients using pairing against the hosted address, or direct
requests to the listener — can no longer get in. To have quarkd check an
ID token directly instead, the gateway would forward the ID token (for
example as `X-Forwarded-Id-Token`) and quarkd would get
`--hosted-oidc-issuer`, `--hosted-oidc-audience`,
`--hosted-oidc-header x-forwarded-id-token` and
`--hosted-oidc-email <owner>`.

## From the apps

The desktop app and the iPhone and iPad app add a hosted listener as *Another
address*: over `https`, or over plain `http` when it is a Tailscale name
(`http://<machine>.<tailnet>.ts.net:<port>`), since Tailscale encrypts that
traffic between the devices. That reliance holds only while the name is
resolved by Tailscale and the device is in the tailnet. Each asks for a code
when the Quark does. On an iPhone or iPad, the
Camera app opens the QR code in Quark. On a Mac, the desktop app, QuarkBar and
the CLI share one sign-in per address.

Native clients cannot pass a browser sign-in proxy, so they don't reach a
hosted workspace behind one.
