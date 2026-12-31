# Remote workers (Phase 6 proof of concept)

Status: steps 1–4 built (quark#345), live journey next, 2026-11-30. Plan: Phase 6 §6a (remote workers on boxd,
driven by the local quarkd). Transport decided by Matt 2026-11-30: no SSH
to boxd machines; everything rides one `boxd machine exec` stream per
machine, so it works behind corporate VPNs that block SSH.

## Goal

A task dispatched from the Mac runs its worker on another machine, shows
its terminal in the app, reports through Quark's MCP and hooks, pushes its
branch and lands a PR. The coordinator, the event log and quarkd stay on
the Mac. The first remote machines are boxd machines, which a backend
driver creates, wakes, hibernates and destroys; plain SSH hosts use the
same path with `ssh` as the carrier.

## Why not SSH

Measured from Mac.lan on 2026-11-30 (boxd CLI 0.3.10, region `nyc`): with
the IBM VPN up, SSH to boxd machines opens TCP but never gets a banner,
while `boxd machine exec` works (it goes through boxd's API). One exec
stream carries bytes both ways as they are written, is binary-safe, and
stayed open idle for 70 s. Each new exec costs about 1.7 s on the VPN
(0.3 s off it), so Quark opens one long-lived stream per machine instead of
one exec per command.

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

## The relay

`quark-relay` is a small static Linux binary that quarkd puts on each
remote machine (`~/.quark/bin/quark-relay`, uploaded through the carrier
on first contact and replaced when its version differs). quarkd starts it
with one long-lived **carrier** command whose stdin and stdout become the
link:

- boxd: `boxd machine exec <name> --region <r> -- ~/.quark/bin/quark-relay serve`
  (plain mode; `--json` merges stderr into stdout);
- SSH host: `ssh -T <host> ~/.quark/bin/quark-relay serve`.

On a Linux host, readying a worker's folder (`quark-relay prepare`) also
writes `~/.quark/shims/gh` and `~/.quark/gh-env`. Workers start through the
second, so their `gh` never waits on a locked keyring there
([gh on a Linux machine nobody signs in to](../getting-started/external-tools.md#gh-on-a-linux-machine-nobody-signs-in-to)).

Over that link the relay multiplexes numbered channels with
length-prefixed frames:

| Channel | What it does |
|---|---|
| `exec` | Runs a command (argv, env, cwd, stdin, timeout) and returns its exit code, stdout and stderr. quarkd's side is `RelayRuntime`, an `quark_runtime::Exec`, so `TmuxSessions`, `fs` and `probe` work over it unchanged. |
| `listen` | The relay listens on `127.0.0.1:<port>` on the machine; each connection a worker opens becomes a channel that quarkd connects to its own loopback port. This replaces the SSH reverse tunnel: workers get `WorkerUrls { base: "http://127.0.0.1:<port>/worker" }`. |
| `ping` | Every 15 s each way. Three missed pings end the link. |

When the link ends (VPN drop, Mac sleep, machine hibernated), quarkd
restarts the carrier with backoff; the relay on the machine exits with its
stdin. Worker sessions live in tmux on the machine, so they keep running;
their reports to quarkd fail and the harness hooks retry until the link is
back, which the stall detector treats like a host sleep (quark#343).

The relay is the first piece of the node agent in 6.2: the same frames
later run over a connection the node dials out to the data-plane core.

## Seams

The supervisor stays one supervisor with one fleet. Remote work plugs in
behind the contracts it already uses, by routing on the placement, so its
25 session call sites and the app's terminal API do not change.

| Contract | Today | With remote workers |
|---|---|---|
| `SessionBackend` | `quark-ptyd` (`PtyClient`) | `RoutedSessions`: local sessions go to `quark-ptyd`; a session whose spec names a worker host goes to that host's `TmuxSessions` over its `RelayRuntime`. Session ids of remote sessions carry the host (`<host>~<name>`), so `input`, `snapshot`, `kill` and `list` route without a lookup. |
| `WorktreeProvider` | native worktree pool | `RoutedWorktrees`: local requests go to the pool; a request with a placement goes to `CloneWorktrees` on that host, which clones the repo's `origin` into `~/.quark/work/<task>` over `Exec`, creates the branch from `base`, and on return checks for unpushed work before deleting (`ReturnOutcome::Kept` otherwise). Ids carry the host like sessions. |
| `Isolation` | Seatbelt / bubblewrap | Not applied on a worker host: the machine is the sandbox. A host can later opt into bubblewrap. |
| Worker protocol | HTTP on quarkd's loopback port, file fallback | Same HTTP routes reached through the relay's `listen` channel. The status file lives on the host; the file fallback is off for remote workers in the PoC. |
| Generation state dir | `~/.quark/workers/<project>/<task>/<gen>` on the Mac | The same path under the host's home (`HostPlace::state_dir`), the brief and env file written private (umask 077) over `Exec`. |
| Harness config | `quark_harness::prepare_folder` (trust, hooks) | `quark-relay prepare` runs the same code on the host, under its home, and says whether the hooks reach quarkd. |
| Transcripts (`Conversations`) | harness session files on the Mac | `quark-relay conversation` finds the log on the host and quarkd reads it by offset over `Exec`; `quark-relay bob` reads IBM Bob's database there, and `quark-relay opencode` one session of OpenCode's. `quark-relay opencode-session` says whether the host's own OpenCode database holds one exact session id, so an OpenCode worker there resumes, is parked and wakes like a local one. |
| Unpushed work | `quark_worktree::checks` on the worktree | `quark-relay worktree` answers the same check on the host's own linked worktree, read-only and time-bounded; an older relay prints usage, which quarkd reads as "not asked". |

`SessionSpec` and `WorktreeRequest` gain an optional `host: Option<HostId>`.
`None` is the local machine, so every existing caller is unchanged.

## Placement in dispatch

Admission already places tasks across hosts ([dispatch](dispatch.md#admission-control)):
health, `Host.projects`, `Capacity.max_workers`, CPU and memory from
telemetry, least loaded wins. What is missing is everything after the
choice:

- **Spawner.** `LocalSpawner` takes placements on this machine and on
  every configured worker host (`remotes`), handing them to the one
  supervisor with `Assignment.host` set.
- **Registration.** Worker hosts come from `~/.quark/hosts.yaml` and
  register as `RuntimeKind::Hosted` (a backend's machine) or `Ssh`,
  unreachable until their relay is up (`quarkd::worker_hosts`). Which
  Projects may use a host is the existing `Host.projects` list. A Project
  that some host lists is **pinned**: it runs only on the hosts that list
  it, so pinning Selah to a boxd host keeps it off the Mac.

  ```yaml
  hosts:
    - id: nyc-1
      backend: boxd
      machine: quark-nyc-1   # woken if asleep; created if missing
      projects: [prj_…]
      max_workers: 4
      idle_minutes: 15       # sleep after this long with no worker; 0 never
      # relay: /home/boxd/.quark/bin/quark-relay  (the default on boxd)
    - id: devbox
      ssh: me@devbox        # relay defaults to ~/.quark/bin/quark-relay
  ```

  The machine needs `git`, `tmux` and the harnesses at hand. quarkd
  uploads `quark-relay` when the host has none or an older one: from
  `~/.quark/bin/quark-relay-<target>` if present, else the release asset
  of quarkd's own version.
- **Idle machines sleep.** A backend's machine with no worker at work
  (queued or running) for `idle_minutes` (default 15) is put to sleep
  through the backend and the host's health becomes `asleep`. Workers
  waiting in review or on a person don't keep it awake: boxd hibernation
  keeps memory, so their sessions carry on after a wake, and a message for
  one of them (a steer, an answer, a review comment or a CI failure, all
  sent as steers) wakes the host and is delivered once it connects.
  Cancelling one takes effect at once, without waking the host: the worker is
  stopped when the host next connects. Clearing one wakes the host and waits up
  to 45 s, to check its clone for work that has not landed; if the host does
  not come up, only a clear with `discard` takes the task off the board.
  Admission still places workers there
  (after awake hosts at the same load); the supervisor's
  `WorkerHosts::ready` then wakes the machine and waits up to five minutes
  for its relay before cloning. A machine found asleep when quarkd starts
  stays asleep until a worker is placed. SSH hosts never sleep.
- **Telemetry.** A remote host has no sampler of its own: quarkd probes it
  over `Exec` every minute (`quark_runtime::probe` plus `df`/`free`). A host
  with no fresh sample is judged by worker count alone, as today.
- **Agent sidecar.** On a Quark Cluster whose deployment runs an agent
  sidecar, each worker host gets the sidecar's settings file over its relay
  when it connects and after every ask of Quark Cloud, before any worker is
  placed there ([Agent sidecar](../configuration/agent-sidecar.md)).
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

## Credentials

Keys and tokens are resolved on the Mac (`crate::secrets`, quark#228) and
never land in the session's command line: the launch writes the whole
worker environment to a 0600 `env` file in the generation's state dir on
the host over the relay's `exec` stdin, and the session command
(`/bin/sh -c '. env && rm env && exec …'`) sources then deletes it. Subscription
OAuth files are never copied, and a host launch drops this Mac's account
dir variables (`manifest.account.env`, e.g. `CLAUDE_CONFIG_DIR`).

Credentials belong to an owner, never to every host
([credentials.md](credentials.md)):

| Owner | Kept as | On the host |
|---|---|---|
| An account (Claude Code: from `claude setup-token`) | `quark/accounts/<id>/host-token` | `CLAUDE_CODE_OAUTH_TOKEN` in the launch env of workers leased that account |
| A Project | `quark/projects/<pid>/github-token` | `GH_TOKEN` in the launch env of the Project's workers, plus `~/.quark/credentials/<pid>/github-token` (0600) behind a credential helper in each of the Project's clones (`credential.https://github.com.helper`, the clone's own config) |

Both are set in the app (Accounts; a Project's Settings › GitHub token). Clones
rewrite `git@github.com:` remotes to https so the helper applies, and
`prepare` marks Claude onboarding done in the worker's `.claude.json`. A
worker whose account or Project has none starts without it and relies on
whatever the host has itself.

## Reports

A remote worker appends its report lines to its status file in its
generation dir on the host. The supervisor's poll reads that file over the
relay from the last offset (`HostPlace::read_from`) while the host is
connected, and records the lines as it does for a local file. Hooks and the
worker MCP route reach quarkd through the relay's listen port.

Files a worker publishes to the library are read over the relay too
(`crates/quarkd/src/worker_files.rs`), in pieces, and only from inside its
worktree. The supervisor copies the file an `artifact [path=...]` line names
to `<home>/artifact-files/` as soon as it reads the line, before a `done` can
give the worktree back; copies are dropped after a day. A line waits up to a
day for a host out of reach. One that can't be published is entered in the
task's activity log and told to the worker.

## Terminals

`TmuxSessions::attach` polls the screen over the runtime: the first chunk
is the history, then a repaint of the visible screen whenever it changed,
read every 250 ms while a viewer is attached. Each read is one relay exec,
so with a corporate VPN in the path (about 0.7–0.9 s a round trip on the
first live run) a remote terminal refreshes about once a second. Keys go
through `input`. Live streaming arrives with `quark-ptyd` on
nodes (6.2).

## Gates and landing

Gates run on the worker host over `Exec` in the task's clone, with the
same commands as locally. Rebase and merge stay with the PR center, which
works on GitHub, not on the worktree. Before a hosted machine is
hibernated or destroyed, the landed-work check runs over `Exec`.

## Failure and recovery

- **Link down:** an `Exec` error is "unknown", never "gone"
  (`quark-runtime`). quarkd restarts the carrier; after
  `unhealthy_after` the worker host is marked unhealthy and takes no new
  work. Its workers are not relaunched elsewhere.
- **Session gone, host up:** the existing recovery relaunches the worker in
  the same clone, resuming its conversation when the harness can.
- **Host gone, or back as it was earlier:** see the next section.

## Surviving the loss of a worker host

A Quark Cluster's worker host keeps its files in memory. It is saved only when it sleeps, so when it crashes (runs out of
memory, loses its machine) Substrate brings it back as its last snapshot, agents and all, which may be hours old.

- **Staying inside its memory** (`quark-relay/src/memory.rs`). From 80% of its memory on, `quark-relay accept` ends the
  largest command (256 MB or more) that a worker runs on the host, one at a time, as the kernel of a full machine would.
  The command's stderr says why, so its agent can run it in smaller parts. There is no fixed limit per worker: one alone
  on a host may use all of it. Agents and what runs in their own process group are never ended, so a harness that runs
  commands in its own group isn't covered. Nor is memory taken by files; the relay's log then says how much that is.
- **Checkpoints** (`quarkd/src/checkpoints.rs`). Each worker's worktree, committed or not, is pushed to its origin as
  `refs/quark/wip/<task>`: at the end of each turn, at least every 5 minutes, soon after its host connects, at once
  when the host is short of memory, and before the host sleeps. A failed one is tried again after a minute; after 10
  minutes system health says so (`workers.unsaved`).
- **Never backwards.** A checkpoint is pushed only over the one its worktree knows (`--force-with-lease`). Any other one
  on origin is first kept as `refs/quark/wip-kept/<task>/<commit>`.
- **Noticing.** quarkd and the host both count its connections. The host's count goes back with its files, so a count
  behind quarkd's means the host is back as it was earlier (`crossed` in `quarkd/src/worker_hosts.rs`). A host with no count and no clones is a new one. quarkd then ends
  the host's agent sessions and marks its clones (`.git/quark-went-back`).
- **Restoring.** Each worker is started again in its worktree, taken again first (`CloneWorktrees::get`): a missing clone
  is made from the checkpoint; a marked one is brought up to it when origin's is another than the clone knows, after what
  the clone held is kept on origin too. Two workers start between two memory samples, and none while the host is over
  75% of its memory. Ten losses in a row, with no run of 30 minutes between them, fail the task.
- **A worker in review** is parked instead, and woken by the next message. So is one that exits by itself in review with nothing left to answer. An OpenCode worker there is parked and woken on its session id too, when `quark-relay opencode-session` proves its id is still in the host's OpenCode database. A "no" or an older relay that does not know the question is not proof: the worker starts a new conversation at once and is not parked. A "cannot tell" (a locked or unreadable database, or a link lost mid-check) is asked again on later ticks for about a minute before a new conversation is started, and the task's log says so.
- **Resuming an OpenCode session by id** is read-only and time-bounded (a two-second busy timeout), in the host's own OpenCode data only, by a well-formed `ses_…` id: the relay never takes a path from the caller. A relay older than the question answers with its usage text, which quarkd reads as "too old" and starts fresh, so either side can be updated first.
- **Conversations** (`quarkd/src/conversations.rs`). With each checkpoint, what the harness logged of the worker's session
  is copied to `<home>/worker-hosts/conversations/<host>/` on quarkd's machine. This needs only the host's link, not the
  origin. Before a lost worker starts again, its conversation is put back when the host has none or went back
  (`.git/quark-conversation-behind`), so the harness resumes it. Claude Code, Codex, Kiro and Pi only: IBM Bob and
  Antigravity keep every worker's conversation in shared files. Copies over 32 MB are not kept, and those of workers gone
  from the host are dropped after 7 days.

What is lost: edits and conversation since the last checkpoint, and files `.gitignore` excludes. Without a conversation
the worker starts a new session with its brief and a note.

## Build order

1. Backend contract and boxd driver over the CLI (done in this PR).
2. `quark-relay` (frames, `exec`, `listen`, `ping`), `RelayRuntime`, the
   boxd and SSH carriers, upload and version check. Tested in CI with a
   local carrier (`sh -c`).
3. `host` on `SessionSpec`/`WorktreeRequest`; `RoutedSessions`,
   `RoutedWorktrees`, `CloneWorktrees`; worker hosts from
   `~/.quark/hosts.yaml` and `~/.quark/backends.yaml`; `HostSpawner`;
   telemetry by probe.
4. Remote state dir and env file; transcripts and gates over the relay;
   the app's Hosts view lists worker hosts; snapshot-polled terminal.
5. `verify-quark` journey on a boxd machine in `nyc`: dispatch, the worker
   opens a PR, gates pass, the machine hibernates. Run once with the VPN
   up on Mac.lan.
