# Working on Quark

Quark is a Cargo workspace (the daemon and the native engine) plus a Tauri app in `app/`.
Build and run it as in [Build from source](../getting-started/build-from-source.md).

## Repository layout

| Path | What |
| :--- | :--- |
| `crates/` | the Rust crates, below |
| `api/openapi.json` | the committed `/v1` contract ([API overview](../api/README.md)) |
| `app/` | the desktop app: Tauri 2, React, TypeScript, xterm.js ([`app/README.md`](../../app/README.md)) |
| `selfhost/` | Quark's own Project definition and `project-init.sh` ([`selfhost/README.md`](../../selfhost/README.md)) |
| `docs/` | this documentation ([index](../README.md)) |
| `.agents/skills/` | agent skills for this repo, harness neutral (`.claude/skills` links to it) |

## Crates

`quarkd` is the daemon: the `/v1` REST API, the WebSocket event stream, the SQLite projection, the engine adapter seam (`quarkd::engine`) and terminal sessions.
The `quark-*` crates are the native engine, one per subsystem, meeting at the contracts in `quark-core` ([Engine internals](../engine/README.md)).

| Crate | Purpose |
| :--- | :--- |
| [`quark-coordinator`](../../crates/quark-coordinator) | The judgment-only coordinator for the native Quark engine (slice 6): layered prompt, wake queue, native tools and turn accounting. |
| [`quark-core`](../../crates/quark-core) | Contracts for the native Quark engine: event, task, worktree, session, harness, worker, verification, isolation, host, telemetry and persona traits, plus in-memory fakes. |
| [`quark-dispatch`](../../crates/quark-dispatch) | Dispatch, account pools and admission control for the native Quark engine (slice 5): which agent runs a task, under which account, and on which host, with every decision in the event log. |
| [`quark-eventlog`](../../crates/quark-eventlog) | The native engine's crash-safe event log (SQLite events.db), task state machine and replay. |
| [`quark-harness`](../../crates/quark-harness) | Declarative harness manifests: the built-in TOML manifests, the loader and registry, and the detection, credential and launch logic every engine shares. |
| [`quark-hosts`](../../crates/quark-hosts) | Host resource telemetry for the native Quark engine: sampled CPU, memory, pressure and disk, attributed per Project and task. |
| [`quark-isolation`](../../crates/quark-isolation) | Isolation for the native Quark engine: native processes and sandboxes (Seatbelt on macOS, bubblewrap on Linux). |
| [`quark-persona`](../../crates/quark-persona) | Persona packs: the built-in plain, nautical and kitchen brigade packs, the TOML and prompt-fragment loader, and the global default with per-Project overrides. |
| [`quark-runtime`](../../crates/quark-runtime) | Runtimes for the native Quark engine: run commands, move files and host terminal sessions on the local machine or an SSH host, behind one interface. |
| [`quark-sessions`](../../crates/quark-sessions) | Terminal sessions for the native Quark engine: tmux control mode and the PTY supervisor, behind quark-core's SessionBackend. |
| [`quark-supervisor`](../../crates/quark-supervisor) | Spawn, steer and supervise workers for the native Quark engine (slice 4): worktree, harness manifest, isolation and session composed behind one supervisor, with every change in the event log. |
| [`quark-systems`](../../crates/quark-systems) | Neutral /v1 API and event types for the Quark control plane |
| [`quark-transcript`](../../crates/quark-transcript) | Readers of harness session logs (Claude Code, Codex, Pi, Kiro CLI, Antigravity CLI) and databases (IBM Bob, OpenCode) into neutral transcript entries. |
| [`quark-triggers`](../../crates/quark-triggers) | Triggers, channels (the inbox first) and the away policy for the native Quark engine (slice 7), recorded in the event log. |
| [`quark-verify`](../../crates/quark-verify) | The native engine's verification workflow and merge guard (slice 2): gates, rebase and re-verify, and the red-main guardrail. |
| [`quark-worker`](../../crates/quark-worker) | The worker protocol: MCP tools, harness hook ingest and a status-file fallback, all recorded in the event log. |
| [`quark-worktree`](../../crates/quark-worktree) | WorktreeProvider for the native Quark engine: the native worktree pool (slice 9, the default), the treehouse 3.1.2 adapter it replaced (a fallback) and the shadow comparing them, with the isolation assertion, tangle check and landed-work check. |
| [`quarkd`](../../crates/quarkd) | Quark local control plane daemon |

