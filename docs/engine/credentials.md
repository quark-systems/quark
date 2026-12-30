# Credentials

Quark keeps the secrets workers sign in with in one secret store, each tied
to its owner. A secret never reaches the database, the event log or a
command line: the database records only that one is kept (its last four
characters and when it was set), and a worker's environment carries a
reference (`QUARK_SECRET_<VAR>=keychain:<service>`, whichever store it is in)
the supervisor resolves for the one session it starts
(`quark_supervisor::secrets`). A secret that can't be read stops that launch
with the reason; a worker never starts without a variable it should have.

## Where they are kept

| quarkd runs | Secrets are in |
|---|---|
| on Linux, hosted or not | the system keyring when it is usable, else a sealed file ([below](#on-linux)) |
| on macOS | the login Keychain, account name `quark` |
| on macOS, hosted | nowhere, unless started with `--disable-keychain=false` (then the Keychain): it can ask on the Mac's own screen, where nobody may be looking |
| hosted with `--hosted-allow-anyone-unsafe` | nowhere, unless started with `--disable-keychain=false`: nothing checks who opens it ([hosted-listener.md](hosted-listener.md)) |
| as a data-plane core | Secrets Manager, or a sealed file with a key handed in ([remote-core.md](remote-core.md)) |
| with `--disable-keychain=true` (`QUARKD_DISABLE_KEYCHAIN=true`) | nowhere |

`/v1/health` says which under `capabilities.secrets` (`keychain`, `local`,
`managed` or `none`, with the reason in `secrets_off`). Where nothing is kept,
setting a secret answers `501 keychain_disabled` with the reason, and the app
shows it.

## On Linux

**Which store.** Each time a secret is saved, Quark asks the system keyring
(the freedesktop Secret Service: GNOME Keyring, KeePassXC, KWallet) whether
it can take it: the service is running on quarkd's session bus, answers
within 5 seconds, and its default collection is unlocked. If so the secret goes there.
Otherwise it goes to the sealed file. A replaced value follows the same rule,
so it can move. Quark never asks for a keyring to be unlocked, never starts
one, and never copies a secret from one store to the other on its own.

`GET /v1/projects/{id}/secrets` and the account and token answers say where
each one is (`kept_in`: `keyring` or `file`), as the app does. `storage`
there says where the next would go, and what is wrong, if anything.

**Files.** `<home>/secrets/` (usually `~/.quark/secrets/`, mode 0700) holds:

- `secrets.json` (0600): which store has each secret, and the values kept in
  the file, each sealed with ChaCha20-Poly1305 for its own name.
- `key` (0600): the 32-byte key they are sealed with, made with the first one.

Quark refuses to use either when another user owns it or can open it, when the
key is missing or not the one the values were sealed with, and when the record
is damaged. The error names the file and the fix. It never makes a new key
while the file still holds sealed values.

**When the keyring is locked or gone.** A desktop keyring is usually unlocked
by signing in to the desktop. After an unattended restart it stays locked, so
workers that need a secret kept there don't start, and System health says so.
Either unlock the keyring, or save the value again: with the keyring locked it
goes to the file, which needs nobody to unlock it. The old value stays in the
locked keyring until Quark can delete it, which it does at its next start or
the next look at the project's secrets with the keyring unlocked; until then
it is shown (`old_copy`, `storage.old_copies`). The same goes for removing a
secret. On a machine that must restart unattended, save secrets while no
keyring is unlocked.

**What protects them, and from whom.**

| | System keyring | Sealed file |
|---|---|---|
| Another user of the machine | protected | protected by file permissions |
| A copy of the disk or a backup | protected by the keyring's password while that is strong | protected only if the copy lacks `key`; with both files anyone can read them |
| Any program running as the same user, a worker included | **not** protected while unlocked | **not** protected |
| root | not protected | not protected |

A project's workers get the real value and can read it. Workers run as the
same user as quarkd, so another project's worker that goes looking can also
reach either store unless it is isolated. People who can open a hosted Quark
can set, replace and remove secrets and use its terminals: whoever may pass
the gateway is trusted with all of it. Quark has no roles outside a Quark
Cluster.

**Backup and loss.** Back up `secrets.json` and `key` together to be able to
restore, and keep the copy as safe as the secrets themselves; to back up the
home without giving them away, leave out `secrets/key`. Quark's own backups
before an update hold only the databases. Values in the keyring are in the
keyring's own files, not in the Quark home. If `key` is lost, its values can't
be recovered: put it back from a backup, or remove those secrets and add them
again (make new ones where you no longer have the value). A home moved to
another machine takes along what is in the file, not what is in the keyring.

## Credentials

| Credential | Owner | Service | Set in | Used for |
|---|---|---|---|---|
| API key | a key account (Bob), or a default account given one (Kiro) | `quark/accounts/<id>` | Accounts | the harness's `account.key_env` on every launch and quota read (quark#151, #228) |
| Host token | an account of a harness with `account.host_token_env` (Claude Code) | `quark/accounts/<id>/host-token` | Accounts › Worker hosts | that variable (`CLAUDE_CODE_OAUTH_TOKEN`) on launches on a worker host, where the account's config directory does not reach |
| GitHub token | a Project | `quark/projects/<pid>/github-token` | Project Settings › GitHub token | the Project's clones and `gh` on worker hosts |
| Project secret | a Project | `quark/projects/<pid>/secrets/<id>` | Project Settings › Connections › Secrets | the variable it names, in the Project's workers |
| Classifier key | the dispatch classifier | `quark/classifier` or `quark/classifier/<name>` | Rule editor (classifier key) or `PUT /v1/classifier-key` | the System-1 call for a `system1` classifier |

## Classifier credential

A `classifier.credential` of `keychain:<service>` names a System-1 key by
service, never the key itself. It may name only `quark/classifier` or a
name under it, checked exactly (case, spaces and `..` count) when the
settings are saved and again when the key is read: the store also holds
`quark/accounts/…`, `quark/projects/…` and `quark/hosts/…`, and a
classifier must never send one of those to a server of choice. On macOS
it is read with `security find-generic-password -s <service> -w`, under
any account, so an item the user stored themselves keeps working, but
nothing under Quark's own `quark/` names; on Linux it is read through
the store above (`LocalSecrets`: the keyring when the record names it,
else the sealed file), through the same `quark_supervisor::Secrets` code
the supervisor uses for workers. A key saved through Quark is bound to
the provider and server it was saved for: the binding rides in the same
store value as the key, written in a single `set`, and every read path
(the secret store on Linux, `security` on macOS) checks it, so changing
either refuses the key until it is entered again, and a crash or a
failed replace never leaves a key without its binding. A refused or missing credential goes through the
classifier's normal `on_failure` handling — set `TYPESAFE_API_KEY` in
quarkd's environment instead, or use a credential-free local Ollama
classifier. Either way the read is time-bounded and never prompts: a
locked or unanswering keyring is a clear failure naming the service, not
a wait, and the value never reaches a log, event, API answer or command
line.

## Worker access tokens

Each worker generation gets a random 256-bit access token when it is
launched, in the form `qkw_` followed by 43 base64url characters. That
form is what Quark's redaction strikes out wherever the token appears
bare in stored text, without needing a `Bearer` or a `NAME_TOKEN=`
around it. The token of a worker already running keeps its old form
(64 hex digits) until its next start, and a bare old-form token is not
struck out until then. Quark does not filter the agents' own transcript
files, artifacts or issues, so a token a worker writes there by hand
stays there. The generation id in the worker addresses
(`/v1/worker/.../mcp/<task>/<generation>`, `/hooks/...`, `/memory/...`)
is a plain identifier: it appears in folder names, log lines and the
brief. The token is the only credential: the routes require it as
`Authorization: Bearer <token>`, compared in constant time against the
SHA-256 hash of the token.

Only the hash is stored, in the `supervisor.launched` event, so quarkd
can still check it after a restart without the event log ever holding
the token, and nothing serves or exports the token from there. The
token reaches the worker only through its environment
(`QUARK_WORKER_TOKEN`, and `QUARK_WORKER_AUTHORIZATION` for harnesses
whose MCP config takes a ready Authorization value) or through a
private (0600) file in its generation directory; harness configs name
the environment variable, never the value, so it is not on any command
line, in the brief, or in a log line. Hooks send it as a header from
the environment: `printf 'Authorization: Bearer %s\n' "$QUARK_WORKER_TOKEN" |
curl -H @- ...`, so the token is on curl's standard input, never in its
arguments (an unquoted `-H Authorization: Bearer $token` would split
into four words and put the token in `ps`). With no token -- a worker
launched before the token existed -- the hook and the memory script
ask without a header. The relay forwards worker bytes unchanged, so worker
hosts get the same check, including hosts still running an older relay.

How each harness gets it (every manifest in
`crates/quark-harness/manifests`):

| Harness | MCP / tools | Turn signals |
|---|---|---|
| Claude Code | `--mcp-config` header `${QUARK_WORKER_AUTHORIZATION}` | `--settings` hooks, `curl -H @-` |
| Codex | `-c mcp_servers.quark.env_http_headers` naming `QUARK_WORKER_AUTHORIZATION` | `notify` hook, `curl -H @-` |
| Kiro | agent file `headers: Bearer ${QUARK_WORKER_TOKEN}` (Kiro expands it) | agent-file hooks, `curl -H @-` |
| IBM Bob | plugin `mcp.json` header `Bearer ${env:QUARK_WORKER_TOKEN}` | settings hooks, `curl -H @-` |
| Antigravity | `.agents/mcp_config.json` header `Bearer ${env:QUARK_WORKER_TOKEN}` | `hooks.json` hook, `curl -H @-` |
| OpenCode | config `headers: {env:QUARK_WORKER_AUTHORIZATION}`; plugin reads `QUARK_HOOK_URL` / token from `process.env` | plugin `server.ts` |
| Pi, Pi-signed | extension reads `QUARK_WORKER_TOKEN` from `process.env` | extension |
| Gemini, Grok, Kimi, Cursor, Copilot, OMP, Rovo | no Quark MCP server | no Quark hook wiring in `prepare_folder`; environment only, status file, and the `quark-memory` script |

A worker without the MCP `recall` tool reads memory with the
`quark-memory` script in its generation's `tools` folder (`sh
<tools>/quark-memory <key>`): it reads `QUARK_MEMORY_URL` and
`QUARK_WORKER_TOKEN` from the environment and sends the header with
`curl -H @-`, so the brief names only the script's path, never the
token.

Tmux has no way to set a variable without an argument (`new-window -e
NAME=value` shows the value in the client's `ps` line), so *every*
variable goes in a private (0600) file beside the tmux socket instead
-- a project secret's name is the user's choice (`DATABASE_PASSWORD`,
`PGPASSWORD`, ...), so no name-based guess is safe; the pane shell
sources it and deletes it before running the program, and a failed
launch removes it too. The one exception is `BASH_FUNC_*`: Quark's
`gh` shim is an exported bash function, which the pane shell cannot
source, so it rides in `new-window -e` / `new-session -e` -- its
value is a function definition naming the shim script, not a secret.
The relay, the pty spawner, dispatch and the isolation wrappers
pass environment through the process environment, not arguments.

Generations launched before this change recorded no hash and are
accepted by generation id alone, only while they are current; a new
generation's id without its token is refused, and a replaced
generation's token stops working when its replacement launches.

A worker's access ends with its work. The token is checked before
anything the worker sends is recorded, and it stops working once the
task's work has landed (a merged pull request), the task was
cancelled or its worktree given back, or the generation's session
ended or was parked. Reports and hooks keep a short grace (30
seconds, from the recorded end) after an end or a landing, so the
last messages a worker sends while finishing are still recorded;
reading memory and publishing artifacts get no grace. A replaced
generation must show its own token, and only within the same grace
after its end. The status file is unchanged: quarkd reads it itself,
with no token.

## Host tokens

An account's lease env carries `QUARK_HOST_SECRET_<var>=keychain:<service>`
beside its config directory. A launch on this machine drops it (the account
signs in from its config directory as before); a launch on a worker host
drops the config directory and turns it into `QUARK_SECRET_<var>`
(`quark_supervisor::hosts::host_env`). So a worker on a host runs under the
same account, and the same quota, as the lease says. The manifest names the
variable and the command that makes the token:

```toml
[account]
host_token_env = "CLAUDE_CODE_OAUTH_TOKEN"
host_token_command = "claude setup-token"
```

## GitHub tokens

Each Project's token serves only its own clones. When a worker host clones
for a Project (`quark_runtime::CloneWorktrees` with `CloneCredentials`),
quarkd writes the token to `~/.quark/credentials/<pid>/github-token` (0600)
and sets a credential helper for `https://github.com` in that clone's own
config that reads the file while it exists. The file is refreshed on every
clone and removed when the Project's token is forgotten. Workers also get
`GH_TOKEN` (`HostPlace::env`). Workers on this machine keep using its own git
and `gh` sign-in. On Linux that sign-in may be in a locked keyring, which
Quark never waits for: see
[gh on a Linux machine nobody signs in to](../getting-started/external-tools.md#gh-on-a-linux-machine-nobody-signs-in-to).

## API

- `GET /v1/classifier-key?service=quark/classifier`: whether a classifier
  key is saved, where it is kept and what provider and server it was
  saved for. `PUT` the same with `{service, provider, url?, value}`
  saves or replaces it (bound to that provider and server, in the same
  value); `DELETE` removes it. The value never comes back.
- `PUT /v1/accounts/{id}/host-token {token}`, `DELETE` the same: the
  account comes back with `host_token: {hint, set_at}`.
- `GET /v1/projects/{id}/credentials`: `{github_token: {hint, set_at} | null}`.
- `PUT /v1/projects/{id}/github-token {token}`, `DELETE` the same.

Removing an account or deleting a Project forgets its credentials, from the
secret store too.

## Migration from one token for every host

quark#349 read two Keychain items for every worker host,
`quark/hosts/claude-token` and `quark/hosts/github-token`. At start quarkd
moves them to their owners once (`Credentials::migrate_host_globals`): the
Claude token becomes the default Claude Code account's host token and the
GitHub token every existing Project's GitHub token, each only where none is
kept yet; then the old item is deleted. On connect, a worker host's global
git helper that read `~/.quark/github-token` is unset and the file removed.
