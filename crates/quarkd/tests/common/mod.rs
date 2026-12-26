//! Shared test setup.

use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::Duration;

/// Prefix for the temporary homes the Beads-driving tests make. A
/// `dolt sql-server` started by one of them names its `--config` under
/// such a home, so [`sweep_dead_test_homes`] can recognise a home that
/// belongs to these tests (and only such a home) when the test process
/// that made it was killed before its cleanup ran.
pub const TEST_HOME_PREFIX: &str = "quarkd-test-home-";

/// How old a server must be before the sweep may stop it. A home made or
/// removed by a live test a moment ago is not yet a leftover.
pub const SWEEP_MIN_AGE_SECS: u64 = 300;

/// File inside a test home recording the test process that owns it.
/// Written completely (via rename) before any server can start.
pub const OWNER_FILE: &str = ".quarkd-test-owner";

/// Makes a temporary home with [`TEST_HOME_PREFIX`], so servers started
/// under it are recognisable. Use this, not `tempfile::tempdir()`, for
/// homes whose Beads databases start a `dolt sql-server`. Records the
/// owning process (pid and start time) before returning, so a later
/// sweep can tell a killed owner's home from a live one's.
#[allow(dead_code)]
pub fn test_home() -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix(TEST_HOME_PREFIX)
        .tempdir()
        .unwrap();
    if let OwnerState::Running(start) = process_start_token(std::process::id()) {
        // Best effort: without a record the sweep leaves the home
        // alone, which is the safe fallback.
        let _ = write_owner_record_for(dir.path(), std::process::id(), &start);
    }
    dir
}

/// Serialise an owner record: `"<pid>\n<start>\n"`. `start` is an
/// opaque token identifying when the process started (Linux starttime
/// ticks, or `ps` lstart elsewhere); it is what makes a reused pid
/// distinguishable from the original owner.
fn owner_record_content(pid: u32, start: &str) -> String {
    format!("{pid}\n{start}\n")
}

/// Parse an owner record strictly. Any missing, unreadable or
/// half-written content (no trailing newline, missing/extra lines,
/// non-numeric pid, empty start) is `None`, so callers leave the
/// home alone.
fn parse_owner_record(content: &str) -> Option<(u32, String)> {
    let mut lines = content.lines();
    let pid: u32 = lines.next()?.parse().ok()?;
    if pid == 0 {
        return None;
    }
    let start = lines.next()?;
    if start.is_empty() || lines.next().is_some() || !content.ends_with('\n') {
        return None;
    }
    Some((pid, start.to_owned()))
}

/// Write an owner record atomically: write a sibling temp file, then
/// rename it over [`OWNER_FILE`], so a reader never sees a half-written
/// record (at worst it sees none, which the sweep treats as unknown).
fn write_owner_record_for(home: &Path, pid: u32, start: &str) -> std::io::Result<()> {
    let tmp = home.join(format!(".{OWNER_FILE}.tmp-{pid}"));
    std::fs::write(&tmp, owner_record_content(pid, start))?;
    std::fs::rename(&tmp, home.join(OWNER_FILE))
}

/// What is known about a process, for the owner check. `Unknown`
/// (could not find out: `ps` failed to start, `/proc` unreadable) is
/// deliberately not `Absent`: "could not tell" must never count as
/// "gone", or a live test run could lose its home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerState {
    Running(String),
    Absent,
    Unknown,
}

