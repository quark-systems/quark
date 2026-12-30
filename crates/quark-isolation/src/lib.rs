//! Running worker processes natively or in a sandbox: the
//! [`quark_core::Isolation`] contract.
//!
//! [`HostIsolation`] turns a [`ProcessSpec`] into the argv and env a session
//! backend runs, so isolation composes with tmux and the PTY supervisor
//! instead of owning the process.
//!
//! - [`IsolationMode::Native`]: the command as given.
//! - [`IsolationMode::Sandbox`]: Seatbelt (`sandbox-exec`) on macOS,
//!   bubblewrap (`bwrap`) on Linux.
//! - [`IsolationMode::Container`]: not here; it arrives with Cloud mode.
//!
//! Beside those, [`HostIsolation::wrap_process_only`] runs a command in
//! a bubblewrap process-only wrapper (Linux only): its own PID
//! namespace and fresh `/proc`, nothing else changed. It is not an
//! [`IsolationMode`]; the supervisor calls it when the Quark-wide
//! `process-only` setting is on (see
//! `docs/engine/process-only-isolation.md`); see
//! [`bwrap::process_only_argv`] and [`check_process_only`].
//!
//! Both sandboxes enforce the same [`Policy`] ([`policy`] has the rules):
//! the whole filesystem stays readable, writes are limited to the policy's
//! writable paths plus temp directories and `/dev`, the policy's readable
//! paths are read-only even inside a writable one, and with `network` off
//! no IP traffic leaves the process (Unix sockets still work).
//! [`git_worktree_policy`] builds a policy that lets a worker commit in a
//! linked worktree without being able to plant config that would run code
//! the next time Quark runs git there outside the sandbox.

mod bwrap;
pub mod policy;
mod seatbelt;
pub mod start_token;
#[cfg(test)]
mod test_helpers;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use quark_core::isolation::ProcessSpec;
use quark_core::{CoreError, Isolation, IsolationMode, Result};
use tokio::process::Command;

pub use bwrap::{process_only_argv, ProcessOnlyOptions};
pub use policy::{git_worktree_policy, Resolved};
pub use start_token::{
    claim_start_token, create_start_token, start_retry_pause, with_start_token, Claim,
    MAX_START_TRIES,
};

/// Why the process-only check failed. Each variant is a distinct,
/// honest answer: a missing binary, a refused namespace, and a
/// namespace that ran but still showed a host process are not the
/// same, and none of them is reported as success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOnlyCheck {
    /// `bwrap` is not on `PATH` (or the named path does not run).
    NoBubblewrap,
    /// A program the check needs is not on `PATH`.
    ProgramMissing(String),
    /// The system is not Linux; the mode needs a PID namespace.
    NotLinux,
    /// `bwrap` could not be started at all.
    SpawnFailed(String),
    /// `bwrap` started and exited non-zero without a verdict.
    BwrapFailed(String),
    /// It ran, but inside was in the host's PID namespace.
    SamePidNamespace,
    /// It ran, but `/proc` inside was not fresh (no pid 1).
    NoFreshProc,
    /// `env --default-signal` is missing (GNU coreutils 8.31 or
    /// newer); without it the agent would keep HUP/TERM/INT ignored.
    EnvDefaultSignalMissing,
    /// `ssh -G` works outside but fails inside the wrapper.
    SshConfig(String),
    /// More ssh files than the outer shell can hand to `bwrap`
    /// (fds 3 to 9); some would be left as they are.
    TooManySshFiles(usize),
    /// A step of the check did not finish in about 10 seconds.
    TimedOut(String),
}

impl std::fmt::Display for ProcessOnlyCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBubblewrap => write!(f, "no bubblewrap (bwrap) on PATH"),
            Self::ProgramMissing(p) => write!(f, "no {p} on PATH"),
            Self::NotLinux => write!(f, "process-only isolation is Linux only"),
            Self::SpawnFailed(e) => write!(f, "could not start bwrap: {e}"),
            Self::BwrapFailed(e) => write!(f, "bwrap failed: {e}"),
            Self::SamePidNamespace => write!(f, "inside was in the host's PID namespace"),
            Self::TooManySshFiles(n) => {
                write!(
                    f,
                    "{n} ssh files to re-present, more than the 7 descriptors available"
                )
            }
            Self::TimedOut(step) => write!(f, "check step timed out after 10 seconds: {step}"),
            Self::NoFreshProc => write!(f, "/proc inside was not fresh (no pid 1)"),
            Self::EnvDefaultSignalMissing => write!(
                f,
                "env --default-signal is missing (needs GNU coreutils 8.31 or newer)"
            ),
            Self::SshConfig(e) => write!(f, "ssh -G works outside but fails inside: {e}"),
        }
    }
}

impl std::error::Error for ProcessOnlyCheck {}

/// Whether `exe` (usually `bwrap` on `PATH`) really gives a command
/// its own process list: runs the process-only wrapper around a
/// check that fails unless the PID namespace inside is new and
/// `/proc` is fresh for it. A bare "`true` exits 0" is not enough,
/// and neither is a successful spawn. Also checks `env
/// --default-signal` exists and, where `ssh` is installed and
/// `ssh -G` works outside, that it still works inside (with the
/// ssh binds applied). Each step is limited to about 10 seconds.
/// The caller decides what a failure means; this only reports it.
pub async fn check_process_only(exe: &Path) -> Result<(), ProcessOnlyCheck> {
    check_process_only_by(exe, std::time::Instant::now() + Duration::from_secs(10)).await
}

