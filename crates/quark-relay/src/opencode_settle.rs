//! `quark-relay opencode-settle`: settle one OpenCode session Quark
//! recorded for its own ended worker, on this host's own OpenCode
//! database, in the same way as on quarkd's machine
//! ([`quark_settle::settle_with_state`]). Reads a [`Request`] as JSON
//! on stdin and prints an [`Answer`]. The database is the host's own,
//! from the relay's environment: the request names only the session
//! id and when Quark's run of it ended, never a path.
//!
//! `quark-relay opencode-settle-cancel` asks a running settle of one
//! session to stop cleanly and waits, bounded, until it has: it
//! writes a cancel file in the settle's lock, which the settle
//! watches, and the settle interrupts its run, switches the model
//! back and ends its server before releasing the lock.
//!
//! A settle holds a per-session lock directory under the host's home
//! (`.quark/settle-locks/<session>.lock/`) for the whole run, so two
//! settle processes cannot settle one session at once, and a resume
//! can tell whether a settle still runs there after a lost link or a
//! quarkd restart: the lock goes away when the process does (a lock
//! whose process is gone is stale and is removed). The settle's
//! remembered claims and original models live in
//! `.quark/settle-state.json`, written atomically (temporary file,
//! then rename) and merged under a short state lock, so a retry
//! remembers what a previous attempt made even when that attempt was
//! killed after switching the model.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use quark_harness::opencode::well_formed_session_id;
use quark_settle::{find_opencode, SettleOutcome, SettleState};
use serde::{Deserialize, Serialize};

/// Longest one settle may run before it is reported as failed: every
/// step of the settle is itself bounded (server start, each API call,
/// the interrupt wait), and this bound keeps a stuck one from holding
/// the caller. The caller retries a failure.
pub const TIMEOUT: Duration = Duration::from_secs(240);
/// Longest a cancel waits for a settle's lock to go away.
pub const CANCEL_WAIT: Duration = Duration::from_secs(180);
/// Longest to wait for another settle's lock before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// A lock older than this (with no live process behind it) is stale.
const LOCK_STALE: Duration = Duration::from_secs(300);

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
    /// no database, no `opencode`, or the bound above). The caller
    /// retries a failure, and never treats this as proof the
    /// session is fine.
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CancelRequest {
    /// The session whose settle is to stop.
    pub session: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CancelAnswer {
    /// A settle was running and was asked to stop.
    #[serde(default)]
    pub cancelled: bool,
    /// No settle of the session runs there any more: the lock is
    /// gone, so a resume may start beside nothing.
    #[serde(default)]
    pub clear: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn locks_dir(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| h.join(".quark").join("settle-locks"))
}

fn lock_dir(home: Option<&Path>, session: &str) -> Option<PathBuf> {
    locks_dir(home).map(|d| d.join(format!("{session}.lock")))
}

fn state_path(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| h.join(".quark").join("settle-state.json"))
}

/// Whether `pid` still runs. `/proc` on Linux; without it, assume
/// alive and let the age check decide.
fn pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

/// A lock whose process is gone, or that is older than a settle
/// could run, is stale and may be taken.
fn lock_stale(dir: &Path) -> bool {
    let Some(pid) = std::fs::read_to_string(dir.join("pid"))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return false;
    };
    if !pid_alive(pid) {
        return true;
    }
    std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > LOCK_STALE)
}

