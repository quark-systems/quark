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
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;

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
    /// It ran, but a host process was still visible in `/proc` inside.
    HostProcessVisible,
    /// It ran, but `/proc` inside was not fresh (no pid 1).
    NoFreshProc,
    /// `env --default-signal` is missing (GNU coreutils 8.31 or
    /// newer); without it the agent would keep HUP/TERM/INT ignored.
    EnvDefaultSignalMissing,
    /// `ssh -G` works outside but fails inside the wrapper.
    SshConfig(String),
}

impl std::fmt::Display for ProcessOnlyCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBubblewrap => write!(f, "no bubblewrap (bwrap) on PATH"),
            Self::NotLinux => write!(f, "process-only isolation is Linux only"),
            Self::SpawnFailed(e) => write!(f, "could not start bwrap: {e}"),
            Self::BwrapFailed(e) => write!(f, "bwrap failed: {e}"),
            Self::HostProcessVisible => {
                write!(f, "a host process was visible inside the PID namespace")
            }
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
/// its own process list: runs the process-only wrapper around a check
/// that fails if this process's pid is visible inside, or if `/proc`
/// is not fresh. A bare "`true` exits 0" is not enough, and neither
/// is a successful spawn. Also checks `env --default-signal` exists
/// and, where `ssh` is installed and `ssh -G` works outside, that it
/// still works inside (with the ssh config binds applied). The
/// caller decides what a failure means; this only reports it.
pub async fn check_process_only(exe: &Path) -> Result<(), ProcessOnlyCheck> {
    check_process_only_for(exe, std::process::id()).await
}

async fn check_process_only_for(exe: &Path, host_pid: u32) -> Result<(), ProcessOnlyCheck> {
    if !cfg!(target_os = "linux") {
        return Err(ProcessOnlyCheck::NotLinux);
    }
    // The signal-ignoring start needs GNU coreutils 8.31+; BusyBox
    // `env` and older coreutils have no --default-signal.
    let env_ok = Command::new("env")
        .args(["--default-signal=HUP,TERM,INT,QUIT", "/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);
    if !env_ok {
        return Err(ProcessOnlyCheck::EnvDefaultSignalMissing);
    }
    let args = bwrap::process_only_probe_args(exe, host_pid);
    let out = Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ProcessOnlyCheck::NoBubblewrap
            } else {
                ProcessOnlyCheck::SpawnFailed(e.to_string())
            }
        })?;
    match out.status.code() {
        Some(0) => {}
        Some(3) => return Err(ProcessOnlyCheck::HostProcessVisible),
        Some(4) => return Err(ProcessOnlyCheck::NoFreshProc),
        Some(code) => return Err(ProcessOnlyCheck::BwrapFailed(format!("exit {code}"))),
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
    let outside = Command::new(&ssh)
        .args(["-G", "example.com"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    if !matches!(outside, Ok(s) if s.success()) {
        return Ok(());
    }
    // The binds hold open files; run the inside half synchronously
    // with extra fds, keeping the files alive for the call.
    let exe = exe.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<(), ProcessOnlyCheck> {
        let binds = bwrap::ssh_config_binds();
        let dests: Vec<PathBuf> = binds.iter().map(|b| b.dest.clone()).collect();
        let mut argv =
            bwrap::process_only_argv(&exe, Path::new("/"), ProcessOnlyOptions::default(), &dests);
        argv.extend(["ssh".into(), "-G".into(), "example.com".into()]);
        let mut cmd = std::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::process::Stdio::piped());
        // No extra_fds in this std: duplicate the ssh files to
        // fds 3, 4, … in pre_exec, staging via high fds first so
        // two files cannot clobber each other.
        let raws: Vec<i32> = binds.iter().map(|b| b.file.as_raw_fd()).collect();
        // SAFETY: dup2 only, before exec.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(move || {
                extern "C" {
                    fn dup2(oldfd: i32, newfd: i32) -> i32;
                }
                let mut staged = Vec::with_capacity(raws.len());
                for (i, fd) in raws.iter().enumerate() {
                    let high = 100 + i as i32;
                    if dup2(*fd, high) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    staged.push(high);
                }
                for (i, high) in staged.iter().enumerate() {
                    if dup2(*high, 3 + i as i32) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let out = cmd
            .output()
            .map_err(|e| ProcessOnlyCheck::SpawnFailed(e.to_string()))?;
        if out.status.success() {
            return Ok(());
        }
        let reason = String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("ssh -G failed inside")
            .to_string();
        Err(ProcessOnlyCheck::SshConfig(reason))
    })
    .await
    .unwrap_or_else(|e| Err(ProcessOnlyCheck::BwrapFailed(e.to_string())))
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
    /// dies on them, taking the agent with it. So the command is
    /// started as `sh -c 'trap "" HUP TERM INT QUIT; exec "$@"'` around
    /// `bwrap`, and `env --default-signal=HUP,TERM,INT,QUIT` resets those
    /// dispositions for the agent itself. A signal sent only to the
    /// outer pid therefore does *not* reach the agent: the caller
    /// must signal the whole process group (as Quark's stop does),
    /// which reaches the agent directly. Do not add `--new-session`.
    pub fn wrap_process_only(
        &self,
        spec: &ProcessSpec,
        opts: ProcessOnlyOptions,
    ) -> Result<ProcessOnlyWrap> {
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
        let binds = bwrap::ssh_config_binds();
        let dests: Vec<PathBuf> = binds.iter().map(|b| b.dest.clone()).collect();
        let mut inner = process_only_argv(exe, &spec.cwd, opts, &dests);
        debug_assert_eq!(inner.last().map(String::as_str), Some("--"));
        inner.pop(); // the `--` before the agent, re-added below
        let mut argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "trap \"\" HUP TERM INT QUIT; exec \"$@\"".to_string(),
            "sh".to_string(),
        ];
        argv.extend(inner);
        argv.extend([
            "--".to_string(),
            "env".to_string(),
            "--default-signal=HUP,TERM,INT,QUIT".to_string(),
        ]);
        argv.extend(spec.argv.iter().cloned());
        let mut env = spec.env.clone();
        env.insert(ISOLATION_ENV.into(), "bubblewrap-process-only".into());
        Ok(ProcessOnlyWrap {
            argv,
            env,
            ssh_files: binds.into_iter().map(|b| b.file).collect(),
        })
    }
}

/// A wrapped command from [`HostIsolation::wrap_process_only`].
/// Run it as `argv` with `env`, passing `ssh_files` as extra fds in
/// order (fd 3, 4, …) — the `--ro-bind-data` binds in `argv` refer
/// to them, and the files must stay alive until the child is
/// spawned.
pub struct ProcessOnlyWrap {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub ssh_files: Vec<std::fs::File>,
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

    #[tokio::test]
    async fn check_reports_a_missing_bwrap_by_name() {
        assert_eq!(
            check_process_only(Path::new("/definitely/not/bwrap")).await,
            Err(ProcessOnlyCheck::NoBubblewrap)
        );
    }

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

    #[tokio::test]
    async fn check_reports_a_wrapper_that_shows_host_pids() {
        // A fake "bwrap" that runs the command it is given without a
        // namespace: the host pid stays visible, so the check must
        // say so instead of trusting a zero exit from `true`.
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
            check_process_only_for(&fake, std::process::id()).await,
            Err(ProcessOnlyCheck::HostProcessVisible)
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