## Tests

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# Mac release target, on Linux: the `macos-check` CI job's exact command
# (its C dependencies are skipped there; see .github/workflows/ci.yml).
rustup target add aarch64-apple-darwin
LIBSQLITE3_SYS_USE_PKG_CONFIG=1 \
  CC_aarch64_apple_darwin="$PWD/.github/scripts/macos-check-cc.sh" \
  AR_aarch64_apple_darwin="$PWD/.github/scripts/macos-check-cc.sh" \
  cargo check --workspace --all-targets --target aarch64-apple-darwin

cd app
npm run build           # typecheck and production bundle
npm test                # unit tests (vitest)
npm run e2e             # Playwright against the demo daemon
```

The worktree parity tests compare with treehouse 3.1.2 (`selfhost/treehouse.sh`, or `TREEHOUSE_BIN`) and pass vacuously without it; CI installs it.

`crates/quarkd/tests/` has 38 files but only 8 test binaries: `autotests = false` in `crates/quarkd/Cargo.toml` declares each binary explicitly. Most files are grouped (up to nine per binary) in a `tests/group_*.rs` wrapper that includes each file unchanged as its own module (`#[path = "accounts.rs"] mod accounts;`), so helpers and `mod common` in one file never clash with another's. Three files stay solo because they set process-wide state: `beads.rs` and `project_export.rs` call `std::env::set_var` (their comments say the only test in the binary reads it, and a neighbour would read a stale value), and `pull_requests.rs` installs a process-wide tracing subscriber via `set_global_default`. Every other file was audited for shared process state — process-wide env, current directory, fixed ports (all binds are `127.0.0.1:0`; the `7380`/`7777`/`8090` occurrences are string constants or headers, never binds), fixed paths (temp dirs only, except `transcripts.rs`'s shared `quark-test-home` under the temp dir, which its tests only use as a layout root), global statics, signal handlers and process counts — and none was found. A new test file goes in the group that fits it (or gets its own `[[test]]` if it sets process-wide state); `scripts/check-quarkd-test-groups.py`, run in CI, fails when a file in `tests/` is in no group and no `[[test]]`, so a new file is never silently left out.

To run one file's tests, run its group binary and filter by the module prefix, e.g. `cargo test -p quarkd --test group_api -- accounts::` (the solo binaries keep their old names: `--test beads`, `--test project_export`, `--test pull_requests`). To run just one test, append its name after the module, e.g. `cargo test -p quarkd --test group_api -- accounts::lists_adds_updates_and_removes_accounts`.

The Beads-driving tests (`beads`, `project_export`, `firstmate_import`) make their homes with `common::test_home()`, under the `quarkd-test-home-` prefix in the system temp folder. `bd init --server` detaches a `dolt sql-server` that outlives its test, so each harness stops the servers under its home on drop, and the first harness in a test process sweeps servers left by a killed run: only a `dolt sql-server` of the same user whose `--config` is under a prefixed home and is older than five minutes is stopped. Each home records its owning test process (pid and start time) before any server starts; when that owner is gone the sweep also removes the home, and when the home itself is already gone it stops the server alone. Tests still run where `bd` or `dolt` is not installed.
CI does not run the same checks everywhere: the heavy runs go on `main` only, where they queue behind each other (one running, the newest waiting) instead of piling up. Pull requests run the cheap checks that can catch a regression before merge; the rest run when the change lands, and a new push to a pull request cancels the previous commit's checks.

