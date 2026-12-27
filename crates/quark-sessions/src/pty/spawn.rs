//! Opening a pseudo-terminal and starting a program on it.

use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};

use quark_core::session::{SessionSpec, TermSize};
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{tcsetwinsize, Winsize};

/// Environment every program gets unless the spec sets it.
const DEFAULT_ENV: [(&str, &str); 2] = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];

/// A started program and the controlling side of its terminal.
pub struct Spawned {
    pub master: File,
    pub child: Child,
    /// Whether the program really runs in a systemd scope (false when a
    /// scoped start fell back to a direct start).
    pub scoped: bool,
}

/// Opens a pseudo-terminal sized `spec.size` and starts `spec.argv` on it in
/// a new session, with the terminal as its controlling terminal. An empty
/// argv runs `$SHELL`, or `/bin/sh`. When `scope` names a transient
/// systemd user scope, the program runs inside it via `systemd-run`
/// (see `super::scope`): the program still gets its own session and
/// controlling terminal, and `systemd-run` returns its exit code.
pub fn spawn(spec: &SessionSpec, scope: Option<&str>) -> std::io::Result<Spawned> {
    let master: OwnedFd = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let name = ptsname(&master, Vec::new())?;
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(rustix::fs::OFlags::NOCTTY.bits() as i32)
        .open(std::ffi::OsStr::new(
            std::str::from_utf8(name.as_bytes()).map_err(std::io::Error::other)?,
        ))?;
    // Size the terminal only now that the program side is open: macOS 27
    // answers TIOCSWINSZ on a master with ENOTTY until then.
    set_size(master.as_fd(), spec.size)?;

    let (program, args) = match spec.argv.split_first() {
        Some((p, a)) => (p.clone(), a.to_vec()),
        None => (
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()),
            Vec::new(),
        ),
    };
    if scope.is_some() && !resolvable(&program, &spec.cwd, &spec.env) {
        // systemd-run checks the executable itself and exits 1 at once,
        // which would surface as a session that exited 1 instead of the
        // start failure a direct spawn reports. Check first, so the
        // scoped path fails the same way.
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("program not found: {program}"),
        ));
    }
    // Builds the command for one mode. The scoped build runs through
    // systemd-run, under `setsid -c` so the program gets its own
    // session, process group and controlling terminal (systemd-run
    // alone execs it in the caller's group, which would make a
    // process-group kill hit the wrong processes); the direct build
    // does setsid/TIOCSCTTY in pre_exec. A scoped build that cannot
    // even start (systemd-run vanished, or the manager went away
    // since the probe) retries directly, so isolation never fails a
    // launch.
    let build = |scoped: bool| -> std::io::Result<Command> {
        let mut cmd = match scope.filter(|_| scoped) {
            Some(unit) => {
                let argv = if super::scope::has_program("setsid") {
                    let mut argv = super::scope::scope_args(unit, "Quark worker session");
                    argv.extend(["setsid".into(), "-c".into(), program.clone()]);
                    argv.extend(args.iter().cloned());
                    argv
                } else {
                    super::scope::scope_command(
                        unit,
                        "Quark worker session",
                        std::path::Path::new(&program),
                        &args,
                    )
                };
                let mut cmd = Command::new("systemd-run");
                cmd.args(argv);
                cmd
            }
            None => {
                let mut cmd = Command::new(&program);
                cmd.args(&args);
                cmd
            }
        };
        cmd.current_dir(&spec.cwd)
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave.try_clone()?));
        for (k, v) in DEFAULT_ENV {
            if !spec.env.contains_key(k) {
                cmd.env(k, v);
            }
        }
        cmd.envs(&spec.env);
        if !scoped {
            // SAFETY: setsid and the TIOCSCTTY ioctl are single system calls, safe
            // between fork and exec.
            unsafe {
                cmd.pre_exec(|| {
                    rustix::process::setsid()?;
                    rustix::process::ioctl_tiocsctty(BorrowedFd::borrow_raw(0))?;
                    Ok(())
                });
            }
        }
        Ok(cmd)
    };
    let (mut child, scoped) = match build(scope.is_some())?.spawn() {
        Ok(child) => (child, scope.is_some()),
        Err(e) if scope.is_some() => {
            tracing::warn!(error = %e, "starting in a systemd scope failed: starting the program directly");
            (build(false)?.spawn()?, false)
        }
        Err(e) => return Err(e),
    };
    // A scoped start only counts once the unit is actually active:
    // `systemd-run` execs only once the manager has the unit, so a
    // kill issued in between would find no unit. A child that exits
    // before the unit appears never ran the program (scope creation
    // failed after `systemd-run` spawned), so retry directly rather
    // than hand back an exited child as a session. A child still
    // running past the wait keeps running, under `setsid`, so
    // process-group kills work; only the scope backup is dropped.
    let mut scoped = scoped;
    if let (true, Some(unit)) = (scoped, scope) {
        match super::scope::wait_for_scope(unit, &mut child, super::scope::UNIT_TIMEOUT) {
            super::scope::ScopeWait::Active => {}
            super::scope::ScopeWait::ExitedBeforeActive => {
                tracing::warn!("starting in a systemd scope failed: starting the program directly");
                child = build(false)?.spawn()?;
                scoped = false;
            }
            super::scope::ScopeWait::Timeout => scoped = false,
        }
    }
    // The command holds the last copies of the terminal's program side;
    // drop them so reads on the master end once the program exits.
    drop(slave);
    Ok(Spawned {
        master: File::from(master),
        child,
        scoped,
    })
}

/// Whether `program` names an executable file, by path or by `PATH`,
/// resolved the way the direct spawn would: a relative path against
/// the session's working directory, and `PATH` from the session's
/// environment when it sets one.
fn resolvable(
    program: &str,
    cwd: &std::path::Path,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    let executable = |p: &std::path::Path| -> bool {
        p.is_file()
            && std::fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    };
    if program.contains('/') {
        let path = std::path::Path::new(program);
        return if path.is_absolute() {
            executable(path)
        } else {
            executable(&cwd.join(path))
        };
    }
    let path = env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    path.map(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(program))))
        .unwrap_or(false)
}

pub fn set_size(master: BorrowedFd<'_>, size: TermSize) -> std::io::Result<()> {
    tcsetwinsize(
        master,
        Winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolvable_finds_paths_and_path_names() {
        let env: std::collections::BTreeMap<String, String> = Default::default();
        assert!(resolvable("/bin/sh", std::path::Path::new("."), &env));
        assert!(!resolvable(
            "/definitely/not/a/program",
            std::path::Path::new("."),
            &env
        ));
        assert!(resolvable("sh", std::path::Path::new("."), &env));
        assert!(!resolvable(
            "definitely-not-a-program-quark",
            std::path::Path::new("."),
            &env
        ));
    }

    #[test]
    fn resolvable_uses_the_session_cwd_and_path() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("worker");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env: std::collections::BTreeMap<String, String> = Default::default();
        // A relative path resolves against the session's cwd, not
        // the supervisor's.
        assert!(resolvable("./worker", dir.path(), &env));
        assert!(!resolvable("./worker", std::path::Path::new("/"), &env));
        // A session PATH finds programs the supervisor's PATH lacks.
        let mut session_env: std::collections::BTreeMap<String, String> = env.clone();
        session_env.insert("PATH".into(), dir.path().to_string_lossy().into_owned());
        assert!(resolvable(
            "worker",
            std::path::Path::new("/"),
            &session_env
        ));
        assert!(!resolvable("worker", std::path::Path::new("/"), &env));
    }
}
