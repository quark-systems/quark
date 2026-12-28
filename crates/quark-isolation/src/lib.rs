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
//! [`IsolationMode`] and no caller uses it yet; see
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

/// Why the process-only check failed. Each variant is a distinct,
/// honest answer: a missing binary, a refused namespace, and a
/// namespace that ran but still showed a host process are not the
/// same, and none of them is reported as success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOnlyCheck {
    /// `bwrap` is not on `PATH` (or the named path does not run).
    NoBubblewrap,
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
    check_process_only_for(exe).await
}

/// One check step, at most 10 seconds, killing what it started.
async fn run_step(
    name: &str,
    mut cmd: tokio::process::Command,
) -> Result<std::process::Output, ProcessOnlyCheck> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ProcessOnlyCheck::NoBubblewrap
            } else {
                ProcessOnlyCheck::SpawnFailed(e.to_string())
            }
        })?;
    use tokio::io::AsyncReadExt;
    // Drain both pipes concurrently with the wait, so a child
    // that prints more than a pipe holds cannot block forever.
    let mut stdout_task = child.stdout.take().map(|mut so| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = so.read_to_end(&mut buf).await;
            buf
        })
    });
    let mut stderr_task = child.stderr.take().map(|mut se| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = se.read_to_end(&mut buf).await;
            buf
        })
    });
    let status = tokio::select! {
        s = child.wait() => s.map_err(|e| ProcessOnlyCheck::SpawnFailed(e.to_string()))?,
        _ = tokio::time::sleep(Duration::from_secs(10)) => {
            // Kill what was started; a hung step must not linger.
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(ProcessOnlyCheck::TimedOut(name.into()));
        }
    };
    let out = match stdout_task.as_mut() {
        Some(task) => task.await.unwrap_or_default(),
        None => Vec::new(),
    };
    let err = match stderr_task.as_mut() {
        Some(task) => task.await.unwrap_or_default(),
        None => Vec::new(),
    };
    Ok(std::process::Output {
        status,
        stdout: out,
        stderr: err,
    })
}

async fn check_process_only_for(exe: &Path) -> Result<(), ProcessOnlyCheck> {
    if !cfg!(target_os = "linux") {
        return Err(ProcessOnlyCheck::NotLinux);
    }
    let host_ns = std::fs::read_link("/proc/self/ns/pid")
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // The signal-ignoring start needs GNU coreutils 8.31+; BusyBox
    // `env` and older coreutils have no --default-signal.
    let mut env_cmd = Command::new("env");
    env_cmd.args(["--default-signal=HUP,TERM,INT,QUIT", "/bin/true"]);
    if !run_step("env --default-signal", env_cmd)
        .await?
        .status
        .success()
    {
        return Err(ProcessOnlyCheck::EnvDefaultSignalMissing);
    }
    let args = bwrap::process_only_probe_args(exe, &host_ns);
    let mut probe = Command::new(&args[0]);
    probe.args(&args[1..]);
    let out = run_step("pid namespace probe", probe).await?;
    match out.status.code() {
        Some(0) => {}
        Some(3) => return Err(ProcessOnlyCheck::SamePidNamespace),
        Some(4) => return Err(ProcessOnlyCheck::NoFreshProc),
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
    check_ssh_inside(exe).await
}

/// `ssh -G example.com` inside the wrapper (ssh binds applied) must
/// work when it works outside. No ssh installed, or ssh already
/// broken outside, is not this mode's failure and passes.
async fn check_ssh_inside(exe: &Path) -> Result<(), ProcessOnlyCheck> {
    let Some(ssh) = find_on_path("ssh") else {
        return Ok(());
    };
    let mut outside = Command::new(&ssh);
    outside.args(["-G", "example.com"]);
    if !run_step("ssh -G outside", outside).await?.status.success() {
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
    let mut cmd = Command::new("sh");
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
    let out = run_step("ssh -G inside", cmd).await?;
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

/// [`Isolation`] for the local host.
#[derive(Debug, Clone)]
pub struct HostIsolation {
    sandbox: Sandbox,
}

impl HostIsolation {
    /// Use this sandbox without probing it.
    pub fn new(sandbox: Sandbox) -> Self {
        Self { sandbox }
    }

    /// Find the host's sandbox and check that it can actually start a
    /// process (bubblewrap needs user namespaces, which some kernels and
    /// AppArmor policies forbid). Falls back to [`Sandbox::None`].
    pub async fn detect() -> Self {
        let sandbox = if cfg!(target_os = "macos") {
            let exe = PathBuf::from("/usr/bin/sandbox-exec");
            let probe = [
                "-p".to_string(),
                "(version 1)(allow default)".to_string(),
                "/usr/bin/true".to_string(),
            ];
            if probe_ok(&exe, &probe).await {
                Sandbox::Seatbelt(exe)
            } else {
                Sandbox::None
            }
        } else if cfg!(target_os = "linux") {
            match find_on_path("bwrap") {
                Some(exe) if probe_ok(&exe, &bwrap::probe_args()).await => Sandbox::Bubblewrap(exe),
                _ => Sandbox::None,
            }
        } else {
            Sandbox::None
        };
        Self { sandbox }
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
        if spec.argv.is_empty() {
            return Err(CoreError::Invalid("empty argv".into()));
        }
        if !cfg!(target_os = "linux") {
            return Err(CoreError::Unsupported(
                "process-only isolation is Linux only".into(),
            ));
        }
        let Sandbox::Bubblewrap(exe) = &self.sandbox else {
            return Err(CoreError::Unsupported(
                "this host has no bubblewrap for process-only isolation".into(),
            ));
        };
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
    fn modes(&self) -> Vec<IsolationMode> {
        match self.sandbox {
            Sandbox::None => vec![IsolationMode::Native],
            _ => vec![IsolationMode::Native, IsolationMode::Sandbox],
        }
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
                        return Err(CoreError::Unsupported(
                            "this host has no usable sandbox (Seatbelt or bubblewrap)".into(),
                        ))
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
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn check_reports_a_missing_bwrap_by_name() {
        assert_eq!(
            check_process_only(Path::new("/definitely/not/bwrap")).await,
            Err(ProcessOnlyCheck::NoBubblewrap)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn check_reports_a_bwrap_that_fails() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        std::fs::write(&fake, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(matches!(
            check_process_only(&fake).await,
            Err(ProcessOnlyCheck::BwrapFailed(_))
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn check_reports_a_wrapper_that_shows_host_pids() {
        // A fake "bwrap" that runs the command it is given without a
        // namespace: the PID namespace inside is the host's, so the
        // check must say so instead of trusting a zero exit.
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("bwrap");
        std::fs::write(
            &fake,
            "#!/bin/sh\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(
            check_process_only_for(&fake).await,
            Err(ProcessOnlyCheck::SamePidNamespace)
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
