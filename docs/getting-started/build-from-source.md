# Build from source

This page builds the daemon and the desktop app from a checkout and starts your first Project. To install the Mac app instead, see [Install](../../README.md#install).
macOS is the main target. Linux runs the daemon and the app's web build; the desktop build needs the WebKitGTK packages listed in [`app/README.md`](../../app/README.md).

## Prerequisites

[External tools](external-tools.md) lists every program Quark runs and where.

| Tool | Why | Notes |
| :--- | :--- | :--- |
| Rust (stable) | builds `quarkd` | [rustup](https://rustup.rs) |
| Node 22 | builds the app | |
| git | repos and worktrees | |
| tmux 3.2 or newer | coordinator terminals | `--tmux` or `QUARKD_TMUX` picks the binary |
| GitHub CLI (`gh`) | cloning, the PR center, merges | run `gh auth login` first; on a Linux machine without a desktop, [sign in without the keyring](external-tools.md#gh-on-a-linux-machine-nobody-signs-in-to) |
| Claude Code, Codex, Pi, Kiro, Antigravity CLI or IBM Bob | the coordinator, and workers | signed in; Claude Code is the default; other harnesses are optional for workers |
| `bd` and `dolt` ([Beads](https://github.com/gastownhall/beads)) | issues, decisions and memory | quarkd sets up one Beads database per Project under `~/.quark/beads/` |

Optional:

- treehouse 3.1.2+ only to run the worktree pool on treehouse instead of quarkd's own (`QUARK_WORKTREE_POOL=treehouse`; `selfhost/treehouse.sh` installs it).
- Any other harness you want workers to use (Antigravity CLI, IBM Bob, Cursor Agent, Gemini CLI, Grok Build, Kimi Code, Muse, OpenCode, Rovo Dev and more), installed and signed in. The app detects what is installed.

## Check this Mac

`cargo run -p quarkd -- doctor` lists what Quark needs (git, tmux 3.2+, gh signed in, a coordinator harness signed in, Beads and Dolt) and, only when `QUARK_WORKTREE_POOL=treehouse` asks for it, treehouse, with the command that fixes each, and exits 1 while something required is missing. The app's **Setup** page (in the app menu) shows the same checks from `GET /v1/setup`, opens on its own the first time something is missing, and can run the installs that need no prompt (Homebrew, npm) when you press their button. Sign-ins stay in your terminal.

## Build and run the daemon

```sh
git clone git@github.com:quark-systems/quark.git
cd quark
cargo run --release -p quarkd
```

quarkd serves `http://127.0.0.1:7380` and starts its PTY supervisor (`quarkd ptyd`), which keeps running after quarkd stops so workers survive a restart.
The native engine is the default; `--engine stub` runs an in-memory adapter with no engine behind it, for tests.

Useful flags (`cargo run -p quarkd -- --help` lists them all):

| Flag | Environment | Default |
| :--- | :--- | :--- |
| `--home` | `QUARK_HOME` | `~/.quark` |
| `--listen` | `QUARKD_LISTEN` | `127.0.0.1:7380` |
| `--tmux` | `QUARKD_TMUX` | `tmux` on `PATH` |
| `--user-memory` | `QUARK_USER_MEMORY` | `<home>/memory` |
| `--refresh-secs` | | `5` |
| `--pr-refresh-secs` | | `30` |
| | `QUARKD_LOG` | `quarkd=info,quark_supervisor=info,quark_worker=info,quark_verify=info,tower_http=info` |

The daemon logs to stderr and, as JSON lines, to `<home>/logs/quarkd.<date>.jsonl`, one file a day, keeping a week. Every hour it also prunes the store: successful engine reads after a day, failed ones after 30 days, and a finished task's terminal output down to its last 256 KB.

`quarkd diagnose [--home <home>] [--hours 24] [--json]` reports what went wrong lately: warnings and errors from that log, failed engine reads, supervisor and dispatch trouble, workers gone quiet, decisions left waiting and an oversized store. It reads the home directly, so it works with the daemon down; `GET /v1/diagnostics?hours=24` returns the same report. Each finding has a fingerprint that stays the same while the trouble does.
Run it with the quarkd that runs the home: one too old for the home (its format, `quark.db` or the event log has moved on in a way that quarkd can't read) refuses and exits 1 instead of reporting what it misreads, and a `quark.db` at another schema that it can still read is named at the top of the report, not listed as a finding.

`quarkd triage --project <id> | --beads-dir <dir> [--sync] [--dry-run]` files those findings (warnings and worse by default) as beads: a new one becomes a bug labelled `diagnostics` with `external_ref diag:<fingerprint>`, one seen again gets a comment, and one that came back after it was closed is reopened. `--sync` runs `bd dolt pull` before and `bd dolt push` after, for a database shared between Macs. A Quark trigger runs it daily: an `every` rule whose command is `["quarkd", "triage", "--project", "<id>", "--sync"]`. The daemon runs its own executable for a command named `quarkd`, so the rule keeps filing with the current quarkd after an update (see [triggers](../engine/triggers.md#triggers)).

## Running quarkd as a systemd user service (Linux)

On Linux with systemd, run quarkd as a user service so it survives a
terminal closing:

```ini
# ~/.config/systemd/user/quarkd.service
[Unit]
Description=Quark daemon (quarkd)
After=network-online.target

[Service]
ExecStart=/home/you/.local/bin/quarkd --engine native
Environment=PATH=/home/you/.local/bin:/usr/local/bin:/usr/bin:/bin
Restart=on-failure
RestartSec=2
KillMode=process
# Record how the service ended before a restart, so the next start
# can say whether it was killed for memory. systemd resets Result
# when the service starts again, so this file is the only record
# that survives; without it Quark says only that it stopped
# unexpectedly.
ExecStopPost=/bin/sh -c 'echo "$SERVICE_RESULT" > "${QUARK_HOME:-$HOME/.quark}/last-stop-result"'

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now quarkd.service
```

The `ExecStopPost` line writes systemd's `$SERVICE_RESULT`
(`oom-kill`, `exit-code`, ...) to the home's `last-stop-result`
before a restart. `systemctl show` cannot be trusted for this:
the Result is reset when the service starts again, so a memory
kill reads as `success` from inside the new run. Without the line
Quark says only that it stopped unexpectedly.

`KillMode=process` stops a restart killing the PTY supervisor quarkd
starts, and quarkd puts `quark-ptyd` and every worker session in its own
transient systemd scope, so a memory kill takes one worker, not all of
them (see [Supervision](../engine/supervision.md#memory-pressure-one-workers-cgroup)).

Do not add `OOMScoreAdjust` to the unit, and do not set
`ManagedOOMPreference`: a user manager cannot lower a process's OOM
score (checked on systemd 249: the value stays 0), systemd-oomd picks
whole cgroups by pressure rather than by the kernel OOM score, and
children inherit the score, so it would protect a worker's build as
much as quarkd. The scopes are what keep a memory kill to one worker.
Keep `DBUS_SESSION_BUS_ADDRESS=disabled:` on the
service when `gh` would otherwise wait on a locked keyring: scope
creation still works through `$XDG_RUNTIME_DIR/systemd/private`, and
workers get no session bus they did not have.

## Run the app

```sh
cd app
npm install
npm run tauri dev       # desktop app with hot reload
npm run dev             # or the web build on http://127.0.0.1:1420
npx tauri build         # release bundle for this platform
```

The app finds the daemon at `http://127.0.0.1:7380`. Change it with `?daemon=<url>` in the web build, `QUARK_DAEMON` for the desktop app, or in the app under Connections (Add connection, Another address).

`npm run mock` serves demo data on port 7380 instead of quarkd, which is handy for UI work with no agents running.

## Your first Project

1. Click **New project**.
2. Give it a name and a goal, add one or more GitHub repositories, and choose the default agent (harness, model, effort).
3. Create it. quarkd clones the repos, seeds the Project's workspace and Project repo, and starts the coordinator; the card shows each step.
4. Open the Project's **Agents** tab and tell the coordinator what you want. It starts workers, and they appear in the Project panel beside the coordinator.
5. Answer questions in **Decisions**, review and merge in the PR center. Turn on standing approval in Settings to let green PRs merge on their own.

To describe a Project in files instead (gates, instructions, a kickoff message), see [Self-hosting](../../selfhost/README.md) and `selfhost/project-init.sh`.

## Where things live

Everything is under `~/.quark` (or `QUARK_HOME`):

| Path | What |
| :--- | :--- |
| `workspaces/command/` | the command center's clones of every repo |
| `workspaces/<project-id>/` | a Project's workspace: repo checkouts, worktrees, config and state |
| `projects/<project-id>.git` | the Project repo: instructions, `project.yaml`, `dispatch.yaml`, `memory/`, `holdout/` |
| `memory/` | user-level memory every coordinator reads |
| `beads/<project-id>/` | the Project's Beads database |
| `run/tmux/quark` | the private tmux server's socket |
| `config.yaml` | user-level settings, such as the [classifier](../configuration/dispatch-rules.md#classifier) |
| `format.json` | which layout these files follow; see Upgrading |

## Upgrading

Pull and rebuild:

```sh
git pull
cargo build --release -p quarkd
```

Restart quarkd; running workers stay up in the PTY supervisor and reattach.

After going back to 0.5.0-beta.5 or older, that version treats an owner who was signed in through OIDC or a gateway like any other: it shows their stored sign-in id, which with some providers is an email address, to people who can use this Quark, and puts their name on tracker issues, and they gain no rights; make a backup with `quarkd backup` before updating, so who does not want that can restore it.

`~/.quark/format.json` records the home's format. When a new quarkd changes the layout, it upgrades the home on its first start and logs what it did; a quarkd older than the home refuses to start rather than read files it doesn't know. A home from before 0.1 (no `format.json`) is upgraded once: firstmate's files are moved out of its workspaces into `~/.quark/backups/firstmate`, and source clones firstmate made under a workspace's `projects/` are linked from `repos/`.
If you ran Quark before firstmate was retired, `~/.quark/engine` is no longer used and can be deleted, and any Project that lists the `firstmate` repo can detach it in its settings.
