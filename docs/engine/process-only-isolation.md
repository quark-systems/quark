# Process-only isolation (Linux)

A worker may run in a bubblewrap wrapper that gives it its own
process list and nothing else. It is built in `crates/quark-isolation`
(`HostIsolation::wrap_process_only`, checked by
`check_process_only`) and is turned on by a Quark-wide setting
(`GET`/`PUT /v1/process-only`, kept in `process-only.json` under
Quark's home), Linux only and off by default. The supervisor reads
the setting at each launch, so a change takes effect with the next
generation and a running worker is never affected. Workers on
worker hosts and the coordinator are not wrapped, and a `Sandbox`
assignment keeps its own wrapper. The launch records whether the
generation was wrapped in the `supervisor.launched` event's
optional `process_only` field, whether the setting was on in the
optional `process_only_setting` field (only when a local `Native`
launch read a setting file), and, when it started without the
wrapper although the setting was on, the reason in the optional
`process_only_fallback` field (redacted and capped like a launch
warning), so one can see how a running worker was started, and
still can after a restart. The task API reports that start as
`process_only`: `{"state": "wrapped"}`, `{"state": "off"}`,
`{"state": "fallback", "reason": "..."}` or `{"state": "unknown"}`.
`off` is only reported when the start recorded the setting as
off; a start recorded by an older version has
`process_only: false` both when the setting was off and when the
worker fell back, so without a recorded setting it reads as
`unknown`. The same goes for a worker host, the coordinator, a
`Sandbox` assignment and a launch without a setting file: no
answer to "was it on" is recorded. A worker that has ended still
reports how it was started. When the setting is on but
`check_process_only` says
the mode cannot be used here, the worker starts without the wrapper,
exactly as today, and the reason is recorded as a launch warning —
never silently. The same goes for a setting file that cannot be read
or parsed: it counts as off, and the launch warning names the file,
so a person who switched the mode on is not left with unwrapped
workers and no sign why. While any running worker has fallen back
with the setting on, system health says so once for the machine,
with the newest reason; workers that fell back do run, so it never
counts as Quark being unable to start work. The default, and
`Sandbox`, are unchanged.

It **stops accidents, not a worker that means harm**. A worker inside
it can still reach the Docker socket, servers on loopback and the
shared filesystem, and can write anywhere it could write before.
Directly, by process id or through `/proc`, it cannot see, signal or
read the environment of another worker's processes: they are in a
different PID namespace, and `/proc` inside is fresh for that
namespace. That is the whole of the separation: a worker that means
harm can still reach another worker through a shared socket or
server — the Docker socket, tmux's socket, Quark's own local API —
or through the shared filesystem. `sudo` and other setuid
programs do not gain rights inside (bubblewrap sets
`no_new_privs`). It is not available on macOS, which has no PID
namespace equivalent.

Who can change the setting: anyone who can run a process on this
machine, workers included, through the API or by writing
`process-only.json`. On a remote core that is an administrator; on
a self-hosted listener, any signed-in device. No more than that:
the setting is a convenience against accidents, not a control
against a worker that means harm.

## What the wrapper does

The command line is complete in itself, so tmux and quark-ptyd can
start it. An outer `sh` ignores HUP/TERM/INT/QUIT, opens each
ssh file handed to it as an argument (fds 3–9, replacing a
`--quark-ssh-binds` marker in the `bwrap` arguments with
`--perms 0444 --ro-bind-data FD DEST`), unsets its own variables,
and execs:

```
sh -c '<outer script>' sh \
  bwrap --unshare-user --unshare-pid --bind / / --dev-bind /dev /dev \
    --proc /proc --quark-ssh-binds \
    --chdir <worktree> -- env --default-signal=HUP,TERM,INT,QUIT <command>
```

- `--unshare-user`: explicit, because a non-root caller cannot make a
  PID namespace without a user namespace unless `bwrap` is installed
  setuid root; the behaviour should not depend on the installation.
- `--unshare-pid` with `--proc`: the whole point of the mode.
- `--bind / /` read-write and the host `/dev`: files and network are
  exactly as today. No writable-path list, no network namespace.
- No `--unshare-ipc`, `--unshare-uts` or `--unshare-cgroup`:
  shared memory, host name and cgroup stay shared, as today. Only
  processes are separated.
- No `--new-session`: the agent must stay in the wrapper's process
  group, so a group signal reaches it directly (below).
- Exit status: `bwrap` returns the initial application process's
  exit status (man `bwrap`, EXIT STATUS); an agent ended by a signal
  shows as 128 + the signal number, as with a shell.

### Signals

`bwrap` has the default handling of HUP/TERM and dies on them,
taking the agent with it before it can save. So HUP/TERM/INT/QUIT
are ignored before `bwrap` starts and reset to default for the
agent with `env --default-signal` (GNU coreutils 8.31 or newer;
the check reports the mode unavailable without it). A signal sent
only to the outer pid does **not** reach the agent — the caller
must signal the whole process group, as Quark's stop does. Killing
`bwrap` alone leaves the program inside running, so a stop always
goes to the group. Ctrl-C
is the same group INT; Ctrl-Z stops the group and the agent
stays stopped. There is a short moment at every start, before the
outer `sh` has installed its traps, in which an INT ends the outer
shell instead of reaching the agent. Tested in
`crates/quark-isolation/tests/process_only.rs`. A session leader's
group is orphaned, so Linux drops TSTP's default action for it
whether wrapped or not; the Ctrl-Z test therefore compares wrapped
and unwrapped in the same setting, and a real stop needs an
interactive shell with job control in between (the Engine trial).

`--die-with-parent` is a caller choice, off by default. The man page
ties it to the thread that started the process (`PR_SET_PDEATHSIG`),
not only to the process. Sessions are started on a thread that lives
exactly as long as the program; the flag stays off unless a caller
asks for it.

### ssh configuration

In the user namespace root-owned files appear owned by `nobody`,
and ssh refuses a configuration file it does not find owned by the
user or root. Only the files ssh *includes* need the fix:
`/etc/ssh/ssh_config` itself is accepted as-is. At wrap time,
`quark-isolation` follows every `Include` line in
`/etc/ssh/ssh_config` (including lines after `Host` and `Match`
lines — ssh opens Includes after `Host` even when it does not
match, and following all of them is harmless), through absolute and
relative paths (relative to `/etc/ssh`, per ssh_config(5)),
globs (`*`, `?`, `[...]`, `\`) and symlinks, to a fixed depth of
3. That is the end of what pattern matching is our job: what else
ssh can do in a pattern is not our job, because the check runs
`ssh -G` inside and reports it honestly. A file is handed in
only if ssh would accept it outside — a regular file owned by
root or by the user, not writable by group or others, checked by
path just before the launch (only root or the user can change
such a file). The command line is complete in itself: the outer
`sh` opens each handed-in file and inserts a `--perms 0444
--ro-bind-data` argument for it, so inside it belongs to the user
and is read-only, with nothing stored on disk. A file that fails
the check, or has gone since, stays as it is (or is skipped), so
ssh still refuses it — never weaken ssh's checks. Never a key,
never `sshd_config*`, never `~/.ssh`. At most 7 files fit
(dash knows only one-digit descriptors); the check says so
when there are more.

On this machine (bwrap 0.6.1) I tried: `git config --global`
works inside; `sudo` fails inside for the separate reason above
(`no_new_privs`), not file ownership; coreutils and Python do not
check file owners. ssh's client configuration was the only one
found. For the trial: every program that expects root as the owner
of a file sees `nobody` instead.

## What does not work inside

- `sudo` and other setuid programs do not gain rights
  (`no_new_privs`); a worker that needs them must run unwrapped.
- Programs that read a process id from a file and expect it to
  name a host process (a pid file, a lock file holding a pid) see
  ids from the wrapper's own namespace, so the id names nothing
  outside it.
- Background commands that leave the agent's process group (for
  example with `setsid` or a daemon) now end with the worker: a
  stop signals the whole group, and the `SIGKILL` after the grace
  time reaches them through the wrapper as well. A background
  command meant to outlive the worker does not.
- A signal sent only to the wrapper's pid does not reach the
  agent; stops always go to the whole process group (see
  [Signals](#signals)).
- `systemd-run --user` does not work: the user's systemd cannot be reached from inside ("Failed to connect to bus"). Tests that need a systemd scope skip themselves or fail there.

`git push` over ssh works inside: the ssh client configuration
included files are re-presented as described above, and the test
in `crates/quark-isolation/tests/ssh_push.rs` pushes to a bare
repository over an sshd the test starts itself.

## When a start fails in the wrapper

`bwrap` copies the machine's mount list and remounts every entry
when it sets up. If a disk, a container or a snap is mounted or
unmounted at that moment, the start can end in `bwrap` itself
before the agent runs, with an error about a mount that will not
remount. That is a passing change, not a machine that cannot do
the mode, so the supervisor tries again: at most 3 tries in all,
waiting 200 ms after the first try and 1 second after the second,
and the same pauses for the check.

A try is repeated only when the agent provably did not run. The
supervisor gives each try a start token: a file in the
generation's own private directory. The agent's command is
wrapped, before the wrapper wraps it, in a small shell that
removes the token and execs the agent only if it removed it.
Removing the file succeeds for exactly one of the two, the
supervisor claiming it or the agent's shell claiming it. If the
supervisor claims it, that try can never run the agent, now or
later, so another try is safe; if the token is gone, the agent
ran and it is never tried again. An exit code, or a line on the
screen starting with `bwrap:`, decides nothing on its own: an
agent can print that and exit 1. The shell tries nothing again
itself; the supervisor does, and each new try opens the ssh
files afresh. If every try is claimed, or the wait runs past
30 seconds, the worker starts without the wrapper, by the same
path as when the check says no: a launch warning naming the
tries and the wrapper's last line when a try ended, or that
the wrapper did not get ready within 30 seconds when the wait
ran out, and `process_only: false` in the start record, so the
record always says how the agent really runs. No token file is left behind on any way out, except
that if a token's place has become a directory the claim answers
"unknown": the launch fails, nothing more is started, and the
directory is left alone.

The check's first probe asks only for what the wrapper uses (a
new user and PID namespace, the root and `/dev` binds, a fresh
`/proc`). It does not ask for network, IPC or UTS namespaces, so
a machine that forbids only those is still reported available.

## The Sandbox start

A `Sandbox` assignment on Linux uses the same start token and the
same tries as the process-only wrapper, with a fresh token and
session for each try. A try that ends before the agent runs is
tried again, at most 3 tries in all; a try the agent claimed is
never tried again. The difference is the end: when the tries are
used up, or after the wait without a claim, the launch fails with
the reason, and a `Sandbox` assignment never starts unwrapped —
not when the token cannot be made, not when wrapping fails, and
not after the tries. The token sits in the generation's folder,
which the policy must make writable inside the Sandbox; a policy
whose read-only carve-out covers that folder fails the launch
at once instead of waiting. Seatbelt on macOS keeps its single
start, since it copies no mounts.

The Sandbox probe at start-up is retried under one deadline and
keeps the reason when it fails: no `bwrap` on `PATH`, or
`bwrap`'s own last line, redacted and cut. A launch probes
afresh, throttled to one probe per 10 seconds, so a `bwrap`
installed later works without a restart, and one that is gone
later gives the reason at the launch.

## The check

`check_process_only` does not accept "`true` exits 0". It runs the
wrapper around a check that fails unless the PID namespace inside
is new (its `ns/pid` link differs from the host's, and `/proc/1`
is in that same namespace). It also
verifies `env --default-signal` exists, and, where `ssh` is
installed and `ssh -G` works outside, that it still works inside
with the ssh binds applied. A missing `bwrap`, a refused namespace
and a namespace that still shows a host process are reported as
different reasons, never as success. A caller that wants the mode
should run it first and decide what a failure means; the check
itself decides nothing.

## Sources

- Local man page: `man bwrap`, bubblewrap 0.6.1 (this machine).
- Upstream man page: Debian testing `bwrap.1`, bubblewrap 0.13.1
  (<https://manpages.debian.org/testing/bubblewrap/bwrap.1.en.html>),
  checked 28 December 2026 for `--die-with-parent`, `--new-session`,
  `--unshare-pid` and EXIT STATUS.
- Behaviour above (signal handling, ssh, thread death) was tried on
  this machine with processes the test started itself, in a temp
  folder; see `crates/quark-isolation/tests/process_only.rs`.
