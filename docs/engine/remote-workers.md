# Remote workers (Phase 6 proof of concept)

Status: proposed, 2026-11-30. Plan: Phase 6 §6a (remote workers on boxd,
driven by the local quarkd).

## Goal

A task dispatched from the Mac runs its worker on another machine, shows
its terminal in the app, reports through Quark's MCP and hooks, pushes its
branch and lands a PR. The coordinator, the event log and quarkd stay on
the Mac. The first remote machines are plain SSH hosts; boxd machines are
SSH hosts that a backend driver creates, wakes, hibernates and destroys.

Out of scope here: a remote quarkd (`--role core`/`node`), leases, host-loss
takeover, the control plane. Those are tracks 6.1 to 6.6 and replace the
shortcuts below.

## Words

- **Worker host**: a machine that runs workers, registered in the host
  registry with `RuntimeKind::Ssh` (a machine you own) or
  `RuntimeKind::Hosted` (one a backend made). The Mac is the local worker
  host.
- **Worker hosts of a Project**: the worker hosts its tasks may run on.
  Called *host pools* in the plan; this document says *worker hosts* so the
  word *pool* keeps meaning account pools (`quark-dispatch::pools`).
- **Placement**: the worker host a task runs on, chosen at dispatch and
  recorded in the task's `Assignment`. A task never moves host in the PoC.
- **Backend**: what creates and manages hosted worker hosts (boxd first).

## Seams

The supervisor stays one supervisor with one fleet. Remote work plugs in
behind the contracts it already uses, by routing on the placement, so its
25 session call sites and the app's terminal API do not change.

| Contract | Today | With remote workers |
|---|---|---|
| `SessionBackend` | `quark-ptyd` (`PtyClient`) | `RoutedSessions`: local sessions go to `quark-ptyd`; a session whose spec names a worker host goes to that host's `TmuxSessions` over its `SshRuntime`. Session ids of remote sessions carry the host (`<host>~<name>`), so `input`, `snapshot`, `kill` and `list` route without a lookup. |
| `WorktreeProvider` | native worktree pool | `RoutedWorktrees`: local requests go to the pool; a request with a placement goes to `CloneWorktrees` on that host, which clones the repo's `origin` into `~/.quark/work/<task>` over `Exec`, creates the branch from `base`, and on return checks for unpushed work before deleting (`ReturnOutcome::Kept` otherwise). Ids carry the host like sessions. |
| `Isolation` | Seatbelt / bubblewrap | Not applied on a worker host: the machine is the sandbox. A host can later opt into bubblewrap. |
| Worker protocol | HTTP on quarkd's loopback port, file fallback | Same HTTP routes reached through a per-host reverse tunnel (below). The status file lives on the host; the file fallback is off for remote workers in the PoC. |
| Generation state dir | `~/.quark/workers/<project>/<task>/<gen>` on the Mac | The same path under the host's home, written with `quark_runtime::fs` over `Exec`. The Mac keeps its copy for the brief and records. |
| Transcripts (`Conversations`) | harness session files on the Mac | Offset reads over `Exec` (`quark_runtime::fs`) from the host's harness home. Resume after a lost session works the same way when the files are there. |

`SessionSpec` and `WorktreeRequest` gain an optional `host: Option<HostId>`.
`None` is the local machine, so every existing caller is unchanged.

## Placement in dispatch

Admission already places tasks across hosts ([dispatch](dispatch.md#admission-control)):
health, `Host.projects`, `Capacity.max_workers`, CPU and memory from
telemetry, least loaded wins. What is missing is everything after the
choice:

- **Spawner.** `LocalSpawner` refuses placements on other hosts. It becomes
  a `HostSpawner` that hands any registered worker host's placement to the
  one supervisor with `SpawnRequest.host` set.
- **Registration.** Worker hosts come from `~/.quark/hosts.yaml` (SSH
  target, `max_workers`, the Projects it runs) and register as
  `RuntimeKind::Ssh` or `Hosted`. Which Projects may use a host is the
  existing `Host.projects` list.
- **Telemetry.** A remote host has no sampler of its own: quarkd probes it
  over `Exec` every minute (`quark_runtime::probe` plus `df`/`free`). A host
  with no fresh sample is judged by worker count alone, as today.
- **Hosted machines on demand.** When no host has room and a backend can
  make more, dispatch asks the backend for a machine (6.4). The PoC uses a
  fixed set of boxd machines.
- **Backend settings.** Each backend's account settings live in
  `~/.quark/backends.yaml`, editable later from Settings › Hosts. For boxd:
  `region` (`nyc` or `fra`; machines go where it says, and Frankfurt adds
  latency from US machines), default size and snapshot. The API key stays in
  the Keychain (`quark/backends/boxd`); without one the CLI's own
  `boxd login` is used.

  ```yaml
  boxd:
    region: nyc
    vcpu: 2
    snapshot: quark-worker
  ```

## Reaching quarkd from a worker host

quarkd stays loopback-only. For each worker host quarkd runs
`ssh -N -o ExitOnForwardFailure=yes -R 127.0.0.1:<port>:127.0.0.1:<quarkd>`
(`<port>` picked per host and recorded), supervised and restarted with
backoff. Workers on that host get `WorkerUrls { base:
"http://127.0.0.1:<port>/worker" }`. While the tunnel is down workers keep
running; their reports fail and the harness hooks retry, and the stall
detector treats it like a host sleep (quark#343).

## Credentials

Keys and tokens are resolved on the Mac (`crate::secrets`, quark#228) and
never land in the session's command line: the launch writes them to a
0600 env file in the generation's state dir on the host over `Exec` stdin,
and the session command sources then deletes it. Claude Code runs with
`CLAUDE_CODE_OAUTH_TOKEN` from a setup-token; pushes use a fine-grained
GitHub token in a credential helper scoped to the clone. Subscription
OAuth files are never copied.

## Terminals

`TmuxSessions::attach` is unsupported over a runtime. The app's terminal
for a remote worker polls `snapshot` (about 4 per second while a viewer is
open) and sends keys through `input`. Live streaming arrives with
`quark-ptyd` on nodes (6.2).

## Gates and landing

Gates run on the worker host over `Exec` in the task's clone, with the
same commands as locally. Rebase and merge stay with the PR center, which
works on GitHub, not on the worktree. Before a hosted machine is
hibernated or destroyed, the landed-work check runs over `Exec`.

## Failure and recovery

- **SSH unreachable:** an `Exec` error is "unknown", never "gone"
  (`quark-runtime`). The supervisor marks the worker host unhealthy and
  does not relaunch its workers elsewhere.
- **Session gone, host up:** the existing recovery relaunches the worker in
  the same clone, resuming its conversation when the harness can.
- **Host gone** (a destroyed boxd machine): out of scope for the PoC; the
  task is blocked for the coordinator. 6.3 adds checkpoint refs and
  takeover.

## Build order

1. `host` on `SessionSpec`/`WorktreeRequest`; `RoutedSessions`,
   `RoutedWorktrees`, `CloneWorktrees`; worker hosts in the registry from
   `~/.quark/hosts.yaml`. Tested against a local `sshd` in CI.
2. Reverse tunnel per host; remote state dir and env file; `HostSpawner`
   and telemetry by probe.
3. Transcripts and gates over `Exec`; the app's Hosts view lists worker
   hosts; snapshot-polled terminal.
4. Backend trait (`create`, `wake`, `hibernate`, `destroy`,
   `capabilities`) and the boxd driver over its CLI.
5. `verify-quark` journey: dispatch to an SSH host, worker opens a PR,
   gates pass.
