//! Saying what happened when the previous run of quarkd ended badly.
//!
//! A graceful stop writes a clean marker; an update changes the
//! version in the marker. Anything else means the process ended
//! without asking: the previous start time is then known, and on
//! Linux the service's `Result` (from `systemctl --user show`, no
//! root or journal rights) says whether systemd-oomd killed it
//! (`oom-kill`), a unit was stopped (`exit-code`), or the cause
//! cannot be told. Worker scopes from PR 760 are `--collect` and
//! gone by the next start, so their kills surface only as workers
//! the supervisor restarts; those are counted from the event log
//! and named in the notice.
//!
//! The notice is written once, at startup, to
//! `<home>/startup-notice.json`, and system health shows it until
//! it is cleared. A first-ever start, a clean stop and an update
//! write none.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// The marker left by the previous run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviousRun {
    pub started_at: String,
    pub version: String,
}

/// What systemd reports about a unit, from `systemctl --user show`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitState {
    /// `Result` such as `success`, `oom-kill`, `exit-code`.
    pub result: Option<String>,
    pub exec_main_status: Option<i64>,
    pub inactive_exit_timestamp: Option<String>,
}

/// Reads unit state without root or journal access.
pub trait UnitInspector: Send + Sync {
    fn show(&self, unit: &str) -> Option<UnitState>;
}

/// No inspection (non-Linux, tests that do not care).
#[derive(Debug, Default)]
pub struct NoInspector;

impl UnitInspector for NoInspector {
    fn show(&self, _unit: &str) -> Option<UnitState> {
        None
    }
}

/// The real inspector: one time-limited `systemctl --user show`.
#[derive(Debug, Default)]
pub struct SystemctlInspector;

impl UnitInspector for SystemctlInspector {
    fn show(&self, unit: &str) -> Option<UnitState> {
        use std::io::Read;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        let mut child = Command::new("systemctl")
            .args([
                "--user",
                "show",
                unit,
                "-p",
                "Result",
                "-p",
                "ExecMainStatus",
                "-p",
                "InactiveExitTimestamp",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = child.kill();
                    return None;
                }
            }
        }
        let mut out = String::new();
        child.stdout.take()?.read_to_string(&mut out).ok()?;
        let mut state = UnitState::default();
        for line in out.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k {
                    "Result" => state.result = Some(v.to_string()),
                    "ExecMainStatus" => state.exec_main_status = v.parse().ok(),
                    "InactiveExitTimestamp" => state.inactive_exit_timestamp = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        Some(state)
    }
}

/// What the next start should say, if anything.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartupNotice {
    pub kind: NoticeKind,
    /// When the previous run started (RFC 3339).
    pub since: String,
    /// Workers the supervisor restarted after this start, by task.
    #[serde(default)]
    pub restarted: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    OomKill,
    Unexpected,
}

impl StartupNotice {
    pub fn title(&self) -> String {
        match self.kind {
            NoticeKind::OomKill => "Quark was killed for using too much memory.".to_string(),
            NoticeKind::Unexpected => "Quark stopped unexpectedly.".to_string(),
        }
    }

    pub fn summary(&self) -> String {
        let restarted = match self.restarted.len() {
            0 => "No workers needed restarting.".to_string(),
            1 => format!("1 worker was restarted: {}.", self.restarted[0]),
            n => format!("{n} workers were restarted: {}.", self.restarted.join(", ")),
        };
        match self.kind {
            NoticeKind::OomKill => format!(
                "It started at {since} and the system killed it for memory. {restarted} \
                 Running workers were not stopped by this.",
                since = self.since
            ),
            NoticeKind::Unexpected => format!(
                "It started at {since} and ended without a clean stop, and the cause could not be told. {restarted}",
                since = self.since
            ),
        }
    }

    pub fn detail(&self) -> Option<String> {
        match self.kind {
            NoticeKind::OomKill => {
                Some("systemd reported Result=oom-kill for quarkd.service".into())
            }
            NoticeKind::Unexpected => None,
        }
    }
}

fn marker_path(home: &Path) -> PathBuf {
    home.join("previous-run.json")
}

fn notice_path(home: &Path) -> PathBuf {
    home.join("startup-notice.json")
}

