# Hosted listener: who may call it

`quarkd --hosted-listen <addr>` serves the web app and the browser `/v1` API on
a non-loopback address, for a hosted workspace (one quarkd per person behind a
sign-in gateway, such as quark8s). The loopback guard does not cover it, so a
hosted quarkd states how callers are checked. Pick one:

| Setting | What quarkd does |
| --- | --- |
| `--hosted-oidc-issuer <url>` and `--hosted-oidc-audience <client id>` | Every request must carry an ID token from that issuer for that audience. quarkd fetches the issuer's keys (`/.well-known/openid-configuration`, then `jwks_uri`), checks the signature, `iss`, `aud`, `exp` and `nbf` (60 s leeway), and removes the token header before the API sees the request. Missing token: `401 token_missing`; any failure: `401 token_invalid`. |
| `--hosted-oidc-header <name>` | Where the token is. Default `authorization` (`Bearer <token>`, what oauth2-proxy sends with `pass_authorization_header = true`); any other header carries the bare token (for example `x-forwarded-id-token`). |
| `--hosted-oidc-email <a,b>` | Also requires the token's `email` (case ignored; a token saying `email_verified: false` is refused) to be one of these: the workspace's owner. |
| `--hosted-trust-gateway` | No check in quarkd. The operator states that the gateway in front checks every caller and that nothing else can reach the listener. |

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
`QUARKD_HOSTED_TRUST_GATEWAY` and `QUARKD_HOSTED_ALLOW_ANYONE_UNSAFE`. An issuer
together with the trust flag, or OIDC options without an issuer, stop quarkd
at start.

With neither setting quarkd **refuses to start**, before opening the home,
the database or any listener: the hosted listener would serve the web app
and the browser `/v1` API — terminals included — to anyone who can reach
it (secrets stay refused either way, see
[credentials.md](credentials.md#where-they-are-kept)). A loopback bind is
no exception: loopback is per-machine, not per-user, so other users of the
machine and any reverse proxy, port-forward or tunnel reaching `127.0.0.1`
can call it too. Pick one of the ways out above, or start open on purpose
with the unsafe override:

```sh
quarkd serve --hosted-listen <addr> --hosted-allow-anyone-unsafe
# or QUARKD_HOSTED_ALLOW_ANYONE_UNSAFE=true
```

The override starts quarkd as before and logs the warning at every start.
It switches on nothing else: secrets stay refused as above, and a caller
check set alongside it still stays in force. An existing open setup stops
at its next update until its owner adds one of the lines above.

A hosted core (`--role core` with `--hosted-listen`) is not refused on
this ground: its hosted listener is behind the control plane's token gate
and route policy, not this listener's check
([remote-core.md](remote-core.md#in-a-kubernetes-actor)).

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

The desktop app and the iPhone and iPad app add a hosted listener as *Another
address*: over `https`, or over plain `http` when it is a Tailscale name
(`http://<machine>.<tailnet>.ts.net:<port>`), since Tailscale encrypts that traffic. Everyone the tailnet lets reach the port can
use that Quark, unless it checks tokens as above.

Native clients (QuarkBar, the CLI, iPhone and iPad) cannot pass a browser sign-in proxy.
They reach hosted workspaces once quark8s ships device pairing (its Q12 to
Q14); see the client connections design.