async fn check_process_only_by(
    exe: &Path,
    deadline: std::time::Instant,
) -> Result<(), ProcessOnlyCheck> {
    // A bwrap start that ends in bwrap itself, before its check
    // program ran (mounts changing on the machine at that moment
    // can do it), is tried again, at most MAX_START_TRIES
    // in all. Verdicts (same PID namespace, no fresh /proc, a
    // missing `env --default-signal`) and lasting failures are
    // reported at once. One deadline covers every try and every
    // step of a try together, looked at again after each pause,
    // so slow failures do not add up past it.
    let mut last = None;
    for tries in 1..=MAX_START_TRIES {
        if std::time::Instant::now() >= deadline {
            break;
        }
        match check_process_only_for(exe, deadline).await {
            Ok(()) => return Ok(()),
            Err(e @ (ProcessOnlyCheck::BwrapFailed(_) | ProcessOnlyCheck::SshConfig(_))) => {
                last = Some(e);
                if tries == MAX_START_TRIES || std::time::Instant::now() >= deadline {
                    break;
                }
                let pause = start_retry_pause(tries)
                    .min(deadline.saturating_duration_since(std::time::Instant::now()));
                tokio::time::sleep(pause).await;
            }
            Err(ProcessOnlyCheck::TimedOut(_)) if last.is_some() => {
                // A later try ran out of time: keep the earlier
                // reason, which may say more than "timed out".
                return Err(last.take().expect("checked above"));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or(ProcessOnlyCheck::TimedOut("check".into())))
}

/// Whether the process-only wrapper can be used here, detecting
/// `bwrap` afresh on every call: a `bwrap` installed (or a
/// namespace policy relaxed) after this process started is found
/// without a restart. The supervisor and the API both go through
/// this, so they cannot disagree about availability. A missing
/// `bwrap` and a `bwrap` that cannot make a namespace are
/// different reasons, with bwrap's own error text kept for the
/// second.
pub async fn check_process_only_fresh() -> Result<PathBuf, ProcessOnlyCheck> {
    check_process_only_fresh_on(std::env::var_os("PATH").as_deref(), Duration::from_secs(10)).await
}

async fn check_process_only_fresh_on(
    path_var: Option<&std::ffi::OsStr>,
    limit: Duration,
) -> Result<PathBuf, ProcessOnlyCheck> {
    if !cfg!(target_os = "linux") {
        return Err(ProcessOnlyCheck::NotLinux);
    }
    let Some(exe) = find_on_path_in("bwrap", path_var) else {
        return Err(ProcessOnlyCheck::NoBubblewrap);
    };
    // One deadline for the probe and the check together.
    let deadline = std::time::Instant::now() + limit;
    probe_error(&exe, deadline).await?;
    check_process_only_by(&exe, deadline).await?;
    Ok(exe)
}

/// Run the process-only probe (the same flags
/// [`process_only_argv`](bwrap::process_only_argv) uses, running
/// `true`) with the same time limit as the other check steps; an
/// error keeps bwrap's own first stderr line, which usually names
/// what forbids the namespace (AppArmor, a kernel setting). The
/// Sandbox probe is not used here: it also asks for network, IPC
/// and UTS namespaces, which process-only never uses, so a host
/// that forbids only those would be wrongly called unavailable.
/// A start that ends in bwrap itself, before `true` ran, is tried
/// again (at most [`MAX_START_TRIES`] in all): mounts
/// changing on the machine at that moment can end bwrap the same
/// way, and that passing change must not be reported as
/// "not available". A lasting reason is still reported after the
/// tries.
#[cfg(target_os = "linux")]
async fn probe_error(exe: &Path, deadline: std::time::Instant) -> Result<(), ProcessOnlyCheck> {
    let mut last = None;
    for tries in 1..=MAX_START_TRIES {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        // `process_only_probe_command` begins with the bwrap path
        // itself, as `process_only_argv` does; run it as the
        // program, not as an argument to itself.
        let args = bwrap::process_only_probe_command(exe);
        let mut cmd = std::process::Command::new(&args[0]);
        cmd.args(&args[1..]);
        let out = match run_step("bwrap probe", cmd, remaining).await {
            Ok(out) => out,
            Err(ProcessOnlyCheck::TimedOut(_)) if last.is_some() => {
                // A later try ran out of time: keep the earlier
                // reason, which may say more than "timed out".
                return Err(last.take().expect("checked above"));
            }
            Err(e) => return Err(e),
        };
        if out.status.success() {
            return Ok(());
        }
        let first_owned = String::from_utf8_lossy(&out.stderr).into_owned();
        let first = first_owned.lines().next().unwrap_or("").trim();
        last = Some(ProcessOnlyCheck::BwrapFailed(if first.is_empty() {
            "bwrap is there but could not make a namespace (usually AppArmor or a kernel setting forbids user namespaces)".to_string()
        } else {
            format!("bwrap is there but could not make a namespace (usually AppArmor or a kernel setting forbids user namespaces): {first}")
        }));
        if tries == MAX_START_TRIES || std::time::Instant::now() >= deadline {
            break;
        }
        let pause = start_retry_pause(tries)
            .min(deadline.saturating_duration_since(std::time::Instant::now()));
        tokio::time::sleep(pause).await;
    }
    Err(last.unwrap_or(ProcessOnlyCheck::TimedOut("bwrap probe".into())))
}

#[cfg(not(target_os = "linux"))]
async fn probe_error(_exe: &Path, _deadline: std::time::Instant) -> Result<(), ProcessOnlyCheck> {
    Err(ProcessOnlyCheck::NotLinux)
}

/// One check step, at most `limit`, covering the whole step:
/// spawn, wait, and draining both pipes. The child starts in a
/// process group of its own, so on timeout the whole group is
/// killed — killing `bwrap` alone would leave the program inside
/// running, holding the pipes open.
#[cfg(target_os = "linux")]
async fn run_step(
    name: &str,
    mut cmd: std::process::Command,
    limit: Duration,
) -> Result<std::process::Output, ProcessOnlyCheck> {
    // SAFETY: setsid is a single syscall, safe in pre_exec.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            rustix::process::setsid()
                .map(|_| ())
                .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))
        });
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ProcessOnlyCheck::ProgramMissing(cmd.get_program().to_string_lossy().into_owned())
            } else {
                ProcessOnlyCheck::SpawnFailed(e.to_string())
            }
        })?;
    let pid = child.id();
    let run = tokio::task::spawn_blocking(move || -> std::io::Result<std::process::Output> {
        use std::io::Read;
        let stdout_thread = child.stdout.take().map(|mut so| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = so.read_to_end(&mut buf);
                buf
            })
        });
        let stderr_thread = child.stderr.take().map(|mut se| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = se.read_to_end(&mut buf);
                buf
            })
        });
        let status = child.wait()?;
        let stdout = stdout_thread
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        let stderr = stderr_thread
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    });
    match tokio::time::timeout(limit, run).await {
        Ok(Ok(out)) => out.map_err(|e| ProcessOnlyCheck::SpawnFailed(e.to_string())),
        Ok(Err(e)) => Err(ProcessOnlyCheck::SpawnFailed(e.to_string())),
        Err(_) => {
            if let Some(pgid) = rustix::process::Pid::from_raw(pid as i32) {
                let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
            }
            Err(ProcessOnlyCheck::TimedOut(name.into()))
        }
    }
}

#[cfg(not(target_os = "linux"))]
async fn run_step(
    _name: &str,
    _cmd: std::process::Command,
    _limit: Duration,
) -> Result<std::process::Output, ProcessOnlyCheck> {
    Err(ProcessOnlyCheck::NotLinux)
}

fn step_budget(deadline: std::time::Instant) -> Duration {
    deadline
        .saturating_duration_since(std::time::Instant::now())
        .max(Duration::from_millis(1))
}