/// The start-time token for `pid`. Linux reads `/proc/<pid>/stat`
/// field 22 (starttime); other Unix systems use `ps -o lstart=`,
/// which has no `/proc`. `ps` runs with `LC_ALL=C TZ=UTC` both when
/// writing and when reading a record, so the token does not change
/// with the locale or time zone of whoever asks.
fn process_start_token(pid: u32) -> OwnerState {
    if cfg!(target_os = "linux") {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => {
                // Fields after the parenthesised comm (field 2) are
                // fields 3..; starttime is field 22, i.e. index 19.
                return match stat.rsplit_once(')') {
                    Some((_, rest)) => rest
                        .split_whitespace()
                        .nth(19)
                        .filter(|s| !s.is_empty())
                        .map(|s| OwnerState::Running(s.to_owned()))
                        .unwrap_or(OwnerState::Unknown),
                    None => OwnerState::Unknown,
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return OwnerState::Absent,
            Err(_) => return OwnerState::Unknown,
        }
    }
    if cfg!(unix) {
        let out = std::process::Command::new("ps")
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .output();
        return match out {
            Ok(out) if out.status.success() => {
                let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                if token.is_empty() {
                    OwnerState::Unknown
                } else {
                    OwnerState::Running(token)
                }
            }
            // `ps` exits non-zero for a pid with no process.
            Ok(_) => OwnerState::Absent,
            Err(_) => OwnerState::Unknown,
        };
    }
    OwnerState::Unknown
}

/// Whether a record says its owner is gone: the pid has no process, or
/// the process now holding the pid started at a different time (pid
/// reuse). A missing, unreadable or half-written record, and
/// `Unknown` (could not tell), are *not* gone: the caller must leave
/// the home alone.
fn owner_is_gone(content: Option<&str>, start_of: &dyn Fn(u32) -> OwnerState) -> bool {
    let Some((pid, start)) = content.and_then(parse_owner_record) else {
        return false;
    };
    match start_of(pid) {
        OwnerState::Absent => true,
        OwnerState::Running(current) => current != start,
        OwnerState::Unknown => false,
    }
}

/// Whether `home` may be removed by the dead-owner sweep: it is a real
/// directory directly under `temp` with the test-home prefix (never a
/// symlink, never outside `temp`), and its owner record is complete
/// and names a process that is gone. Re-checked just before removal.
fn removal_allowed(
    home: &Path,
    temp: &Path,
    read_record: &dyn Fn(&Path) -> Option<String>,
    start_of: &dyn Fn(u32) -> OwnerState,
    is_symlink: &dyn Fn(&Path) -> bool,
    exists: &dyn Fn(&Path) -> bool,
) -> bool {
    if !exists(home) || is_symlink(home) || home.parent() != Some(temp) {
        return false;
    }
    let Some(name) = home.file_name().and_then(std::ffi::OsStr::to_str) else {
        return false;
    };
    if !name.starts_with(TEST_HOME_PREFIX) || name == TEST_HOME_PREFIX {
        return false;
    }
    owner_is_gone(read_record(&home.join(OWNER_FILE)).as_deref(), start_of)
}

/// (pid, home) pairs for `dolt sql-server`s the sweep may stop because
/// their home's owner is gone, parsed from `ps -eo pid=,uid=,etime=,args=`
/// output. Same guards as [`orphaned_dolt_pids`] (own uid, prefixed home
/// directly in `temp`, server at least `min_age_secs` old), plus the home
/// still exists, is not a symlink, and has a complete owner record naming
/// a gone process. Missing/half-written records, live owners and reused
/// pids with the original start time are all left alone.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn dead_owner_dolt_pids(
    ps_output: &str,
    temp: &Path,
    current_uid: u32,
    min_age_secs: u64,
    read_record: &dyn Fn(&Path) -> Option<String>,
    start_of: &dyn Fn(u32) -> OwnerState,
    is_symlink: &dyn Fn(&Path) -> bool,
    exists: &dyn Fn(&Path) -> bool,
) -> Vec<(u32, PathBuf)> {
    let own_pid = std::process::id();
    ps_output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid: u32 = fields.next()?.parse().ok()?;
            if pid == own_pid || fields.next()?.parse::<u32>().ok()? != current_uid {
                return None;
            }
            if parse_etime(fields.next()?)? < min_age_secs {
                return None;
            }
            let executable = fields.next()?;
            if Path::new(executable)
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                != Some("dolt")
                || fields.next()? != "sql-server"
            {
                return None;
            }
            let cfg = match fields.next()? {
                "--config" => fields.next()?.to_owned(),
                other => other.strip_prefix("--config=")?.to_owned(),
            };
            let home = test_home_of(&cfg, temp)?;
            if !exists(&home) || is_symlink(&home) {
                return None;
            }
            owner_is_gone(read_record(&home.join(OWNER_FILE)).as_deref(), start_of)
                .then_some((pid, home))
        })
        .collect()
}

fn read_owner_record(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Pids of `dolt sql-server` processes whose `--config` path is `home`
/// itself or lies under `home/`, parsed from `ps -eo pid=,args=` output.
/// The process name alone never matches: other tests and the user's own
/// Quark run the same binary with configs elsewhere, and a prefix
/// sibling (`/tmp/.tmpab` for home `/tmp/.tmpa`) does not match.
#[allow(dead_code)]
pub fn dolt_pids_under(ps_output: &str, home: &Path) -> Vec<u32> {
    let prefix = format!("{}/", home.display());
    ps_output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let _executable = fields.next()?; // any path; subcommand + config identify the run
            if fields.next()? != "sql-server" {
                return None;
            }
            let cfg = match fields.next()? {
                "--config" => fields.next()?.to_owned(),
                other => other.strip_prefix("--config=")?.to_owned(),
            };
            (cfg == home.display().to_string() || cfg.starts_with(&prefix)).then_some(pid)
        })
        .collect()
}

