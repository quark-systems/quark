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
//! A settle holds a `flock` on a per-session lock file under the
//! host's home (`.quark/settle-locks/<session>.lock`) for the whole
//! run, so two settle processes cannot settle one session at once,
//! and a resume can tell whether a settle still runs there after a
//! lost link or a quarkd restart: the kernel releases the lock when
//! the process ends, however it ends. The lock file is never
//! deleted, so two processes can never take each other's. The
//! settle's
//! remembered claims and original models live in
//! `.quark/settle-state.json`, written atomically (temporary file,
//! then rename) and merged under a short state lock, so a retry
//! remembers what a previous attempt made even when that attempt was
//! killed after switching the model.

use std::os::unix::io::AsRawFd;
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
/// Milliseconds; tests shorten it.
static LOCK_WAIT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(30_000);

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
    /// The session is on the settle dummy model with nothing
    /// remembered to restore it: the resume must start a new
    /// conversation instead of resuming on the dummy model.
    #[serde(default)]
    pub start_fresh: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn state_path(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| h.join(".quark").join("settle-state.json"))
}

/// An exclusive `flock` on a file that is never deleted: the
/// kernel releases it when the process ends, however it ends, so
/// a killed settle leaves the session lockable at once. The
/// descriptor is opened close-on-exec, so children of the settle
/// (the private `opencode serve`) do not inherit it and hold the
/// lock past their parent.
struct FileLock(std::fs::File);

