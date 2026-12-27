//! `quark-relay opencode-settle`: settle one OpenCode session Quark
//! recorded for its own ended worker, on this host's own OpenCode
//! database, in the same way as on quarkd's machine
//! ([`quark_settle::settle_with_state`]). Reads a [`Request`] as JSON
//! on stdin and prints an [`Answer`]. The database is the host's own,
//! from the relay's environment: the request names only the session
//! id and when Quark's run of it ended, never a path.
//!
//! The relay settles one session per process, so the settle's
//! remembered claims and original models are loaded from, and saved
//! back to, a JSON file under the host's home (`.quark/settle-state.json`),
//! so a retry remembers what a previous attempt made. Without a home
//! the settle still runs, in memory only.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use quark_harness::opencode::well_formed_session_id;
use quark_settle::{SettleOutcome, SettleState};
use serde::{Deserialize, Serialize};

/// Longest one settle may run before it is reported as failed: every
/// step of the settle is itself bounded (server start, each API call,
/// the interrupt wait), and this bound keeps a stuck one from holding
/// the caller. The caller retries a failure.
pub const TIMEOUT: Duration = Duration::from_secs(240);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The session's id.
    pub session: String,
    /// When Quark's own run of the session ended, in epoch
    /// milliseconds, or `None` when that end was never recorded.
    #[serde(default)]
    pub claim_deadline_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub outcome: SettleOutcome,
    /// Why the settle did not run, when it did not (a malformed id,
    /// no database, or the bound above). The caller retries a
    /// failure, and never treats this as proof the session is fine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Answer {
    fn failed(error: impl Into<String>) -> Self {
        Answer {
            outcome: SettleOutcome::Failed,
            error: Some(error.into()),
        }
    }
}

/// Where the settle's remembered state lives on this host.
fn state_path(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| h.join(".quark").join("settle-state.json"))
}

fn load_state(path: Option<&Path>) -> SettleState {
    path.and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_state(path: Option<&Path>, state: &SettleState) {
    let Some(path) = path else { return };
    if let Ok(bytes) = serde_json::to_vec(state) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, bytes);
    }
}

/// Settle `req` from the OpenCode database `db`, `None` when the host
/// has no place for one. A malformed id is not looked up.
pub async fn run(req: &Request, db: Option<&Path>, home: Option<&Path>) -> Answer {
    run_with_timeout(req, db, home, TIMEOUT).await
}

/// [`run`] with an explicit bound, for tests.
pub async fn run_with_timeout(
    req: &Request,
    db: Option<&Path>,
    home: Option<&Path>,
    timeout: Duration,
) -> Answer {
    if !well_formed_session_id(&req.session) {
        return Answer::failed(format!("malformed OpenCode session id: {:?}", req.session));
    }
    let Some(db) = db else {
        return Answer::failed("OpenCode's data folder is not known");
    };
    let claim_deadline = req.claim_deadline_ms.and_then(|ms| {
        if ms < 0 {
            None
        } else {
            Some(SystemTime::UNIX_EPOCH + Duration::from_millis(ms as u64))
        }
    });
    let path = state_path(home);
    let mut state = load_state(path.as_deref());
    let outcome = match tokio::time::timeout(
        timeout,
        quark_settle::settle_with_state(
            db,
            &req.session,
            claim_deadline,
            &std::sync::atomic::AtomicBool::new(false),
            &mut state,
        ),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => {
            save_state(path.as_deref(), &state);
            return Answer::failed("settling the session timed out");
        }
    };
    save_state(path.as_deref(), &state);
    Answer {
        outcome,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_id_and_no_database_fail_without_looking_up() {
        let dir = tempfile::tempdir().unwrap();
        let req = Request {
            session: "ses_1/2".into(),
            claim_deadline_ms: None,
        };
        let got = futures_lite_block_on(run(&req, Some(&dir.path().join("opencode.db")), None));
        assert_eq!(got.outcome, SettleOutcome::Failed);
        assert!(got.error.is_some());
        let req = Request {
            session: "ses_known".into(),
            claim_deadline_ms: None,
        };
        let got = futures_lite_block_on(run(&req, None, None));
        assert_eq!(got.outcome, SettleOutcome::Failed);
        assert!(got.error.is_some());
    }

    #[tokio::test]
    async fn an_unmarked_session_is_skipped_and_the_state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, time_suspended INTEGER, time_busy INTEGER, model TEXT); \
             INSERT INTO session_v2 VALUES ('ses_1', NULL, NULL, NULL);",
        )
        .unwrap();
        drop(con);
        let home = dir.path().join("home");
        let got = run(
            &Request {
                session: "ses_1".into(),
                claim_deadline_ms: Some(1_000),
            },
            Some(&db),
            Some(&home),
        )
        .await;
        assert_eq!(got.outcome, SettleOutcome::Skipped);
        assert!(got.error.is_none());
        // The state file was written and loads back.
        let saved = std::fs::read(home.join(".quark").join("settle-state.json")).unwrap();
        assert_eq!(
            serde_json::from_slice::<SettleState>(&saved).unwrap(),
            SettleState::default()
        );
    }

    #[tokio::test]
    async fn a_settle_past_its_bound_is_a_failure_not_a_hang() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, time_suspended INTEGER, time_busy INTEGER, model TEXT, time_updated INTEGER); \
             CREATE TABLE session_message (session_id TEXT); \
             INSERT INTO session_v2 VALUES ('ses_1', 1000, 1500, '{\"providerID\":\"fake\",\"id\":\"test\"}', 1000);",
        )
        .unwrap();
        drop(con);
        // A marked session needs a private server; a bound of one
        // millisecond cannot wait for one, so it fails at once.
        let got = run_with_timeout(
            &Request {
                session: "ses_1".into(),
                claim_deadline_ms: Some(2_000),
            },
            Some(&db),
            None,
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(got.outcome, SettleOutcome::Failed);
        assert!(got.error.unwrap().contains("timed out"));
    }

    fn futures_lite_block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }
}
