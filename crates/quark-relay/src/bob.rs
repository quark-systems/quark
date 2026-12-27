//! `quark-relay bob`: on a worker host, what IBM Bob wrote for a worker's
//! folder since a cursor, as quarkd reads its own machine's Bob database.
//! Bob keeps its conversations in a database, so there is no log for quarkd
//! to read through the host. Reads a [`Request`] as JSON on stdin and prints
//! an [`Answer`].

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use quark_transcript::bob_db::{has_task, task_messages, BobCursor, TaskMessage};
use serde::{Deserialize, Serialize};

/// Most bytes of messages one answer carries, beyond its first message; the
/// next request reads on from there.
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Request {
    /// The worker's folder.
    pub cwd: PathBuf,
    /// Only tasks started at or after this many milliseconds since the Unix
    /// epoch count: when the worker's task took the folder.
    #[serde(default)]
    pub since_ms: Option<u64>,
    #[serde(default)]
    pub cursor: BobCursor,
    /// Most messages to return; with none, only [`Answer::found`] is asked.
    #[serde(default)]
    pub limit: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// Whether Bob has a conversation to continue in the folder.
    pub found: bool,
    #[serde(default)]
    pub messages: Vec<TaskMessage>,
    /// Why the database could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Answer `req` from Bob's database under `home`.
pub fn run(req: &Request, home: &Path) -> Answer {
    let db = home.join(".bob").join("db").join("bob.db");
    let since = req
        .since_ms
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms));
    let mut answer = Answer {
        found: has_task(&db, &req.cwd, since),
        ..Default::default()
    };
    if req.limit == 0 {
        return answer;
    }
    match task_messages(&db, &req.cwd, since, &req.cursor, req.limit) {
        Ok(rows) => {
            let mut bytes = 0;
            answer.messages = rows
                .into_iter()
                .enumerate()
                .take_while(|(i, m)| {
                    bytes += m.data.len();
                    *i == 0 || bytes <= MAX_BYTES
                })
                .map(|(_, m)| m)
                .collect();
        }
        Err(e) => answer.error = Some(e),
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_folders_conversation_on_from_a_cursor() {
        let home = tempfile::tempdir().unwrap();
        let mut req = Request {
            cwd: "/w/t1".into(),
            limit: 10,
            ..Default::default()
        };
        // No Bob here yet.
        assert_eq!(run(&req, home.path()), Answer::default());

        let dir = home.path().join(".bob/db");
        std::fs::create_dir_all(&dir).unwrap();
        let con = rusqlite::Connection::open(dir.join("bob.db")).unwrap();
        con.execute_batch(
            "CREATE TABLE tasks (id TEXT, project_id TEXT, created_at INTEGER);
             CREATE TABLE messages (id TEXT, task_id TEXT, created_at INTEGER, data TEXT);
             INSERT INTO tasks VALUES ('a', 'file:/w/t1', 1000), ('b', 'file:/w/t2', 1000);
             INSERT INTO messages VALUES
               ('m1', 'a', 1001, '{\"n\":1}'), ('m2', 'a', 1002, '{\"n\":2}'),
               ('m3', 'b', 1003, '{\"n\":3}');",
        )
        .unwrap();
        drop(con);
        let got = run(&req, home.path());
        assert!(got.found);
        let ids = |a: &Answer| a.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&got), ["m1", "m2"]);
        // It crosses the link as JSON.
        let sent = serde_json::to_string(&got).unwrap();
        assert_eq!(serde_json::from_str::<Answer>(&sent).unwrap(), got);

        req.cursor = req.cursor.after(&got.messages[..1]);
        assert_eq!(ids(&run(&req, home.path())), ["m2"]);
        // An earlier occupant's task is not this worker's.
        req.since_ms = Some(2000);
        assert_eq!(run(&req, home.path()), Answer::default());
    }
}