/// The per-session lock, held by [`run`] for the whole settle and
/// released when the process ends (normally, by dropping this; after
/// a kill, by the stale check above).
struct SessionLock {
    dir: PathBuf,
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn acquire_lock(dir: &Path) -> Option<SessionLock> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match std::fs::create_dir(dir) {
            Ok(()) => {
                let _ = std::fs::write(dir.join("pid"), std::process::id().to_string());
                return Some(SessionLock {
                    dir: dir.to_path_buf(),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if lock_stale(dir) {
                    let _ = std::fs::remove_dir_all(dir);
                    continue;
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

/// Acquire the short lock serializing state-file reads and writes.
fn with_state_lock<T>(home: Option<&Path>, f: impl FnOnce() -> T) -> T {
    let Some(dir) = home.map(|h| h.join(".quark").join("settle-state.lock")) else {
        return f();
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                let _ = std::fs::write(dir.join("pid"), std::process::id().to_string());
                let out = f();
                let _ = std::fs::remove_dir_all(&dir);
                return out;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if lock_stale(&dir) || Instant::now() >= deadline {
                    let _ = std::fs::remove_dir_all(&dir);
                    continue;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return f(),
        }
    }
}

fn load_state(home: Option<&Path>) -> SettleState {
    with_state_lock(home, || {
        state_path(home)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    })
}

/// Save `state`'s entries for `session` only, merging into whatever
/// is on disk, atomically (temporary file, then rename). An error
/// means the original was not saved: the caller must not switch.
fn save_session_state(
    home: Option<&Path>,
    session: &str,
    state: &SettleState,
) -> Result<(), String> {
    with_state_lock(home, || {
        let Some(path) = state_path(home) else {
            return Err("no home to save the settle state in".to_string());
        };
        let mut disk: SettleState = state_path(home)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        match state.claims.get(session) {
            Some(claim) => {
                disk.claims.insert(session.to_string(), *claim);
            }
            None => {
                disk.claims.remove(session);
            }
        }
        match state.originals.get(session) {
            Some(model) => {
                disk.originals.insert(session.to_string(), model.clone());
            }
            None => {
                disk.originals.remove(session);
            }
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec(&disk).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    })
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
    if find_opencode(home).is_none() {
        return Answer::failed(
            "opencode not found on PATH or in $HOME/.opencode/bin or $HOME/.local/bin; cannot settle the session",
        );
    }
    // Without a home there is no lock to hold: the settle runs
    // in memory only, as before.
    let lock = match lock_dir(home, &req.session) {
        Some(dir) => match acquire_lock(&dir) {
            Some(lock) => Some(lock),
            None => {
                return Answer::failed(
                    "another settle of this session is running, or its lock could not be taken",
                )
            }
        },
        None => None,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(lock) = &lock {
        let cancel = cancel.clone();
        let lock_dir = lock.dir.clone();
        tokio::spawn(async move {
            while !cancel.load(Ordering::SeqCst) {
                if lock_dir.join("cancel").exists() {
                    cancel.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
    let claim_deadline = req.claim_deadline_ms.and_then(|ms| {
        if ms < 0 {
            None
        } else {
            Some(SystemTime::UNIX_EPOCH + Duration::from_millis(ms as u64))
        }
    });
    let mut state = load_state(home);
    let session = req.session.clone();
    let mut persist = |state: &SettleState| save_session_state(home, &session, state);
    let outcome = match tokio::time::timeout(
        timeout,
        quark_settle::settle_with_state(
            db,
            &req.session,
            claim_deadline,
            &cancel,
            &mut state,
            &mut persist,
        ),
    )
    .await
    {
        Ok(outcome) => {
            // Save whatever the settle remembered (a skipped or
            // live session may still have left a claim behind);
            // the switch-back path already saved the original.
            let _ = save_session_state(home, &session, &state);
            outcome
        }
        Err(_) => {
            // The future was dropped mid-settle; the original, if
            // one was switched to, was saved before the switch.
            return Answer::failed("settling the session timed out");
        }
    };
    Answer {
        outcome,
        error: None,
    }
}

/// Ask a running settle of `session` to stop cleanly and wait,
/// bounded, until its lock is gone. No lock means no settle runs
/// there, and the session is clear to resume.
pub async fn cancel(req: &CancelRequest, home: Option<&Path>) -> CancelAnswer {
    if !well_formed_session_id(&req.session) {
        return CancelAnswer {
            cancelled: false,
            clear: false,
            error: Some(format!("malformed OpenCode session id: {:?}", req.session)),
        };
    }
    let Some(dir) = lock_dir(home, &req.session) else {
        return CancelAnswer {
            cancelled: false,
            clear: true,
            error: Some("no home to look for a settle lock in".to_string()),
        };
    };
    if !dir.exists() {
        return CancelAnswer {
            cancelled: false,
            clear: true,
            error: None,
        };
    }
    if lock_stale(&dir) {
        let _ = std::fs::remove_dir_all(&dir);
        return CancelAnswer {
            cancelled: false,
            clear: true,
            error: None,
        };
    }
    let _ = std::fs::write(dir.join("cancel"), b"");
    let deadline = Instant::now() + CANCEL_WAIT;
    while Instant::now() < deadline {
        if !dir.exists() {
            return CancelAnswer {
                cancelled: true,
                clear: true,
                error: None,
            };
        }
        if lock_stale(&dir) {
            let _ = std::fs::remove_dir_all(&dir);
            return CancelAnswer {
                cancelled: true,
                clear: true,
                error: None,
            };
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    CancelAnswer {
        cancelled: true,
        clear: false,
        error: Some("the settle did not stop in time".to_string()),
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

    #[tokio::test]
    async fn a_session_on_the_dummy_model_with_nothing_remembered_is_not_switched() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, time_suspended INTEGER, time_busy INTEGER, model TEXT, time_updated INTEGER); \
             CREATE TABLE session_message (session_id TEXT); \
             INSERT INTO session_v2 VALUES ('ses_1', 1000, 1500, '{\"providerID\":\"quark-settle\",\"id\":\"dummy\"}', 1000);",
        )
        .unwrap();
        drop(con);
        let home = dir.path().join("home");
        let got = run(
            &Request {
                session: "ses_1".into(),
                claim_deadline_ms: Some(2_000),
            },
            Some(&db),
            Some(&home),
        )
        .await;
        assert_eq!(got.outcome, SettleOutcome::Failed);
        // Still on the dummy model, untouched: no switch happened.
        let con = rusqlite::Connection::open(&db).unwrap();
        let model: String = con
            .query_row("SELECT model FROM session_v2 WHERE id = 'ses_1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(model, r#"{"providerID":"quark-settle","id":"dummy"}"#);
    }

    #[tokio::test]
    async fn an_unwritable_state_file_stops_the_switch() {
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
        // The state file's path is a directory, so the atomic
        // rename onto it must fail: saving the original must fail,
        // and the model must not move.
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".quark").join("settle-state.json")).unwrap();
        let got = run(
            &Request {
                session: "ses_1".into(),
                claim_deadline_ms: Some(2_000),
            },
            Some(&db),
            Some(&home),
        )
        .await;
        assert_eq!(got.outcome, SettleOutcome::Failed);
        let con = rusqlite::Connection::open(&db).unwrap();
        let model: String = con
            .query_row("SELECT model FROM session_v2 WHERE id = 'ses_1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(model, r#"{"providerID":"fake","id":"test"}"#);
    }

    #[tokio::test]
    async fn cancel_with_no_lock_is_clear() {
        let dir = tempfile::tempdir().unwrap();
        let got = cancel(
            &CancelRequest {
                session: "ses_1".into(),
            },
            Some(dir.path()),
        )
        .await;
        assert_eq!(
            got,
            CancelAnswer {
                cancelled: false,
                clear: true,
                error: None
            }
        );
    }

    fn futures_lite_block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }
}