async fn check_process_only_for(
    exe: &Path,
    deadline: std::time::Instant,
) -> Result<(), ProcessOnlyCheck> {
    if !cfg!(target_os = "linux") {
        return Err(ProcessOnlyCheck::NotLinux);
    }
    let host_ns = std::fs::read_link("/proc/self/ns/pid")
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // The signal-ignoring start needs GNU coreutils 8.31+; BusyBox
    // `env` and older coreutils have no --default-signal.
    let mut env_cmd = std::process::Command::new("env");
    env_cmd.args(["--default-signal=HUP,TERM,INT,QUIT", "/bin/true"]);
    if !run_step("env --default-signal", env_cmd, step_budget(deadline))
        .await?
        .status
        .success()
    {
        return Err(ProcessOnlyCheck::EnvDefaultSignalMissing);
    }
    let args = bwrap::process_only_probe_args(exe, &host_ns);
    let mut probe = std::process::Command::new(&args[0]);
    probe.args(&args[1..]);
    let out = run_step("pid namespace probe", probe, step_budget(deadline)).await?;
    match out.status.code() {
        Some(0) => {}
        Some(3) => return Err(ProcessOnlyCheck::SamePidNamespace),
        Some(4) => return Err(ProcessOnlyCheck::NoFreshProc),
        Some(5) => {
            return Err(ProcessOnlyCheck::BwrapFailed(
                "could not read /proc/self/ns/pid".into(),
            ));
        }
        Some(6) => {
            return Err(ProcessOnlyCheck::BwrapFailed(
                "could not read /proc/1/ns/pid".into(),
            ));
        }
        Some(code) => {
            let first = String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            return Err(ProcessOnlyCheck::BwrapFailed(if first.is_empty() {
                format!("exit {code}")
            } else {
                format!("exit {code}: {first}")
            }));
        }
        None => return Err(ProcessOnlyCheck::BwrapFailed("killed by a signal".into())),
    }
    check_ssh_inside(exe, deadline).await
}

/// `ssh -G example.com` inside the wrapper (ssh binds applied) must
/// work when it works outside. No ssh installed, or ssh already
/// broken outside, is not this mode's failure and passes.
async fn check_ssh_inside(
    exe: &Path,
    deadline: std::time::Instant,
) -> Result<(), ProcessOnlyCheck> {
    let Some(ssh) = find_on_path("ssh") else {
        return Ok(());
    };
    let mut outside = std::process::Command::new(&ssh);
    outside.args(["-G", "example.com"]);
    if !run_step("ssh -G outside", outside, step_budget(deadline))
        .await?
        .status
        .success()
    {
        return Ok(());
    }
    let paths = bwrap::ssh_config_paths();
    if paths.len() > bwrap::MAX_SSH_BINDS {
        return Err(ProcessOnlyCheck::TooManySshFiles(paths.len()));
    }
    let mut inner = bwrap::process_only_argv(exe, Path::new("/"), ProcessOnlyOptions::default());
    debug_assert_eq!(inner.last().map(String::as_str), Some("--"));
    inner.pop();
    insert_bind_marker(&mut inner);
    let exe_arg = inner.remove(0);
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c").arg(bwrap::OUTER_SCRIPT).arg("sh");
    cmd.arg(exe_arg).arg(paths.len().to_string());
    for path in &paths {
        cmd.arg(path);
    }
    cmd.args(&inner);
    cmd.arg("--")
        .arg("env")
        .arg("--default-signal=HUP,TERM,INT,QUIT");
    cmd.arg("ssh").arg("-G").arg("example.com");
    let out = run_step("ssh -G inside", cmd, step_budget(deadline)).await?;
    if out.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&out.stderr)
        .lines()
        .next()
        .unwrap_or("ssh -G failed inside")
        .to_string();
    Err(ProcessOnlyCheck::SshConfig(reason))
}

/// Insert the marker the outer shell replaces with the ssh binds,
/// just before `--chdir` (after the base mounts).
fn insert_bind_marker(inner: &mut Vec<String>) {
    if let Some(pos) = inner.iter().position(|a| a == "--chdir") {
        inner.insert(pos, "--quark-ssh-binds".into());
    }
}

/// Env var set on every sandboxed process, so a worker can tell it is
/// sandboxed and which backend holds it (`seatbelt` or `bubblewrap`).
pub const ISOLATION_ENV: &str = "QUARK_ISOLATION";

/// The sandbox a host offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sandbox {
    /// No sandbox: only [`IsolationMode::Native`].
    None,
    /// macOS Seatbelt through `sandbox-exec` at this path.
    Seatbelt(PathBuf),
    /// Linux bubblewrap through `bwrap` at this path.
    Bubblewrap(PathBuf),
}

impl Sandbox {
    fn name(&self) -> &'static str {
        match self {
            Sandbox::None => "none",
            Sandbox::Seatbelt(_) => "seatbelt",
            Sandbox::Bubblewrap(_) => "bubblewrap",
        }
    }
}

/// How long `detect` spends probing a Sandbox backend, in all.
const SANDBOX_DETECT_DEADLINE: Duration = Duration::from_secs(5);
/// How long a fresh Sandbox probe may take, in all.
const SANDBOX_FRESH_DEADLINE: Duration = Duration::from_secs(5);
/// How long a fresh Sandbox probe result is reused, so a host is
/// not probed on every request. A launch after the interval
/// probes afresh; a `bwrap` that appears is found then.
const SANDBOX_PROBE_CACHE: Duration = Duration::from_secs(10);

/// [`Isolation`] for the local host.
#[derive(Debug, Clone)]
pub struct HostIsolation {
    sandbox: Sandbox,
    /// Why `detect` found no usable sandbox, when it did.
    unavailable_reason: Option<String>,
    /// Last fresh Sandbox probe, keyed by the `PATH` it used.
    probe_cache: SandboxProbeCache,
    /// `PATH` for fresh probes, fixed by [`Self::for_path`];
    /// `None` reads the process's own `PATH` each call.
    path_var: Option<Option<std::ffi::OsString>>,
    /// How long a fresh Sandbox probe result is reused.
    probe_cache_ttl: Duration,
}

/// One fresh Sandbox probe result, keyed by the `PATH` it used.
type SandboxProbeCache = std::sync::Arc<
    std::sync::Mutex<
        Option<(
            Option<std::ffi::OsString>,
            std::time::Instant,
            Result<PathBuf, String>,
        )>,
    >,
>;

impl HostIsolation {
    /// Use this sandbox without probing it.
    pub fn new(sandbox: Sandbox) -> Self {
        Self {
            sandbox,
            unavailable_reason: None,
            probe_cache: Default::default(),
            path_var: None,
            probe_cache_ttl: SANDBOX_PROBE_CACHE,
        }
    }

