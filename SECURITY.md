# Security policy

## Reporting a vulnerability

Please do not report security problems in public issues, pull requests or discussions.

Report them privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability** ([direct link](https://github.com/quark-systems/quark/security/advisories/new)).
Include what you found, the version or commit, how to reproduce it, and what an attacker could do with it.

We aim to acknowledge a report within three working days and to keep you updated until it is fixed.
When a fix ships, we publish a GitHub security advisory and credit you unless you ask us not to.

## Supported versions

Quark is pre-1.0. Fixes go into `main` and the next release; older releases are not patched.

## Scope

Quark runs coding agents on your machine with your credentials, so these are in scope:

- quarkd's `/v1` API and event stream, including anything reachable by another local user, a web page or another host.
- Credential handling: API keys and secrets in the Keychain, the system keyring or the sealed file, account tokens, and what is passed to agents and logs.
- Worker isolation (Seatbelt on macOS, bubblewrap on Linux) and escapes from a task's worktree.
- The desktop app, the menu bar app and the update feed.
- The remote control plane and data planes.

Out of scope: what an agent you chose to run does with the access you gave it, and bugs in the harnesses themselves (Claude Code, Codex and others), which go to their own projects.
