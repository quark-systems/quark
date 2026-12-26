//! Isolating a session (or `quark-ptyd` itself) in its own transient
//! systemd user scope on Linux.
//!
//! quarkd, `quark-ptyd` and every worker used to share one cgroup
//! (`quarkd.service`). systemd-oomd kills a whole cgroup, so one overloaded
//! build took down quarkd, ptyd and every worker. A `--scope` unit gives
//! each program its own cgroup: a memory kill then takes one worker, and a
//! restart of `quarkd.service` cannot take ptyd or workers with it.
//!
//! Mechanism: `systemd-run --user --scope --collect`, not the D-Bus
//! `StartTransientUnit` API. `systemd-run` forks, waits for the program
//! and returns its exit code, so the PTY supervisor's existing
//! child-waiting, exit codes, signals and `kill` paths keep working. The
//! program still gets its own session and controlling terminal: it runs
//! under `setsid -c` inside the scope, because `systemd-run` itself just
//! execs the program in the caller's process group. The D-Bus API
//! would make the program a child of PID 1, which would need a second
//! exit-detection path and a MainPID lookup for every session.
//!
//! `systemd-run --user` finds the user manager through
//! `$XDG_RUNTIME_DIR/systemd/private` when `DBUS_SESSION_BUS_ADDRESS` is
//! `disabled:` (as a self-hosted quarkd sets it, so `gh` never waits on a
//! locked keyring), and it inherits the caller's environment, so a worker
//! gets exactly the session bus it had before: none, when disabled.
//! We never set `DBUS_SESSION_BUS_ADDRESS` ourselves.
//!
//! Without systemd (containers, no user bus, macOS) or when a scope
//! cannot be made, the caller starts the program exactly as before and
//! logs the reason once. Every call into systemd is time-limited and a
//! failed probe is cached, so isolation never fails or delays a launch
//! beyond one short probe.

use rustix::process::kill_process_group;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Time allowed for the one-time availability probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Time allowed for a `systemctl --user kill` of a scope.
const KILL_TIMEOUT: Duration = Duration::from_secs(3);
/// How long to wait for a scope unit to become active after spawning
/// `systemd-run`: it execs at once, but the unit only appears when it
/// has talked to the manager, so a kill issued before that would find
/// no unit. Sessions that exit before the unit appears do not wait.
pub(crate) const UNIT_TIMEOUT: Duration = Duration::from_secs(2);

static AVAILABLE: OnceLock<(bool, Option<String>)> = OnceLock::new();
static SEQ: AtomicU64 = AtomicU64::new(0);

/// Whether systemd user scopes can be made here, probed once per process.
/// Logs the reason once when they cannot.
pub fn available() -> bool {
    let (ok, _reason) = AVAILABLE.get_or_init(|| {
        let decision = decide();
        if decision.is_ok() {
            tracing::info!("systemd user scopes available: sessions and quark-ptyd run in their own scopes");
        }
        match decision {
            Ok(()) => (true, None),
            Err(reason) => {
                tracing::warn!(reason = %reason, "systemd user scopes unavailable: starting sessions without isolation");
                (false, Some(reason))
            }
        }
    });
    *ok
}

/// Pure decision over the environment facts, so the `disabled:` case is
/// testable on machines without systemd.
fn decide() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("not Linux".into());
    }
    if !has_program("systemd-run") {
        return Err("systemd-run is not on PATH".into());
    }
    if !manager_reachable(
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").as_deref(),
    ) {
        return Err("no user systemd manager is reachable".into());
    }
    if !probe() {
        return Err("systemd-run could not start a probe scope".into());
    }
    Ok(())
}

/// A user manager is reachable when its private socket exists (the way
/// `systemd-run --user` connects when the session bus is `disabled:`) or
/// when a real session bus address is set.
fn manager_reachable(
    xdg_runtime_dir: Option<&std::ffi::OsStr>,
    dbus: Option<&std::ffi::OsStr>,
) -> bool {
    if let Some(dir) = xdg_runtime_dir {
        let socket = std::path::Path::new(dir).join("systemd/private");
        if socket.exists() {
            return true;
        }
    }
    matches!(dbus.and_then(|v| v.to_str()), Some(v) if !v.is_empty() && v != "disabled:")
}

pub fn has_program(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
}

