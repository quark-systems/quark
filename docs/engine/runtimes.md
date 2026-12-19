# Runtimes

`quark-runtime` reaches a host: run a command, move files, host terminal sessions.
`LocalRuntime` and `SshRuntime` today; hosted and private-cloud runtimes plug in through the same trait.
quarkd's worker hosts and the Cluster backends (`quark-backends`, `quark-relay`) use it.

Firstmate's second mates (persistent coordinators with their own homes) are not ported: a group of Projects under a program office replaces them, with every Project's coordinator run by quarkd. See [project-groups.md](project-groups.md).

`Exec` extends the `quark_core::Runtime` contract with one primitive: run an argv with environment, working directory and stdin.
Everything else is built on it, so the same code works on every host:

- `fs` writes files atomically, reads from a byte offset and lists directories, passing paths as arguments, never inside a script.
- `probe` reports the platform, home directory, tmux version and which tools are on `PATH`.
- `TmuxSessions` is a `SessionBackend` that runs one `tmux` command per call on the host, on its own socket (`tmux -L quark`) with `remain-on-exit`, so a session belongs to the host's tmux server and outlives the connection that started it. It needs tmux 3.2 or later. Live output streaming over a runtime is not there yet; viewers poll `snapshot`.

`SshRuntime` runs each command as one OpenSSH invocation in batch mode with agent, X11 and port forwarding off and keepalives on, so a vanished host fails within a bounded time.
Hosts, users, keys and host-key checking come from the user's own OpenSSH configuration; `QUARK_SSH` overrides the client.
The remote login shell gets a quoted command line, so it must be POSIX-compatible, and the usual per-user tool directories (`~/.local/bin`, Homebrew, Nix, Cargo) are put in front of its `PATH`.

An `Err` from `run` means the command did not run or its outcome is unknown: ssh exit 255, a timeout, a missing program.
A command that ran and failed is `Ok` with its exit code.
Callers treat the first as "try again later" and never as proof that anything on the host is gone.