| Check | Pull request | `main` |
| --- | --- | --- |
| DCO sign-off (`sign-off`) | Every pull request | — |
| Rust job: fmt, clippy, tests, upgrade test (`rust`) | When a changed file can affect the workspace (skipped for `app/` outside `app/src-tauri`, `ios/`, `mac/`, `apple/` and `docs/` only) | Only when not already checked on its pull request's head (below) |
| macOS-target check (`macos-check`): `cargo check --workspace --all-targets --target aarch64-apple-darwin` on Linux | Only when a file that can affect workspace compilation changes: `crates/*`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain*`, `.cargo/*`, `.github/workflows/ci.yml`, `.github/scripts/macos-check-cc.sh`, or `selfhost/treehouse.sh` (the one compile-time include from outside `crates/`) | Only when not already checked on its pull request's head (below) |
| Desktop app: build, unit tests, packaging and plugin scripts, API check (`desktop-app`) | Every pull request | Only when not already checked on its pull request's head (below) |
| Desktop app: browser suite (`npm run e2e`, `browser.yml`) | Run the touched specs locally before opening the pull request (see `AGENTS.md`) | When `app/` or the workflow changes |
| Desktop app: `app/src-tauri` fmt, clippy, tests | When `app/src-tauri/` or `crates/quark-client/` changed | Only when not already checked on its pull request's head (below) |
| Terraform (`terraform`) | When its paths change | When its paths change |
| iOS, Mac, release dry run | — | When their paths change (release: the `packaging/`, `mac/scripts/` or workflow paths) |
| Images (`images.yml`) | — | Nightly on `main` (only when main's newest commit has no images yet), `v*` tags, `hotfix/**` branches, and by hand |

"Not already checked" on `main` means the `changes` job could not prove the pushed commit's tree is the tree of its pull request's head with that head's CI run green (its `rust`, `macos-check`, `desktop-app` and `go-services` jobs successful or skipped): a tree that differs from its pull request's head, a direct push with no pull request, a failed API call, or a pull request whose CI was not green all run. A changed cache-key file — `Cargo.lock`, `app/src-tauri/Cargo.lock`, `app/package-lock.json`, any `Cargo.toml`, a `rust-toolchain` file, `.cargo/config.toml`, `ci.yml` or the decision script `.github/scripts/ci-already-checked.sh` — also runs in full, so `main` saves a fresh rust/npm cache under its own scope. The weekly scheduled run and a hand run always run everything.

To run a heavy one by hand on a branch, open the workflow in the Actions tab, choose **Run workflow**, pick the branch and run it: CI, Browser, iOS, Mac, Images and Release all take a manual run (Release's `sign` input defaults to off, so it stays an unsigned dry run).

## Build sizes

The `dev` and `test` profiles in the root `Cargo.toml` (and `app/src-tauri/Cargo.toml`) keep only line tables for the workspace's own crates, carry no debug information for dependencies, and disable incremental compilation. A `quarkd` test binary was about 800 MB with full debug information, 83–87% of it debug data; with these profiles it is a fraction of that, and no incremental data accumulates in `target/debug`. Panics and backtraces still name a file and line for Quark's own crates. The `release` profile is unchanged.

### Full debug information for a debugger session

Only for the build you are about to debug, restore full debug information for one command — do not change `Cargo.toml` for this:

```sh
CARGO_PROFILE_TEST_DEBUG=2 cargo test -p quarkd --test group_dashboard -- activity::
CARGO_PROFILE_DEV_DEBUG=2 cargo build -p quarkd
```

These environment variables override `Cargo.toml` for that invocation only (a full-debug `test` build also needs `CARGO_INCREMENTAL=1` if you want incremental data back for that build; it is not needed for a one-off debugging session). The next build without them returns to the small defaults. Debugging a *dependency* needs a per-package override too: the environment variable does not beat the `package."*"` setting, so add a temporary section to the root `Cargo.toml` for the one crate, build, and revert it:

```toml
[profile.dev.package.<dependency-name>]
debug = 2
```

(use `[profile.test.package.<dependency-name>]` for a test build). Expect a large binary while it is in place.

After changing the API, regenerate the contract with `cargo run -p quarkd -- openapi > api/openapi.json`.

## Agent skills

- `verify-quark` launches an isolated Quark (quarkd from this checkout, the app's web build against it, a headless Chromium) and drives it the way a user does, with evidence and cleanup. Its `features/` map lists what to verify and which journey covers each feature.
- `create-verification` is the generic skill that generated it, adapted from Cursor's create-verification-skill (MIT); it generates a `verify-<app>` skill for any repo. `maintain-verification` keeps one current. Quark ships both to every Project ([getting a driver](../engine/verify.md#getting-a-driver)), so their files are in `crates/quark-supervisor/skills` and `.agents/skills` links to them.
- `beads` covers issue tracking with `bd`.

Agents working in this repo follow [`AGENTS.md`](../../AGENTS.md). Everyone follows [CONTRIBUTING.md](../../CONTRIBUTING.md), including the DCO sign-off on every commit.

## Writing docs

Put a new page in the `docs/` folder it belongs to and link it from that folder's index and from [the docs index](../README.md).
Engine pages describe one crate each; API pages describe one resource each, with its routes and events.
Keep the README short: it is for someone deciding to try Quark and getting it running.