    /// Use this sandbox without probing it, with a fixed `PATH`
    /// for fresh probes and a probe-cache interval, so tests can
    /// point the probe at a stand-in `bwrap` and control reuse
    /// without touching the process's own environment.
    pub fn for_path(
        sandbox: Sandbox,
        path_var: Option<std::ffi::OsString>,
        probe_cache_ttl: Duration,
    ) -> Self {
        Self {
            sandbox,
            unavailable_reason: None,
            probe_cache: Default::default(),
            path_var: Some(path_var),
            probe_cache_ttl,
        }
    }

    /// Find the host's sandbox and check that it can actually start a
    /// process (bubblewrap needs user namespaces, which some kernels and
    /// AppArmor policies forbid). Falls back to [`Sandbox::None`], keeping
    /// the reason. Probes are retried (at most [`MAX_START_TRIES`] in all,
    /// one deadline) as in the process-only check, so a mount changing
    /// at probe time does not report a usable host as unusable.
    pub async fn detect() -> Self {
        let deadline = std::time::Instant::now() + SANDBOX_DETECT_DEADLINE;
        let (sandbox, unavailable_reason) = if cfg!(target_os = "macos") {
            let exe = PathBuf::from("/usr/bin/sandbox-exec");
            let probe = [
                "-p".to_string(),
                "(version 1)(allow default)".to_string(),
                "/usr/bin/true".to_string(),
            ];
            if probe_retried(&exe, &probe, deadline).await {
                (Sandbox::Seatbelt(exe), None)
            } else {
                (
                    Sandbox::None,
                    Some("sandbox-exec could not start a process".to_string()),
                )
            }
        } else if cfg!(target_os = "linux") {
            match find_on_path("bwrap") {
                Some(exe) => match sandbox_probe(&exe, deadline).await {
                    Ok(()) => (Sandbox::Bubblewrap(exe), None),
                    Err(reason) => (Sandbox::None, Some(reason)),
                },
                None => (
                    Sandbox::None,
                    Some("no bubblewrap (bwrap) on PATH".to_string()),
                ),
            }
        } else {
            (
                Sandbox::None,
                Some("this host has no sandbox backend".to_string()),
            )
        };
        Self {
            sandbox,
            unavailable_reason,
            probe_cache: Default::default(),
            path_var: None,
            probe_cache_ttl: SANDBOX_PROBE_CACHE,
        }
    }

    /// Why `detect` found no usable sandbox, when it did.
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable_reason.as_deref()
    }

    pub fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }

    /// Whether the process-only wrapper works on this host, checked
    /// honestly (see [`check_process_only`]). Only a caller that has
    /// decided to use the mode should call this; [`Self::detect`]
    /// stays free of any extra process.
    pub async fn check_process_only(&self) -> Result<(), ProcessOnlyCheck> {
        match &self.sandbox {
            Sandbox::Bubblewrap(exe) => check_process_only(exe).await,
            _ => Err(ProcessOnlyCheck::NoBubblewrap),
        }
    }

    /// Wrap `spec` in the process-only bubblewrap wrapper: its own
    /// PID namespace and fresh `/proc`, files and network as given.
    /// `spec.mode` and `spec.policy` are ignored: this mode has no
    /// file policy. The env gains [`ISOLATION_ENV`] set to
    /// `bubblewrap-process-only`. Linux only; an error when this
    /// host has no bubblewrap.
    ///
    /// Signals: `bwrap` has the default handling of HUP/TERM and
    /// dies on them, taking the agent with it. So the outer `sh`
    /// installs `trap "" HUP TERM INT QUIT` around `bwrap`, and
    /// `env --default-signal=HUP,TERM,INT,QUIT` resets those
    /// dispositions for the agent itself. A signal sent only to the
    /// outer pid therefore does *not* reach the agent: the caller
    /// must signal the whole process group (as Quark's stop does),
    /// which reaches the agent directly. Do not add `--new-session`.
    pub fn wrap_process_only(
        &self,
        spec: &ProcessSpec,
        opts: ProcessOnlyOptions,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        let Sandbox::Bubblewrap(exe) = &self.sandbox else {
            return Err(CoreError::Unsupported(
                "this host has no bubblewrap for process-only isolation".into(),
            ));
        };
        self.wrap_process_only_at(spec, exe, opts)
    }

    /// Wrap `spec` with the `bwrap` at `exe` (proved usable by a
    /// fresh check), regardless of the sandbox found at start-up.
    pub fn wrap_process_only_at(
        &self,
        spec: &ProcessSpec,
        exe: &Path,
        opts: ProcessOnlyOptions,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        if spec.argv.is_empty() {
            return Err(CoreError::Invalid("empty argv".into()));
        }
        if !cfg!(target_os = "linux") {
            return Err(CoreError::Unsupported(
                "process-only isolation is Linux only".into(),
            ));
        }
        // The command line is complete in itself: the outer `sh`
        // opens the ssh files and adds the bwrap arguments, because
        // workers start through tmux or quark-ptyd, which take a
        // command line, not descriptors. Owner and mode are
        // checked here, just before; only root or the user can
        // change such a file, so another worker cannot race it.
        let paths = bwrap::ssh_config_paths();
        let paths: Vec<PathBuf> = paths.into_iter().take(bwrap::MAX_SSH_BINDS).collect();
        let mut inner = process_only_argv(exe, &spec.cwd, opts);
        insert_bind_marker(&mut inner);
        debug_assert_eq!(inner.last().map(String::as_str), Some("--"));
        inner.pop(); // the `--` before the agent, re-added below
        let mut argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            bwrap::OUTER_SCRIPT.to_string(),
            "sh".to_string(),
            inner.remove(0),
            paths.len().to_string(),
        ];
        argv.extend(paths.iter().map(|p| p.display().to_string()));
        argv.extend(inner);
        argv.extend([
            "--".to_string(),
            "env".to_string(),
            "--default-signal=HUP,TERM,INT,QUIT".to_string(),
        ]);
        argv.extend(spec.argv.iter().cloned());
        let mut env = spec.env.clone();
        env.insert(ISOLATION_ENV.into(), "bubblewrap-process-only".into());
        Ok((argv, env))
    }
}

#[async_trait]
impl Isolation for HostIsolation {
    async fn wrap_process_only(
        &self,
        spec: &ProcessSpec,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        self.wrap_process_only(spec, ProcessOnlyOptions::default())
    }

