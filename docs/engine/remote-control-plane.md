# The control plane

Status: built, 2026-12-10. Code: `crates/quark-control`. Tokens and roles: [remote auth](remote-auth.md).

One multi-tenant service for everyone. It signs people in, keeps orgs, members and roles, keeps the registry of data planes, and gives a person a 15-minute token for one data plane.
It never sees code, transcripts, task state or any tenant's secrets: each data-plane core keeps those (CRED-1).
If it is down, running data planes keep working, and clients holding a valid token keep working until it expires.

## Running it

`quark-control` is one stateless binary over Postgres. On AWS it runs on Fargate behind CloudFront and an internal load balancer, with RDS Postgres ([Quark on AWS](remote-aws.md), `deploy/aws/control/Dockerfile`). On the local Quark Cluster it runs in namespace `quark-cloud` beside a Postgres StatefulSet (`deploy/k8s/k8s/cloud/quark-cloud.yaml`): `just kind-up` builds it from the checkout and keeps its signing key and database password in a Secret, and `just kind-open` serves it at `http://quark.localhost:8091`. For GitHub sign-in, run `just kind-cloud-github-app <name>` once: it registers Quark Cloud's GitHub App with one click on GitHub (callback `http://quark.localhost:8091/v1/auth/github/callback`) and keeps its client, id and private key in `~/.config/quark-cloud/github-app.json`, outside every checkout, so `kind-up` from any checkout or worktree signs people in with GitHub and gives Clusters repo tokens. `QUARK_CLOUD_GITHUB_*` in `deploy/k8s/.env` override it, for an App registered by hand. Without an App it uses the dev identity, and the port stays on localhost. There, `http://quark.localhost:8091` is the gateway's cluster listener: it serves each Cluster's app at `/dp/<id>/` and sends every other path to quark-control. A browser signs in at `/` (Sign in with GitHub) and keeps an httpOnly session cookie, which the gateway trades with quark-control (`POST /v1/auth/web/token`) for a short `user` token for the Cluster it opens.

| Setting | Meaning |
|---|---|
| `QUARK_CONTROL_URL` | Public https URL; also the token issuer (`iss`). Plain http only for a URL on this machine: `localhost`, `*.localhost` (such as `http://quark.localhost:8091` on the local Quark Cluster) or loopback |
| `QUARK_CONTROL_DATABASE_URL` | Postgres URL, injected as a secret |
| `QUARK_CONTROL_DATABASE_HOST`, `_PORT`, `_NAME`, `_USER`, `_PASSWORD` | Instead of the URL: its parts, as RDS hands them out (user and password from its managed secret) |
| `QUARK_CONTROL_DATABASE_CA` | Extra CA roots (the image sets the RDS bundle) |
| `QUARK_CONTROL_SIGNING_KEY` | `<kid>.<seed>` from `quark-control keygen`, injected as a secret |
| `QUARK_CONTROL_GITHUB_CLIENT_ID`, `_SECRET` | The GitHub OAuth app people sign in with. Without them sign-in answers 503 and everything else (keys, registration, heartbeats) works |
| `QUARK_CONTROL_GITHUB_APP_ID`, `_KEY` | The Quark GitHub App and its private key (PEM), for cores' installation tokens ([GitHub on a data plane](remote-github.md)). Without them cores get no GitHub tokens |
| `QUARK_CONTROL_APNS_KEY`, `_KEY_ID`, `_TEAM`, `_APP` | Apple's push key, for notifications in the iPhone and iPad app ([Notifications](push.md)). Without it none are sent |
| `QUARK_CONTROL_SIGN_IN`, `QUARK_CONTROL_ADMINS` | Who may sign in. `open` (default): any GitHub account. `allowlist`: only the deployment admins in `QUARK_CONTROL_ADMINS` (comma-separated numeric GitHub user ids, required), the people they add on the console's Access page (`/v1/sign-in`, kept by GitHub id), and anyone with a pending org invitation (added to the list when they first sign in). Others get the invite-only page and no account. Removing someone revokes their refresh tokens and withdraws their invitations. `QUARK_CONTROL_SIGN_IN` only seeds the rule at first start (table `instance_settings`); after that admins change it on the Access page (`PUT /v1/sign-in/rule {mode}`), and it takes effect at once. With no admins it is always open |
| `QUARK_CONTROL_TEST_PEOPLE` | `true`: the sign-in page also offers made-up test people (subject `test-<login>`), beside GitHub, to try invitations and a second developer. Refused unless `QUARK_CONTROL_URL` is on this machine. On in the local Quark Cluster |
| `QUARK_CONTROL_DEV_IDENTITY` | A login. While no GitHub OAuth app is set, sign-in skips GitHub and signs in this one person (subject `dev-<login>`). Refused unless `QUARK_CONTROL_URL` is on this machine. For the local Quark Cluster and tests |
| `QUARK_CONTROL_CLUSTERS_URL`, `QUARK_CONTROL_CLUSTERS_TOKEN` | The Quark Cluster's cluster API (workspace-gateway's cluster listener, `deploy/k8s/services/workspace-gateway/clusters.go`) and its token. Set, a data plane created with region `cluster` is made there, and a person's first visit to `/` in a browser makes their personal Cluster |
| `QUARK_CONTROL_LISTEN` | Default `0.0.0.0:8080` |

