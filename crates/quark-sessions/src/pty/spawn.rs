//! Opening a pseudo-terminal and starting a program on it.

use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt as _;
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
    let mut cmd = match scope {
        Some(unit) => {
            let mut cmd = Command::new("systemd-run");
            cmd.args(super::scope::scope_args(unit));
            cmd.arg(&program).args(args);
            cmd
        }
        None => {
            let mut cmd = Command::new(program);
            cmd.args(args);
            cmd
        }
    };
    cmd.current_dir(&spec.cwd)
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    for (k, v) in DEFAULT_ENV {
        if !spec.env.contains_key(k) {
            cmd.env(k, v);
        }
    }
    cmd.envs(&spec.env);
    if scope.is_none() {
        // SAFETY: setsid and the TIOCSCTTY ioctl are single system calls, safe
        // between fork and exec. systemd-run does this itself for a scoped
        // program, so a scoped command must not do it again.
        unsafe {
            cmd.pre_exec(|| {
                rustix::process::setsid()?;
                rustix::process::ioctl_tiocsctty(BorrowedFd::borrow_raw(0))?;
                Ok(())
            });
        }
    }
    let child = cmd.spawn()?;
    // `cmd` holds the last copies of the terminal's program side; drop them
    // so reads on the master end once the program exits.
    drop(cmd);
    Ok(Spawned {
        master: File::from(master),
        child,
    })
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