impl Drop for FileLock {
    fn drop(&mut self) {
        // SAFETY: a plain flock on an fd this File owns.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open(path)
}

/// Take `path` exclusively, waiting up to `wait`. `None` when
/// another process holds it for the whole wait; an error when the
/// file cannot be opened at all.
fn acquire_flock(path: &Path, wait: Duration) -> std::io::Result<Option<FileLock>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = open_lock_file(path)?;
    let deadline = Instant::now() + wait;
    loop {
        // SAFETY: a plain flock on an fd this File owns.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(Some(FileLock(file)));
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EWOULDBLOCK)
            && std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN)
        {
            return Err(std::io::Error::last_os_error());
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn lock_file(home: Option<&Path>, session: &str) -> Option<PathBuf> {
    home.map(|h| {
        h.join(".quark")
            .join("settle-locks")
            .join(format!("{session}.lock"))
    })
}

fn cancel_marker(home: Option<&Path>, session: &str) -> Option<PathBuf> {
    home.map(|h| {
        h.join(".quark")
            .join("settle-locks")
            .join(format!("{session}.cancel"))
    })
}

/// Run `f` under the short lock serializing state-file reads and
/// writes. An error means the lock could not be taken: the caller
/// must not go on without it, since two writers could interleave.
fn with_state_lock<T>(
    home: Option<&Path>,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let Some(path) = home.map(|h| h.join(".quark").join("settle-state.lock")) else {
        return f();
    };
    let Some(_lock) = acquire_flock(&path, Duration::from_secs(10)).map_err(|e| e.to_string())?
    else {
        return Err("could not take the settle state lock".to_string());
    };
    f()
}

fn load_state(home: Option<&Path>) -> Result<SettleState, String> {
    with_state_lock(home, || {
        let Some(path) = state_path(home) else {
            return Ok(Default::default());
        };
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("reading the settle state {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(format!("reading the settle state {}: {e}", path.display())),
        }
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
        let mut disk: SettleState = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("reading the settle state {}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
            Err(e) => {
                return Err(format!("reading the settle state {}: {e}", path.display()));
            }
        };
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
    let _lock = match lock_file(home, &req.session) {
        Some(path) => match acquire_flock(
            &path,
            Duration::from_millis(LOCK_WAIT_MS.load(std::sync::atomic::Ordering::Relaxed)),
        ) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => {
                return Answer::failed(
                    "another settle of this session is running, or its lock could not be taken",
                )
            }
            Err(e) => return Answer::failed(format!("could not take the settle lock: {e}")),
        },
        None => None,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(marker) = cancel_marker(home, &req.session) {
        // A marker left by an earlier cancel must not stop this
        // settle: only the holder may clear it.
        let _ = std::fs::remove_file(&marker);
        let cancel = cancel.clone();
        tokio::spawn(async move {
            while !cancel.load(Ordering::SeqCst) {
                if marker.exists() {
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
    let mut state = match load_state(home) {
        Ok(state) => state,
        Err(e) => return Answer::failed(e),
    };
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
/// bounded, until it has. Before answering `clear`, take the
/// session lock (which proves no settle runs there) and restore a
/// remembered original if the session was left on the dummy model
/// by a killed settle: a resume must never start on the dummy
/// model. If that restore fails, the answer is not clear.
pub async fn cancel(req: &CancelRequest, db: Option<&Path>, home: Option<&Path>) -> CancelAnswer {
    if !well_formed_session_id(&req.session) {
        return CancelAnswer {
            cancelled: false,
            clear: false,
            start_fresh: false,
            error: Some(format!("malformed OpenCode session id: {:?}", req.session)),
        };
    }
    let Some(path) = lock_file(home, &req.session) else {
        return CancelAnswer {
            cancelled: false,
            clear: true,
            start_fresh: false,
            error: Some("no home to look for a settle lock in".to_string()),
        };
    };
    if let Some(marker) = cancel_marker(home, &req.session) {
        if let Some(parent) = marker.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&marker, b"");
    }
    let deadline = Instant::now() + CANCEL_WAIT;
    loop {
        match acquire_flock(&path, Duration::from_millis(200)) {
            Ok(Some(_lock)) => {
                // No settle holds the lock now. Restore a
                // remembered original before saying clear.
                let restored = restore_if_left_on_dummy(db, &req.session, home).await;
                return match restored {
                    Ok(RestoreVerdict::Clear) => CancelAnswer {
                        cancelled: true,
                        clear: true,
                        start_fresh: false,
                        error: None,
                    },
                    Ok(RestoreVerdict::StartFresh) => CancelAnswer {
                        cancelled: true,
                        clear: true,
                        start_fresh: true,
                        error: None,
                    },
                    Err(e) => CancelAnswer {
                        cancelled: true,
                        clear: false,
                        start_fresh: false,
                        error: Some(e),
                    },
                };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    return CancelAnswer {
                        cancelled: true,
                        clear: false,
                        start_fresh: false,
                        error: Some("the settle did not stop in time".to_string()),
                    };
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => {
                return CancelAnswer {
                    cancelled: true,
                    clear: false,
                    start_fresh: false,
                    error: Some(format!("could not take the settle lock: {e}")),
                }
            }
        }
    }
}

/// What a cancel found when it took the session lock.
enum RestoreVerdict {
    /// Clear to resume as usual.
    Clear,
    /// The session is on the dummy model with nothing remembered
    /// to restore it: start a new conversation instead.
    StartFresh,
}

/// Restore a remembered original when `session` is still on the
/// dummy model (a settle was killed after the switch). Not clear
/// only when an original is remembered for the session and it
/// cannot be confirmed as restored. With nothing remembered, a
/// session or database that is gone, or a session with no model
/// stored, the answer is clear (or start-fresh on the dummy model)
/// and the resume's own existence check decides.
async fn restore_if_left_on_dummy(
    db: Option<&Path>,
    session: &str,
    home: Option<&Path>,
) -> Result<RestoreVerdict, String> {
    let mut state = load_state(home)?;
    let Some(original) = state.originals.get(session).cloned() else {
        let on_dummy = match db.and_then(|db| quark_harness::opencode::session_model(db, session)) {
            Some(model) => model.provider == quark_settle::DUMMY_PROVIDER,
            None => false,
        };
        return Ok(if on_dummy {
            RestoreVerdict::StartFresh
        } else {
            RestoreVerdict::Clear
        });
    };
    let Some(db) = db else {
        return Err(
            "an original model is remembered but OpenCode's data folder is not known".to_string(),
        );
    };
    if quark_harness::opencode::session_state(db, session)
        == quark_harness::opencode::SessionState::Absent
    {
        // The session is gone: starting fresh is right, and the
        // remembered original is stale.
        state.originals.remove(session);
        let _ = save_session_state(home, session, &state);
        return Ok(RestoreVerdict::Clear);
    }
    let Some(current) = quark_harness::opencode::session_model(db, session) else {
        return Err(
            "an original model is remembered but the session's model could not be read".to_string(),
        );
    };
    if current.provider != quark_settle::DUMMY_PROVIDER {
        return Ok(RestoreVerdict::Clear);
    }
    // Restore on a fresh bare server, then drop the remembered
    // original only once the database shows it back.
    let restored = quark_settle::restore_original(db, session, &original).await;
    if !restored {
        return Err(format!("could not restore {session}'s model"));
    }
    state.originals.remove(session);
    let _ = save_session_state(home, session, &state);
    Ok(RestoreVerdict::Clear)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in `opencode` in the temp home, so tests that only
    /// need the binary to be found do not need a real one (the
    /// check machines have none). `find_opencode` accepts it.
    fn stub_opencode(home: &Path) {
        let bin = home.join(".opencode/bin/opencode");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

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
        stub_opencode(&home);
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
        let home = dir.path().join("home");
        stub_opencode(&home);
        let got = run_with_timeout(
            &Request {
                session: "ses_1".into(),
                claim_deadline_ms: Some(2_000),
            },
            Some(&db),
            Some(&home),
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
        stub_opencode(&home);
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
        stub_opencode(&home);
        std::fs::create_dir_all(home.join(".quark").join("settle-state.json")).unwrap();
        assert!(save_session_state(Some(&home), "ses_1", &SettleState::default()).is_err());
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
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, model TEXT); \
             INSERT INTO session_v2 VALUES ('ses_1', '{\"providerID\":\"fake\",\"id\":\"test\"}');",
        )
        .unwrap();
        drop(con);
        let got = cancel(
            &CancelRequest {
                session: "ses_1".into(),
            },
            Some(&db),
            Some(dir.path()),
        )
        .await;
        assert_eq!(
            got,
            CancelAnswer {
                cancelled: true,
                clear: true,
                start_fresh: false,
                error: None
            }
        );
        // A second lock attempt right after is free: the first
        // cancel released it, and the lock file is still there.
        assert!(dir.path().join(".quark/settle-locks/ses_1.lock").exists());
        assert!(acquire_flock(
            &dir.path().join(".quark/settle-locks/ses_1.lock"),
            Duration::from_millis(10)
        )
        .unwrap()
        .is_some());
    }

    #[test]
    fn a_held_flock_is_free_at_once_when_its_holder_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ses_1.lock");
        let first = acquire_flock(&path, Duration::from_millis(10))
            .unwrap()
            .unwrap();
        // A second holder waits and gives up while the first holds it.
        assert!(acquire_flock(&path, Duration::from_millis(100))
            .unwrap()
            .is_none());
        drop(first);
        // The kernel released it: lockable at once, file still there.
        assert!(acquire_flock(&path, Duration::from_millis(10))
            .unwrap()
            .is_some());
        assert!(path.exists());
    }

    #[tokio::test]
    async fn an_old_cancel_marker_does_not_cancel_a_new_settle() {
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
        stub_opencode(&home);
        let marker = home.join(".quark/settle-locks/ses_1.cancel");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, b"").unwrap();
        let got = run(
            &Request {
                session: "ses_1".into(),
                claim_deadline_ms: Some(1_000),
            },
            Some(&db),
            Some(&home),
        )
        .await;
        // The marker was cleared when the settle took the lock, so
        // the unmarked session is skipped, not cancelled.
        assert_eq!(got.outcome, SettleOutcome::Skipped);
    }

    #[tokio::test]
    async fn cancel_is_clear_when_the_session_or_model_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, model TEXT); \
             INSERT INTO session_v2 VALUES ('ses_nomodel', NULL);",
        )
        .unwrap();
        drop(con);
        let home = dir.path().join("home");
        for (session, database) in [
            ("ses_absent", Some(db.as_path())),
            ("ses_nomodel", Some(db.as_path())),
            ("ses_absent", None),
        ] {
            let got = cancel(
                &CancelRequest {
                    session: session.into(),
                },
                database,
                Some(&home),
            )
            .await;
            assert!(got.clear, "{session} db={database:?}: {got:?}");
        }
    }

    #[tokio::test]
    async fn two_settles_started_together_only_one_runs() {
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
        let home = dir.path().join("home");
        stub_opencode(&home);
        LOCK_WAIT_MS.store(200, std::sync::atomic::Ordering::Relaxed);
        let req = || Request {
            session: "ses_1".into(),
            claim_deadline_ms: Some(2_000),
        };
        let req_a = req();
        let req_b = req();
        let (first, second) = tokio::join!(
            run_with_timeout(&req_a, Some(&db), Some(&home), Duration::from_secs(5)),
            run_with_timeout(&req_b, Some(&db), Some(&home), Duration::from_secs(5)),
        );
        LOCK_WAIT_MS.store(30_000, std::sync::atomic::Ordering::Relaxed);
        let lock_errors = [&first, &second]
            .iter()
            .filter(|a| {
                a.error
                    .as_deref()
                    .is_some_and(|e| e.contains("another settle"))
            })
            .count();
        assert_eq!(
            lock_errors, 1,
            "exactly one settle must be turned away: {first:?} / {second:?}"
        );
    }

    #[tokio::test]
    async fn a_broken_state_file_is_not_overwritten_and_cancel_is_not_clear() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, model TEXT); \
             INSERT INTO session_v2 VALUES ('ses_1', '{\"providerID\":\"fake\",\"id\":\"test\"}');",
        )
        .unwrap();
        drop(con);
        let home = dir.path().join("home");
        stub_opencode(&home);
        std::fs::create_dir_all(home.join(".quark")).unwrap();
        std::fs::write(home.join(".quark").join("settle-state.json"), b"not json").unwrap();
        // A settle does not go on over a state file it cannot read.
        let got = run(
            &Request {
                session: "ses_1".into(),
                claim_deadline_ms: Some(1_000),
            },
            Some(&db),
            Some(&home),
        )
        .await;
        assert_eq!(got.outcome, SettleOutcome::Failed);
        assert_eq!(
            std::fs::read(home.join(".quark").join("settle-state.json")).unwrap(),
            b"not json"
        );
        // And a cancel that cannot read it must not answer clear.
        let got = cancel(
            &CancelRequest {
                session: "ses_1".into(),
            },
            Some(&db),
            Some(&home),
        )
        .await;
        assert!(!got.clear, "{got:?}");
    }

    fn futures_lite_block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }
}