Migrations run at start under an advisory lock, so tasks starting together don't race.

`quark-control bootstrap` makes the first admin before anyone can sign in. It takes the admin's numeric GitHub id and login, an org name, a data plane name and region, and the sha256 of a registration code the deployer made. It creates the user (who signs in later with that GitHub account), the org with them as admin, and a pending data plane, and prints their ids as JSON. Running it again finds what exists and renews the code of a data plane that hasn't registered. The code itself goes only to the data plane's Secrets Manager path; the control plane sees its hash.

## Sign-in

GitHub sign-in is OAuth 2.0, not OpenID Connect, so each identity provider is an adapter (`idp::IdentityProvider`) that ends in a stable subject, a login and a name. w3id (OIDC) is the next adapter.

`GET /.well-known/quark-cloud.json` says which sign-in parameters the start route takes — the start parameters and the code-challenge methods — as a fixed answer that needs no sign-in and says nothing about the installation. Fields may be added under `schema` 1 and readers ignore what they don't know; a change that breaks readers gets a new number. A missing answer tells a client nothing: it can come from an older Quark Cloud, but also from a proxy or an outage, so a client must not take it for an older Quark Cloud. `start_parameters` names only the two ways to say where to return, and a client sends exactly one of them; `code_challenge` (required), `state` and `device` are not in the list.