/// Runs the one-time probe: a trivial program in a throwaway scope.
/// The probe unit name is unique per process and counter.
fn probe() -> bool {
    let unit = format!(
        "quark-scope-probe-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let mut args = scope_args(&unit, "Quark scope probe");
    args.push("/bin/true".into());
    run_with_timeout("systemd-run", &args, PROBE_TIMEOUT)
        .map(|status| status.success())
        .unwrap_or(false)
}

/// The argv after `systemd-run` for running a program in a scope.
/// `--quiet` keeps "Running scope as unit: ..." off the worker's screen.
/// `description` is fixed text with nothing from the program's
/// arguments: without it systemd uses the whole command line as the
/// unit's description and writes it to the journal, and a worker's
/// argv holds its complete instructions and a generation id that is
/// also its access token.
pub fn scope_args(unit: &str, description: &str) -> Vec<String> {
    vec![
        "--user".into(),
        "--scope".into(),
        "--collect".into(),
        "--quiet".into(),
        format!("--unit={unit}"),
        format!("--description={description}"),
    ]
}

/// The full argv for `systemd-run` running `program <args...>` in `unit`.
pub fn scope_command(
    unit: &str,
    description: &str,
    program: &std::path::Path,
    args: &[String],
) -> Vec<String> {
    let mut argv = scope_args(unit, description);
    argv.push(program.to_string_lossy().into_owned());
    argv.extend(args.iter().cloned());
    argv
}

/// Unit name for a session: unique per process and counter. The counter
/// is process-wide, not per supervisor: two supervisors in one process
/// reusing a name would make systemd-run refuse the second with the
/// unit still being collected.
pub fn next_session_unit_name() -> String {
    session_unit_name(SEQ.fetch_add(1, Ordering::Relaxed) + 1)
}

pub fn session_unit_name(counter: u64) -> String {
    format!("quark-session-{}-{counter}", std::process::id())
}

/// Unit name for a `quark-ptyd` on `socket`. Unique per start, like a
/// session's: a fresh supervisor takes over the socket while the old
/// one still runs (moved aside, keeping its sessions), and a fixed
/// name would make `systemd-run` refuse the second with the unit
/// still active. `--collect` removes each scope when its ptyd exits,
/// so nothing is left behind.
pub fn ptyd_unit_name(socket: &std::path::Path) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in socket.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!(
        "quark-ptyd-{hash:x}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// How waiting for a scope unit ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeWait {
    /// The unit became active: the program runs in the scope.
    Active,
    /// The child exited before the unit ever became active: scope
    /// creation failed and the program never started, so the caller
    /// may safely start it directly instead.
    ExitedBeforeActive,
    /// The child is still running but the unit did not become active
    /// in time: keep the child, drop only the scope bookkeeping.
    Timeout,
}

/// Waits until `unit`'s scope is active, or `child` exits, or `timeout`
/// passes. `systemd-run` only execs the program once the manager has
/// the unit, so a kill issued before that would find no unit, and a
/// child that exits before the unit appears never ran the program.
/// Activity is checked before exit each round, so a program that
/// starts and ends in the same instant still counts as scoped.
/// Every `systemctl` call is time-limited.
pub fn wait_for_scope(unit: &str, child: &mut std::process::Child, timeout: Duration) -> ScopeWait {
    let deadline = Instant::now() + timeout;
    loop {
        if run_with_timeout(
            "systemctl",
            &[
                "--user".to_string(),
                "is-active".to_string(),
                format!("{unit}.scope"),
            ],
            Duration::from_millis(400),
        )
        .map(|status| status.success())
        .unwrap_or(false)
        {
            return ScopeWait::Active;
        }
        if child.try_wait().ok().flatten().is_some() {
            return ScopeWait::ExitedBeforeActive;
        }
        if Instant::now() >= deadline {
            return ScopeWait::Timeout;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The argv after `systemctl` for signalling a scope's programs.
pub fn kill_scope_args(unit: &str, signal: &str) -> Vec<String> {
    vec![
        "--user".into(),
        "kill".into(),
        format!("--signal={signal}"),
        format!("{unit}.scope"),
    ]
}

/// Signals every process in `unit`'s scope. Best effort and
/// time-limited: the caller falls back to its own kill on failure.
pub fn kill_scope(unit: &str, signal: &str) {
    let _ = run_with_timeout("systemctl", &kill_scope_args(unit, signal), KILL_TIMEOUT);
}

/// The pids of `parent`'s children, from `/proc` (Linux only).
/// `systemd-run --scope` forks and waits for the program, so the
/// program is a child of the wrapper `PtySupervisor` holds.
#[cfg(target_os = "linux")]
pub fn child_pids(parent: rustix::process::Pid) -> Vec<rustix::process::Pid> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(format!("/proc/{}/task", parent.as_raw_nonzero().get()))
    else {
        return out;
    };
    for entry in entries.flatten() {
        if let Ok(children) = std::fs::read_to_string(entry.path().join("children")) {
            for pid in children.split_whitespace() {
                if let Ok(pid) = pid.parse::<i32>() {
                    if let Some(pid) = rustix::process::Pid::from_raw(pid) {
                        out.push(pid);
                    }
                }
            }
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn child_pids(_parent: rustix::process::Pid) -> Vec<rustix::process::Pid> {
    Vec::new()
}

/// Signals the program `systemd-run` started for a scoped session, by
/// its process group: the program leads its own session, so its group
/// holds everything it started. `systemctl kill` on a scope does not
/// reliably reach the program in systemd 249 (the scope reports no
/// MainPID), so this is the primary path; `kill_scope` is the backup.
pub fn kill_scoped_program(wrapper: rustix::process::Pid, signal: rustix::process::Signal) -> bool {
    // `systemd-run --scope` execs the program in place on systemd 249
    // (and `setsid -c` keeps it a session leader), so the child held
    // here *is* the program, leading its own session and process
    // group; its children inherit that group. Signal that group
    // first: signalling groups named after the children would hit
    // groups that do not exist and miss the worker entirely.
    if kill_process_group(wrapper, signal).is_ok() {
        return true;
    }
    // Only if the wrapper's group is not the program's (a build of
    // systemd-run that forks and waits) try the children, and only
    // report success when a signal actually landed.
    child_pids(wrapper)
        .into_iter()
        .any(|child| kill_process_group(child, signal).is_ok())
}

/// Spawns `program` with `args`, waiting at most `timeout`. Returns the
/// exit status, or `Err` when it cannot start or times out (killed then).
fn run_with_timeout(
    program: &str,
    args: &[String],
    timeout: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "systemd call timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn scope_command_wraps_the_program_and_quietly() {
        let argv = scope_command(
            "quark-session-1-2",
            "Quark worker session",
            std::path::Path::new("/bin/sh"),
            &["-c".to_string(), "echo hi".to_string()],
        );
        assert_eq!(
            argv,
            [
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--unit=quark-session-1-2",
                "--description=Quark worker session",
                "/bin/sh",
                "-c",
                "echo hi"
            ]
        );
    }

    #[test]
    fn scope_args_always_sets_a_fixed_description() {
        assert!(scope_args("quark-ptyd-1", "Quark PTY supervisor")
            .contains(&"--description=Quark PTY supervisor".to_string()));
    }

    #[test]
    fn scope_description_never_contains_the_program_arguments() {
        // A worker's argv holds its instructions and a generation id
        // that is also its access token; systemd would use the whole
        // command line as the unit description without --description.
        let secret = "generation-token-xyz";
        let argv = scope_command(
            "quark-session-1-2",
            "Quark worker session",
            std::path::Path::new("/bin/sh"),
            &["-c".to_string(), format!("run --token {secret}")],
        );
        let description = argv
            .iter()
            .find(|a| a.starts_with("--description="))
            .expect("scope argv always sets --description");
        assert_eq!(description, "--description=Quark worker session");
        assert!(!description.contains(secret));
        assert!(!description.contains("/bin/sh"));
        // The program and its arguments come after the description.
        let desc_pos = argv.iter().position(|a| a == description).unwrap();
        assert!(argv[desc_pos + 1..].contains(&"/bin/sh".to_string()));
    }

    #[test]
    fn unit_names_are_unique_and_stable() {
        assert_ne!(session_unit_name(1), session_unit_name(2));
        let a = ptyd_unit_name(std::path::Path::new("/home/u/.quark/run/ptyd.sock"));
        let b = ptyd_unit_name(std::path::Path::new("/home/u/.quark/run/ptyd.sock"));
        let c = ptyd_unit_name(std::path::Path::new("/home/u/.quark/run/other.sock"));
        // Unique per start: two ptyd on one socket (old and fresh
        // builds) must not fight over one unit name.
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("quark-ptyd-"));
    }

    #[test]
    fn kill_command_names_the_scope_unit() {
        assert_eq!(
            kill_scope_args("quark-session-1-2", "HUP"),
            ["--user", "kill", "--signal=HUP", "quark-session-1-2.scope"]
        );
    }

    #[test]
    fn disabled_bus_with_private_socket_is_reachable() {
        // The self-hosted case: DBUS_SESSION_BUS_ADDRESS=disabled: but
        // $XDG_RUNTIME_DIR/systemd/private exists, so systemd-run works.
        let dir = std::env::temp_dir().join(format!("quark-scope-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("systemd"));
        std::fs::write(dir.join("systemd/private"), b"").unwrap();
        let reachable = manager_reachable(Some(dir.as_os_str()), Some(OsStr::new("disabled:")));
        assert!(reachable);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_bus_without_private_socket_is_not_reachable() {
        let missing = std::path::PathBuf::from("/nonexistent-quark-test-dir");
        assert!(!manager_reachable(
            Some(missing.as_os_str()),
            Some(OsStr::new("disabled:"))
        ));
        assert!(!manager_reachable(None, Some(OsStr::new("disabled:"))));
        assert!(!manager_reachable(None, None));
    }

    #[test]
    fn a_real_bus_address_is_reachable() {
        assert!(manager_reachable(
            None,
            Some(OsStr::new("unix:path=/run/user/1000/bus"))
        ));
    }

    #[test]
    fn wait_for_scope_times_out_for_a_unit_that_never_appears() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert_eq!(
            wait_for_scope(
                "quark-scope-no-such-unit-xyz",
                &mut child,
                Duration::from_millis(200)
            ),
            ScopeWait::Timeout
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn wait_for_scope_reports_a_child_that_exits_before_any_unit() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        assert_eq!(
            wait_for_scope(
                "quark-scope-no-such-unit-xyz",
                &mut child,
                Duration::from_secs(2)
            ),
            ScopeWait::ExitedBeforeActive
        );
    }

    #[test]
    fn probe_does_not_fail_without_systemd() {
        // On machines without systemd this returns false; on a systemd
        // host it runs /bin/true in a scope. Either way it must not panic.
        let _ = probe();
    }
}