#[allow(dead_code)]
fn live_dolt_pids(home: &Path) -> Vec<u32> {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-eo", "pid=,args="])
        .output()
    else {
        return Vec::new();
    };
    dolt_pids_under(&String::from_utf8_lossy(&out.stdout), home)
}

#[allow(dead_code)]
fn signal(pids: &[u32], sig: &str) {
    for pid in pids {
        let _ = std::process::Command::new("kill")
            .arg(sig)
            .arg(pid.to_string())
            .status();
    }
}

/// Stop the Dolt sql-servers a test home's Beads databases left running.
/// `bd dolt stop` first (the clean path); then, because it can fail
/// silently and leave a daemonized server behind, any server still
/// under `home` is stopped by its config path and waited on. Only
/// processes under `home` are ever signalled.
#[allow(dead_code)]
pub fn stop_dolt_for_home(home: &Path, bd: &str) {
    if let Ok(dirs) = std::fs::read_dir(home.join("beads")) {
        for dir in dirs.flatten() {
            let _ = std::process::Command::new(bd)
                .args(["dolt", "stop"])
                .current_dir(dir.path())
                .output();
        }
    }
    if !cfg!(unix) {
        return;
    }
    for _ in 0..25 {
        let pids = live_dolt_pids(home);
        if pids.is_empty() {
            return;
        }
        signal(&pids, "-TERM");
        std::thread::sleep(Duration::from_millis(200));
    }
    for _ in 0..10 {
        let pids = live_dolt_pids(home);
        if pids.is_empty() {
            return;
        }
        signal(&pids, "-KILL");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `ps -eo pid=,uid=,etime=,args=` output, or empty when `ps` cannot run.
fn ps_table() -> String {
    std::process::Command::new("ps")
        .args(["-eo", "pid=,uid=,etime=,args="])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// Age in seconds of a `ps` `etime` value (`MM:SS`, `HH:MM:SS`, or
/// `DD-HH:MM:SS`). `None` when the value is not one of those.
fn parse_etime(value: &str) -> Option<u64> {
    let (days, rest) = match value.split_once('-') {
        Some((days, rest)) => (days.parse::<u64>().ok()?, rest),
        None => (0, value),
    };
    let mut parts: Vec<&str> = rest.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let seconds: u64 = parts.pop()?.parse().ok()?;
    let minutes: u64 = parts.pop()?.parse().ok()?;
    let hours: u64 = match parts.pop() {
        Some(h) => h.parse().ok()?,
        None => 0,
    };
    Some(days * 86_400 + hours * 3_600 + minutes * 60 + seconds)
}

/// The home a `--config` path belongs to, when it is exactly
/// `<temp>/<TEST_HOME_PREFIX>…/beads/…`. `None` for any other path,
/// including a prefix look-alike such as `quarkd-test-home` (no dash)
/// or a path outside `temp`.
fn test_home_of(config: &str, temp: &Path) -> Option<PathBuf> {
    let mut parts = Path::new(config).components();
    // Walk the temp prefix component by component.
    let mut head = PathBuf::new();
    for comp in temp.components() {
        if parts.next()? != comp {
            return None;
        }
        head.push(comp.as_os_str());
    }
    let home_name = parts.next()?.as_os_str().to_str()?;
    if !home_name.starts_with(TEST_HOME_PREFIX) || home_name == TEST_HOME_PREFIX {
        return None;
    }
    if parts.next()?.as_os_str() != "beads" {
        return None;
    }
    let _ = parts.next()?;
    Some(head.join(home_name))
}

/// Pids of `dolt sql-server` processes the sweep may stop, parsed from
/// `ps -eo pid=,uid=,etime=,args=` output: the process is ours, its
/// `--config` names a Beads database under a test home in `temp`, that
/// home no longer exists, and the server is at least `min_age_secs` old.
/// A live home, another user's server, a path outside `temp`, and a
/// young server are all left alone, so a home being made or removed by
/// a test running right now is safe. Old leftovers from before homes
/// carried the prefix never match: the prefix is what makes a home
/// recognisable.
#[allow(dead_code)]
pub fn orphaned_dolt_pids(
    ps_output: &str,
    temp: &Path,
    current_uid: u32,
    min_age_secs: u64,
    exists: &dyn Fn(&Path) -> bool,
) -> Vec<u32> {
    let own_pid = std::process::id();
    ps_output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid: u32 = fields.next()?.parse().ok()?;
            if pid == own_pid || fields.next()?.parse::<u32>().ok()? != current_uid {
                return None;
            }
            if parse_etime(fields.next()?)? < min_age_secs {
                return None;
            }
            let executable = fields.next()?;
            if Path::new(executable)
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                != Some("dolt")
                || fields.next()? != "sql-server"
            {
                return None;
            }
            let cfg = match fields.next()? {
                "--config" => fields.next()?.to_owned(),
                other => other.strip_prefix("--config=")?.to_owned(),
            };
            let home = test_home_of(&cfg, temp)?;
            (!exists(&home)).then_some(pid)
        })
        .collect()
}

/// Stops servers left behind by a killed test run, once per process.
/// `bd init --server` detaches its `dolt sql-server` (parent pid 1), so
/// a `cargo test` killed with SIGKILL skips the `Drop` cleanup and the
/// server runs on under a home that is already gone. Only servers
/// [`orphaned_dolt_pids`] selects are signalled, so a live test's
/// servers and the user's own Quark are never touched. Best effort:
/// no `ps`, no known user, or no `dolt` installed means nothing to do,
/// and the tests still run.
#[allow(dead_code)]
pub fn sweep_dead_test_homes() {
    static ONCE: Once = Once::new();
    ONCE.call_once(sweep_dead_test_homes_once);
}

fn sweep_dead_test_homes_once() {
    if !cfg!(unix) {
        return;
    }
    let Some(uid) = current_uid() else { return };
    let temp = std::env::temp_dir();
    // Homes already gone (owner killed before cleanup, or a home that
    // was removed): stop only the servers, as before.
    let stopped = orphaned_dolt_pids(&ps_table(), &temp, uid, SWEEP_MIN_AGE_SECS, &Path::exists);
    if !stopped.is_empty() {
        signal(&stopped, "-TERM");
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(200));
            let still =
                orphaned_dolt_pids(&ps_table(), &temp, uid, SWEEP_MIN_AGE_SECS, &Path::exists);
            // The home is gone, so `still` only shrinks as servers exit;
            // signal again only the ones that remain.
            let remaining: Vec<u32> = still
                .into_iter()
                .filter(|pid| stopped.contains(pid))
                .collect();
            if remaining.is_empty() {
                break;
            }
            signal(&remaining, "-TERM");
        }
        let still = orphaned_dolt_pids(&ps_table(), &temp, uid, SWEEP_MIN_AGE_SECS, &Path::exists);
        let remaining: Vec<u32> = still
            .into_iter()
            .filter(|pid| stopped.contains(pid))
            .collect();
        if !remaining.is_empty() {
            signal(&remaining, "-KILL");
        }
    }
    // Homes whose owner is gone but which a SIGKILL left behind: stop
    // their servers, then remove the home itself.
    sweep_dead_owner_homes(&temp, uid);
    // Homes whose owner is gone and which have no server left: the ps
    // sweep above never sees them, so scan the temp folder directly.
    sweep_serverless_dead_owner_homes(&temp, uid);
}

