//! `quark-relay opencode-server`: whether a worker screen process
//! still has its own `opencode serve --stdio` child, and whether its
//! session is claimed by another server. Reads a [`Request`] as JSON
//! on stdin and prints an [`Answer`]. Only the process table of the
//! one pid asked about and the one session id asked about are read;
//! no environment, no name pattern. The claimed decision is the
//! shared [`quark_harness::opencode::claimed`], and `now_ms` is this
//! host's clock, so a first-Gone time recorded from it compares
//! with `time_busy` in the same clock.

use serde::{Deserialize, Serialize};

pub use quark_harness::opencode::Claimed;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The worker screen process's pid, as the session backend reported it.
    pub pid: Option<u32>,
    /// The task's own recorded session id.
    pub session: Option<String>,
    /// The first moment this worker's server was known gone, in
    /// this host's clock (from an earlier answer's `now_ms`).
    pub gone_since_ms: Option<i64>,
    /// The lower anchor, in this host's clock: the host's own
    /// last-Present time, or (locally) this generation's last
    /// `busy` signal. A claim past it, but not past the first
    /// Gone, is "cannot tell".
    pub last_turn_ms: Option<i64>,
    /// The worker is already proven live elsewhere (its health
    /// says so, from the event log): answer only whether the
    /// suspended mark is still set.
    #[serde(default)]
    pub mark_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// `present`, `gone` or `unknown`. `unknown` (no pid, or the
    /// process table could not be told) is never taken as gone.
    #[serde(default)]
    pub state: quark_harness::opencode::ServerState,
    /// Whether the session is claimed by another server.
    #[serde(default)]
    pub claimed: Claimed,
    /// The session's current claim, when the database could say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_ms: Option<i64>,
    /// This host's time now, epoch ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
}

/// Answer `req` from this host's process table and OpenCode database
/// at `db` (`None` when the host has no place for one).
pub fn run(req: &Request, db: Option<&std::path::Path>) -> Answer {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64);
    let state = req
        .pid
        .map_or(quark_harness::opencode::ServerState::Unknown, |pid| {
            quark_harness::opencode::server_state(pid)
        });
    let mut answer = Answer {
        state,
        now_ms,
        ..Answer::default()
    };
    let (Some(session), Some(db)) = (&req.session, db) else {
        return answer;
    };
    if req.mark_only {
        answer.claimed = quark_harness::opencode::claimed_by_mark(db, session);
        return answer;
    }
    let (claimed, claim_ms) =
        quark_harness::opencode::claimed(db, session, req.gone_since_ms, req.last_turn_ms);
    answer.claimed = claimed;
    answer.claim_ms = claim_ms;
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_harness::opencode::ServerState;

    #[test]
    fn no_pid_is_unknown_never_gone() {
        let answer = run(&Request::default(), None);
        assert_eq!(answer.state, ServerState::Unknown);
        assert_eq!(answer.claimed, Claimed::Unknown);
        assert!(answer.now_ms.is_some());
        // This process itself has no `serve --stdio` descendant: gone,
        // not unknown, since the root is readable.
        assert_eq!(
            run(
                &Request {
                    pid: Some(std::process::id()),
                    ..Request::default()
                },
                None
            )
            .state,
            ServerState::Gone
        );
    }

    #[test]
    fn claimed_follows_the_shared_decision() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, time_busy INTEGER, time_suspended INTEGER);
             INSERT INTO session_v2 VALUES ('ses_1', 2000, 2000);",
        )
        .unwrap();
        drop(con);
        let req = |gone: Option<i64>, busy: Option<i64>| Request {
            session: Some("ses_1".into()),
            gone_since_ms: gone,
            last_turn_ms: busy,
            ..Request::default()
        };
        // Claim newer than the first-Gone time: another server.
        assert_eq!(
            run(&req(Some(1000), None), Some(&db)).claimed,
            Claimed::Live
        );
        // Claim at or before it: this worker's own turn.
        assert_eq!(
            run(&req(Some(3000), None), Some(&db)).claimed,
            Claimed::NotLive
        );
        // No first-Gone time: a claim after the last busy is only
        // "cannot tell" (busy may be missing or late).
        assert_eq!(
            run(&req(None, Some(1000)), Some(&db)).claimed,
            Claimed::Unknown
        );
        assert_eq!(
            run(&req(None, Some(1900)), Some(&db)).claimed,
            Claimed::NotLive
        );
        // No database: cannot tell.
        assert_eq!(run(&req(Some(1000), None), None).claimed, Claimed::Unknown);
    }
}
