# quarkd as a data-plane core

Status: built, 2026-12-10. Code: `crates/quarkd/src/remote_core.rs`. Tokens and roles: [remote auth](remote-auth.md). The control plane: [the control plane](remote-control-plane.md).

A data plane is one tenant's Quark: its Projects, event log, dispatch, coordinators, PR center, Beads and secrets. Its **core** is the same quarkd the Mac runs, started with `--role core`:

```sh
quarkd serve --role core \
  --data-plane dp_… \
  --control-plane https://quark.example.com \
  --address https://quark.example.com/dp/dp_… \
  --region us-west-2 \
  --kms-key alias/quark-dp_… \
  --public-listen 0.0.0.0:8443
```

(Every flag also reads `QUARKD_*`; the region reads `AWS_REGION`.)

## Two listeners

| Listener | Who | Auth |
|---|---|---|
| Loopback (`127.0.0.1:7777`), unchanged | workers' hooks and MCP (through the relay), the coordinator's hands, local tools | none: only this machine can reach it |
| Public (`0.0.0.0:8443`) | the app, through the load balancer | a `user` token from the control plane on every request |

The public listener serves the app's `/v1` API and `GET /v1/remote`. It never serves the worker routes or the coordinator's hands, so nothing from the internet can act as a worker.
`GET /v1/health` is open, for the load balancer's health check.

## The gate

Every other request on the public listener needs `Authorization: Bearer <token>`: a `user` token whose issuer is the control plane, whose audience is this data plane, and whose signature checks against the control plane's JWKS.
The core fetches the JWKS at start and again when a token names an unknown key, at most once a minute.
A webview can't add headers to a WebSocket, so the app offers the token as a subprotocol: `Sec-WebSocket-Protocol: quark.v1, bearer.<token>`. The server answers `quark.v1`. A URL would end up in the log of every server and proxy on the way. Servers that read it there say so in `X-Quark-Socket-Auth` on every answer (`gateway` or `core`); the app falls back to `?access_token=`, which only a WebSocket upgrade may use, for a server that doesn't. On a Quark Cluster the gateway passes the token on to the core as the `Authorization` header only.

No secret goes into a log. Everything `quarkd`, Quark Cloud, the relay and the gateway log goes through one redactor (`crates/quark-redact`, `redact.go` in the Go services), and so do diagnostics findings and the logs of gate checks. It removes what looks like a key or a token and the exact values of the secrets the process holds. The edge's access log leaves out query strings and invitation codes, and the WAF keeps no request samples.

