//! `quark-relay opencode`: on a worker host, what OpenCode wrote in one
//! session since a cursor, as quarkd reads its own machine's OpenCode
//! database. Reads a [`Request`] as JSON on stdin and prints an [`Answer`].

use std::path::Path;

use quark_transcript::opencode::{read, Cursor, Read};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The session's id.
    pub session: String,
    #[serde(default)]
    pub cursor: Cursor,
    /// Nothing writes to the session any more, so all of it is read.
    #[serde(default)]
    pub ended: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub read: Read,
    /// Why the database could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Answer `req` from the OpenCode database `db`, `None` when the host has no
/// place for one.
pub fn run(req: &Request, db: Option<&Path>) -> Answer {
    let read = db
        .ok_or_else(|| "OpenCode's data folder is not known".to_string())
        .and_then(|db| read(db, &req.session, &req.cursor, req.ended));
    match read {
        Ok(read) => Answer { read, error: None },
        Err(e) => Answer {
            error: Some(e),
            ..Answer::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_session_on_from_a_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let mut req = Request {
            session: "ses_1".into(),
            ..Request::default()
        };
        assert!(run(&req, None).error.is_some());
        assert!(run(&req, Some(&db)).error.is_some());

        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            r#"CREATE TABLE session_v2 (id TEXT, directory TEXT);
               CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER,
                 time_created INTEGER, data TEXT);
               CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER,
                 time_created INTEGER, data TEXT);
               INSERT INTO session_message VALUES
                 ('m1', 'ses_1', 'user', 1, 1000, '{"text":"Fix it"}'),
                 ('m2', 'ses_mine', 'user', 1, 1000, '{"text":"private"}');"#,
        )
        .unwrap();
        let got = run(&req, Some(&db));
        assert_eq!(got.error, None);
        let texts: Vec<_> = got.read.entries.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["Fix it"]);
        // It crosses the link as JSON.
        let sent = serde_json::to_string(&got).unwrap();
        assert_eq!(serde_json::from_str::<Answer>(&sent).unwrap(), got);

        req.cursor = got.read.cursor;
        assert!(run(&req, Some(&db)).read.entries.is_empty());
    }
}