fn sweep_dead_owner_homes(temp: &Path, uid: u32) {
    let candidates = dead_owner_dolt_pids(
        &ps_table(),
        temp,
        uid,
        SWEEP_MIN_AGE_SECS,
        &read_owner_record,
        &process_start_token,
        &is_symlink,
        &Path::exists,
    );
    // One pass per distinct home, in first-seen order.
    let mut homes: Vec<PathBuf> = Vec::new();
    for (_, home) in &candidates {
        if !homes.contains(home) {
            homes.push(home.clone());
        }
    }
    for home in homes {
        // Re-check just before stopping: fresh ps, fresh record.
        let current = dead_owner_dolt_pids(
            &ps_table(),
            temp,
            uid,
            SWEEP_MIN_AGE_SECS,
            &read_owner_record,
            &process_start_token,
            &is_symlink,
            &Path::exists,
        );
        let pids: Vec<u32> = current
            .iter()
            .filter(|(_, h)| *h == home)
            .map(|(pid, _)| *pid)
            .collect();
        if pids.is_empty() {
            continue;
        }
        signal(&pids, "-TERM");
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(200));
            if live_dolt_pids(&home).is_empty() {
                break;
            }
            signal(&live_dolt_pids(&home), "-TERM");
        }
        if !live_dolt_pids(&home).is_empty() {
            signal(&live_dolt_pids(&home), "-KILL");
            std::thread::sleep(Duration::from_millis(200));
        }
        // Re-check just before deleting: owner still gone, home still a
        // real prefixed directory directly in temp, no server under it.
        if !live_dolt_pids(&home).is_empty()
            || !removal_allowed(
                &home,
                temp,
                &read_owner_record,
                &process_start_token,
                &is_symlink,
                &Path::exists,
            )
        {
            continue;
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}