1. The desktop app asks Quark Cloud itself for the identity provider's page: it sends `GET /v1/auth/github/start` with `redirect_port` (meaning `http://127.0.0.1:<port>/signed-in`, because AWS WAF's common rule set refuses (403) a query that holds a loopback URL), a PKCE S256 `code_challenge`, `state` and `device`, and opens the page the answer points to in the browser. `redirect_uri` must be a loopback address on any port (RFC 8252) or `quark://`. How the app decides on `redirect_port` first, and when it uses the old `redirect_uri` form instead, is in [How the desktop app starts a sign-in](#how-the-desktop-app-starts-a-sign-in) below.

2. GitHub calls back to `/v1/auth/github/callback`. The control plane finds or makes the user and redirects to the app's `redirect_uri` with a one-time code that lasts two minutes.
3. The app trades it with its PKCE verifier at `POST /v1/auth/token` for a refresh token and a 15-minute session token.
4. `POST /v1/auth/refresh` rotates the refresh token on every use. A device can lose the answer with its new token, so for a day the last spent token still works while its replacement is unused, and the lost replacement stops working. Any other spent token revokes every token of that sign-in, so a stolen copy signs both holders out. `POST /v1/auth/logout` revokes too. Refresh tokens last 30 days unused.

### How the desktop app starts a sign-in

Before each browser sign-in the desktop app asks Quark Cloud what sign-in it takes: `GET /.well-known/quark-cloud.json`, at most 3 seconds per try, at most two tries (one more only when no connection could be made), no redirects followed, at most 16 KB read. The answer is fixed content — the start parameters and code-challenge methods the start route takes — with `Cache-Control: no-store`. Unknown extra fields are ignored; a change that breaks readers gets a new `schema` number.

| Discovery answer | Start request | Old way |
|---|---|---|
| 200, valid, `redirect_port` and `S256` listed, `schema` 1 | `redirect_port`, once | never |
| An integer `schema` above 1 (whatever else the answer holds), or a schema-1 answer without `redirect_port` or `S256` | none; "This Quark Cloud needs a newer version of Quark. Update the app and try again." | never |
| "Not here": 404, a redirect, or a 200 with a web page (`text/html`) | `redirect_port`, once | only on the exact old refusal |
| Anything else: 403, 429, 5xx, a timeout, no connection, broken or non-discovery JSON, a 200 with another content type | `redirect_port`, once | never; if the start gives the exact old refusal, "Couldn't check what this Quark Cloud supports. Try again in a moment." |

The exact old refusal is status 400 whose whole body (at most 1 KB) is exactly:

```
Failed to deserialize query string: missing field `redirect_uri`
```

Only a Quark Cloud from before #650 gives it. A similar text, a longer body, or the text inside JSON does not match. The old way is one start request with `redirect_uri=http://127.1:<port>/signed-in` (the short spelling, because the WAF refuses the long one), with the same challenge and `state`. It is needed only for 0.5.0-beta.1, 0.5.0-beta.2 and builds up to fde1f85, and is removed once the oldest supported Quark Cloud is 0.5.0-beta.3 or later.

The sign-in page's address is opened only if it is https, or http on this computer (`localhost`, `*.localhost`, or a loopback address) when Quark Cloud itself runs on this computer. All Quark Cloud requests use a client that does not follow redirects, so a redirect at token exchange, refresh, device token requests or sign-out is an error: a 301, 302, 307 or 308 there says "This Quark Cloud's address has moved", without the new address (other 3xx codes stay plain status lines). Text from a server is shown only from Quark's own JSON error (`error.message`), cleaned — each line break and tab becomes one space, control and invisible/format characters are removed (U+200C and U+200D stay), then trimmed and cut at 300 characters — and a message that cleans to nothing counts as no reason. A 403 without such a message on a sign-in request says "Quark Cloud's firewall refused the sign-in", on other requests "Quark Cloud's firewall refused the request". A success answer that can't be read shows the fixed text "Quark Cloud gave an answer Quark can't read", never the parse error, which can hold text from the server.

Tokens, codes and invitations are random 256-bit values, shown once and stored only as hashes.

A browser signs in at `/` with the same flow and keeps the refresh token as an httpOnly session cookie. Two routes use that cookie:

- `POST /v1/auth/web/token {data_plane}`: the gateway trades it for a `user` token for the Cluster the browser opens.
- `POST /v1/auth/web/session`: a page on Quark Cloud's own origin (the admin console, or the Quark app in the browser) trades it for a 15-minute session token, which it uses to call this API. Only a request whose `Origin` is Quark Cloud's own address gets one.

The admin console is a web app of its own at `/console/`, for an org's Clusters and people across all of its Clusters. It is built from `app/` (`npm run build:console`) into the image, and quark-control serves its files from `QUARK_CONTROL_CONSOLE_DIR` (default `/usr/share/quark-control/console`). Its pages need a signed-in browser; signing in comes back to the page. The Quark app links to it.

`/device` signs another device in by the code it shows (the device flow's `verification_uri`).

An invitation link is `/invite/<code>`. It shows the org, the role and who sent it. Someone who isn't signed in signs in first and comes back to it. Joining is a same-origin `POST` to the same address.

## API

| Route | Who |
|---|---|
| `GET /healthz`, `GET /.well-known/jwks.json`, `GET /.well-known/quark-cloud.json` | anyone |
| `GET /v1/me` | signed in |
| `POST /v1/orgs {name}` | signed in; becomes its admin |
| `POST /v1/invitations/accept {code}` | signed in; the named GitHub login when the invitation names one |
| `POST /v1/tokens {data_plane}` | a member of that data plane's org: a `user` token with their role, and the core's address |
| `GET /v1/orgs/{org}/members`, `GET …/data-planes` | any member; a data plane carries `created_by`, who made it |
| `GET /v1/orgs/{org}/fleet` | any member: what the Quark Cluster says about each active Cluster now (`state`, such as `running` or `suspended`, `current`, whether it runs the newest image, and its `worker_hosts`); `reachable` is false when it answered for none |
| `POST /v1/orgs/{org}/data-planes/{dp}/suspend`, `…/upgrade` | the Cluster's owner or an admin: put it to sleep, or move its core and worker hosts to the newest image (each goes to sleep first and cold-boots on its next use, files kept) |
| `GET /v1/orgs/{org}/agent-policies` | any member: which agents the org allows and how its people may sign in to each (`subscription`, `api_key`); an agent not listed is allowed either way |
| `PUT /v1/orgs/{org}/agent-policies/{harness} {allowed, subscription, api_key}` | admin; an allowed agent keeps at least one way to sign in. Everyone signs in to an agent as themselves: the org approves agents and ways of signing in, and never holds the credential |
| `PATCH /v1/orgs/{org}/members/{user} {role}`, `DELETE …` | admin (anyone may leave); never leaves an org with no admin |
| `POST /v1/orgs/{org}/invitations {role, login?}` | admin; the code is shown once, valid 7 days |
| `GET /v1/orgs/{org}/invitations`, `DELETE …/{id}` | admin: the invitations nobody has used yet (never their codes), and withdrawing one |
| `POST /v1/orgs/{org}/data-planes {name, region}`, `DELETE …/{dp}` | admin; the registration code is shown once. Deleting a `cluster`-region Cluster marks it `deleting` first (keys and registration code cleared), asks the Quark Cluster, and marks it `deleted` only once the Quark Cluster confirms (204). Until then `DELETE` answers 502 `delete_unfinished`, Quark Cloud asks again by itself with a growing wait (one minute after a failed try, doubling up to one hour; six minutes only when the first ask left no answer, kept in the database), and the person can try again. Wake, suspend and upgrade are refused (409 `deleting`) while it is `deleting`. A `cluster`-region Cluster with no gateway configured counts as a gateway that does not answer. A Cluster deployed by hand, with no Quark Cluster to ask, is forgotten at once |
| `POST /v1/orgs/{org}/data-planes/{dp}/remove {confirm_id}` | a deployment admin only: removes a `deleting` Cluster from Quark Cloud anyway, when a gateway is gone for good. The Cluster must be `deleting` after at least one failed try, and its id typed (`confirm_id`). A client must name in its second confirmation what may be left behind at the gateway: the core, worker hosts, encrypted secrets, saved state, and the key. A record of who did it, when, and which Cluster id is kept in `removed_clusters`, apart from the org, so it outlives the org. The instance fleet (`GET /v1/instance/fleet`) lists `deleting` runtimes with `delete_attempts` and `last_delete_attempt_at` next to `status` |
| `POST /v1/data-planes/{dp}/register {code, jwk, address, version}` | the core, once, with its registration code |
| `POST /v1/data-planes/{dp}/heartbeat {address, version, epoch, nodes}` | the core, with its own `core` token |
| `GET /v1/instance/fleet`, `…/alarms`, `…/history` | a deployment admin: every org, runtime, worker host and node with its use, and the alarms. A runtime still `deleting` after an hour with at least five failed tries, or after six hours however few, raises a `runtime-deleting:<id>` alarm (`needs`), timed from when it first became `deleting` (`deleting_since`); it clears when the runtime is deleted or removed |
| `GET /v1/instance/runtimes/{dp}` | a deployment admin: one runtime's worker hosts and workers, joined from its core's last heartbeat (table `runtime_fleet`) and the Quark Cluster's word now. Names, states and use only |
| `PUT /v1/instance/runtimes/{dp}/memory {gib}` | a deployment admin: give one runtime more memory, or the default again (null). One that is up is saved and restarts |
| `PUT /v1/instance/nodes/{node}/hold`, `DELETE …` | a deployment admin: stop new wakes on a node, or allow them again. What runs there stays until it sleeps |
| `GET /v1/data-planes/{dp}/jwks.json` | anyone: the core's public key |
| `GET /v1/orgs/{org}/github` | any member: the linked installation; for an admin, the installations they may link |
| `PUT /v1/orgs/{org}/github {installation_id}`, `DELETE …` | admin; only an installation on their own GitHub account or an organization they own |
| `POST /v1/data-planes/{dp}/github-token` | the core: an hour's token for its org's installation, minted per call and never stored |
| `GET /v1/data-planes/{dp}/agent-policies` | the core: its org's agent policies. The core asks every five minutes, keeps the last answer (`quarkd::agent_policies`), serves it to the app at `GET /v1/agent-policies`, and refuses with 403 `not_allowed_by_org` an account, key or token the org doesn't allow. Before the first answer, and from an older Quark Cloud (404), every agent is allowed either way |
| `GET /v1/data-planes/{dp}/agent-sidecar` | a Quark Cluster's core: `{"enabled": false}` without a sidecar, else `{"enabled": true, config, agent_env, user_id, org_id}`, the deployment's sidecar settings and agents' variables with the runtime owner's ids. The core adds each actor's own `AGENT_SIDECAR_RUNTIME_ID`, asks at start and every five minutes, writes the settings in every actor and gives the variables to every agent ([Agent sidecar](../configuration/agent-sidecar.md)). Any other data plane gets 404, as from an older Quark Cloud: no sidecar |

People outside an org get 404 for it, not 403, so org ids can't be probed. Errors are `{"error": {"code", "message"}}`.

## Data model

Postgres tables: `users`, `identities` (provider + subject → user), `orgs`, `memberships` (role), `invitations`, `data_planes` (status `pending` → `active` → `deleting` → `deleted`, the core's JWKS, address, version, epoch, last heartbeat; `delete_attempts` and `last_delete_attempt_at` hold the growing wait before asking the Quark Cluster again), `removed_clusters` (an instance administrator removing a `deleting` Cluster from Quark Cloud anyway: who, when, which Cluster id; no foreign keys, so it outlives the org), `login_states`, `login_codes`, `refresh_tokens`. Schema: `crates/quark-control/migrations`.

Deleting an org with `confirm_name` marks the org as being deleted (no new Clusters), marks each Cluster `deleting` and asks the Quark Cluster for each; the org goes only once every Cluster is `deleted`. Otherwise it stays, with 502 `delete_unfinished`, and the background round finishes it once its last Cluster is gone.

Going back to an older version: it ignores the mark (`deleting_since`) and the `deleting` status, so nothing asks again for a `deleting` Cluster there, and the person cannot make a new one until they delete it again (the same can show for a moment during a roll-out). The organisations with a mark are listed by `SELECT id, deleting_since FROM orgs WHERE deleting_since IS NOT NULL`. On the next upgrade, the background round clears the mark — and leaves the organisation and its live Clusters — when a Cluster was made after the mark; only a new confirmed deletion deletes it.

## Not yet

- Deploying a data plane from the control plane (today the deployer runs the data plane's stack and hands the core its registration code).
- Waking a stopped core, and routing GitHub webhooks to it.
- w3id sign-in; device management in the app.