    async fn check_process_only(&self) -> Result<(), String> {
        // Detect afresh on every launch, not from the sandbox found
        // once at start-up: a bwrap installed later must work
        // without a restart. Same shared check as the API's read.
        check_process_only_fresh()
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn process_only_exe(&self) -> Result<PathBuf, String> {
        check_process_only_fresh().await.map_err(|e| e.to_string())
    }

    async fn wrap_process_only_at(
        &self,
        spec: &ProcessSpec,
        exe: &Path,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        self.wrap_process_only_at(spec, exe, ProcessOnlyOptions::default())
    }

    fn modes(&self) -> Vec<IsolationMode> {
        match self.sandbox {
            Sandbox::None => vec![IsolationMode::Native],
            _ => vec![IsolationMode::Native, IsolationMode::Sandbox],
        }
    }

    fn sandbox_backend(&self) -> quark_core::SandboxBackend {
        match self.sandbox {
            Sandbox::None => quark_core::SandboxBackend::None,
            Sandbox::Seatbelt(_) => quark_core::SandboxBackend::Seatbelt,
            Sandbox::Bubblewrap(_) => quark_core::SandboxBackend::Bubblewrap,
        }
    }

    async fn sandbox_exe(&self) -> Result<PathBuf, String> {
        // Throttled fresh probe: a result is reused for the
        // probe-cache interval while the PATH is unchanged, so a
        // host is not probed on every request; after that it is
        // probed afresh, so a bwrap installed (or a policy
        // relaxed) since start-up works without a restart.
        if !cfg!(target_os = "linux") {
            // No probe exists here: keep the reason `detect`
            // recorded (for example, `sandbox-exec` failing),
            // rather than a bare "no usable sandbox".
            return Err(self
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "this host has no usable sandbox".to_string()));
        }
        let path_var = match &self.path_var {
            Some(fixed) => fixed.clone(),
            None => std::env::var_os("PATH"),
        };
        if let Ok(cache) = self.probe_cache.lock() {
            if let Some((cached_path, at, result)) = &*cache {
                if *cached_path == path_var && at.elapsed() < self.probe_cache_ttl {
                    return result.clone();
                }
            }
        }
        let deadline = std::time::Instant::now() + SANDBOX_FRESH_DEADLINE;
        let result = check_sandbox_fresh_on(path_var.as_deref(), deadline).await;
        if let Ok(mut cache) = self.probe_cache.lock() {
            *cache = Some((path_var, std::time::Instant::now(), result.clone()));
        }
        result
    }

    async fn wrap_sandbox_at(
        &self,
        spec: &ProcessSpec,
        exe: &Path,
        token: &Path,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        if spec.argv.is_empty() {
            return Err(CoreError::Invalid("empty argv".into()));
        }
        if !cfg!(target_os = "linux") {
            return Err(CoreError::Unsupported(
                "sandbox isolation with bubblewrap is Linux only".into(),
            ));
        }
        let resolved = Resolved::from_spec(spec)?;
        // The inner shell claims the token by removing it, so the
        // token's folder must be writable inside the sandbox for
        // every policy. A read-only carve-out wins over a writable
        // parent, as the binds are applied in that order. Failing
        // here is fast; waiting would burn 30 seconds per try on a
        // token that can never be claimed.
        let Some(parent) = token.parent() else {
            return Err(CoreError::Invalid("start token has no folder".into()));
        };
        // `Resolved` paths are canonical, so canonicalize the
        // folder first: a state folder behind a symlink would
        // otherwise match nothing and refuse every start.
        let dir = std::fs::canonicalize(parent).map_err(|e| {
            CoreError::Invalid(format!("start-token folder {}: {e}", parent.display()))
        })?;
        let writable = resolved
            .writable
            .iter()
            .any(|w| dir == *w || dir.starts_with(w))
            || bwrap::TEMP_DIRS.iter().any(|t| {
                std::fs::canonicalize(t)
                    .map(|c| dir == c || dir.starts_with(c))
                    .unwrap_or(false)
            });
        let carved_out = resolved
            .readable
            .iter()
            .any(|r| dir == *r || dir.starts_with(r));
        if !writable || carved_out {
            return Err(CoreError::Unsupported(format!(
                "the start-token folder {} is not writable inside this sandbox policy; the Sandbox start cannot be retried safely",
                dir.display()
            )));
        }
        let mut argv = bwrap::argv(exe, &resolved);
        argv.extend(spec.argv.iter().cloned());
        let mut env = spec.env.clone();
        env.insert(ISOLATION_ENV.into(), "bubblewrap".into());
        Ok((argv, env))
    }

    async fn wrap(&self, spec: &ProcessSpec) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        if spec.argv.is_empty() {
            return Err(CoreError::Invalid("empty argv".into()));
        }
        match spec.mode {
            IsolationMode::Native => Ok((spec.argv.clone(), spec.env.clone())),
            IsolationMode::Container => Err(CoreError::Unsupported(
                "container isolation arrives with Cloud mode".into(),
            )),
            IsolationMode::Sandbox => {
                let resolved = Resolved::from_spec(spec)?;
                let mut argv = match &self.sandbox {
                    Sandbox::None => {
                        return Err(CoreError::Unsupported(match &self.unavailable_reason {
                            Some(reason) => format!("this host has no usable sandbox: {reason}"),
                            None => {
                                "this host has no usable sandbox (Seatbelt or bubblewrap)".into()
                            }
                        }))
                    }
                    Sandbox::Seatbelt(exe) => seatbelt::argv(exe, &resolved),
                    Sandbox::Bubblewrap(exe) => bwrap::argv(exe, &resolved),
                };
                argv.extend(spec.argv.iter().cloned());
                let mut env = spec.env.clone();
                env.insert(ISOLATION_ENV.into(), self.sandbox.name().into());
                Ok((argv, env))
            }
        }
    }
}

/// One-line, redacted, capped reason from `bwrap`'s output: its
/// last non-empty line, or a plain fallback when there is none.
fn sandbox_reason(output: &std::process::Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    let last = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    let redacted = quark_redact::redact(last).into_owned();
    let capped: String = redacted.trim().chars().take(200).collect();
    if capped.is_empty() {
        "bwrap is there but could not make a namespace (usually AppArmor or a kernel setting forbids user namespaces)".to_string()
    } else {
        format!("bwrap could not make a namespace: {capped}")
    }
}

/// Probe `bwrap` with the Sandbox flags (`probe_args`), retried at
/// most [`MAX_START_TRIES`] in all under one deadline. The reason
/// kept is `bwrap`'s own last line, redacted and cut.
#[cfg(target_os = "linux")]
async fn sandbox_probe(exe: &Path, deadline: std::time::Instant) -> Result<(), String> {
    let mut last = None;
    for tries in 1..=MAX_START_TRIES {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let args = bwrap::probe_args();
        let mut cmd = std::process::Command::new(exe);
        cmd.args(&args);
        match run_step("sandbox probe", cmd, remaining).await {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => last = Some(sandbox_reason(&out)),
            Err(ProcessOnlyCheck::TimedOut(_)) if last.is_some() => {
                // A later try ran out of time: keep the earlier
                // reason, which may say more than "timed out".
            }
            Err(e) => last = Some(format!("bwrap could not be started: {e}")),
        }
        if tries == MAX_START_TRIES || std::time::Instant::now() >= deadline {
            break;
        }
        let pause = start_retry_pause(tries)
            .min(deadline.saturating_duration_since(std::time::Instant::now()));
        tokio::time::sleep(pause).await;
    }
    Err(last.unwrap_or_else(|| "bwrap probe timed out".to_string()))
}

