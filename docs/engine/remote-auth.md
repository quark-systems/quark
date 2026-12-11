# Remote auth: tokens between people, the control plane, cores and nodes

Status: accepted, 2026-12-10. Part of the remote on AWS (Phase 6, tracks 6.1, 6.2 and 6.6). Code: `crates/quark-auth`.

Quark's remote has one multi-tenant **control plane** (sign-in, orgs, users, roles, the data-plane registry) and single-tenant **data planes**, each a **core** (quarkd `--role core`) plus **nodes** that run workers.
Every call between them carries a short-lived token.
The token is what grants access, not the network: the control plane and every core sit behind a public load balancer, so a phone on cellular can reach them, and a node that can reach a core still cannot act as another node or another tenant.
Security groups and the WAF are the second layer.

## Tokens

All tokens are compact JWS signed with Ed25519 (`alg: EdDSA`, RFC 8037), with the signing key's `kid` in the header.

| Kind | Issued by | `aud` | `sub` | Required claims | Longest life |
|---|---|---|---|---|---|
| `user` | the control plane | a data plane id | user id | `org`, `role` | 15 minutes |
| `core` | the core itself | the control plane's URL | data plane id | `org` | 1 hour |
| `node` | the node's core | the core's data plane id | node id | `instance` (the machine it is bound to) | 1 hour |
| `session` | the control plane | the control plane's URL | user id | none | 15 minutes |

Every token also has `iss`, `iat`, `nbf`, `exp`, `jti` and `kind`. People's tokens may carry `name`; node tokens may carry `pool`.

### Verification (`quark_auth::Verifier`)

A verifier is built for one issuer, one audience and one kind, and refuses, in this order:

1. anything but three base64url parts;
2. an `alg` other than `EdDSA` (so `none` and HMAC confusion are impossible);
3. a `kid` not in the issuer's JWKS, or a JWKS entry that is not an Ed25519 signing key;
4. a bad signature;
5. the wrong `iss`, `aud` or `kind`;
6. `exp` passed or `nbf` ahead, each with 30 seconds of leeway;
7. a lifetime (`exp - iat`) over the kind's maximum, even when the signature is good;
8. a missing required claim.

Errors name the check, never the token.

## Keys and JWKS

- **Control plane.** One active signing key in Secrets Manager. Its JWKS is at `GET /.well-known/jwks.json`. Cores cache it and refetch on an unknown `kid`, at most once a minute.
- **Core.** Each core makes its own key on first start and keeps it in its own data plane's secret store. It never leaves the data plane (CRED-1). It registers the public half with the control plane, which serves it at `GET /v1/data-planes/{id}/jwks.json`, so the control plane can check the core's own `core` tokens and nodes can check nothing they don't need to.
- **Stored form.** A private key is one string, `<kid>.<base64url seed>`, so it fits one Secrets Manager entry or Keychain item.
- **Rotation.** Publish the new key in the JWKS, then sign with it, then drop the old key once its last token has expired (one hour at most).

## Roles and the policy table

A user token carries one role for the org. The core maps it to actions with one table (`quark_auth::policy`); anything not in the table is denied, and a role this build doesn't know fails to parse.

| Role | View | Steer | Answer | Merge | Admin |
|---|---|---|---|---|---|
| viewer | yes | | | | |
| member | yes | yes | yes | yes | |
| admin | yes | yes | yes | yes | yes |

- **View**: read anything, including terminals read-only.
- **Steer**: message a worker or coordinator, type in a terminal, dispatch or cancel a task.
- **Answer**: answer a decision or a gate.
- **Merge**: merge or close a PR.
- **Admin**: change the data plane itself (Projects, accounts, credentials, nodes, settings).

Every core route names the action it needs. A route that names none is refused.

## Flows

### A person signs in

1. Quark.app opens the control plane's sign-in in the browser (GitHub OAuth first; w3id OIDC later, behind the same adapter).
2. The control plane maps the identity to a user, picks their org and role, and returns a refresh token bound to the device (opaque, stored hashed, rotated on every use).
3. Refreshing returns a 15-minute `session` token for the control plane's own API (orgs, members, data planes). The app trades it for a 15-minute `user` token for one data plane (`POST /v1/tokens`) and calls that core with it.
4. A core that is down or asleep does not affect sign-in; the app reports it and the control plane can wake it.

### A device signs in from another client

A client that cannot run the browser sign-in itself (the CLI on a build box, the iOS app) uses the device grant (RFC 8628):

1. It calls `POST /v1/auth/device` with its name and gets a long `device_code`, a short `user_code` (`BCDF-GHJK`, 10 minutes) and `verification_uri_complete` (`quark://device?control=…&code=…`, for a QR code).
2. A person signed in on another client types or scans the code. That client calls `POST /v1/auth/device/lookup` to show which device is asking, then `POST /v1/auth/device/approve`. Both need their session token.
3. The new client polls `POST /v1/auth/device/token` every `interval` seconds. It gets `authorization_pending` until the code is approved, then its own token pair once, as the approver, in a new token family (signing it out leaves the approver's sign-in alone), then `expired_token`.

Both codes are stored only as hashes. A user code only names a pending sign-in, and approving it needs a signed-in person.

### A core registers and heartbeats

1. The control plane creates a data plane with a one-time **registration code**, written once to the data plane's secret path and then forgotten by the control plane (it stores only a hash).
2. On first start the core makes its key and calls `POST /v1/data-planes/{id}/register` with the code and its public JWK. The code is spent.
3. From then on the core sends a heartbeat with its own `core` token (address, version, epoch, node count). The control plane verifies it against the registered JWK.

### A node enrols

Nodes dial out to their core; nothing dials in to a node.

1. When the core launches an instance it records a one-time **enrolment nonce** for that instance id as an event, before the launch call, and passes the nonce in the instance's user data.
2. The node's agent reads the nonce once, then opens the relay WebSocket to the core with `{instance, nonce}`.
3. The core accepts only if the nonce is unspent and was issued for that instance, the instance is one of its own (tagged with its data plane id, running) and the connection comes from that instance's private address. It spends the nonce and returns a 1-hour `node` token bound to the instance.
4. The node presents that token on every reconnect and renews it over the link before it expires. The core checks it at the WebSocket upgrade and again in the relay hello.
5. Because the nonce is spent, a worker on the node that later reads the user data gets nothing useful; the node's instance role can read no secrets either.

## What this replaces

Local mode is unchanged: quarkd on a Mac listens on loopback only and needs no token. Tokens apply only when quarkd runs with `--role core`, which refuses to start without a control-plane issuer to trust.