/// Whether a server-less home may be removed: ours (same uid), at
/// least `min_age_secs` old, and [`removal_allowed`] — prefixed,
/// directly in `temp`, not a symlink, complete record naming a gone
/// owner. `Unknown` owner state counts as alive here too.
#[allow(clippy::too_many_arguments)]
fn is_stale_serverless_home(
    home: &Path,
    temp: &Path,
    uid: u32,
    now: std::time::SystemTime,
    min_age_secs: u64,
    read_record: &dyn Fn(&Path) -> Option<String>,
    start_of: &dyn Fn(u32) -> OwnerState,
    is_symlink: &dyn Fn(&Path) -> bool,
    exists: &dyn Fn(&Path) -> bool,
    modified: &dyn Fn(&Path) -> Option<std::time::SystemTime>,
    uid_of: &dyn Fn(&Path) -> Option<u32>,
) -> bool {
    uid_of(home) == Some(uid)
        && modified(home)
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age.as_secs() >= min_age_secs)
        && removal_allowed(home, temp, read_record, start_of, is_symlink, exists)
}

/// Direct entries of `temp` that are stale server-less dead-owner
/// homes, in the order given. Only direct entries are ever passed in,
/// so nothing nested or outside `temp` can be selected.
#[allow(clippy::too_many_arguments)]
fn serverless_dead_owner_homes(
    entries: &[PathBuf],
    temp: &Path,
    uid: u32,
    now: std::time::SystemTime,
    min_age_secs: u64,
    read_record: &dyn Fn(&Path) -> Option<String>,
    start_of: &dyn Fn(u32) -> OwnerState,
    is_symlink: &dyn Fn(&Path) -> bool,
    exists: &dyn Fn(&Path) -> bool,
    modified: &dyn Fn(&Path) -> Option<std::time::SystemTime>,
    uid_of: &dyn Fn(&Path) -> Option<u32>,
) -> Vec<PathBuf> {
    entries
        .iter()
        .filter(|home| {
            is_stale_serverless_home(
                home,
                temp,
                uid,
                now,
                min_age_secs,
                read_record,
                start_of,
                is_symlink,
                exists,
                modified,
                uid_of,
            )
        })
        .cloned()
        .collect()
}

fn sweep_serverless_dead_owner_homes(temp: &Path, uid: u32) {
    use std::os::unix::fs::MetadataExt;
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let uid_of = |path: &Path| std::fs::metadata(path).ok().map(|m| m.uid());
    let Ok(read) = std::fs::read_dir(temp) else {
        return;
    };
    let entries: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
    let now = std::time::SystemTime::now();
    for home in serverless_dead_owner_homes(
        &entries,
        temp,
        uid,
        now,
        SWEEP_MIN_AGE_SECS,
        &read_owner_record,
        &process_start_token,
        &is_symlink,
        &Path::exists,
        &modified,
        &uid_of,
    ) {
        // Re-check just before deleting, and make sure no server has
        // appeared under the home since the scan.
        if !live_dolt_pids(&home).is_empty()
            || !is_stale_serverless_home(
                &home,
                temp,
                uid,
                std::time::SystemTime::now(),
                SWEEP_MIN_AGE_SECS,
                &read_owner_record,
                &process_start_token,
                &is_symlink,
                &Path::exists,
                &modified,
                &uid_of,
            )
        {
            continue;
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}

fn current_uid() -> Option<u32> {
    // `ps` truncates long login names in its `user` column, so the
    // sweep compares numeric UIDs. `/proc/self/status` on Linux,
    // `id -u` elsewhere.
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                return rest.split_whitespace().next()?.parse().ok();
            }
        }
    }
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8_lossy(&out.stdout).trim().parse().ok())
}