#[cfg(not(target_os = "linux"))]
async fn sandbox_probe(_exe: &Path, _deadline: std::time::Instant) -> Result<(), String> {
    Err("this host has no sandbox backend".into())
}

/// Fresh Sandbox check: find `bwrap` on `path_var` and probe it.
/// No cache here; [`HostIsolation::sandbox_exe`] throttles calls.
async fn check_sandbox_fresh_on(
    path_var: Option<&std::ffi::OsStr>,
    deadline: std::time::Instant,
) -> Result<PathBuf, String> {
    if !cfg!(target_os = "linux") {
        return Err("this host has no usable sandbox".into());
    }
    let Some(exe) = find_on_path_in("bwrap", path_var) else {
        return Err("no bubblewrap (bwrap) on PATH".into());
    };
    sandbox_probe(&exe, deadline).await?;
    Ok(exe)
}

/// Probe `probe_ok` retried at most [`MAX_START_TRIES`] in all
/// under one deadline (the Seatbelt probe at start-up).
async fn probe_retried(exe: &Path, args: &[String], deadline: std::time::Instant) -> bool {
    for tries in 1..=MAX_START_TRIES {
        if std::time::Instant::now() >= deadline {
            break;
        }
        if probe_ok(exe, args).await {
            return true;
        }
        if tries == MAX_START_TRIES {
            break;
        }
        let pause = start_retry_pause(tries)
            .min(deadline.saturating_duration_since(std::time::Instant::now()));
        tokio::time::sleep(pause).await;
    }
    false
}

async fn probe_ok(exe: &Path, args: &[String]) -> bool {
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    find_on_path_in(name, std::env::var_os("PATH").as_deref())
}

