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
    if scope.is_some() && !resolvable(&program) {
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
                    let mut argv = super::scope::scope_args(unit);
                    argv.extend(["setsid".into(), "-c".into(), program.clone()]);
                    argv.extend(args.iter().cloned());
                    argv
                } else {
                    super::scope::scope_command(unit, std::path::Path::new(&program), &args)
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
    // `systemd-run` execs before the manager creates it, so a kill
    // issued in between would find no unit. When the wait fails the
    // session still runs (under `setsid`, so process-group kills work);
    // only the scope backup is dropped.
    let scoped = match (scoped, scope) {
        (true, Some(unit)) => {
            super::scope::wait_active(unit, &mut child, super::scope::UNIT_TIMEOUT)
        }
        _ => scoped,
    };
    // The command holds the last copies of the terminal's program side;
    // drop them so reads on the master end once the program exits.
    drop(slave);
    Ok(Spawned {
        master: File::from(master),
        child,
        scoped,
    })
}

/// Whether `program` names an executable file, by path or by `PATH`.
fn resolvable(program: &str) -> bool {
    let executable = |p: &std::path::Path| -> bool {
        p.is_file()
            && std::fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    };
    if program.contains('/') {
        return executable(std::path::Path::new(program));
    }
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(program))))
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
        assert!(resolvable("/bin/sh"));
        assert!(!resolvable("/definitely/not/a/program"));
        assert!(resolvable("sh"));
        assert!(!resolvable("definitely-not-a-program-quark"));
    }
}