/// A host with Claude Code installed and signed in, under `dir`: a Project
/// can only be created where at least one agent is set up.
#[allow(dead_code)]
pub fn agent_host(dir: &Path) -> quarkd::harness::HostEnv {
    use std::os::unix::fs::PermissionsExt;
    let (bin, home) = (dir.join("agent-bin"), dir.join("agent-home"));
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\necho '2.1.200 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude/.credentials.json"), "{}").unwrap();
    quarkd::harness::HostEnv {
        path: Some(bin.into_os_string()),
        home: Some(home),
        vars: Default::default(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_servers_under_the_home_match() {
        let home = Path::new("/tmp/.tmpa");
        let ps = "\
  101 /home/u/.local/bin/dolt sql-server --config /tmp/.tmpa/beads/prj_a/.beads/dolt-server-config.yaml
  102 /home/u/.local/bin/dolt sql-server --config /tmp/.tmpab/beads/prj_a/.beads/dolt-server-config.yaml
  103 /home/u/.local/bin/dolt sql-server --config /home/u/.quark/beads/prj_own/.beads/dolt-server-config.yaml
  104 /home/u/.local/bin/dolt version
  105 /home/u/.local/bin/dolt sql-server --host 127.0.0.1
  106 /home/u/.local/bin/dolt sql-server --config=/tmp/.tmpa/beads/prj_b/.beads/dolt-server-config.yaml
  107 bash -c dolt sql-server --config /tmp/.tmpa/beads/prj_c/.beads/dolt-server-config.yaml";
        assert_eq!(dolt_pids_under(ps, home), vec![101, 106]);
    }

    #[test]
    fn the_sweep_picks_only_a_dead_old_test_home_of_the_same_user() {
        let temp = Path::new("/tmp");
        let live = Path::new("/tmp/quarkd-test-home-live");
        let ps = "\
  201 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-dead/beads/prj_a/.beads/dolt-server-config.yaml
  202 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-live/beads/prj_a/.beads/dolt-server-config.yaml
  203 2000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-dead2/beads/prj_a/.beads/dolt-server-config.yaml
  204 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /home/u/quarkd-test-home-dead3/beads/prj_a/.beads/dolt-server-config.yaml
  205 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-homeX/beads/prj_a/.beads/dolt-server-config.yaml
  206 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test/beads/prj_a/.beads/dolt-server-config.yaml
  207 1000 02:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-young/beads/prj_a/.beads/dolt-server-config.yaml
  208 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config=/tmp/quarkd-test-home-dead4/beads/prj_a/.beads/dolt-server-config.yaml
  209 1000 1-02:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-dead5/beads/prj_a/.beads/dolt-server-config.yaml
  210 1000 01:00:00 /home/u/.local/bin/dolt version
  211 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-dead6/other/prj_a/.beads/dolt-server-config.yaml
  212 1000 01:00:00 /usr/bin/dolt sql-server --config /tmp/quarkd-test-home-dead7/beads/prj_a/.beads/dolt-server-config.yaml";
        // Only `live` still exists; `min_age` is 5 minutes.
        let exists = |path: &Path| path == live;
        assert_eq!(
            orphaned_dolt_pids(ps, temp, 1000, 300, &exists),
            vec![201, 208, 209, 212]
        );
        // A bar just above an hour leaves every one-hour server behind.
        assert_eq!(
            orphaned_dolt_pids(ps, temp, 1000, 3_601, &exists),
            vec![209]
        );
    }

    #[test]
    fn the_sweep_never_picks_a_home_that_still_exists() {
        let temp = Path::new("/tmp");
        let ps = "  301 1000 01:00:00 /bin/dolt sql-server --config /tmp/quarkd-test-home-here/beads/p/.beads/dolt-server-config.yaml";
        assert!(orphaned_dolt_pids(ps, temp, 1000, 300, &|_| true).is_empty());
        assert_eq!(
            orphaned_dolt_pids(ps, temp, 1000, 300, &|_| false),
            vec![301]
        );
    }

    // Fake process table: pid -> start token, for the dead-owner tests.
    /// Fake process table: pid -> start token. Pids not in the table
    /// are `Absent`; use `fake_start_of_unknown` for `Unknown`.
    fn fake_start_of<'a>(table: &'a [(u32, &'a str)]) -> impl Fn(u32) -> OwnerState + 'a {
        move |pid| match table.iter().find(|(p, _)| *p == pid) {
            Some((_, s)) => OwnerState::Running((*s).to_owned()),
            None => OwnerState::Absent,
        }
    }

    fn fake_start_of_unknown(_pid: u32) -> OwnerState {
        OwnerState::Unknown
    }

    fn fake_read<'a>(records: &'a [(PathBuf, String)]) -> impl Fn(&Path) -> Option<String> + 'a {
        move |path| {
            records
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, c)| c.clone())
        }
    }

    fn dead_owner_ps() -> &'static str {
        "\
  401 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-gone/beads/p/.beads/dolt-server-config.yaml
  402 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-alive/beads/p/.beads/dolt-server-config.yaml
  403 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-reused/beads/p/.beads/dolt-server-config.yaml
  404 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-norecord/beads/p/.beads/dolt-server-config.yaml
  405 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-half/beads/p/.beads/dolt-server-config.yaml
  406 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-link/beads/p/.beads/dolt-server-config.yaml
  407 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /home/u/quarkd-test-home-outside/beads/p/.beads/dolt-server-config.yaml
  408 1000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/other-home/beads/p/.beads/dolt-server-config.yaml
  409 1000 02:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-young/beads/p/.beads/dolt-server-config.yaml
  410 2000 01:00:00 /home/u/.local/bin/dolt sql-server --config /tmp/quarkd-test-home-otheruid/beads/p/.beads/dolt-server-config.yaml"
    }

    #[test]
    fn dead_owner_sweep_picks_only_a_gone_owners_home() {
        let temp = Path::new("/tmp");
        let record = |home: &str, pid: u32, start: &str| {
            (
                Path::new(home).join(OWNER_FILE),
                owner_record_content(pid, start),
            )
        };
        // 999: gone. 998: alive with matching start. 997: pid reused
        // (different start). Young/other-uid/outside/prefix cases are
        // excluded by the ps guards, not the record.
        let records = vec![
            record("/tmp/quarkd-test-home-gone", 999, "111"),
            record("/tmp/quarkd-test-home-alive", 998, "222"),
            record("/tmp/quarkd-test-home-reused", 997, "333"),
            record("/tmp/quarkd-test-home-link", 995, "555"),
            record("/tmp/quarkd-test-home-otheruid", 994, "666"),
        ];
        // Half-written record for 405's home.
        let mut records = records;
        records.push((
            Path::new("/tmp/quarkd-test-home-half").join(OWNER_FILE),
            "996\n".to_owned(),
        ));
        let starts = [(998, "222"), (997, "999"), (995, "555"), (994, "666")];
        let exists = |path: &Path| !path.as_os_str().is_empty() && path.starts_with("/tmp/");
        let is_link = |path: &Path| path == Path::new("/tmp/quarkd-test-home-link");
        // Only `gone` (owner 999 absent) and `reused` (997 now has a
        // different start) qualify; alive, half-written, symlink,
        // outside-temp, unprefixed, young and other-uid do not.
        assert_eq!(
            dead_owner_dolt_pids(
                dead_owner_ps(),
                temp,
                1000,
                300,
                &fake_read(&records),
                &fake_start_of(&starts),
                &is_link,
                &exists
            ),
            vec![
                (401, PathBuf::from("/tmp/quarkd-test-home-gone")),
                (403, PathBuf::from("/tmp/quarkd-test-home-reused")),
            ]
        );
    }

    #[test]
    fn owner_record_roundtrips_and_rejects_half_written() {
        assert_eq!(
            parse_owner_record("123\n456\n"),
            Some((123, "456".to_owned()))
        );
        assert_eq!(parse_owner_record("123"), None);
        assert_eq!(parse_owner_record("123\n"), None);
        assert_eq!(parse_owner_record("123\n456"), None);
        assert_eq!(parse_owner_record(""), None);
        assert_eq!(parse_owner_record("abc\n456\n"), None);
        assert_eq!(parse_owner_record("123\n456\nextra\n"), None);
        assert_eq!(parse_owner_record("123\n\n"), None);
        assert_eq!(parse_owner_record("0\n456\n"), None);
    }

    #[test]
    fn removal_allowed_rechecks_symlink_prefix_and_owner() {
        let temp = Path::new("/tmp");
        let home = Path::new("/tmp/quarkd-test-home-x");
        let records = vec![(home.join(OWNER_FILE), owner_record_content(999, "111"))];
        let starts: [(u32, &str); 0] = [];
        let ok = |path: &Path| !path.as_os_str().is_empty();
        assert!(removal_allowed(
            home,
            temp,
            &fake_read(&records),
            &fake_start_of(&starts),
            &|_| false,
            &ok
        ));
        // A symlink home is never removed, even with a dead owner.
        assert!(!removal_allowed(
            home,
            temp,
            &fake_read(&records),
            &fake_start_of(&starts),
            &|_| true,
            &ok
        ));
        // Outside temp / without prefix.
        assert!(!removal_allowed(
            Path::new("/home/u/quarkd-test-home-x"),
            temp,
            &fake_read(&records),
            &fake_start_of(&starts),
            &|_| false,
            &ok
        ));
        assert!(!removal_allowed(
            Path::new("/tmp/plain"),
            temp,
            &fake_read(&records),
            &fake_start_of(&starts),
            &|_| false,
            &ok
        ));
        // Live owner.
        assert!(!removal_allowed(
            home,
            temp,
            &fake_read(&records),
            &fake_start_of(&[(999, "111")]),
            &|_| false,
            &ok
        ));
    }

    #[test]
    fn owner_record_writes_atomically_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        write_owner_record_for(dir.path(), 4242, "777").unwrap();
        assert_eq!(
            parse_owner_record(&std::fs::read_to_string(dir.path().join(OWNER_FILE)).unwrap()),
            Some((4242, "777".to_owned()))
        );
        assert!(!dir.path().join(".quarkd-test-owner.tmp-4242").exists());
    }

    #[test]
    fn owner_is_gone_needs_a_definitive_answer() {
        let record = Some("999\n111\n".to_owned());
        // Running with the recorded start: alive.
        assert!(!owner_is_gone(
            record.as_deref(),
            &fake_start_of(&[(999, "111")])
        ));
        // Running with another start: pid reused, owner gone.
        assert!(owner_is_gone(
            record.as_deref(),
            &fake_start_of(&[(999, "222")])
        ));
        // No such process: gone.
        assert!(owner_is_gone(
            record.as_deref(),
            &fake_start_of(&[(1, "111")])
        ));
        // Could not tell: alive, never gone.
        assert!(!owner_is_gone(record.as_deref(), &fake_start_of_unknown));
        // No record: alive.
        assert!(!owner_is_gone(None, &fake_start_of(&[])));
    }

    #[cfg(unix)]
    #[test]
    fn process_start_token_distinguishes_running_from_absent() {
        assert!(matches!(
            process_start_token(std::process::id()),
            OwnerState::Running(_)
        ));
        assert_eq!(process_start_token(u32::MAX), OwnerState::Absent);
    }

    #[test]
    fn serverless_sweep_picks_only_old_dead_owner_homes() {
        let temp = Path::new("/tmp");
        let now = std::time::SystemTime::now();
        let old = now - Duration::from_secs(600);
        let young = now - Duration::from_secs(60);
        let home = |name: &str| PathBuf::from(format!("/tmp/{name}"));
        let entries = vec![
            home("quarkd-test-home-old-dead"),
            home("quarkd-test-home-young-dead"),
            home("quarkd-test-home-old-alive"),
            home("quarkd-test-home-old-norecord"),
            home("quarkd-test-home-old-link"),
            home("quarkd-test-home-old-otheruid"),
            PathBuf::from("/home/u/quarkd-test-home-outside"),
            home("plain"),
        ];
        let records = vec![
            (
                home("quarkd-test-home-old-dead").join(OWNER_FILE),
                owner_record_content(999, "111"),
            ),
            (
                home("quarkd-test-home-young-dead").join(OWNER_FILE),
                owner_record_content(998, "111"),
            ),
            (
                home("quarkd-test-home-old-alive").join(OWNER_FILE),
                owner_record_content(997, "111"),
            ),
            (
                home("quarkd-test-home-old-link").join(OWNER_FILE),
                owner_record_content(996, "111"),
            ),
            (
                home("quarkd-test-home-old-otheruid").join(OWNER_FILE),
                owner_record_content(995, "111"),
            ),
        ];
        // 997 alive with matching start; the rest absent.
        let starts = [(997, "111")];
        let modified = |path: &Path| {
            if path == home("quarkd-test-home-young-dead") {
                Some(young)
            } else {
                Some(old)
            }
        };
        let uid_of = |path: &Path| {
            if path == home("quarkd-test-home-old-otheruid") {
                Some(2000)
            } else {
                Some(1000)
            }
        };
        let is_link = |path: &Path| path == home("quarkd-test-home-old-link");
        assert_eq!(
            serverless_dead_owner_homes(
                &entries,
                temp,
                1000,
                now,
                300,
                &fake_read(&records),
                &fake_start_of(&starts),
                &is_link,
                &|_| true,
                &modified,
                &uid_of,
            ),
            vec![home("quarkd-test-home-old-dead")]
        );
        // With an unknown owner state, even the dead-owner home stays.
        assert!(serverless_dead_owner_homes(
            &entries,
            temp,
            1000,
            now,
            300,
            &fake_read(&records),
            &fake_start_of_unknown,
            &is_link,
            &|_| true,
            &modified,
            &uid_of,
        )
        .is_empty());
    }

    #[test]
    fn etime_parses_each_shape() {
        assert_eq!(parse_etime("02:00"), Some(120));
        assert_eq!(parse_etime("01:00:00"), Some(3_600));
        assert_eq!(parse_etime("1-02:00:00"), Some(93_600));
        assert_eq!(parse_etime("nope"), None);
        assert_eq!(parse_etime("01:00:00:00"), None);
    }
}
