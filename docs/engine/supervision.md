# Spawn, steer and supervise (slice 4)

`crates/quark-supervisor` is the native replacement for firstmate's `fm-spawn`, `fm-send`, `fm-control`, `fm-teardown` and the watcher's liveness checks.
It composes the other native crates through their `quark-core` contracts and keeps everything it must remember in the event log.

| Step | Contract | Crate |
|---|---|---|
| isolated worktree per task | `WorktreeProvider` | `quark-worktree` (the native pool) |
| launch command, keys, hooks | `HarnessManifest` | `quark-harness` |
| native or sandboxed process | `Isolation` | `quark-isolation` |
| terminal session | `SessionBackend` | `quark-sessions` (`quark-ptyd`, tmux) |
| worker messages | `WorkerProtocol` | `quark-worker` |
| task state | `TaskLedger` | `quark-eventlog` |

## Lifecycle

- **Spawn** records `Queued` and a `supervisor.assigned` event (title, brief, repo, branch, harness, model, effort, isolation), takes a worktree on a new branch, asserts it is a linked worktree outside the primary checkout, and launches the first worker generation.
- **Launch** mints a plain generation id and a random 256-bit access token for it (only the token's SHA-256 hash is recorded, in `supervisor.launched`; see [credentials.md](credentials.md#worker-access-tokens)), writes the brief and an empty status file under `<state>/<project>/<task>/<generation>/` (outside the worktree), builds the argv from the manifest, wraps it for the task's isolation mode (the worktree and the generation directory are writable), creates the session and records `supervisor.launched`, then `Started`. On a worker host the harness is prepared there first (`HostPlace::prepare`); on this machine, `quark_harness::prepare_folder` prepares it instead. A failed prepare starts no session and fails the launch with the cause (secret references scrubbed from it), so an unprepared agent never lands on trust and onboarding screens: a first spawn fails the task, recovery and a wake fail it instead of retrying on every tick, and a relaunch reports the error. A prepare that fails because the host could not be reached (`CoreError::Unreachable`: the relay never ran) is an ordinary launch error instead, retried on a later tick like any other unreachable host; so is a local prepare that fails over a passing error (a busy or locked file, a full disk, a path blocked by a directory), retried on a later tick from recovery or a wake. A successful prepare whose hooks may not reach quarkd (`Ok(Some(false))`) still launches.
  Harnesses that take the prompt on the command line get it there; `paste` and `stdin` harnesses get it as a bracketed paste once an idle pattern has stayed on screen for `ready_settle` (a harness with no idle pattern: once its screen stops changing; a still loading screen never counts for one that has patterns). A harness whose `busy` signal comes from hooks that reach quarkd must send it (or any worker message) within `brief_confirm` (10 s) of the paste; otherwise the supervisor presses Enter, waits again, and pastes the brief once more, since a paste sent before the agent's input is live is dropped without a trace. This check runs only when the harness's settings name `QUARK_HOOK_URL` (`quark_harness::hooks_reach_quark`; Claude Code and IBM Bob settings are read, other installers are assumed live). Quark adds its hooks to IBM Bob's settings before each launch (`prepare_folder`; each hook is a no-op unless `QUARK_HOOK_URL` is set), and waits up to `ready_timeout` for Bob's `SessionStart` hook (the `ready` signal) before it looks for the composer. Without it the brief is typed once: a second paste would land in an agent already working on the first, where IBM Bob leaves it in its composer.
  Before that, start-up questions the manifest lists under `launch.dialogs` are answered from the visible screen (rendered through a terminal emulator, so scrollback never counts): with all of a dialog's `detect` text on screen the selector is moved one arrow key at a time toward `choose` and Enter is pressed only once it is there, and while any one piece shows the screen is never taken as ready. A fully drawn dialog wins over another entry's partial match, since dialogs can share words such as "to navigate". Kiro's trust-all-tools confirmation, which opens on "No, exit", is answered this way with the session-only "Yes, I accept", and its once-per-folder workspace-trust question with "Trust, continue".
  A harness whose manifest sets `launch.enter_again_ms` gets one more Enter that long after the brief, and after steering, because IBM Bob can leave a pasted message unsent in its composer.
  A harness with a model catalog command (`models.list`, Kiro's `kiro-cli chat --list-models --format json`) has the model checked first; one the catalog does not list fails the launch, since Kiro would silently start its default model, and an unreadable catalog lets it go ahead with a warning.
  Anything the person must set up for the harness to run unattended is recorded as a `supervisor.warning` on the task (`quark_harness::launch_warnings`): IBM Bob asks before touching files outside its workspace, whatever `--auto-approve` says, unless `approval.permissionOptions` in `~/.bob/settings/settings.json` opts the `read`, `write` and `edit` groups in, and a worker writes its status file outside its worktree. Quark only checks that setting; it never writes it. A launch warning carries a kind (`launch`, `retry` or `opencode_config`) and the task can carry more than one; a new launch starts clean, and a finished task keeps none. An OpenCode launch that starts without Quark's tools — both `OPENCODE_CONFIG_CONTENT` and `OPENCODE_CONFIG` taken, or a worker host whose probe could not tell — is recorded the same way, with kind `opencode_config`, naming the variables but never their values, so the app can say what is missing and what to unset.
  Every worker gets `QUARK_PROJECT`, `QUARK_TASK`, `QUARK_GENERATION`, `QUARK_STATUS_FILE` and, when quarkd serves the worker routes, `QUARK_MCP_URL`, `QUARK_HOOK_URL`, `QUARK_MEMORY_URL` and, when quarkd serves the worker routes, `QUARK_WORKER_TOKEN` and `QUARK_WORKER_AUTHORIZATION` (environment only; the worker routes require the token). A new worker's brief (not a resumed one's) ends with the Project's memory index: each Beads memory's key and first line, at most 4 KB. The worker reads one in full with the MCP `recall` tool or `GET $QUARK_MEMORY_URL?key=<key>` (`?query=` searches). Workers get no `BEADS_DIR`, so a repo's own Beads database stays the one its `bd` uses.
- **Steer** records `supervisor.steer` first, then pastes it into the live session and records `supervisor.delivered`; with `launch.enter_again_ms` set, Enter is pressed once more that long later without holding up the call.
  A harness reads a message typed while it works only at a safe point: Claude Code and Codex at the next model call, Kiro CLI once the running tool finishes (Kiro shows it as pending steering until then), so a steer can wait minutes behind a long command. **Steer now** (`Supervisor::steer_now`; `interrupt: true` on `POST /v1/tasks/{id}/messages` and on the coordinator's `steer` tool) presses the manifest's `keys.interrupt` first, which cancels the running command, waits up to 10 s for the idle composer, then steers as above, so the message arrives as the worker's next prompt. A worker with a prompt on its screen is not interrupted; the message waits for the prompt like any steer.
  A message the worker could not receive (no session, or the session just died) goes into the next generation's brief, so steering is never lost; delivery is at least once. While a prompt is on the worker's screen (see Screen prompts below) steering waits, since pasted text and Enter would answer the prompt.
  Each message then shows whether the worker reacted (`Steer::status`, `GET /v1/tasks/{id}/messages`, and the coordinator's `task` and `fleet` tools): `queued` until it is typed in, `delivered` until a worker message from the generation that got it follows its `supervisor.delivered`, `read` once that is the harness's `busy` hook (a turn started), and `answered` once the worker finished a turn or reported. A steer that stays `delivered` is a worker that may be stuck; the coordinator can look at its screen or relaunch it. A delivery also records the status file as it stood when the message was typed (its identity and length, when readable), and a status-file line at or below that point in the same file never answers the message, however late it is polled: only a line past it, or a report through hooks or Quark's tools, does. A message held that way answers on the next such report.
- **Withdraw** (`Supervisor::withdraw`, `DELETE /v1/tasks/{id}/messages/{message}`) takes back a steer still `queued` by recording `supervisor.withdrawn`; it then reaches no session and no brief. One already typed in is refused, and so is the answer to a worker's question.
- **Answer** records `DecisionAnswered` and steers the answer in. A question keyed `screen-…` is a prompt on the worker's screen instead: the answer names a choice by number or label, and the supervisor moves the prompt's cursor there with the arrow keys and presses Enter.
- **Interrupt** sends the manifest's interrupt keys. **Cancel** records `Cancelled` first (so the task is not recovered), types the manifest's exit command, and kills the session after a grace period. **Relaunch** stops the current generation and launches a new one in the same worktree, optionally on another harness, model, effort or account, with a note for the new worker. A finished task relaunches the same way while its worktree is still there (resuming its conversation when it can); a cancelled task, a task whose work landed, and a task whose worktree was given back are refused, and the refusal says to start a new task.
- **A machine limit** applies to relaunches too: `WorkerLimit::machine_max_workers` (the engine-wide cap dispatch enforces) refuses a finished task's restart at the cap, like the per-Project limit. Pressure holds never apply here: recovery and answers are not new placements.
- **A message to a finished task** never waits silently. While its worktree is still there, `steer` starts its worker again with the message: resuming the conversation when the harness can and the conversation still exists (OpenCode by its session id, checked in its database), otherwise a fresh generation with its brief, the message and a note on the worktree. A cancelled task, a task whose work landed (a `done` with a pull request), a task whose worktree is gone, or one with no room for a worker (its host at capacity, or `Config::max_workers` reached) is refused at once, recording nothing, so the `steer` tool, the API and the app all report a refusal instead of "sent". The PR center's automatic messages only ever name open pull requests, so a merged task is never woken by a late review comment.
- **A `done` with unpushed work** is not a landing: with commits ahead of the default branch and no pull request, the supervisor asks once to push and open a pull request, or to say plainly that none is meant, and keeps the task running. A second `done` still unpushed fails the task with "its work is not pushed", so its issue is not closed as landed. A summary that says no pull request is meant (a report, an investigation) finishes normally. On a worker host the check is asked of the host's relay (`quark-relay worktree`, read-only and time-bounded, only the task's own linked worktree, no git argument from the caller), which is also told the heads Quark rebased from and the base branch so its answer matches this machine's; an older relay ignores those fields and answers as before; a host that is not connected, an older relay, or a lost link is said once in the task's done report (and the log) and the task finishes, never woken only to ask and never read as "nothing there".
- **Complete** records that the work landed and stops the worker. **Teardown** is refused until the task is done or failed, then returns the worktree; a worktree with uncommitted or unpushed work is reported `Kept` and never discarded.

## Supervision pass

`Supervisor::tick` runs on a timer (quarkd: every 2s):

1. reads each worker's status file into the log (the file protocol; ids are derived from file offsets, so re-reading after a restart records nothing twice);
2. turns new `worker.message` events into transitions: `blocked`/`paused`/`failed` reports, `needs-decision` asks, `done` (`InReview` with a pull request, `Completed` without), and a `working` report resuming a blocked task; how far it got is recorded as `supervisor.handled`, so a restart never re-applies an old message;
3. finishes a spawn a crash interrupted (assigned but never launched, or launched before `Started` was recorded);
4. notices ended sessions (`supervisor.exited` with the exit code) and relaunches an active task's worker in the same worktree, telling it what happened, up to `max_recoveries` times in a row before failing the task. A non-zero exit within `fast_exit_after` (10 s) of launch, or the same last screen as the previous generation's exit, fails the task at once instead: the worker never got going, and relaunching it lands on the same start-up problem. The failure carries the last screen, captured before the ended session was closed. When the harness can resume (`launch.resume` in its manifest, appended to its command, or `launch.resume_argv`, a whole command used instead when resuming is a subcommand before the prompt, as Codex's `codex resume --last <prompt>`) and the supervisor's `Conversations` finds a conversation it logged in the worktree (for IBM Bob, a top-level task for the worktree in `~/.bob/db/bob.db` (its `directory`, or `project_id = file:<path>` as Bob 2.x records it), continued with `--resume latest`; for Kiro CLI, a session in `~/.kiro/sessions` whose `session.json` lists the worktree, continued with `--resume`, which picks the newest local session for the directory; for a harness that resumes by an id Quark chose (`launch.session_id`, such as OpenCode's `ses_…`), the previous generation's id, still present in the harness's database), the new generation continues that conversation and is sent the note and missed steering without the brief again. Pool slots are reused, so only a conversation logged since the task took the worktree counts (`Worker::worktree_at`, the time of its `supervisor.worktree` event); a previous occupant's is never resumed, and the new generation starts fresh with its brief. The transcript tap and usage ingest skip those earlier logs the same way. Secret references in the worker's environment (`QUARK_SECRET_<VAR>=keychain:<service>`) are read from the Keychain into `<VAR>` only for the session being started, so no key is written to the log. A session runs the agent as its own program, so the agent exiting ends it; a tmux pane that outlives its program (`remain-on-exit`, or a SIGCHLD tmux missed) is listed as ended and closed before the relaunch;
5. reads each running worker's screen for a prompt waiting for a keypress (Screen prompts below);
6. asks stalled workers to carry on (Stalled workers below);
7. delivers steering still waiting;
8. records `supervisor.stale` once per episode when a running worker's screen and messages have not changed for `stale_after` (15 minutes by default).
9. parks a worker that waits with nothing to do (Parked workers below).

## Parked workers

A worker whose task is `InReview` or `NeedsDecision` would otherwise keep its agent running for hours or days. Once its screen and messages have not changed for `park_after` (10 minutes; `QUARK_PARK_AFTER_SECS` in quarkd, 0 turns it off), the supervisor records `supervisor.parked` and stops its session, keeping the worktree. It parks only a worker that can come back as it was: its harness able to resume and a conversation logged in the worktree (as for recovery above; on a worker host, `quark-relay conversation` looks in the host's default session roots), healthy, with no steering waiting or unanswered, and no prompt on its screen, since a screen prompt is answered on the screen.

A parked generation's exit is not a crash: it is never recovered, and `quarkd diagnose` leaves it out. Dispatch does not count a parked task against its host's worker limit until a launch wakes it (a wake is never held for a slot). The next steering message wakes it (`Cause::Wake`): the supervisor starts a new generation (waking its host first) that resumes the conversation and is sent a note and the waiting messages, and the task stays where it was (in review, or running once its decision was answered). That covers a person's message, an answered decision and the PR center's steers: conflicts, failed checks, and reviews on the pull request's head that request changes or comment (from anyone but the pull request's author, and not from bots), each told once. `POST /v1/tasks/{id}:wake` wakes it without a message, telling it to wait for one; the app calls it when the worker's terminal is opened. The task carries `parked_at` and a note while it is parked.

## Screen prompts

A permission or approval request (Claude Code's `❯ 1. Yes`, Codex's `› 1. Yes, proceed`, IBM Bob's `● 1. Yes, allow once` when a command is not on its approved list) or a question drawn as a menu shows only in the worker's terminal: no hook fires and nothing reaches its status file, and an agent's spinner or timer can keep the screen changing, so the worker never looks quiet either. Every pass reads the rendered visible screen of each running or asking worker (`quark_supervisor::prompt::detect`): a numbered list of two or more choices, starting at 1, with the cursor on one of them, among the last twelve lines with text, framed or not. A prompt that stays `prompt_after` (10 s) is recorded as the worker asking it (`worker.message` `ask`, `via: screen`), keyed `screen-` and a hash of the lines above the choices and the choices, with those lines and the numbered choices as the question. It then reaches the coordinator and the user like any worker question: the task needs a decision, the away policy routes it, and the app lists it.

Answering it (the coordinator's `answer`, or the user in the app) selects the choice on screen. A prompt that leaves the screen unanswered (someone answered it in the terminal, or the agent moved on) closes its question with `DecisionAnswered` once it has been gone 4 s, and steering waiting on it is delivered. The coordinator's `screen` tool shows a worker's screen at any time.

## Stalled workers

A worker whose turn dies on an error that passes by itself sits at its prompt until someone types: Kiro CLI prints `Your connection was interrupted. Please try again in a moment.` and waits, and so does a worker whose host slept or restarted under it. Every pass (`crates/quark-supervisor/src/stall.rs`) looks for two signs on each running worker's screen:

- **An error line.** A line matching the manifest's `turn_signals.stall_patterns` (Kiro's connection errors, Claude Code's "API Error: Connection error", Codex's "stream disconnected before completion", Gemini's "fetch failed") among the last twelve lines with text. Rate limits and refused sign-ins are never stall patterns: failover and worker health handle those.
- **A gap.** The wall clock moved on at least a minute further than the monotonic clock since the last pass (the host slept), or at start the heartbeat file (`<state_dir>/heartbeat`, written every 15 s) is at least a minute old (the host or quarkd was down). A worker whose screen has not changed since and shows its harness's idle prompt (`turn_signals.idle_patterns`) counts as stalled, once per gap. A quick quarkd restart does not count.

A line matching the manifest's `turn_signals.fatal_patterns` is not a stall: it means the launch itself was refused (OpenCode's `Variant unavailable for provider/model: effort`, when a model defines no variant for the effort a rule named). The worker is marked unhealthy and its task blocked at once, with that line as the reason, and nothing is typed into it. OpenCode cannot list a model's variants (`models` takes no `--verbose` in 2.6.7, and `debug config` only lists user-configured providers), so this screen check is how the refusal is caught.

Once a stalled screen has stayed still for `stall_settle` (1 minute), the worker is steered to carry on (`supervisor.stalled` with the reason and attempt, then a steering message saying what stopped it). Each further attempt waits twice as long (1, 2, 4, 8 minutes), and attempts count afresh after 15 minutes without one. A worker that is still stalled after `stall_retries` (4) attempts is escalated: `supervisor.unhealthy` with a reason starting "the worker keeps stalling", and the task blocked, which wakes the coordinator to steer, relaunch or cancel it. Once its screen moves on with no error line near the bottom it is marked healthy and the task resumes. Nothing is typed while a dialog, menu or screen prompt is on screen, and a task blocked for another reason is left alone. The state is in memory, so after a restart a worker gets at most one more attempt.

quarkd's transcript tap also nudges Claude Code workers whose session log ends at a passing API error (`crates/quarkd/src/nudge.rs`); whichever nudge comes first moves the log on and cancels the other.

## Fleet check

The supervision pass only reports a quiet worker. quarkd's fleet check (`crates/quarkd/src/fleet_check.rs`, firstmate's watcher heartbeat in the native engine) acts on it. Every 5 minutes (`QUARK_FLEET_CHECK_SECS`; 0 turns it off) it reads `Supervisor::quiet_workers`, and for a running worker quiet for `stale_after`:

1. nudges it once in 6 hours (`Supervisor::nudge`): a steering message that says how long it has been quiet and asks it to report what it waits on, report done, or carry on. A screen showing a manifest dialog or a numbered menu (`❯ 1. Yes`) is never typed into, since text and Enter could pick an option for the worker;
2. when it is quiet that long again after its nudge, or a dialog stopped the nudge, wakes the coordinator (`coordinator.requested` by "the fleet check", with the last lines of the worker's screen) to steer, answer, relaunch or cancel it, or ask the user. At most once in 2 hours per worker.

A new generation starts over. The check's memory is in-process, so after a restart quiet time counts from zero again.

## Worker health

A worker whose agent's sign-in is refused (an expired login, a revoked key) sits at its prompt, and steering it only fails again. The transcript tap reads that from the agent's session log: Claude Code's `{"isApiErrorMessage":true,"error":"authentication_failed"}` turn and Codex's `error` event with `codex_error_info` `unauthorized`, when the log ends there. quarkd then calls `Supervisor::mark_unhealthy`, which records `supervisor.unhealthy` for the current generation and blocks a running, paused or asking task with the reason (which wakes the coordinator). The task's note says the agent needs signing in again. An error written before the current generation started belongs to an earlier worker and is ignored.

When the log shows the agent writing again (someone signed it in and it carried on), `Supervisor::mark_healthy` records `supervisor.healthy` and resumes the blocked task. A relaunch starts a healthy generation.

## Durability

The supervisor holds no state the log does not have; its in-memory watch data (status-file cursors, screen hashes) is rebuilt from scratch.

- **Daemon crash:** `quark-ptyd` keeps the sessions. A new supervisor replays the log, `recover` adopts the sessions of current generations and kills any session no generation owns, and supervision carries on with the same workers.
- **Session server loss, reboot:** the sessions are gone, so the next pass records each as exited and relaunches the worker in its worktree with a note and any steering it missed.
- **Replaced workers:** the worker protocol checks the generation against the fleet, so a message from a replaced worker is recorded and refused.

The tests in `crates/quark-supervisor/tests/lifecycle.rs` drive each of these against real pseudo-terminals, real git worktrees and the SQLite log, with a shell script as the agent.

## Memory pressure: one worker's cgroup

On Linux with a systemd user manager, `quark-ptyd` runs in a transient scope
of its own (`quark-ptyd-*.scope`, `systemd-run --user --scope
--collect`), and every PTY session gets one too (`quark-session-<pid>-<n>.scope`).
quarkd, ptyd and every worker used to share `quarkd.service`'s cgroup, so
systemd-oomd killing that cgroup took quarkd, ptyd and every worker at once.
Now a memory kill takes one worker's scope, and a restart of
`quarkd.service` cannot take ptyd or workers with it (`KillMode=process`
already kept the direct children; the scope keeps the rest).

`systemd-run --scope` is used, not the D-Bus `StartTransientUnit` API: it
forks, waits for the program and returns its exit code, so the supervisor's
existing child-waiting, exit codes, signals and kill paths keep working, and
the program still gets its own session and controlling terminal: it runs
under `setsid -c` inside the scope, because `systemd-run` alone execs it
in the caller's process group. A scope
kill signals the program's process group, with `systemctl --user kill` on
the scope as backup; `--collect` removes the scope once its program exits.
Every scope is created with a fixed `--description` (`Quark worker
session`, `Quark PTY supervisor`): without one systemd uses the whole
command line as the description and writes it to the journal, and a
worker's argv holds its complete instructions and a generation id
that is also its access token.
so stopping, parking and recovering a worker leaves no empty scope. A scope
killed externally (for example by systemd-oomd) ends the session exactly
like a crash: the supervision pass recovers or fails that one worker, and
the others are untouched.

`systemd-run --user` finds the user manager through
`$XDG_RUNTIME_DIR/systemd/private` when `DBUS_SESSION_BUS_ADDRESS` is
`disabled:` (as a self-hosted quarkd sets it, so `gh` never waits on a
locked keyring), and it inherits the caller's environment, so workers get
no session bus they did not have. Without systemd (containers, no user bus,
macOS) or when a scope cannot be made, sessions start exactly as before,
with one warning; every systemd call is time-limited and a failed probe is
cached, so isolation never fails or delays a launch.

The scopes are the protection, not a score setting. Do not set
`OOMScoreAdjust` on `quarkd.service` or `ManagedOOMPreference` for a
user service: a user manager cannot lower a process's OOM score
(checked on systemd 249: `-p OOMScoreAdjust=-500` leaves
`/proc/self/oom_score_adj` at 0, and `--scope` rejects the property
outright), systemd-oomd picks whole cgroups by pressure rather than
by the kernel OOM score, children inherit the score, and
`ManagedOOMPreference` is ignored for cgroups not owned by root.
See [Build from source](../getting-started/build-from-source.md#running-quarkd-as-a-systemd-user-service-linux).

## What each agent's workers get

Whichever of the six main agents a worker runs on, it gets the same from Quark: Quark's tools (the `quark` MCP server at `QUARK_MCP_URL`), a signal when each turn ends, its conversation in the app, a resumed conversation after a restart, and a nudge when it stops on an error that passes by itself. `every_main_agents_workers_get_the_same_from_quark` (`quarkd/src/native.rs`) fails when one of them lacks any of these.

| Agent | Quark's tools | Turn signals |
|---|---|---|
| Claude Code | `--mcp-config` | `--settings`, beside the person's own hooks |
| Codex | `-c mcp_servers.quark` | `-c notify`: turn end only, as Codex's hooks ask for trust first |
| Kiro CLI | the agent `~/.kiro/agents/quark-worker.json`, started with `--agent`; it copies the person's default agent when they chose one | hooks in that agent |
| IBM Bob | the plugin folder `.bob/plugins/quark-worker/` in the worktree, which ignores itself in git | `~/.bob/settings/settings.json`, a no-op outside a worker |
| Antigravity CLI | `--add-dir` with a folder of the worker's own | `~/.gemini/config/hooks.json`, a no-op outside a worker |
| Pi | an extension loaded with `-e`, since Pi has no MCP client | the same extension |

OpenCode is not one of the six, but gets the tools and the signals too (below).

The Antigravity CLI offers a model its MCP tools only from the second turn after a start or resume, so `launch.warm_up` starts it on a one-line message and the brief is typed in once that turn ends. Every worker still gets the status file: other agents report with it, and so does one whose tools did not load.

### OpenCode

Checked with OpenCode 2.6.7 only. It takes neither an MCP server nor a plugin on its command line, but reads one more configuration from `OPENCODE_CONFIG_CONTENT`, on top of the person's and the project's files. Quark puts three things in it for that one launch (`crates/quark-harness/src/opencode.rs`):

- **Quark's tools:** quarkd's MCP server as `quark`, with `codemode: false` so the model calls `quark_report`, `quark_ask` and the rest directly. The configuration names the variable `QUARK_MCP_URL`, not the address, which holds the worker's token. A person's own server called `quark` gives way to it in a worker.
- **One `allow` rule for each of those tools**, by its whole name. Every other permission stays as the person set it, and Quark never passes `--auto`. OpenCode applies the rules of an agent definition last, so one there that asks before every tool also asks before Quark's.
- **A plugin** (`opencode_worker.ts`, written beside the brief) that posts `busy` when OpenCode starts working on the worker's session (`session.execution.started`) or reads a message in the middle of a turn (`session.inbox.delivered`), `turn_end` when the work succeeds, fails or is interrupted, and `ready` once OpenCode is connected to Quark's tools. Subagents' sessions are left out. It takes the configuration out of the environment, so an `opencode` the worker runs itself is not taken for the worker. It also forwards a permission request (`permission.asked`) to quarkd as the worker's question, keyed `opencode-perm-<request id>`, with the action and resources truncated and never acted on. The person's answer is stashed by quarkd, the plugin picks it up and replies to OpenCode with it (`ctx.permission.reply`); the question closes when OpenCode's own `permission.replied` comes back, or on a turn end, an interrupt, or the worker ending. Steering waits while a request is open. The `always` choice is shown only when OpenCode would save an approval for it, and says so: it saves an approval for the project, beyond this session. Quark never answers one itself, adds no allow rule, and never passes `--auto`. When the coordinator puts a permission request to the user, each rewritten option must keep an original choice's name at the start of its label (`Allow once`, `Allow always` only when offered, `Reject` always there); the answer is then sent as the decision's name (`once`, `always`, `reject`), never as a position in the rewritten list, so a rewrite cannot turn Reject into an allow. If the plugin did not load, no request is forwarded and the prompt stays in the worker's terminal, as before.

A person who uses `OPENCODE_CONFIG_CONTENT` themselves keeps it: Quark's configuration then goes in a file named by `OPENCODE_CONFIG`, which a project's own OpenCode configuration can override. With both in use on quarkd's machine the worker starts without Quark's, and the log says so. On a worker host the same rule is applied from what a session there inherits: before launching, Quark runs a throwaway tmux session on the host, made exactly as the worker's (no environment of its own), and reads only whether each variable is set there, never a value, which can hold API keys. A tmux server keeps the environment of the client that started it, so the relay's environment is not asked. If the probe does not prove which are set — an older relay that cannot run it, a link lost mid-probe, or an unclear answer — the worker starts without Quark's tools and turn signals, as with both set, and the log says so; it never fails to start, and nothing the person set is taken over. The worker reports through its status file until the probe can run.

When the tools or the plugin do not load, the worker carries on with its status file. No `ready` within `ready_timeout` (30 s) is logged as a warning, with the plugin's reason when it could give one; otherwise OpenCode's log (`~/.local/share/opencode/log`) has it.

Quark picks the id of the worker's OpenCode session (`launch.session_id`, passed with `--session`, which creates a session that does not exist) and records it in `supervisor.launched` as `agent_session` (`Generation::agent_session`). A person who starts another session in the worker's terminal leaves that one behind, and the app does not show the new one.

The Transcript view shows that session, read from OpenCode's database ([Worker transcripts](native-engine.md#worker-transcripts)).

A recovered, parked or woken OpenCode worker resumes that exact session: the manifest's `launch.resume_argv` is the same `mini` command with the previous generation's id carried over (so a second resume still has it) and the model it was given, and the note arrives once, as a new message. It never uses `--continue`, which could pick up the user's own last session. Because `--session` creates a session that does not exist, Quark first checks the id in OpenCode's database (`session_v2` in `opencode.db`, opened read-only); when it is gone, the worker starts a new conversation with its brief and the log says so. A relaunch on another harness or model starts fresh as before. On a worker host the host's relay checks its own database the same way (`quark-relay opencode-session`, read-only and time-bounded, by a well-formed id only), so its workers resume, park and wake the same way; a "no" or an older relay is not proof, so the worker starts fresh at once and is not parked. A "cannot tell" — a locked or unreadable database, or a link lost mid-check — is asked again on later supervisor ticks, every 10 seconds for about a minute (recorded as `supervisor.resume_check`, so a quarkd restart keeps the wait, and an opening of the worker's terminal is remembered in the check itself, so ticks carry it even with no message waiting), and only then starts fresh, with `supervisor.resume_unknown` in the task's log saying in plain words that Quark could not tell whether the conversation still exists. A fresh start needs several asks spread over the window with no long break: if the last ask is longer ago than the window, the window starts again, and a pending check whose message was withdrawn or whose task finished is dropped (`supervisor.resume_check_dropped`). The tools and turn signals are wired the same way on a resume.

Stopping a worker mid-turn leaves its OpenCode session marked `time_suspended` in the shared database, and the next `opencode serve --service` Quark did not start resumes every marked session. Quark never starts `--service` against the shared database. Instead, stopping a worker interrupts its turn first, and the recorded session is queued for settling in the background (`quark_supervisor::opencode_settle`), one at a time, never holding up a stop, cancel, relaunch or park. A settle is decided by the mark itself, read-only from the database: it runs only while `time_suspended` is set, and only counts when it is clear afterwards. On a private bare server — which resumes nothing by itself — with only a settle-only dummy provider configured and no plugins or MCP servers, it cancels the session's background jobs quietly, switches the session to the dummy provider, starts it with a synthetic message, interrupts it, confirms it is not running, and switches the model back (whole model, variant included), which clears the mark. No request reaches a real provider and no tool from the old turn runs; other sessions in the database are not named. A session whose rows are changing during a short watch is treated as live in another server and skipped, and a resume cancels a settle of the same session and waits for its server to end. The same queue runs at quarkd start for every OpenCode session Quark recorded for its local workers, earlier runs included. Settling adds a synthetic message and an idle entry to the session's history, which the Transcript view shows as they are.

Worker hosts hold their own database, settled the same way through the host's relay (`quark-relay opencode-settle`, running the shared `quark-settle` code on the host's own database): when a worker there ends, its recorded session is queued on the same background queue, routed to that host. The settle decides by the host's mark and last claim exactly as locally, switches to the same dummy provider, and reaches no real provider. A host that is not connected is not an attempt: the session is retried at the longest wait without counting towards the queue's twelve attempts, so a host asleep for days is settled when it comes back. A link that ends mid-settle is a retryable failure on the same growing wait. A relay too old to know the request is not a failure: the session is skipped, not retried, and the worker is not failed. The relay's settle remembers its own claims and switch-backs in a JSON file under the host's home (`.quark/settle-state.json`), written atomically, and saves the original model before switching to the dummy provider, since each settle runs in its own process and may be killed after the switch. A resume asks the host to cancel a running settle (`opencode-settle-cancel`): the settle interrupts its run, switches the model back and ends its server, and the resume waits, bounded, until the settle's per-session lock on the host is gone — including after a lost link, when the local attempt was already counted over. An older relay never ran a settle, so a resume there needs no wait.

## In quarkd

quarkd starts the PTY supervisor (itself as `quarkd ptyd`, or the `quark-ptyd` binary `QUARK_PTYD` names) on `<home>/run/ptyd.sock`, build the supervisor over `events.db`, the worktree pool ([worktrees.md](worktrees.md)), `<home>/harnesses` and the host sandbox, recover, supervise, and serve the worker protocol under `/v1/worker`.

## Not yet

- Relaunching from an open decision keeps the task in `NeedsDecision`: the reference machine has no `Started` from there, so the ledger keeps the older generation id while the fleet has the current one. A small `quark-core` amendment could allow it.