fn clean_path(home: &Path) -> PathBuf {
    home.join("clean-shutdown")
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write_json(path: &Path, value: &impl Serialize) {
    if let Ok(text) = serde_json::to_string(value) {
        let _ = std::fs::write(path, text);
    }
}

/// Record this run, deciding what the previous one ended as. Call
/// once at startup, before serving. `version` is the build's
/// version string; a change from the previous run is an update.
/// `unit` is the service unit name on Linux (`quarkd.service`),
/// `None` elsewhere.
pub fn begin(home: &Path, version: &str, unit: Option<&str>, inspector: &dyn UnitInspector) {
    let previous = read_json::<PreviousRun>(&marker_path(home));
    let clean = clean_path(home).exists();
    let _ = std::fs::remove_file(clean_path(home));
    if let Some(prev) = previous {
        if prev.version != version {
            // An update: not a crash.
        } else if clean {
            // A graceful stop.
        } else if let Some(unit) = unit {
            let state = inspector.show(unit);
            // Only oom-kill names a cause; every other unclean end
            // (including a missing Result) is just unexpected.
            let kind = if state.as_ref().and_then(|s| s.result.as_deref()) == Some("oom-kill") {
                Some(NoticeKind::OomKill)
            } else {
                Some(NoticeKind::Unexpected)
            };
            if let Some(kind) = kind {
                write_json(
                    &notice_path(home),
                    &StartupNotice {
                        kind,
                        since: prev.started_at,
                        restarted: Vec::new(),
                    },
                );
            }
        }
    }
    write_json(
        &marker_path(home),
        &PreviousRun {
            started_at: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .unwrap_or_default(),
            version: version.to_string(),
        },
    );
}

/// Mark the run as ending cleanly, on a graceful shutdown signal.
pub fn mark_clean(home: &Path) {
    let _ = std::fs::write(clean_path(home), "");
}

/// The notice for system health, if one was written.
pub fn read_notice(home: &Path) -> Option<StartupNotice> {
    read_json(&notice_path(home))
}

/// Clear the notice, once a person has seen it (the app does this
/// when it opens the health list; tests use it directly).
pub fn clear_notice(home: &Path) {
    let _ = std::fs::remove_file(notice_path(home));
}

/// Record workers restarted after a kill, so the notice can name
/// them. Appended once, when supervision has recovered them.
pub fn note_restarted(home: &Path, tasks: Vec<String>) {
    let Some(mut notice) = read_notice(home) else {
        return;
    };
    for t in tasks {
        if !notice.restarted.contains(&t) {
            notice.restarted.push(t);
        }
    }
    write_json(&notice_path(home), &notice);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeInspector(Mutex<HashMap<String, UnitState>>);

    impl UnitInspector for FakeInspector {
        fn show(&self, unit: &str) -> Option<UnitState> {
            self.0.lock().unwrap().get(unit).cloned()
        }
    }

    fn fake(result: Option<&str>) -> FakeInspector {
        let mut m = HashMap::new();
        m.insert(
            "quarkd.service".into(),
            UnitState {
                result: result.map(Into::into),
                exec_main_status: None,
                inactive_exit_timestamp: None,
            },
        );
        FakeInspector(Mutex::new(m))
    }

    fn seed(home: &Path, version: &str) {
        write_json(
            &marker_path(home),
            &PreviousRun {
                started_at: "2026-12-26T10:00:00Z".into(),
                version: version.into(),
            },
        );
    }

    #[test]
    fn first_start_and_clean_stop_write_no_notice() {
        let dir = tempfile::tempdir().unwrap();
        begin(
            dir.path(),
            "1.0",
            Some("quarkd.service"),
            &fake(Some("oom-kill")),
        );
        assert!(read_notice(dir.path()).is_none());
        mark_clean(dir.path());
        begin(
            dir.path(),
            "1.0",
            Some("quarkd.service"),
            &fake(Some("oom-kill")),
        );
        assert!(read_notice(dir.path()).is_none());
    }

    #[test]
    fn an_update_is_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "1.0");
        begin(
            dir.path(),
            "1.1",
            Some("quarkd.service"),
            &fake(Some("oom-kill")),
        );
        assert!(read_notice(dir.path()).is_none());
    }

    #[test]
    fn an_oom_kill_is_named() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "1.0");
        begin(
            dir.path(),
            "1.0",
            Some("quarkd.service"),
            &fake(Some("oom-kill")),
        );
        let n = read_notice(dir.path()).unwrap();
        assert_eq!(n.kind, NoticeKind::OomKill);
        assert!(n.title().contains("killed for using too much memory"));
        note_restarted(dir.path(), vec!["t1".into(), "t2".into()]);
        assert!(read_notice(dir.path())
            .unwrap()
            .summary()
            .contains("t1, t2"));
    }

    #[test]
    fn an_unknown_stop_says_only_what_is_known() {
        for result in [Some("success"), Some("exit-code"), None] {
            let dir = tempfile::tempdir().unwrap();
            seed(dir.path(), "1.0");
            begin(dir.path(), "1.0", Some("quarkd.service"), &fake(result));
            let n = read_notice(dir.path()).unwrap();
            assert_eq!(n.kind, NoticeKind::Unexpected, "{result:?}");
            assert!(n.detail().is_none());
            assert!(n.summary().contains("2026-12-26T10:00:00Z"));
            assert!(n.summary().contains("could not be told"));
        }
        // Non-Linux: no unit, no notice.
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "1.0");
        begin(dir.path(), "1.0", None, &NoInspector);
        assert!(read_notice(dir.path()).is_none());
    }
}