The token's role must allow the request's action ([policy table](remote-auth.md#roles-and-the-policy-table)):

- `GET` and `HEAD` are **View**.
- Every route that changes something is placed in one table (`remote_core::RULES`) as **Steer**, **Answer**, **Merge** or **Admin**. Accounts, credentials, dispatch, Projects' settings, repos, triggers, personas, setup and updates are Admin; decisions and memory proposals are Answer; PR actions are Merge; tasks, messages, terminals, side chats, artifacts and issue drafts are Steer.
- A change no row names is **Admin**: a new route is admin-only until it is placed.

Refusals are `401` (no or bad token) and `403` (role too low), with `{"error": {"code", "message"}}`.

## Secrets

A core keeps every secret in AWS Secrets Manager instead of the Keychain (`secrets::SecretsManager`, through the `aws` CLI and the instance role). The service names don't change: `quark/accounts/<id>/host-token` is secret `quark/<data plane>/accounts/<id>/host-token`, so the core's role, scoped to `quark/<data plane>/*`, reaches only its own data plane's secrets.
New secrets are encrypted with the data plane's KMS key and tagged `quark:data-plane`. Values go to the CLI on stdin, never its command line. Reads are cached for a minute.

## Accounts

No one logs in on a core, so its harness accounts are **token accounts** (CRED-2 (a)): a label and a token made with the harness's `host_token_command` (`claude setup-token` for Claude Code), added in the app's Accounts screen. The token is the account's host token, kept in Secrets Manager. Unlike a directory account's, it signs in on the core too: launches carry `QUARK_SECRET_<host_token_env>` for the core (the coordinator, which `coordinator_env` resolves) and `QUARK_HOST_SECRET_<host_token_env>` for workers on nodes. With no pool named, a coordinator or worker takes a ready token account before a default login that isn't known to be signed in, as on a core. A token account has no config directory, so its agents keep their sessions in the harness's default one. Its quota is not read yet.

**Each person's own sign-in.** Everyone signs in to an agent as themselves. Any member, not only an admin, adds an account in Accounts. The core records the caller as its owner (`account_owners`; `Account.owner`), and only work in Projects that person owns runs under it: their coordinators, their workers (`Accounts::lease`, `pool_accounts`, `next_account`, and dispatch's `accounts_for`). An account with no owner (the Cluster's built-in logins, or one from before accounts had owners) serves every Project, and its admins look after it. The org holds no sign-in: a Cluster takes away any org-provided key accounts left from before (`org_agents::reconcile` to none). Only the person who added an account sees it (`GET /v1/accounts` lists only theirs, plus the Cluster's own logins nobody added) and changes it, plans a change to it or grants it Keychain access (403 `not_your_account`; 404 for someone else's), admins included: admins don't add or change sign-ins, they choose which agents, and which ways in, are available (`quarkd::agent_policies`).

The core instance has the same harness CLIs and `gh` as the node image, since coordinators run there.

## Registration, heartbeat and epoch

- **Key.** On first start the core makes an Ed25519 key and keeps it as `quark/core/signing-key`. It never leaves the data plane.
- **Registration.** If `<home>/remote/registered.json` is missing, the core reads `quark/core/registration-code` (written by whoever deployed the data plane), registers its public key and address with the control plane, records the org, and deletes the code.
- **Heartbeat.** Every minute: address, version, epoch and node count, signed with a 5-minute `core` token. It also carries what Quark Cloud's console shows of the runtime: its Projects, and its worker hosts and workers for the instance admin's live map (`fleet`, `quarkd::fleet_report`): each host's health and last sample, and each unfinished worker's title, harness, state, host and memory, at most 200. The title goes through the redactor; no transcript, code or prompt is sent. It costs no sampling of its own: the numbers are the ones admission control took last.
- **Epoch.** `<home>/remote/epoch` rises on every start and is reported by `GET /v1/remote`. A client that sees it change re-reads state instead of trusting its event cursor, since a restore from Litestream can lose the last second of the log.

## Durability (D-B)

On its own instance (`deploy/aws`), the core's SQLite databases are streamed to the data plane's S3 prefix by Litestream, a sidecar that runs beside quarkd on the instance. On a new instance, the boot script restores them before quarkd starts. The instance runs in an Auto Scaling group of one. The deploy templates set this up.

In a Kubernetes actor the core's whole home is in memory, and Substrate saves it only by snapshot, hours apart. So the workspace gateway keeps a copy of it in object storage:

- **What is copied.** The home directory: Quark's databases and event log, sealed secrets, Beads, workspaces, the coordinators' conversations and the copies of workers' conversations. Not caches, logs, `node_modules` and build output marked with a `CACHEDIR.TAG`.
- **How.** About every 20 seconds the gateway asks the core what changed (`quarkd state-copy pack`) and stores the answer. The core has no access to the storage. Databases are read inside a read transaction, so a copy never holds half of one.
- **After a crash.** The core comes back as its last snapshot, sees that the copy is newer, and the gateway sends it the copy. Quark and its agents are stopped, the home becomes what the copy says (`quarkd state-copy restore`), and Quark starts again, as after an upgrade: agents resume their sessions.
- **What a crash can still cost.** What changed since the last copy: usually up to about 20 seconds, up to about a minute when the home is large and slow to look through, and longer while the first copy of a large home is being made. A coordinator's turn that was running is cut short.
- **When there is no copy.** Without a bucket (`STATE_BUCKET`), or with a core older than this, a crash costs everything since the last snapshot.

## In a Kubernetes actor

A Quark Cluster on Kubernetes (`deploy/k8s`) runs its core in a Substrate actor, with the workspace image's layout. Three settings make that work:

- **Hosted core.** `--role core` together with `--hosted-listen` and `--web-dir`: the hosted listener serves the web app and the full API (shells included), behind the same token gate and route policy as the public listener, which isn't started. Shells are admin-only, reads included: watching one is as much as typing in it.
- **Internal control plane address.** `--control-plane` stays the issuer people's tokens are checked against (the public URL, such as `http://quark.localhost:8091` on a laptop). `--control-plane-internal` is where the core fetches keys, registers and heartbeats, such as `http://quark-control.quark-cloud.svc.cluster.local:8080`. Plain http is allowed only for a URL on this machine (`localhost`, `*.localhost`, loopback) and, for the internal address, a cluster service (`*.svc`, `*.svc.cluster.local`).

  Do not change `--control-plane` until quark-gn8 (a list of earlier addresses, so owners recorded under them still match) is done: stored Project and sign-in owners carry the address they were recorded under, and changing it would make people lose access to their Projects and sign-ins.
- **Sealed secrets file.** `--secrets-key-file <path>` keeps secrets in `<home>/remote/secrets.sealed` instead of Secrets Manager: each value sealed with ChaCha20-Poly1305 under a 32-byte key (raw or base64 in the file), with its service name as associated data. The key lives outside the actor and is handed in on every boot, so the durable home alone opens nothing. `--region` is then not needed. Since nothing outside quarkd can write that file, the registration code comes in a file too (`--registration-code-file`), read on first start only.

## Not yet

- Nodes dialling in over the relay (next), and the node count in the heartbeat.
- Auditing each request's user in the event log (the claims are on the request already).
- Viewing the audit log ([audit-log.md](audit-log.md)): secret and account changes are now written there, in one entry shape with an accountable person. Who may read it, and how long it is kept, is not decided yet. Backups copy `quark.db` whole, so they hold these records too.
- Waking a stopped core from the control plane.
