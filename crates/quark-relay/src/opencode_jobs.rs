//! `quark-relay opencode-jobs`: on a worker host, whether OpenCode's
//! database there has a background job still running for a session, as
//! quarkd reads its own machine's database
//! ([`quark_harness::opencode::running_jobs`]), so a worker there with a
//! command moved to the background is not parked while it waits. Reads
//! a [`Request`] as JSON on stdin and prints an [`Answer`]. The database
//! is the host's own OpenCode data, from the relay's environment: the
//! request names only the session id and a time, never a path.

use std::path::Path;

use quark_harness::opencode::{running_jobs, BackgroundJobs};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The session's id.
    pub session: String,
    /// Only jobs created at or after this Unix millisecond count: the
    /// start of the current generation, so a leftover `running` row
    /// from an earlier generation does not count.
    #[serde(default)]
    pub since_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub state: BackgroundJobs,
    /// Why the database could not be told, when it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Answer `req` from the OpenCode database `db`, `None` when the host has
/// no place for one. A missing or unreadable database is
/// [`BackgroundJobs::Unknown`], never "nothing runs": a worker that has
/// run has a database, so a missing one means the place was not found.
pub fn run(req: &Request, db: Option<&Path>) -> Answer {
    let Some(db) = db else {
        return Answer {
            state: BackgroundJobs::Unknown,
            error: Some("OpenCode's data folder is not known".to_string()),
        };
    };
    let state = running_jobs(db, &req.session, req.since_ms);
    Answer {
        error: (state == BackgroundJobs::Unknown)
            .then_some("OpenCode's database could not be read".to_string()),
        state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_db(dir: &Path) -> std::path::PathBuf {
        let db = dir.join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE job (notification_id TEXT PRIMARY KEY, session_id TEXT, \
             child_session_id TEXT, kind TEXT, status TEXT, time_created INTEGER); \
             INSERT INTO job VALUES ('n1','ses_live',NULL,'shell','running',1000);",
        )
        .unwrap();
        drop(con);
        db
    }

    #[test]
    fn running_none_and_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let db = make_db(dir.path());
        let req = |since_ms: i64| Request {
            session: "ses_live".into(),
            since_ms,
        };
        assert_eq!(run(&req(1000), Some(&db)).state, BackgroundJobs::Running);
        assert_eq!(run(&req(1001), Some(&db)).state, BackgroundJobs::None);
        assert_eq!(run(&req(0), None).state, BackgroundJobs::Unknown);
        let plain = dir.path().join("plain.db");
        std::fs::write(&plain, b"not a database").unwrap();
        assert_eq!(run(&req(0), Some(&plain)).state, BackgroundJobs::Unknown);
    }
}
