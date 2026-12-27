//! `quark-relay opencode-session`: on a worker host, whether OpenCode's
//! database there holds a session with exactly an id, as quarkd reads its
//! own machine's database ([`quark_harness::opencode::session_state`]), so
//! a worker there can resume, be parked and woken like a local one. Reads
//! a [`Request`] as JSON on stdin and prints an [`Answer`]. The database
//! is the host's own OpenCode data, from the relay's environment: the
//! request names only the session id, never a path.

use std::path::Path;

use quark_harness::opencode::{session_state, well_formed_session_id, SessionState};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The session's id.
    pub session: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub state: SessionState,
    /// Why the database could not be told, when it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Answer `req` from the OpenCode database `db`, `None` when the host has
/// no place for one. A malformed id is [`SessionState::Unknown`], never
/// looked up.
pub fn run(req: &Request, db: Option<&Path>) -> Answer {
    if !well_formed_session_id(&req.session) {
        return Answer {
            state: SessionState::Unknown,
            error: Some(format!("malformed OpenCode session id: {:?}", req.session)),
        };
    }
    let Some(db) = db else {
        return Answer {
            state: SessionState::Unknown,
            error: Some("OpenCode's data folder is not known".to_string()),
        };
    };
    let state = session_state(db, &req.session);
    Answer {
        error: (state == SessionState::Unknown)
            .then_some("OpenCode's database could not be read".to_string()),
        state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_db(dir: &Path, id: &str) -> std::path::PathBuf {
        let db = dir.join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(&format!(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY); INSERT INTO session_v2 VALUES ('{id}');"
        ))
        .unwrap();
        drop(con);
        db
    }

    #[test]
    fn present_absent_and_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let db = make_db(dir.path(), "ses_known");
        let req = |session: &str| Request {
            session: session.into(),
        };
        assert_eq!(
            run(&req("ses_known"), Some(&db)).state,
            SessionState::Present
        );
        assert_eq!(
            run(&req("ses_other"), Some(&db)).state,
            SessionState::Absent
        );
        assert_eq!(
            run(&req("ses_known"), None),
            Answer {
                state: SessionState::Unknown,
                error: Some("OpenCode's data folder is not known".into()),
            }
        );
        // No database file: no session there.
        assert_eq!(
            run(&req("ses_known"), Some(&dir.path().join("absent.db"))).state,
            SessionState::Absent
        );
        // A file that is not a database cannot be told.
        let plain = dir.path().join("plain.db");
        std::fs::write(&plain, b"not a database").unwrap();
        let got = run(&req("ses_known"), Some(&plain));
        assert_eq!(got.state, SessionState::Unknown);
        assert!(got.error.is_some());
    }

    #[test]
    fn a_malformed_id_is_unknown_and_no_path_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let db = make_db(dir.path(), "ses_known");
        for session in ["", "ses", "ses_1/2", "ses_1?x", "other_1"] {
            let got = run(
                &Request {
                    session: session.into(),
                },
                Some(&db),
            );
            assert_eq!(got.state, SessionState::Unknown, "{session:?}");
            assert!(got.error.is_some());
        }
        // A caller naming a path changes nothing: the request has no
        // such field, and the host's own database is the one read.
        let parsed: Request =
            serde_json::from_str(r#"{"session":"ses_known","db":"/etc/passwd"}"#).unwrap();
        assert_eq!(run(&parsed, Some(&db)).state, SessionState::Present);
        // It crosses the link as JSON.
        let sent = serde_json::to_string(&run(
            &Request {
                session: "ses_known".into(),
            },
            Some(&db),
        ))
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Answer>(&sent).unwrap(),
            Answer {
                state: SessionState::Present,
                error: None,
            }
        );
    }
}
