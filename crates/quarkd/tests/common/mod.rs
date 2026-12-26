//! Shared test setup.

use std::path::Path;
use std::time::Duration;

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
}
