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

/// Makes a temporary home with [`TEST_HOME_PREFIX`], so servers started
/// under it are recognisable. Use this, not `tempfile::tempdir()`, for
/// homes whose Beads databases start a `dolt sql-server`.
#[allow(dead_code)]
pub fn test_home() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(TEST_HOME_PREFIX)
        .tempdir()
        .unwrap()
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
    let stopped = orphaned_dolt_pids(&ps_table(), &temp, uid, SWEEP_MIN_AGE_SECS, &Path::exists);
    if stopped.is_empty() {
        return;
    }
    signal(&stopped, "-TERM");
    for _ in 0..25 {
        std::thread::sleep(Duration::from_millis(200));
        let still = orphaned_dolt_pids(&ps_table(), &temp, uid, SWEEP_MIN_AGE_SECS, &Path::exists);
        // The home is gone, so `still` only shrinks as servers exit;
        // signal again only the ones that remain.
        let remaining: Vec<u32> = still
            .into_iter()
            .filter(|pid| stopped.contains(pid))
            .collect();
        if remaining.is_empty() {
            return;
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

    #[test]
    fn etime_parses_each_shape() {
        assert_eq!(parse_etime("02:00"), Some(120));
        assert_eq!(parse_etime("01:00:00"), Some(3_600));
        assert_eq!(parse_etime("1-02:00:00"), Some(93_600));
        assert_eq!(parse_etime("nope"), None);
        assert_eq!(parse_etime("01:00:00:00"), None);
    }
}
