# The control plane

Status: built, 2026-12-10. Code: `crates/quark-control`. Tokens and roles: [remote auth](remote-auth.md).

One multi-tenant service for everyone. It signs people in, keeps orgs, members and roles, keeps the registry of data planes, and gives a person a 15-minute token for one data plane.
It never sees code, transcripts, task state or any tenant's secrets: each data-plane core keeps those (CRED-1).
If it is down, running data planes keep working, and clients holding a valid token keep working until it expires.

## Running it

`quark-control` is one stateless binary over Postgres. On AWS it runs as two Fargate tasks behind the load balancer, with RDS Postgres (`deploy/aws/control/Dockerfile`).

| Setting | Meaning |
|---|---|
| `QUARK_CONTROL_URL` | Public https URL; also the token issuer (`iss`) |
| `QUARK_CONTROL_DATABASE_URL` | Postgres URL, injected as a secret |
| `QUARK_CONTROL_DATABASE_CA` | Extra CA roots (the image sets the RDS bundle) |
| `QUARK_CONTROL_SIGNING_KEY` | `<kid>.<seed>` from `quark-control keygen`, injected as a secret |
| `QUARK_CONTROL_GITHUB_CLIENT_ID`, `_SECRET` | The GitHub OAuth app people sign in with |
| `QUARK_CONTROL_LISTEN` | Default `0.0.0.0:8080` |

Migrations run at start under an advisory lock, so tasks starting together don't race.

## Sign-in

GitHub sign-in is OAuth 2.0, not OpenID Connect, so each identity provider is an adapter (`idp::IdentityProvider`) that ends in a stable subject, a login and a name. w3id (OIDC) is the next adapter.

1. The app opens `GET /v1/auth/github/start?redirect_uri=…&code_challenge=…&state=…&device=…` in the browser. `redirect_uri` must be a loopback address on any port (RFC 8252) or `quark://`; the challenge must be PKCE S256.
2. GitHub calls back to `/v1/auth/github/callback`. The control plane finds or makes the user and redirects to the app's `redirect_uri` with a one-time code that lasts two minutes.
3. The app trades it with its PKCE verifier at `POST /v1/auth/token` for a refresh token and a 15-minute session token.
4. `POST /v1/auth/refresh` rotates the refresh token on every use. A refresh token used twice revokes every token of that sign-in, so a stolen copy signs both holders out. `POST /v1/auth/logout` revokes too. Refresh tokens last 30 days unused.

Tokens, codes and invitations are random 256-bit values, shown once and stored only as hashes.

## API

| Route | Who |
|---|---|
| `GET /healthz`, `GET /.well-known/jwks.json` | anyone |
| `GET /v1/me` | signed in |
| `POST /v1/orgs {name}` | signed in; becomes its admin |
| `POST /v1/invitations/accept {code}` | signed in; the named GitHub login when the invitation names one |
| `POST /v1/tokens {data_plane}` | a member of that data plane's org: a `user` token with their role, and the core's address |
| `GET /v1/orgs/{org}/members`, `GET …/data-planes` | any member |
| `PATCH /v1/orgs/{org}/members/{user} {role}`, `DELETE …` | admin (anyone may leave); never leaves an org with no admin |
| `POST /v1/orgs/{org}/invitations {role, login?}` | admin; the code is shown once, valid 7 days |
| `POST /v1/orgs/{org}/data-planes {name, region}`, `DELETE …/{dp}` | admin; the registration code is shown once |
| `POST /v1/data-planes/{dp}/register {code, jwk, address, version}` | the core, once, with its registration code |
| `POST /v1/data-planes/{dp}/heartbeat {address, version, epoch, nodes}` | the core, with its own `core` token |
| `GET /v1/data-planes/{dp}/jwks.json` | anyone: the core's public key |

People outside an org get 404 for it, not 403, so org ids can't be probed. Errors are `{"error": {"code", "message"}}`.

## Data model

Postgres tables: `users`, `identities` (provider + subject → user), `orgs`, `memberships` (role), `invitations`, `data_planes` (status `pending` → `active` → `deleted`, the core's JWKS, address, version, epoch, last heartbeat), `login_states`, `login_codes`, `refresh_tokens`. Schema: `crates/quark-control/migrations`.

## Not yet

- Deploying a data plane from the control plane (today the deployer runs the data plane's stack and hands the core its registration code).
- Waking a stopped core, and routing GitHub webhooks to it.
- w3id sign-in; device management in the app.