fn find_on_path_in(name: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path = path_var?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::write_script;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fresh_check_without_bwrap_on_path_says_so() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            check_process_only_fresh_on(Some(dir.path().as_os_str()), Duration::from_secs(10))
                .await,
            Err(ProcessOnlyCheck::NoBubblewrap)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fresh_check_with_a_bwrap_that_cannot_make_a_namespace_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(
            &fake,
            "#!/bin/sh\necho 'fake: operation not permitted' >&2\nexit 1\n",
        );
        assert_eq!(
            check_process_only_fresh_on(Some(dir.path().as_os_str()), Duration::from_secs(10)).await,
            Err(ProcessOnlyCheck::BwrapFailed(
                "bwrap is there but could not make a namespace (usually AppArmor or a kernel setting forbids user namespaces): fake: operation not permitted".into()
            ))
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_host_built_without_bwrap_wraps_with_one_that_appears_later() {
        // A usable `bwrap` that makes a real PID namespace with a
        // fresh /proc via unshare, as in
        // `check_passes_with_a_real_new_namespace`.
        let Some(unshare) = find_on_path("unshare") else {
            eprintln!("SKIPPED fresh wrap: no unshare on PATH");
            return;
        };
        if !std::process::Command::new(&unshare)
            .args([
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--mount-proc",
                "true",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            eprintln!("SKIPPED fresh wrap: user namespaces refused on this host");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(
            &fake,
            format!(
                "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec {} --user --map-root-user --pid --fork --mount-proc \"$@\"\n",
                unshare.display()
            ),
        ); // Built as if Quark had started before any usable bwrap.
        let iso = HostIsolation::new(Sandbox::None);
        // The namespace probe and PID-namespace check prove this
        // path; the fake ignores the ssh binds, so the ssh step may
        // fail for that reason only, as in
        // `check_passes_with_a_real_new_namespace`.
        probe_error(&fake, std::time::Instant::now() + Duration::from_secs(10))
            .await
            .unwrap();
        assert!(matches!(
            check_process_only(&fake).await,
            Ok(()) | Err(ProcessOnlyCheck::SshConfig(_))
        ));
        // The wrap runs with the proved path, not the start-up one.
        let spec = ProcessSpec {
            argv: vec!["true".into()],
            cwd: dir.path().to_path_buf(),
            env: std::collections::BTreeMap::new(),
            mode: IsolationMode::Native,
            policy: quark_core::isolation::Policy::default(),
        };
        let (argv, _) = iso
            .wrap_process_only_at(&spec, &fake, ProcessOnlyOptions::default())
            .unwrap();
        assert!(argv.contains(&fake.display().to_string()), "{argv:?}");
        assert!(!argv.contains(&"--die-with-parent".to_string()));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fresh_check_ignores_a_bwrap_found_at_startup_when_it_is_gone() {
        // The reverse: a sandbox from start-up does not make the
        // fresh check pass when bwrap is no longer on the PATH.
        let dir = tempfile::tempdir().unwrap();
        let iso = HostIsolation::new(Sandbox::Bubblewrap(PathBuf::from("/usr/bin/bwrap")));
        let _ = &iso;
        assert_eq!(
            check_process_only_fresh_on(Some(dir.path().as_os_str()), Duration::from_secs(10))
                .await,
            Err(ProcessOnlyCheck::NoBubblewrap)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn sandbox_fresh_check_without_bwrap_names_it() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            check_sandbox_fresh_on(
                Some(dir.path().as_os_str()),
                std::time::Instant::now() + Duration::from_secs(5)
            )
            .await,
            Err("no bubblewrap (bwrap) on PATH".to_string())
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_deadline_already_past_answers_timed_out_not_a_panic() {
        // The probe succeeds just before the common deadline: the
        // check loop then breaks before its first try, with no
        // error recorded. All three loops answer TimedOut.
        let past = std::time::Instant::now() - Duration::from_secs(1);
        assert_eq!(
            check_process_only_by(Path::new("/usr/bin/bwrap"), past).await,
            Err(ProcessOnlyCheck::TimedOut("check".into()))
        );
        assert_eq!(
            probe_error(Path::new("/usr/bin/bwrap"), past).await,
            Err(ProcessOnlyCheck::TimedOut("bwrap probe".into()))
        );
        let err = sandbox_probe(Path::new("/usr/bin/bwrap"), past)
            .await
            .unwrap_err();
        assert!(err.contains("timed out"), "reason: {err}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_timeout_on_a_later_try_keeps_the_first_reason() {
        // First try fails with a reason, the next hangs: the
        // answer keeps the first reason, not "timed out".
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let fake = dir.path().join(name);
            let count = dir.path().join(format!("{name}-count"));
            write_script(
                &fake,
                format!(
                    "#!/bin/sh\nn=$(cat {count} 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > {count}\nif [ \"$n\" -eq 1 ]; then echo 'fake: first failure reason' >&2; exit 1; fi\nsleep 30\n",
                    count = count.display()
                ),
            );
            fake
        };
        let deadline = || std::time::Instant::now() + Duration::from_secs(2);
        // probe_error
        let fake = make("bwrap-probe");
        assert!(matches!(
            probe_error(&fake, deadline()).await,
            Err(ProcessOnlyCheck::BwrapFailed(ref r)) if r.contains("first failure reason")
        ));
        // sandbox_probe
        let fake = make("bwrap-sandbox");
        let err = sandbox_probe(&fake, deadline()).await.unwrap_err();
        assert!(err.contains("first failure reason"), "reason: {err}");
        // check_process_only_by: the pid-namespace probe is the
        // fake's first invocation.
        let fake = make("bwrap-check");
        assert!(matches!(
            check_process_only_by(&fake, deadline()).await,
            Err(ProcessOnlyCheck::BwrapFailed(ref r)) if r.contains("first failure reason")
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn sandbox_exe_reuses_a_result_until_the_interval_passes() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        let count = dir.path().join("count");
        write_script(
            &fake,
            format!(
                "#!/bin/sh\nn=$(cat {count} 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > {count}\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
                count = count.display()
            ),
        );
        let path = Some(dir.path().as_os_str().to_os_string());
        // Within the interval: two calls, one probe.
        let cached = HostIsolation::for_path(
            Sandbox::Bubblewrap(fake.clone()),
            path.clone(),
            Duration::from_secs(60),
        );
        cached.sandbox_exe().await.unwrap();
        cached.sandbox_exe().await.unwrap();
        assert_eq!(std::fs::read_to_string(&count).unwrap().trim(), "1");
        // No interval: every call probes afresh.
        let uncached =
            HostIsolation::for_path(Sandbox::Bubblewrap(fake.clone()), path, Duration::ZERO);
        uncached.sandbox_exe().await.unwrap();
        uncached.sandbox_exe().await.unwrap();
        assert_eq!(std::fs::read_to_string(&count).unwrap().trim(), "3");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn sandbox_fresh_check_retries_once_then_works() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        let count = dir.path().join("count");
        write_script(
            &fake,
            format!(
                "#!/bin/sh\nn=$(cat {count} 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > {count}\nif [ \"$n\" -eq 1 ]; then echo 'bwrap: Cannot bind mount /oldroot/ on /newroot/' >&2; exit 1; fi\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
                count = count.display()
            ),
        );
        assert_eq!(
            check_sandbox_fresh_on(
                Some(dir.path().as_os_str()),
                std::time::Instant::now() + Duration::from_secs(5)
            )
            .await,
            Ok(fake)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn sandbox_probe_reason_redacts_a_secret_shaped_value() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(
            &fake,
            "#!/bin/sh\necho 'bwrap: failed with API_KEY=made-up-secret-value-12345' >&2\nexit 1\n",
        );
        let err = check_sandbox_fresh_on(
            Some(dir.path().as_os_str()),
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(err.contains("[redacted]"), "reason: {err}");
        assert!(!err.contains("made-up-secret-value-12345"), "reason: {err}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn wrap_sandbox_at_refuses_an_unwritable_token_folder() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("start-token-x");
        let iso = HostIsolation::new(Sandbox::Bubblewrap(PathBuf::from("/usr/bin/bwrap")));
        // A read-only carve-out over the token folder: the inner
        // shell could never claim the token.
        let spec = ProcessSpec {
            argv: vec!["true".into()],
            cwd: dir.path().to_path_buf(),
            env: BTreeMap::new(),
            mode: IsolationMode::Sandbox,
            policy: quark_core::isolation::Policy {
                readable: vec![dir.path().to_path_buf()],
                ..Default::default()
            },
        };
        let err = <HostIsolation as Isolation>::wrap_sandbox_at(
            &iso,
            &spec,
            Path::new("/usr/bin/bwrap"),
            &token,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("not writable inside this sandbox policy"),
            "{err}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn wrap_sandbox_at_accepts_a_token_folder_behind_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let token = link.join("start-token-x");
        let iso = HostIsolation::new(Sandbox::Bubblewrap(PathBuf::from("/usr/bin/bwrap")));
        // The policy names the real folder; the token sits
        // behind the symlink to it.
        let spec = ProcessSpec {
            argv: vec!["true".into()],
            cwd: real.clone(),
            env: BTreeMap::new(),
            mode: IsolationMode::Sandbox,
            policy: Default::default(),
        };
        let (argv, _) = <HostIsolation as Isolation>::wrap_sandbox_at(
            &iso,
            &spec,
            Path::new("/usr/bin/bwrap"),
            &token,
        )
        .await
        .unwrap();
        assert_eq!(argv[0], "/usr/bin/bwrap");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn probe_error_asks_only_for_what_process_only_uses() {
        // A bwrap that refuses --unshare-net (and the Sandbox
        // probe's other namespaces) but accepts the process-only
        // flags: available for this mode.
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(
            &fake,
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\nfor a in \"$@\"; do if [ \"$a\" = \"--unshare-net\" ] || [ \"$a\" = \"--unshare-ipc\" ] || [ \"$a\" = \"--unshare-uts\" ]; then echo 'fake: namespace forbidden' >&2; exit 1; fi; done\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
        );
        probe_error(&fake, std::time::Instant::now() + Duration::from_secs(10))
            .await
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fresh_check_with_the_real_bwrap_is_not_bwrap_failed() {
        // When a plain `bwrap <process-only flags> -- /bin/true`
        // works on this machine, the fresh check must not report
        // BwrapFailed. The probe must run the flags as arguments,
        // not the bwrap path itself as the command (that errored
        // with `execvp /usr/bin/bwrap: No such file or directory`).
        let Some(bwrap) = find_on_path("bwrap") else {
            eprintln!("SKIPPED fresh_check_with_the_real_bwrap: no bwrap on PATH");
            return;
        };
        let plain = std::process::Command::new(&bwrap)
            .args(bwrap::process_only_probe_command(&bwrap)[1..].iter())
            .status()
            .is_ok_and(|s| s.success());
        if !plain {
            eprintln!(
                "SKIPPED fresh_check_with_the_real_bwrap: plain bwrap probe does not work here"
            );
            return;
        }
        let result = check_process_only_fresh().await;
        assert!(
            !matches!(result, Err(ProcessOnlyCheck::BwrapFailed(_))),
            "fresh check reported BwrapFailed although plain bwrap works: {result:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fresh_check_retries_a_first_probe_failure() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        let count = dir.path().join("count");
        write_script(
            &fake,
            format!(
                "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\nn=$(cat {} 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > {}\nif [ \"$n\" -eq 1 ]; then echo 'bwrap: Cannot bind mount /oldroot/ on /newroot/' >&2; exit 1; fi\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
                count.display(),
                count.display()
            ),
        ); // First try fails in bwrap itself, then the probe and the
           // PID-namespace check run. The fake makes no namespace, so
           // the check stops at SamePidNamespace -- the point is it
           // got that far instead of reporting bwrap as unavailable.
        assert!(matches!(
            check_process_only_fresh_on(Some(dir.path().as_os_str()), Duration::from_secs(10))
                .await,
            Err(ProcessOnlyCheck::SamePidNamespace)
        ));
        // One failed probe, one good probe, one PID-namespace probe.
        assert_eq!(std::fs::read_to_string(&count).unwrap().trim(), "3");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn probe_error_times_out_a_hanging_bwrap() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(&fake, "#!/bin/sh\nsleep 30\n");
        let start = std::time::Instant::now();
        assert_eq!(
            probe_error(
                &fake,
                std::time::Instant::now() + Duration::from_millis(200)
            )
            .await,
            Err(ProcessOnlyCheck::TimedOut("bwrap probe".into()))
        );
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn probe_error_slow_failures_do_not_add_up_past_the_deadline() {
        // Each try fails slowly (600ms); with a 1s deadline the
        // second try must not get a fresh full budget.
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(
            &fake,
            "#!/bin/sh\nsleep 0.6\necho 'fake: slow failure' >&2\nexit 1\n",
        );
        let start = std::time::Instant::now();
        let result = probe_error(&fake, std::time::Instant::now() + Duration::from_secs(1)).await;
        assert!(
            matches!(
                result,
                Err(ProcessOnlyCheck::BwrapFailed(_)) | Err(ProcessOnlyCheck::TimedOut(_))
            ),
            "{result:?}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "elapsed: {:?}",
            start.elapsed()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fresh_check_passes_with_a_real_bwrap() {
        if std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("bwrap").is_file()))
        {
            // May still fail on a host that forbids namespaces;
            // then it must say so, not report success.
            assert!(matches!(
                check_process_only_fresh().await,
                Ok(_) | Err(ProcessOnlyCheck::BwrapFailed(_))
            ));
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn check_reports_a_missing_bwrap_by_name() {
        assert_eq!(
            check_process_only(Path::new("/definitely/not/bwrap")).await,
            Err(ProcessOnlyCheck::ProgramMissing(
                "/definitely/not/bwrap".into()
            ))
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn check_reports_a_bwrap_that_fails() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(&fake, "#!/bin/sh\nexit 1\n");
        assert!(matches!(
            check_process_only(&fake).await,
            Err(ProcessOnlyCheck::BwrapFailed(_))
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn check_reports_a_wrapper_without_a_namespace() {
        // A fake "bwrap" that runs the command it is given without a
        // namespace: the PID namespace inside is the host's, so the
        // check must say so instead of trusting a zero exit.
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(
            &fake,
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"\n",
        );
        assert_eq!(
            check_process_only_for(&fake, std::time::Instant::now() + Duration::from_secs(10))
                .await,
            Err(ProcessOnlyCheck::SamePidNamespace)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn check_passes_with_a_real_new_namespace() {
        // A fake "bwrap" that makes a real PID namespace with a
        // fresh /proc via unshare: the check must pass.
        let Some(unshare) = find_on_path("unshare") else {
            eprintln!("SKIPPED unshare: no unshare on PATH");
            return;
        };
        // Some runners refuse user namespaces outright; skip, say so.
        if !std::process::Command::new(&unshare)
            .args([
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--mount-proc",
                "true",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            eprintln!("SKIPPED unshare: user namespaces refused on this host");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        write_script(
            &fake,
            format!(
                "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec {} --user --map-root-user --pid --fork --mount-proc \"$@\"\n",
                unshare.display()
            ),
        ); // The namespace probe passes; the fake ignores the ssh
           // binds, so only the ssh step may fail.
        assert!(matches!(
            check_process_only_for(&fake, std::time::Instant::now() + Duration::from_secs(10))
                .await,
            Ok(()) | Err(ProcessOnlyCheck::SshConfig(_))
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn run_step_timeout_kills_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        // Ends at once but leaves a sleep holding the pipes open:
        // the step must still time out and kill the group, not
        // wait for the pipe to close.
        let fake = dir.path().join("bwrap");
        write_script(&fake, "#!/bin/sh\nsleep 30 &\necho $! > \"$1\"\n");
        let pid_file = dir.path().join("sleep-pid");
        let mut cmd = std::process::Command::new(&fake);
        cmd.arg(&pid_file);
        assert_eq!(
            run_step("fake", cmd, Duration::from_secs(2)).await,
            Err(ProcessOnlyCheck::TimedOut("fake".into()))
        );
        let sleep_pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Give the group kill a moment, then confirm it is gone.
        // A zombie counts as terminated: a PID 1 that does not
        // reap orphans leaves the entry behind.
        for _ in 0..20 {
            let gone = std::fs::read_to_string(format!("/proc/{sleep_pid}/status"))
                .map(|s| s.lines().any(|l| l.starts_with("State:\tZ")))
                .unwrap_or(true);
            if gone {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("sleep {sleep_pid} survived the group kill");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn run_step_timeout_kills_a_hanging_child() {
        let mut cmd = std::process::Command::new("/bin/sleep");
        cmd.arg("30");
        assert_eq!(
            run_step("sleep", cmd, Duration::from_secs(2)).await,
            Err(ProcessOnlyCheck::TimedOut("sleep".into()))
        );
    }

    #[tokio::test]
    async fn wrap_process_only_needs_bubblewrap() {
        let iso = HostIsolation::new(Sandbox::None);
        let spec = ProcessSpec {
            argv: vec!["true".into()],
            cwd: PathBuf::from("/"),
            env: BTreeMap::new(),
            mode: IsolationMode::Native,
            policy: quark_core::isolation::Policy::default(),
        };
        assert!(matches!(
            iso.wrap_process_only(&spec, ProcessOnlyOptions::default()),
            Err(CoreError::Unsupported(_))
        ));
        assert_eq!(
            iso.check_process_only().await,
            Err(ProcessOnlyCheck::NoBubblewrap)
        );
    }
}
