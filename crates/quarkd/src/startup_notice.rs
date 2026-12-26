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

/// The file `ExecStopPost` in the documented unit writes before a
/// restart, with systemd's `$SERVICE_RESULT` (`oom-kill`, `exit-code`,
/// `success`, ...). `systemctl show` cannot be trusted for this: the
/// Result is reset when the service starts again, so a kill that was
/// reported at exit reads as `success` from inside the new run. The
/// file survives the restart; where the unit does not write it,
/// only an unexpected stop is said.
fn stop_result_path(home: &Path) -> PathBuf {
    home.join("last-stop-result")
}

/// How long a notice stays once written, then it ends by itself.
pub const NOTICE_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// What the next start should say, if anything.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartupNotice {
    pub kind: NoticeKind,
    /// When the previous run started (RFC 3339).
    pub since: String,
    /// Workers the supervisor restarted after this start, by task.
    #[serde(default)]
    pub restarted: Vec<String>,
    /// When the notice was written (RFC 3339); it ends after
    /// [`NOTICE_TTL`].
    #[serde(default)]
    pub written_at: String,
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
        // Say nothing about workers until recovery has actually
        // restarted some and named them.
        let restarted = match self.restarted.len() {
            0 => String::new(),
            1 => format!(" 1 worker was restarted: {}.", self.restarted[0]),
            n => format!(
                " {n} workers were restarted: {}.",
                self.restarted.join(", ")
            ),
        };
        match self.kind {
            NoticeKind::OomKill => format!(
                "It started at {since} and the system killed it for memory.{restarted}",
                since = self.since
            ),
            NoticeKind::Unexpected => format!(
                "It started at {since} and ended without a clean stop, and the cause could not be told.{restarted}",
                since = self.since
            ),
        }
    }

    pub fn detail(&self) -> Option<String> {
        match self.kind {
            NoticeKind::OomKill => {
                Some("the service recorded Result=oom-kill when it stopped".into())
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
/// The cause comes from the `ExecStopPost` file, not from
/// `systemctl show`, whose Result resets on restart.
pub fn begin(home: &Path, version: &str) {
    let previous = read_json::<PreviousRun>(&marker_path(home));
    let clean = clean_path(home).exists();
    let _ = std::fs::remove_file(clean_path(home));
    let stop_result = std::fs::read_to_string(stop_result_path(home))
        .ok()
        .map(|s| s.trim().to_string());
    let _ = std::fs::remove_file(stop_result_path(home));
    if let Some(prev) = previous {
        if prev.version != version {
            // An update: not a crash.
        } else if clean {
            // A graceful stop.
        } else {
            // Only an oom-kill recorded at stop time names a cause;
            // every other unclean end is just unexpected.
            let kind = if stop_result.as_deref() == Some("oom-kill") {
                NoticeKind::OomKill
            } else {
                NoticeKind::Unexpected
            };
            write_json(
                &notice_path(home),
                &StartupNotice {
                    kind,
                    since: prev.started_at,
                    restarted: Vec::new(),
                    written_at: OffsetDateTime::now_utc()
                        .format(&Rfc3339)
                        .unwrap_or_default(),
                },
            );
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
    let notice = read_json::<StartupNotice>(&notice_path(home))?;
    let written = OffsetDateTime::parse(&notice.written_at, &Rfc3339).ok()?;
    if OffsetDateTime::now_utc() - written >= time::Duration::try_from(NOTICE_TTL).ok()? {
        clear_notice(home);
        return None;
    }
    Some(notice)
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

    fn seed(home: &Path, version: &str) {
        write_json(
            &marker_path(home),
            &PreviousRun {
                started_at: "2026-12-26T10:00:00Z".into(),
                version: version.into(),
            },
        );
    }

    fn stop_result(home: &Path, result: &str) {
        std::fs::write(stop_result_path(home), result).unwrap();
    }

    #[test]
    fn first_start_and_clean_stop_write_no_notice() {
        let dir = tempfile::tempdir().unwrap();
        begin(dir.path(), "1.0");
        assert!(read_notice(dir.path()).is_none());
        mark_clean(dir.path());
        stop_result(dir.path(), "success");
        begin(dir.path(), "1.0");
        assert!(read_notice(dir.path()).is_none());
    }

    #[test]
    fn an_update_is_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "1.0");
        stop_result(dir.path(), "oom-kill");
        begin(dir.path(), "1.1");
        assert!(read_notice(dir.path()).is_none());
    }

    #[test]
    fn a_recorded_oom_kill_is_named_and_says_nothing_about_workers_yet() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "1.0");
        stop_result(dir.path(), "oom-kill");
        begin(dir.path(), "1.0");
        let n = read_notice(dir.path()).unwrap();
        assert_eq!(n.kind, NoticeKind::OomKill);
        assert!(n.title().contains("killed for using too much memory"));
        assert!(!n.summary().contains("restarted"), "{}", n.summary());
        note_restarted(dir.path(), vec!["t1".into(), "t2".into()]);
        assert!(read_notice(dir.path())
            .unwrap()
            .summary()
            .contains("2 workers were restarted: t1, t2"));
    }

    #[test]
    fn without_a_recorded_result_only_an_unexpected_stop_is_said() {
        for result in [None, Some("success"), Some("exit-code")] {
            let dir = tempfile::tempdir().unwrap();
            seed(dir.path(), "1.0");
            if let Some(r) = result {
                stop_result(dir.path(), r);
            }
            begin(dir.path(), "1.0");
            let n = read_notice(dir.path()).unwrap();
            assert_eq!(n.kind, NoticeKind::Unexpected, "{result:?}");
            assert!(n.detail().is_none());
            assert!(n.summary().contains("2026-12-26T10:00:00Z"));
            assert!(n.summary().contains("could not be told"));
        }
    }

    #[test]
    fn files_are_untouched_until_begin_runs() {
        // A second start that fails to bind never reaches begin(),
        // so the running one's marker, clean flag, stop result and
        // notice stay exactly as they were.
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "1.0");
        mark_clean(dir.path());
        stop_result(dir.path(), "oom-kill");
        let before = (
            std::fs::read_to_string(marker_path(dir.path())).unwrap(),
            std::fs::read_to_string(clean_path(dir.path())).unwrap(),
            std::fs::read_to_string(stop_result_path(dir.path())).unwrap(),
        );
        assert_eq!(
            before.0,
            serde_json::to_string(&PreviousRun {
                started_at: "2026-12-26T10:00:00Z".into(),
                version: "1.0".into()
            })
            .unwrap()
        );
        assert!(read_notice(dir.path()).is_none());
        // (Reading the marker files is not writing them.)
        assert_eq!(
            std::fs::read_to_string(marker_path(dir.path())).unwrap(),
            before.0
        );
        assert!(clean_path(dir.path()).exists());
        assert_eq!(
            std::fs::read_to_string(stop_result_path(dir.path())).unwrap(),
            before.2
        );
    }

    #[test]
    fn a_notice_ends_by_itself_after_a_day_and_can_be_cleared() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "1.0");
        stop_result(dir.path(), "oom-kill");
        begin(dir.path(), "1.0");
        assert!(read_notice(dir.path()).is_some());
        clear_notice(dir.path());
        assert!(read_notice(dir.path()).is_none());
        // Written two days ago: expired on read.
        begin(dir.path(), "1.0");
        write_json(
            &notice_path(dir.path()),
            &StartupNotice {
                kind: NoticeKind::OomKill,
                since: "2026-12-24T10:00:00Z".into(),
                restarted: Vec::new(),
                written_at: "2026-12-24T10:00:00Z".into(),
            },
        );
        assert!(read_notice(dir.path()).is_none());
    }
}
