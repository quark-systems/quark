# Credentials

Quark keeps the secrets workers sign in with in the macOS Keychain, each
tied to its owner. A secret never reaches the database, the event log or a
command line: the store records only that one is kept (its last four
characters and when it was set), and a worker's environment carries a
reference (`QUARK_SECRET_<VAR>=keychain:<service>`) the supervisor resolves
for the one session it starts (`quark_supervisor::secrets`). All Keychain
items use account name `quark`.

| Credential | Owner | Keychain service | Set in | Used for |
|---|---|---|---|---|
| API key | a key account (Bob), or a default account given one (Kiro) | `quark/accounts/<id>` | Accounts | the harness's `account.key_env` on every launch and quota read (quark#151, #228) |
| Host token | an account of a harness with `account.host_token_env` (Claude Code) | `quark/accounts/<id>/host-token` | Accounts › Worker hosts | that variable (`CLAUDE_CODE_OAUTH_TOKEN`) on launches on a worker host, where the account's config directory does not reach |
| GitHub token | a Project | `quark/projects/<pid>/github-token` | Project Settings › GitHub token | the Project's clones and `gh` on worker hosts |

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
and `gh` sign-in.

## API

- `PUT /v1/accounts/{id}/host-token {token}`, `DELETE` the same: the
  account comes back with `host_token: {hint, set_at}`.
- `GET /v1/projects/{id}/credentials`: `{github_token: {hint, set_at} | null}`.
- `PUT /v1/projects/{id}/github-token {token}`, `DELETE` the same.

Removing an account or deleting a Project forgets its credentials, from the
Keychain too.

## Migration from one token for every host

quark#349 read two Keychain items for every worker host,
`quark/hosts/claude-token` and `quark/hosts/github-token`. At start quarkd
moves them to their owners once (`Credentials::migrate_host_globals`): the
Claude token becomes the default Claude Code account's host token and the
GitHub token every existing Project's GitHub token, each only where none is
kept yet; then the old item is deleted. On connect, a worker host's global
git helper that read `~/.quark/github-token` is unset and the file removed.
