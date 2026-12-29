//! Which OpenCode sessions get settled when a worker ends, with a
//! fake settle behind the trait: the settle itself (mark, live watch,
//! providers) is covered by the unit tests and the isolated-home
//! reproduction; here the supervisor decides, in the background.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::{eventually, Env, GitWorktrees, NativeOnly};
use quark_core::worktree::{ProviderStatus, Worktree, WorktreeProvider, WorktreeRequest};
use quark_core::{CoreError, ProjectId, Result, SessionBackend, TaskId};
use quark_sessions::pty::PtySupervisor;
use quark_supervisor::{
    opencode_settle::SettleOutcome, Conversations, HostOpencodeSettle, HostPlace, OpencodeSettle,
    Supervisor, WorkerHosts, WorkerUrls,
};

struct AlwaysConversations;

impl Conversations for AlwaysConversations {
    fn exists(
        &self,
        _manifest: &quark_core::harness::HarnessManifest,
        _cwd: &std::path::Path,
        _env: &std::collections::BTreeMap<String, String>,
        _since: Option<std::time::SystemTime>,
    ) -> bool {
        true
    }
    fn session_exists(
        &self,
        _manifest: &quark_core::harness::HarnessManifest,
        _session: &str,
    ) -> bool {
        true
    }
}

fn ids(task: &str) -> (ProjectId, TaskId) {
    (ProjectId::from("p"), TaskId::from(task))
}

struct RecordingSettle(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl OpencodeSettle for RecordingSettle {
    async fn settle(
        &self,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.lock().unwrap().push(session.to_string());
        SettleOutcome::Settled
    }
}

async fn settle_sup(env: &Env) -> (Supervisor, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    (sup, calls)
}

fn oc_request(env: &Env, task: &str) -> quark_supervisor::SpawnRequest {
    let mut req = env.request(task);
    req.assignment.harness = "oc".into();
    req
}

fn agent_session(sup: &Supervisor, p: &ProjectId, t: &TaskId) -> String {
    sup.task(p, t)
        .unwrap()
        .1
        .current
        .unwrap()
        .agent_session
        .expect("oc generation has a session id")
}

#[tokio::test]
async fn a_finished_worker_is_settled() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "finish", None).await.unwrap();
    eventually("settled", async || {
        sup.tick().await.unwrap();
        calls.lock().unwrap().contains(&session)
    })
    .await;
}

fn write_opencode_db(db: &std::path::Path, parent: &str, child_newest: i64, child_suspended: bool) {
    if let Ok(con) = rusqlite::Connection::open(db) {
        let _ = con.execute_batch(
            "DROP TABLE IF EXISTS session_v2; CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, parent_id TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_busy INTEGER, model TEXT, time_suspended INTEGER);",
        );
    }
    let con = rusqlite::Connection::open(db).unwrap();
    con.execute(
        "INSERT INTO session_v2 VALUES (?1, '/w', NULL, 1, ?2, ?2, NULL, NULL)",
        rusqlite::params![parent, child_newest],
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_v2 VALUES ('ses_child', '/w', ?1, 2, ?2, ?2, NULL, ?3)",
        rusqlite::params![
            parent,
            child_newest,
            child_suspended.then_some(child_newest)
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn a_worktree_with_a_moving_subagent_tree_is_not_given_back() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_settle(Arc::new(RecordingSettle(calls)));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // The child is still running after the end: rows newer than it,
    // with an open turn.
    write_opencode_db(&db, &session, now_ms + 1000, true);
    assert!(matches!(
        sup.teardown(&p, &t).await,
        Ok(quark_core::worktree::ReturnOutcome::Kept { .. })
    ));
}

/// A finished worker whose tree still moves, set up for a
/// discard: returns the supervisor and the session, with the
/// generation exited and the tree's rows newer than the end.
async fn ended_moving_tree(
    env: &Env,
) -> (Supervisor, ProjectId, TaskId, String, std::path::PathBuf) {
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_settle(Arc::new(RecordingSettle(calls)));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    write_opencode_db(&db, &session, now_ms + 1000, true);
    (sup, p, t, session, db)
}

fn assert_discard_refused(
    result: Result<quark_core::worktree::ReturnOutcome, quark_core::CoreError>,
) {
    let err = result.expect_err("discard went through while the tree moves");
    assert!(
        err.to_string()
            .contains("an OpenCode session is still running in its worktree"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn a_discard_of_a_moving_tree_is_refused_without_a_prior_look() {
    let env = Env::new();
    let (sup, p, t, session, db) = ended_moving_tree(&env).await;
    // No normal-path look first: the discard must be refused,
    // not panic on the gate's missing entry.
    assert_discard_refused(sup.discard_teardown(&p, &t).await);
    assert_discard_refused(sup.discard_teardown(&p, &t).await);
    // The gate's lock was not poisoned: another task goes back.
    let (p2, t2) = ids("t2");
    sup.spawn(oc_request(&env, "t2")).await.unwrap();
    sup.cancel(&p2, &t2).await.unwrap();
    eventually("second generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    assert_eq!(
        sup.teardown(&p2, &t2).await.unwrap(),
        quark_core::worktree::ReturnOutcome::Returned
    );
    // The tree goes quiet: the discard goes through.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    write_opencode_db(&db, &session, now_ms - 10_000, false);
    assert_eq!(
        sup.discard_teardown(&p, &t).await.unwrap(),
        quark_core::worktree::ReturnOutcome::Returned
    );
}

#[tokio::test]
async fn a_discard_of_a_moving_tree_is_refused_after_a_normal_look() {
    let env = Env::new();
    let (sup, p, t, session, db) = ended_moving_tree(&env).await;
    // The normal path looks first and keeps the worktree.
    assert!(matches!(
        sup.teardown(&p, &t).await,
        Ok(quark_core::worktree::ReturnOutcome::Kept { .. })
    ));
    // The tree moves again: the discard is refused, and the
    // earlier entry (its quiet time) is kept.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    write_opencode_db(&db, &session, now_ms + 5000, true);
    assert_discard_refused(sup.discard_teardown(&p, &t).await);
    assert_discard_refused(sup.discard_teardown(&p, &t).await);
    // The tree goes quiet: the discard goes through.
    write_opencode_db(&db, &session, now_ms - 10_000, false);
    assert_eq!(
        sup.discard_teardown(&p, &t).await.unwrap(),
        quark_core::worktree::ReturnOutcome::Returned
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReturnMode {
    Returned,
    Kept,
    Fail,
}

/// Worktree provider whose `return_worktree` answers by `mode`,
/// counting how many worktrees were taken.
struct ModeWorktrees {
    inner: Arc<GitWorktrees>,
    mode: Arc<Mutex<ReturnMode>>,
    gets: Arc<Mutex<usize>>,
}

#[async_trait]
impl WorktreeProvider for ModeWorktrees {
    async fn get(&self, request: &WorktreeRequest) -> Result<Worktree> {
        *self.gets.lock().unwrap() += 1;
        self.inner.get(request).await
    }
    async fn return_worktree(&self, _wt: &Worktree) -> Result<quark_core::worktree::ReturnOutcome> {
        let mode = *self.mode.lock().unwrap();
        match mode {
            // Back in the pool: the next `get` hands the same
            // worktree back, as the pool does.
            ReturnMode::Returned => Ok(quark_core::worktree::ReturnOutcome::Returned),
            ReturnMode::Kept => Ok(quark_core::worktree::ReturnOutcome::Kept {
                work: quark_core::worktree::LandedWork {
                    uncommitted: true,
                    unpushed_commits: 0,
                },
            }),
            ReturnMode::Fail => Err(CoreError::Backend("provider refused the return".into())),
        }
    }
    async fn return_merged(&self, wt: &Worktree) -> Result<quark_core::worktree::ReturnOutcome> {
        self.inner.return_merged(wt).await
    }
    async fn discard_worktree(&self, wt: &Worktree) -> Result<quark_core::worktree::ReturnOutcome> {
        self.inner.discard_worktree(wt).await
    }
    async fn lease(&self, request: &WorktreeRequest, owner: &str) -> Result<Worktree> {
        self.inner.lease(request, owner).await
    }
    async fn status(&self) -> Result<ProviderStatus> {
        self.inner.status().await
    }
}

async fn live_start_sup(
    env: &Env,
    mode: ReturnMode,
) -> (
    Supervisor,
    Arc<Mutex<ReturnMode>>,
    Arc<Mutex<usize>>,
    std::path::PathBuf,
) {
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    let mode = Arc::new(Mutex::new(mode));
    let gets = Arc::new(Mutex::new(0usize));
    let provider = Arc::new(ModeWorktrees {
        inner: env.worktrees.clone(),
        mode: mode.clone(),
        gets: gets.clone(),
    });
    let sup = Supervisor::open(
        env.log(),
        env.manifests.clone(),
        provider,
        Arc::new(PtySupervisor::new()),
        Arc::new(NativeOnly),
        config,
    )
    .await
    .unwrap();
    (sup, mode, gets, db)
}

fn seed_live_folder(db: &std::path::Path, directory: &std::path::Path) {
    let con = rusqlite::Connection::open(db).unwrap();
    con.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, directory TEXT NOT NULL, \
         time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_busy INTEGER, \
         model TEXT, time_suspended INTEGER);",
    )
    .unwrap();
    let now = now_ms();
    con.execute(
        "INSERT OR REPLACE INTO session_v2 VALUES ('ses_live', ?1, 1, ?2, ?2, NULL, ?2)",
        rusqlite::params![directory.to_string_lossy().as_ref(), now],
    )
    .unwrap();
}

fn wt_path(env: &Env, task: &str) -> std::path::PathBuf {
    env.dir.path().join(format!("pool/wt-{task}"))
}

#[tokio::test]
async fn a_kept_worktree_from_a_live_folder_is_recorded_and_the_start_fails() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    seed_live_folder(&db, &wt_path(&env, "t1"));
    let (sup, _mode, gets, _db) = live_start_sup(&env, ReturnMode::Kept).await;
    let (p, t) = ids("t1");
    let err = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .expect_err("start went through while a live session held the folder");
    assert!(
        err.to_string()
            .contains("still has a live OpenCode session (ses_live)")
            && err
                .to_string()
                .contains(&wt_path(&env, "t1").display().to_string()),
        "unexpected error: {err}"
    );
    assert_eq!(*gets.lock().unwrap(), 1, "more than one worktree taken");
    let worker = sup.task(&p, &t).unwrap().1;
    assert_eq!(
        worker.worktree.as_ref().map(|w| &w.path),
        Some(&wt_path(&env, "t1")),
        "the kept worktree was not recorded"
    );
    assert!(worker.current.is_none());
    // Teardown finds the recorded worktree.
    assert!(matches!(
        sup.teardown(&p, &t).await,
        Ok(quark_core::worktree::ReturnOutcome::Kept { .. })
    ));
}

#[tokio::test]
async fn a_return_error_for_a_live_folder_is_recorded_and_the_start_fails() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    seed_live_folder(&db, &wt_path(&env, "t1"));
    let (sup, mode, gets, _db) = live_start_sup(&env, ReturnMode::Fail).await;
    let (p, t) = ids("t1");
    let err = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .expect_err("start went through while a live session held the folder");
    assert!(
        err.to_string()
            .contains("still has a live OpenCode session (ses_live)"),
        "unexpected error: {err}"
    );
    assert_eq!(*gets.lock().unwrap(), 1);
    assert_eq!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .worktree
            .as_ref()
            .map(|w| &w.path),
        Some(&wt_path(&env, "t1"))
    );
    // Teardown finds it once the provider answers `Kept` again.
    *mode.lock().unwrap() = ReturnMode::Kept;
    assert!(matches!(
        sup.teardown(&p, &t).await,
        Ok(quark_core::worktree::ReturnOutcome::Kept { .. })
    ));
}

#[tokio::test]
async fn a_recorded_worktree_is_refused_while_live_and_started_once_quiet() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    seed_live_folder(&db, &wt_path(&env, "t1"));
    let (sup, _mode, gets, _db) = live_start_sup(&env, ReturnMode::Kept).await;
    let (p, t) = ids("t1");
    assert!(sup.spawn(oc_request(&env, "t1")).await.is_err());
    assert_eq!(*gets.lock().unwrap(), 1);
    // A second start while the session is still live is refused,
    // without taking another worktree.
    let err = sup
        .relaunch(&p, &t, Default::default())
        .await
        .expect_err("relaunch went through while a live session held the folder");
    assert!(
        err.to_string()
            .contains("still has a live OpenCode session (ses_live)"),
        "unexpected error: {err}"
    );
    assert_eq!(*gets.lock().unwrap(), 1);
    assert!(sup.task(&p, &t).unwrap().1.current.is_none());
    // Once quiet, it starts in the recorded folder.
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute("DELETE FROM session_v2 WHERE id = 'ses_live'", [])
        .unwrap();
    drop(con);
    sup.relaunch(&p, &t, Default::default()).await.unwrap();
    let worker = sup.task(&p, &t).unwrap().1;
    assert_eq!(
        worker.worktree.as_ref().map(|w| &w.path),
        Some(&wt_path(&env, "t1"))
    );
    assert!(worker.current.is_some());
    assert_eq!(*gets.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_returned_worktree_from_a_live_folder_is_tried_again() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    seed_live_folder(&db, &wt_path(&env, "t1"));
    let (sup, _mode, gets, _db) = live_start_sup(&env, ReturnMode::Returned).await;
    let (p, t) = ids("t1");
    let err = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .expect_err("start went through while a live session held the folder");
    assert!(
        err.to_string()
            .contains("still has a live OpenCode session (ses_live)"),
        "unexpected error: {err}"
    );
    // Three retries after returns to the pool, then the last
    // branch refuses without recording a worktree.
    assert_eq!(*gets.lock().unwrap(), 4);
    assert!(sup.task(&p, &t).unwrap().1.worktree.is_none());
}

#[tokio::test]
async fn a_session_that_runs_again_keeps_its_worktree_and_reports_once() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.wake_check_every = Duration::from_millis(1);
    config.tree_quiet = Duration::from_millis(1);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    let first_worktree = sup.task(&p, &t).unwrap().1.worktree.clone().unwrap().path;
    sup.cancel(&p, &t).await.unwrap();
    eventually("generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    // The settle ran (and finished): the second server's rows move.
    eventually("settled", async || calls.lock().unwrap().contains(&session)).await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    write_opencode_db(&db, &session, now_ms + 2000, true);
    // The worktree is not given to another task while it runs.
    assert!(matches!(
        sup.teardown(&p, &t).await,
        Ok(quark_core::worktree::ReturnOutcome::Kept { .. })
    ));
    // A late done written after the end does not count.
    let status_file = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .status_file();
    std::fs::write(&status_file, "done: finished late\n").unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::Cancelled
    );
    // Exactly one wake-up report for the coordinator: the second
    // server keeps moving the rows, past the baseline.
    let bump = Arc::new(std::sync::atomic::AtomicI64::new(now_ms + 2000));
    eventually("one opencode_woken", async || {
        let next = bump.fetch_add(1000, std::sync::atomic::Ordering::SeqCst) + 1000;
        write_opencode_db(&db, &session, next, true);
        sup.tick().await.unwrap();
        woken_count(&env).await == 1
    })
    .await;
    // A new supervisor on the same log, with the same database and
    // watch interval: while the rows keep moving it records nothing
    // again and still says Kept.
    let mut config2 = env.config();
    config2.opencode_db = Some(db.clone());
    config2.wake_check_every = Duration::from_millis(1);
    config2.tree_quiet = Duration::from_millis(1);
    let sup2 = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config2)
        .await
        .with_settle(Arc::new(RecordingSettle(Arc::new(Mutex::new(Vec::new())))));
    for _ in 0..3 {
        bump.fetch_add(1000, std::sync::atomic::Ordering::SeqCst);
        write_opencode_db(
            &db,
            &session,
            bump.load(std::sync::atomic::Ordering::SeqCst),
            true,
        );
        sup2.tick().await.unwrap();
        assert_eq!(woken_count(&env).await, 1);
        assert!(matches!(
            sup2.teardown(&p, &t).await,
            Ok(quark_core::worktree::ReturnOutcome::Kept { .. })
        ));
    }
    // The rows go quiet: the worktree goes back, its slot is free,
    // and the next task starts at once.
    write_opencode_db(&db, &session, now_ms - 1000, false);
    tokio::time::sleep(Duration::from_millis(5)).await;
    sup2.tick().await.unwrap();
    assert_eq!(
        sup2.teardown(&p, &t).await.unwrap(),
        quark_core::worktree::ReturnOutcome::Returned
    );
    let slots = env.worktrees.status().await.unwrap().slots;
    assert!(
        !slots.iter().any(|s| s.path == first_worktree),
        "the first worktree is still held after give-back: {slots:?}"
    );
    sup2.spawn(oc_request(&env, "t2")).await.unwrap();
    assert!(
        sup2.task(&p, &TaskId::from("t2"))
            .unwrap()
            .1
            .worktree
            .is_some(),
        "the next task got no worktree after the first was given back"
    );
}

struct ModeSettle(Arc<Mutex<SettleOutcome>>);

#[async_trait]
impl OpencodeSettle for ModeSettle {
    async fn settle(
        &self,
        _session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        *self.0.lock().unwrap()
    }
}

#[tokio::test]
async fn a_live_settle_after_a_baseline_is_reported_once() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.wake_check_every = Duration::from_millis(1);
    let mode = Arc::new(Mutex::new(SettleOutcome::Settled));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_settle(Arc::new(ModeSettle(mode.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    write_opencode_db(&db, &session, now_ms + 1000, true);
    // Baseline is taken after the (settled) queue drains.
    sup.tick().await.unwrap();
    assert_eq!(woken_count(&env).await, 0);
    // A later settle ends as Live: report at once, baseline or not.
    *mode.lock().unwrap() = SettleOutcome::Live;
    sup.queue_settle(&session, Some(std::time::SystemTime::now()));
    eventually("one opencode_woken from a Live settle", async || {
        sup.tick().await.unwrap();
        woken_count(&env).await == 1
    })
    .await;
    // The session is resumed and ends normally: no second report.
    *mode.lock().unwrap() = SettleOutcome::Settled;
    sup.queue_settle(&session, Some(std::time::SystemTime::now()));
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(woken_count(&env).await, 1);
}

#[tokio::test]
async fn a_late_failed_after_in_review_changes_nothing() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(RecordingSettle(Arc::new(Mutex::new(Vec::new())))));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("task in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    // Wait for the generation to actually end: only then does the
    // end watermark refuse what is written after it.
    eventually("generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    let status_file = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .status_file();
    let report_before = sup
        .task(&p, &t)
        .unwrap()
        .1
        .last_report()
        .map(|r| (r.state.clone(), r.note.clone()));
    let transitions_before = transitions_count(&env).await;
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&status_file)
        .unwrap();
    writeln!(f, "failed: broke after the end").unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    assert_eq!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .last_report()
            .map(|r| (r.state.clone(), r.note.clone())),
        report_before,
        "the late failed: changed the last report"
    );
    assert_eq!(
        transitions_count(&env).await,
        transitions_before,
        "the late failed: recorded a transition (a wake item for the coordinator)"
    );
}

#[tokio::test]
async fn a_truncated_status_file_after_the_end_does_not_count_a_late_failed() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(RecordingSettle(Arc::new(Mutex::new(Vec::new())))));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("task in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    eventually("generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    let status_file = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .status_file();
    let transitions_before = transitions_count(&env).await;
    // Cut the file in place and write a short new line: its
    // length alone falls below the end watermark, but it is
    // from after the end.
    std::fs::write(&status_file, "failed: broke after the end\n").unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    assert_eq!(
        transitions_count(&env).await,
        transitions_before,
        "a truncated status file's late failed: recorded a transition"
    );
}

async fn transitions_count(env: &Env) -> usize {
    env.log()
        .read(quark_core::Seq::ZERO, 10000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.as_str() == "task.transition")
        .count()
}

#[tokio::test]
async fn a_live_report_does_not_repeat_for_a_new_generation_on_the_same_session() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.wake_check_every = Duration::from_millis(1);
    let mode = Arc::new(Mutex::new(SettleOutcome::Settled));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(ModeSettle(mode.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "finish", None).await.unwrap();
    eventually("task done and generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::Done
            && sup
                .task(&p, &t)
                .unwrap()
                .1
                .current
                .as_ref()
                .is_some_and(|g| g.exited.is_some())
    })
    .await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    write_opencode_db(&db, &session, now_ms + 1000, true);
    sup.tick().await.unwrap();
    *mode.lock().unwrap() = SettleOutcome::Live;
    sup.queue_settle(&session, Some(std::time::SystemTime::now()));
    eventually("one opencode_woken from a Live settle", async || {
        sup.tick().await.unwrap();
        woken_count(&env).await == 1
    })
    .await;
    // A message wakes the task: a new generation on the same
    // session, which ends normally. No second report.
    *mode.lock().unwrap() = SettleOutcome::Settled;
    sup.steer(&p, &t, "resume", None).await.unwrap();
    eventually("new generation on the same session", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.agent_session.as_deref() == Some(session.as_str()))
            && sup
                .task(&p, &t)
                .unwrap()
                .1
                .current
                .as_ref()
                .is_some_and(|g| g.exited.is_none())
    })
    .await;
    sup.cancel(&p, &t).await.unwrap();
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(woken_count(&env).await, 1);
}

#[tokio::test]
async fn stopping_a_generation_working_on_a_message_keeps_no_end_line() {
    let env = Env::new();
    let sup = settle_sup(&env).await.0;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("task in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    // The last report is still the `done` from `ship`, and a
    // further message stays unread: only the pre-exit worker can
    // see the unanswered message.
    let old = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    sup.steer(&p, &t, "more", None).await.unwrap();
    eventually("an unanswered message", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.unanswered().is_some()
    })
    .await;
    // Relaunch stops the old generation through Supervisor::stop
    // and leaves the task in review.
    sup.relaunch(&p, &t, Default::default()).await.unwrap();
    eventually("new generation", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != old.id)
    })
    .await;
    assert!(
        !sup.task(&p, &t)
            .unwrap()
            .1
            .end_watermarks
            .contains_key(&old.id),
        "an end line was kept for a generation stopped mid-round"
    );
}

/// A session backend that delays `create` once, holding a recovery
/// launch so a status-file line can be read first.
struct SlowCreateSessions {
    inner: Arc<PtySupervisor>,
    delay_once: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl SessionBackend for SlowCreateSessions {
    fn name(&self) -> &'static str {
        "pty"
    }
    async fn create(
        &self,
        spec: &quark_core::session::SessionSpec,
    ) -> quark_core::Result<quark_core::session::SessionInfo> {
        if self
            .delay_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
        self.inner.create(spec).await
    }
    async fn attach(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<Box<dyn quark_core::session::OutputStream>> {
        self.inner.attach(id).await
    }
    async fn input(
        &self,
        id: &quark_core::session::SessionId,
        bytes: &[u8],
    ) -> quark_core::Result<()> {
        self.inner.input(id, bytes).await
    }
    async fn resize(
        &self,
        id: &quark_core::session::SessionId,
        size: quark_core::session::TermSize,
    ) -> quark_core::Result<()> {
        self.inner.resize(id, size).await
    }
    async fn snapshot(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<quark_core::session::Snapshot> {
        self.inner.snapshot(id).await
    }
    async fn kill(&self, id: &quark_core::session::SessionId) -> quark_core::Result<()> {
        self.inner.kill(id).await
    }
    async fn list(&self) -> quark_core::Result<Vec<quark_core::session::SessionInfo>> {
        self.inner.list().await
    }
}

#[tokio::test]
async fn a_host_away_at_the_exit_keeps_no_end_line() {
    let env = Env::new();
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let delay_once = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let sup = env
        .supervisor(Arc::new(SlowCreateSessions {
            inner: Arc::new(PtySupervisor::new()),
            delay_once: delay_once.clone(),
        }))
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    delay_once.store(true, std::sync::atomic::Ordering::SeqCst);
    // Reads work: the worker reports done and the task is in
    // review, with this generation's last report a done.
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("task in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    let gen = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    assert_eq!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .last_report()
            .map(|r| (r.state.as_str(), r.generation.as_str())),
        Some(("done", gen.id.as_str()))
    );
    // The host goes away; a further line is written while the
    // generation still runs.
    place
        .read_fails
        .store(true, std::sync::atomic::Ordering::SeqCst);
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(gen.status_file())
        .unwrap();
    writeln!(f, "done: second note").unwrap();
    drop(f);
    sup.sessions().kill(&gen.session).await.unwrap();
    eventually("generation exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    assert!(
        !sup.task(&p, &t)
            .unwrap()
            .1
            .end_watermarks
            .contains_key(&gen.id),
        "an end line was kept from a read that did not happen"
    );
    // Reads work again: the line written before the end counts.
    place
        .read_fails
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let transitions_before = transitions_count(&env).await;
    eventually("second note counted", async || {
        sup.tick().await.unwrap();
        transitions_count(&env).await > transitions_before
    })
    .await;
}

async fn woken_count(env: &Env) -> usize {
    env.log()
        .read(quark_core::Seq::ZERO, 10000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.as_str() == "supervisor.opencode_woken")
        .count()
}

async fn live_unhealthy_count(env: &Env) -> usize {
    env.log()
        .read(quark_core::Seq::ZERO, 10000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind.as_str() == "supervisor.unhealthy"
                && e.payload
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .is_some_and(|r| r == quark_supervisor::Supervisor::LIVE_REASON)
        })
        .count()
}

/// `write_opencode_db` marks only the child; the parent needs its
/// own suspended mark for the hold decisions to see it.
fn mark_parent_suspended(db: &std::path::Path, session: &str) {
    let con = rusqlite::Connection::open(db).unwrap();
    con.execute(
        "UPDATE session_v2 SET time_suspended = time_busy WHERE id = ?1",
        rusqlite::params![session],
    )
    .unwrap();
}

/// A settle that, like Quark's own, moves the session's rows
/// when it runs.
struct MovingSettle {
    db: std::path::PathBuf,
    calls: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl OpencodeSettle for MovingSettle {
    async fn settle(
        &self,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.calls.lock().unwrap().push(session.to_string());
        write_opencode_db(&self.db, session, now_ms() + 10_000, true);
        SettleOutcome::Settled
    }
}

async fn held_watch_sup(
    env: &Env,
    unknown_hold: Duration,
) -> (
    Supervisor,
    Arc<Mutex<Vec<String>>>,
    std::sync::Arc<std::sync::Mutex<quark_harness::opencode::ServerState>>,
    std::path::PathBuf,
) {
    use std::sync::Mutex as StdMutex;
    let db = env.dir.path().join("opencode.db");
    let probe = std::sync::Arc::new(StdMutex::new(quark_harness::opencode::ServerState::Present));
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = Duration::ZERO;
    config.unknown_hold = unknown_hold;
    config.wake_check_every = Duration::from_millis(1);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(MovingSettle {
            db: db.clone(),
            calls: calls.clone(),
        }))
        .with_server_probe({
            let probe = probe.clone();
            Arc::new(move |_| *probe.lock().unwrap())
        });
    (sup, calls, probe, db)
}

#[tokio::test]
async fn a_cannot_tell_hold_in_review_reports_no_wake_up_from_its_own_settle() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t, first, last_turn) = killed_in_review_worker(&env, &pty).await;
    let session = first.agent_session.clone().unwrap();
    let db = env.dir.path().join("opencode.db");
    // Claim after the last turn: "cannot tell". Let the claim fall
    // before the exit is recorded, so the hold is set at the exit.
    write_opencode_db(&db, &session, last_turn + 1000, true);
    mark_parent_suspended(&db, &session);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let (sup, calls, _probe, _db) = held_watch_sup(&env, Duration::from_secs(2)).await;
    // No `recover()` sweep: the exit itself must set the hold
    // before any settle is queued.
    wait_exited(&sup, &p, &t).await;
    // The watch looks during the hold: no settle has run, and
    // no baseline may be taken yet.
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(calls.lock().unwrap().is_empty(), "settled during the hold");
    assert_eq!(woken_count(&env).await, 0);
    // The hold runs out; the settle queued then moves the rows.
    // That movement is Quark's own, not a wake-up.
    eventually("settled after the hold", async || {
        sup.tick().await.unwrap();
        calls.lock().unwrap().contains(&session)
    })
    .await;
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        woken_count(&env).await,
        0,
        "Quark's own settle after the hold was reported as a wake-up"
    );
    // A real movement after the settle has ended reports once.
    let bump = Arc::new(std::sync::atomic::AtomicI64::new(now_ms() + 20_000));
    eventually("one opencode_woken", async || {
        let next = bump.fetch_add(1000, std::sync::atomic::Ordering::SeqCst) + 1000;
        write_opencode_db(&db, &session, next, true);
        sup.tick().await.unwrap();
        woken_count(&env).await == 1
    })
    .await;
}

#[tokio::test]
async fn a_proven_live_session_reports_only_its_unhealthy_not_a_wake_up() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_watch_sup(&env, Duration::from_secs(60)).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("task in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    // A claim after the server is known gone: proven live.
    seed_claim(&db, &session, now_ms() + 60_000);
    sup.tick().await.unwrap(); // Present baseline.
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    // The other server keeps moving the rows: still one report,
    // the unhealthy one, and the session is not settled.
    for i in 0..4 {
        write_opencode_db(&db, &session, now_ms() + 1000 + i * 1000, true);
        mark_parent_suspended(&db, &session);
        sup.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(live_unhealthy_count(&env).await, 1);
    assert_eq!(woken_count(&env).await, 0);
    assert!(
        calls.lock().unwrap().is_empty(),
        "settled while proven live"
    );
}

#[tokio::test]
async fn a_worktree_with_a_quiet_subagent_tree_is_given_back_at_once() {
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_settle(Arc::new(RecordingSettle(calls)));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    write_opencode_db(&db, &session, now_ms - 1000, false);
    assert_eq!(
        sup.teardown(&p, &t).await.unwrap(),
        quark_core::worktree::ReturnOutcome::Returned
    );
}

#[tokio::test]
async fn a_cancelled_worker_is_settled() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("settled", async || calls.lock().unwrap().contains(&session)).await;
}

#[tokio::test]
async fn a_relaunched_workers_earlier_session_is_settled() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let old = agent_session(&sup, &p, &t);
    sup.relaunch(&p, &t, Default::default()).await.unwrap();
    let new = agent_session(&sup, &p, &t);
    assert_ne!(old, new);
    eventually("old session settled", async || {
        calls.lock().unwrap().contains(&old)
    })
    .await;
    assert!(
        !calls.lock().unwrap().contains(&new),
        "the live replacement is not settled"
    );
}

#[tokio::test]
async fn a_parked_worker_is_settled() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("settled after parking", async || {
        sup.tick().await.unwrap();
        calls.lock().unwrap().contains(&session)
    })
    .await;
}

#[tokio::test]
async fn a_killed_workers_session_is_settled_at_the_next_start() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (sup, calls, session) = {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let sup = env
            .supervisor_with(pty.clone(), env.config())
            .await
            .with_settle(Arc::new(RecordingSettle(calls.clone())));
        let (p, t) = ids("t1");
        sup.spawn(oc_request(&env, "t1")).await.unwrap();
        let session = agent_session(&sup, &p, &t);
        // Killed out from under the supervisor: no stop runs.
        let session_id = sup.task(&p, &t).unwrap().1.current.unwrap().session.clone();
        pty.kill(&session_id).await.unwrap();
        (sup, calls, session)
    };
    drop(sup);
    // A fresh supervisor on the same log, as at quarkd start.
    let sup2 = env
        .supervisor_with(pty, env.config())
        .await
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    sup2.recover().await.unwrap();
    eventually("settled at start", async || {
        calls.lock().unwrap().contains(&session)
    })
    .await;
}

#[tokio::test]
async fn a_live_session_is_never_queued() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.queue_settle(&session, Some(std::time::SystemTime::now()));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(calls.lock().unwrap().is_empty(), "live session queued");
}

#[tokio::test]
async fn a_resumed_worker_is_not_settled_when_the_supervisor_restarts() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // Wake it in the same conversation, then restart the supervisor
    // while it is alive: the older Launched events must not queue it.
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    eventually("woken", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t), session);
    // Parking settled it once, as it should. Restarting while it is
    // live must not settle it again.
    let before = calls.lock().unwrap().len();
    drop(sup);
    let sup2 = env
        .supervisor_with(pty, env.config())
        .await
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    sup2.recover().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        calls.lock().unwrap().len(),
        before,
        "a live resumed worker was settled again: {:?}",
        calls.lock().unwrap()
    );
}

/// A settle that runs until asked to cancel, then reports Cancelled
/// (as the production one does after interrupting and switching back).
struct SlowSettle(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl OpencodeSettle for SlowSettle {
    async fn settle(
        &self,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.lock().unwrap().push(format!("started:{session}"));
        while !cancel.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.0.lock().unwrap().push(format!("cancelled:{session}"));
        SettleOutcome::Cancelled
    }
}

#[tokio::test]
async fn a_running_settle_is_cancelled_cleanly_by_a_resume() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(SlowSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    // Ending the worker queues a settle; it starts and blocks.
    sup.cancel(&p, &t).await.unwrap();
    eventually("settle running", async || {
        calls
            .lock()
            .unwrap()
            .contains(&format!("started:{session}"))
    })
    .await;
    // A resume cancels it: asked, not aborted, and waited for.
    sup.wait_or_cancel_settle(&session).await.unwrap();
    assert!(
        calls
            .lock()
            .unwrap()
            .contains(&format!("cancelled:{session}")),
        "{:?}",
        calls.lock().unwrap()
    );
}

#[tokio::test]
async fn a_waiting_settle_is_cancelled_by_a_resume() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(SlowSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let first = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("first settle running", async || {
        calls.lock().unwrap().contains(&format!("started:{first}"))
    })
    .await;
    // Queue a second session behind the running one, then cancel it
    // before it starts: it must never run.
    let second = "ses_waiting_1".to_string();
    sup.queue_settle(&second, Some(std::time::SystemTime::now()));
    sup.wait_or_cancel_settle(&second).await.unwrap();
    sup.wait_or_cancel_settle(&first).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !calls.lock().unwrap().contains(&format!("started:{second}")),
        "{:?}",
        calls.lock().unwrap()
    );
}

/// A host whose files live on this machine, for the host test.
struct LocalHost {
    root: std::path::PathBuf,
    cancelled: Arc<Mutex<Vec<String>>>,
    /// When set, the host says the session is gone.
    session_gone: Arc<std::sync::atomic::AtomicBool>,
    /// When set, the host cancel reports the session on the
    /// dummy model with nothing remembered.
    start_fresh: Arc<std::sync::atomic::AtomicBool>,
    /// When set, the host cancel takes 3 s to answer, like a slow host.
    slow_cancel: Arc<std::sync::atomic::AtomicBool>,
    cancel_started: Arc<std::sync::atomic::AtomicBool>,
    cancel_done: Arc<std::sync::atomic::AtomicBool>,
    /// When set, every host cancel takes 3 s, not just the first.
    slow_every: Arc<std::sync::atomic::AtomicBool>,
    /// When set, host cancels fail.
    fail_cancel: Arc<std::sync::atomic::AtomicBool>,
    /// How many times the host was asked whether a session exists.
    session_checks: Arc<std::sync::atomic::AtomicUsize>,
    /// When set, preparing the harness on the host fails.
    fail_prepare: Arc<std::sync::atomic::AtomicBool>,
    /// When set, `read_from` fails, like a host that is away.
    read_fails: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl HostPlace for LocalHost {
    fn state_dir(&self) -> std::path::PathBuf {
        self.root.clone()
    }
    fn worker_urls(&self) -> WorkerUrls {
        WorkerUrls {
            base: "http://127.0.0.1:1".into(),
        }
    }
    async fn write_private(&self, path: &std::path::Path, bytes: &[u8]) -> quark_core::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
        Ok(())
    }
    async fn read_from(
        &self,
        path: &std::path::Path,
        offset: u64,
    ) -> quark_core::Result<(u64, Vec<u8>)> {
        if self.read_fails.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(quark_core::CoreError::Backend("host away".into()));
        }
        match std::fs::read(path) {
            Ok(bytes) => Ok((offset, bytes[offset as usize..].to_vec())),
            Err(_) => Ok((offset, vec![])),
        }
    }
    async fn remove(&self, path: &std::path::Path) -> quark_core::Result<()> {
        let _ = std::fs::remove_file(path);
        Ok(())
    }
    async fn prepare(
        &self,
        _manifest: &quark_core::harness::HarnessManifest,
        _folder: &std::path::Path,
        _env: &std::collections::BTreeMap<String, String>,
    ) -> quark_core::Result<Option<bool>> {
        if self.fail_prepare.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(quark_core::CoreError::Backend("prepare failed".into()));
        }
        Ok(None)
    }

    async fn has_conversation(
        &self,
        _manifest: &quark_core::harness::HarnessManifest,
        _cwd: &std::path::Path,
        _since: Option<std::time::SystemTime>,
    ) -> quark_core::Result<bool> {
        Ok(true)
    }

    async fn opencode_session_exists(
        &self,
        _session: &str,
    ) -> quark_core::Result<Option<quark_harness::opencode::SessionState>> {
        self.session_checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Some(
            if self.session_gone.load(std::sync::atomic::Ordering::SeqCst) {
                quark_harness::opencode::SessionState::Absent
            } else {
                quark_harness::opencode::SessionState::Present
            },
        ))
    }

    async fn opencode_settle_cancel(
        &self,
        session: &str,
        _within: std::time::Duration,
    ) -> quark_core::Result<Option<quark_supervisor::SettleCancel>> {
        self.cancelled.lock().unwrap().push(session.to_string());
        if self.fail_cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(quark_core::CoreError::Backend("host cancel failed".into()));
        }
        if self.slow_every.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        } else if self.slow_cancel.load(std::sync::atomic::Ordering::SeqCst)
            && !self
                .cancel_started
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            // Like the relay: the cancel marker is written at once and
            // the settle stops on its own, even if this call is dropped
            // by a caller that timed out waiting for the answer.
            let done = self.cancel_done.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        } else if self.slow_cancel.load(std::sync::atomic::Ordering::SeqCst) {
            // A later ask waits for the same stop, as the relay does.
            while !self.cancel_done.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
        Ok(Some(
            if self.start_fresh.load(std::sync::atomic::Ordering::SeqCst) {
                quark_supervisor::SettleCancel::ClearStartFresh
            } else {
                quark_supervisor::SettleCancel::Clear
            },
        ))
    }
}

struct OneHost {
    place: Arc<LocalHost>,
}

#[async_trait]
impl WorkerHosts for OneHost {
    async fn ready(&self, _host: &quark_core::HostId) -> quark_core::Result<Arc<dyn HostPlace>> {
        Ok(self.place.clone())
    }
    fn connected(&self, _host: &quark_core::HostId) -> Option<Arc<dyn HostPlace>> {
        Some(self.place.clone())
    }
    fn wake(&self, _host: &quark_core::HostId) {}
}

#[tokio::test]
async fn a_worker_host_session_is_not_queued_without_a_host_settle() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_hosts(Arc::new(OneHost {
            place: Arc::new(LocalHost {
                root: env.dir.path().join("host"),
                cancelled: Arc::default(),
                session_gone: Arc::default(),
                start_fresh: Arc::default(),
                slow_cancel: Arc::default(),
                cancel_started: Arc::default(),
                cancel_done: Arc::default(),
                slow_every: Arc::default(),
                fail_cancel: Arc::default(),
                session_checks: Arc::default(),
                fail_prepare: Arc::default(),
                read_fails: Arc::default(),
            }),
        }))
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.cancel(&p, &t).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(calls.lock().unwrap().is_empty(), "host session queued");
}

/// A host settle that records (host, session), like the local fake.
struct RecordingHostSettle(Arc<Mutex<Vec<(String, String)>>>);

#[async_trait]
impl HostOpencodeSettle for RecordingHostSettle {
    async fn settle(
        &self,
        host: &quark_core::HostId,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0
            .lock()
            .unwrap()
            .push((host.as_str().to_string(), session.to_string()));
        SettleOutcome::Settled
    }
}

#[tokio::test]
async fn a_worker_host_session_is_settled_through_the_host_settle() {
    let env = Env::new();
    let local = Arc::new(Mutex::new(Vec::new()));
    let host_calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_hosts(Arc::new(OneHost {
            place: Arc::new(LocalHost {
                root: env.dir.path().join("host"),
                cancelled: Arc::default(),
                session_gone: Arc::default(),
                start_fresh: Arc::default(),
                slow_cancel: Arc::default(),
                cancel_started: Arc::default(),
                cancel_done: Arc::default(),
                slow_every: Arc::default(),
                fail_cancel: Arc::default(),
                session_checks: Arc::default(),
                fail_prepare: Arc::default(),
                read_fails: Arc::default(),
            }),
        }))
        .with_settle(Arc::new(RecordingSettle(local.clone())))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("host session settled", async || {
        host_calls
            .lock()
            .unwrap()
            .contains(&("m1".to_string(), session.clone()))
    })
    .await;
    // Only the recorded session of this worker, and never locally.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(host_calls.lock().unwrap().len(), 1);
    assert!(
        local.lock().unwrap().is_empty(),
        "host session settled locally"
    );
}

struct SkippingSettle(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl OpencodeSettle for SkippingSettle {
    async fn settle(
        &self,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.lock().unwrap().push(session.to_string());
        SettleOutcome::Skipped
    }
}

#[tokio::test]
async fn an_unmarked_session_is_not_retried() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(SkippingSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("skipped once", async || {
        calls.lock().unwrap().contains(&session)
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| **c == session)
            .count(),
        1
    );
}

#[tokio::test]
async fn a_running_settle_is_not_queued_twice() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(SlowSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("settle running", async || {
        calls
            .lock()
            .unwrap()
            .contains(&format!("started:{session}"))
    })
    .await;
    sup.queue_settle(&session, Some(std::time::SystemTime::now()));
    sup.wait_or_cancel_settle(&session).await.unwrap();
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == &format!("started:{session}"))
            .count(),
        1
    );
}

#[tokio::test]
async fn recover_requeues_a_session_whose_end_was_recorded() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (p, t) = ids("t1");
    {
        let sup = env
            .supervisor_with(pty.clone(), env.config())
            .await
            .with_settle(Arc::new(RecordingSettle(calls.clone())));
        sup.spawn(oc_request(&env, "t1")).await.unwrap();
        let session = agent_session(&sup, &p, &t);
        sup.cancel(&p, &t).await.unwrap();
        eventually("settled at stop", async || {
            calls.lock().unwrap().contains(&session)
        })
        .await;
        assert_eq!(calls.lock().unwrap().len(), 1);
    }
    let sup2 = env
        .supervisor_with(pty, env.config())
        .await
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    sup2.recover().await.unwrap();
    eventually("settled again at start", async || {
        calls.lock().unwrap().len() >= 2
    })
    .await;
}

#[tokio::test]
async fn a_held_session_is_not_queued_until_its_run_ends() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_settle(Arc::new(SlowSettle(calls.clone())));
    let (p1, t1) = ids("t1");
    let (p2, t2) = ids("t2");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let first = agent_session(&sup, &p1, &t1);
    sup.cancel(&p1, &t1).await.unwrap();
    eventually("first settle running", async || {
        calls.lock().unwrap().contains(&format!("started:{first}"))
    })
    .await;
    sup.spawn(oc_request(&env, "t2")).await.unwrap();
    let second = agent_session(&sup, &p2, &t2);
    // Hold the second: a resume is coming. Queueing must not start it.
    sup.wait_or_cancel_settle(&second).await.unwrap();
    sup.queue_settle(&second, Some(std::time::SystemTime::now()));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !calls.lock().unwrap().contains(&format!("started:{second}")),
        "{:?}",
        calls.lock().unwrap()
    );
    // Let the first settle finish being cancelled, then end the
    // second run by killing its terminal: the tick's Exited path
    // drops the hold and queues it.
    sup.wait_or_cancel_settle(&first).await.unwrap();
    let terminal = sup.task(&p2, &t2).unwrap().1.current.unwrap().session;
    pty.kill(&terminal).await.unwrap();
    sup.tick().await.unwrap();
    eventually("second settled after its run ended", async || {
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == &format!("started:{second}"))
    })
    .await;
}

/// A settle that notices the cancel but takes 2 seconds to stop,
/// so a short wait times out while it is still active.
struct SlowToStopSettle(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl OpencodeSettle for SlowToStopSettle {
    async fn settle(
        &self,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.lock().unwrap().push(format!("started:{session}"));
        while !cancel.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        self.0.lock().unwrap().push(format!("stopped:{session}"));
        SettleOutcome::Cancelled
    }
}

#[tokio::test]
async fn a_settle_wait_timeout_releases_the_hold() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(SlowToStopSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("settle running", async || {
        calls
            .lock()
            .unwrap()
            .contains(&format!("started:{session}"))
    })
    .await;
    // The settle does not stop within 300ms: the wait errors, and
    // the hold it put on the session must not leak.
    assert!(sup
        .wait_or_cancel_settle_within(&session, std::time::Duration::from_millis(300))
        .await
        .is_err());
    eventually("settle stopped", async || {
        calls
            .lock()
            .unwrap()
            .contains(&format!("stopped:{session}"))
    })
    .await;
    // Queued again after the run: it starts, which only happens if
    // the timed-out wait released the hold.
    sup.queue_settle(&session, Some(std::time::SystemTime::now()));
    eventually("settle queued again", async || {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| **c == format!("started:{session}"))
            .count()
            == 2
    })
    .await;
}

type DeadlineCalls = Arc<Mutex<Vec<(String, Option<std::time::SystemTime>)>>>;

struct DeadlineFake {
    calls: DeadlineCalls,
}

#[async_trait]
impl OpencodeSettle for DeadlineFake {
    async fn settle(
        &self,
        session: &str,
        deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        let mut calls = self.calls.lock().unwrap();
        calls.push((session.to_string(), deadline));
        if calls.len() == 1 {
            SettleOutcome::Failed
        } else {
            SettleOutcome::Settled
        }
    }
}

#[tokio::test]
async fn a_later_deadline_on_a_pending_session_makes_it_due() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(DeadlineFake {
            calls: calls.clone(),
        }));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    sup.cancel(&p, &t).await.unwrap();
    // The first attempt fails and is re-queued with a long wait. A
    // re-queue with a later deadline must be taken (not dropped
    // because it is already pending) and made due now.
    eventually("first attempt", async || !calls.lock().unwrap().is_empty()).await;
    let early = calls.lock().unwrap()[0].1;
    assert!(early.is_some());
    sup.queue_settle(&session, Some(later));
    eventually("second attempt with the later deadline", async || {
        calls.lock().unwrap().len() >= 2
    })
    .await;
    assert_eq!(calls.lock().unwrap()[1].1, Some(later));
}

struct SlowDeadlineFake {
    calls: DeadlineCalls,
}

#[async_trait]
impl OpencodeSettle for SlowDeadlineFake {
    async fn settle(
        &self,
        session: &str,
        deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        let first = {
            let mut calls = self.calls.lock().unwrap();
            calls.push((session.to_string(), deadline));
            calls.len() == 1
        };
        if first {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            SettleOutcome::Failed
        } else {
            SettleOutcome::Settled
        }
    }
}

#[tokio::test]
async fn a_later_deadline_on_an_active_session_is_kept_for_the_retry() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(SlowDeadlineFake {
            calls: calls.clone(),
        }));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    let later = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000);
    sup.cancel(&p, &t).await.unwrap();
    eventually("first attempt running", async || {
        !calls.lock().unwrap().is_empty()
    })
    .await;
    sup.queue_settle(&session, Some(later));
    // The retry wait is long; the later deadline is kept for it
    // through the deadline update, so a second queue while the
    // first is still active must not start a duplicate attempt.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_host_session_is_queued_at_recover() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let host_calls = Arc::new(Mutex::new(Vec::new()));
    let session = {
        let sup = env
            .supervisor_with(pty.clone(), env.config())
            .await
            .with_hosts(Arc::new(OneHost {
                place: Arc::new(LocalHost {
                    root: env.dir.path().join("host"),
                    cancelled: Arc::default(),
                    session_gone: Arc::default(),
                    start_fresh: Arc::default(),
                    slow_cancel: Arc::default(),
                    cancel_started: Arc::default(),
                    cancel_done: Arc::default(),
                    slow_every: Arc::default(),
                    fail_cancel: Arc::default(),
                    session_checks: Arc::default(),
                    fail_prepare: Arc::default(),
                    read_fails: Arc::default(),
                }),
            }))
            .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
        let (p, t) = ids("t1");
        let mut req = oc_request(&env, "t1");
        req.assignment.host = Some(quark_core::HostId::from("m1"));
        sup.spawn(req).await.unwrap();
        let session = agent_session(&sup, &p, &t);
        // Killed out from under the supervisor, as at quarkd start.
        let session_id = sup.task(&p, &t).unwrap().1.current.unwrap().session.clone();
        pty.kill(&session_id).await.unwrap();
        session
    };
    // A fresh supervisor on the same log: recover queues the host
    // session on its host.
    let sup2 = env
        .supervisor_with(pty, env.config())
        .await
        .with_hosts(Arc::new(OneHost {
            place: Arc::new(LocalHost {
                root: env.dir.path().join("host"),
                cancelled: Arc::default(),
                session_gone: Arc::default(),
                start_fresh: Arc::default(),
                slow_cancel: Arc::default(),
                cancel_started: Arc::default(),
                cancel_done: Arc::default(),
                slow_every: Arc::default(),
                fail_cancel: Arc::default(),
                session_checks: Arc::default(),
                fail_prepare: Arc::default(),
                read_fails: Arc::default(),
            }),
        }))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    sup2.recover().await.unwrap();
    eventually("host session settled at start", async || {
        host_calls
            .lock()
            .unwrap()
            .contains(&("m1".to_string(), session.clone()))
    })
    .await;
}

#[tokio::test]
async fn a_live_host_session_is_not_queued_at_recover() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let host_calls = Arc::new(Mutex::new(Vec::new()));
    {
        let sup = env
            .supervisor_with(pty.clone(), env.config())
            .await
            .with_hosts(Arc::new(OneHost {
                place: Arc::new(LocalHost {
                    root: env.dir.path().join("host"),
                    cancelled: Arc::default(),
                    session_gone: Arc::default(),
                    start_fresh: Arc::default(),
                    slow_cancel: Arc::default(),
                    cancel_started: Arc::default(),
                    cancel_done: Arc::default(),
                    slow_every: Arc::default(),
                    fail_cancel: Arc::default(),
                    session_checks: Arc::default(),
                    fail_prepare: Arc::default(),
                    read_fails: Arc::default(),
                }),
            }))
            .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
        let mut req = oc_request(&env, "t1");
        req.assignment.host = Some(quark_core::HostId::from("m1"));
        sup.spawn(req).await.unwrap();
        // Still running: a restart must not settle it.
    }
    let sup2 = env
        .supervisor_with(pty, env.config())
        .await
        .with_hosts(Arc::new(OneHost {
            place: Arc::new(LocalHost {
                root: env.dir.path().join("host"),
                cancelled: Arc::default(),
                session_gone: Arc::default(),
                start_fresh: Arc::default(),
                slow_cancel: Arc::default(),
                cancel_started: Arc::default(),
                cancel_done: Arc::default(),
                slow_every: Arc::default(),
                fail_cancel: Arc::default(),
                session_checks: Arc::default(),
                fail_prepare: Arc::default(),
                read_fails: Arc::default(),
            }),
        }))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    sup2.recover().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "live host session queued"
    );
}

#[tokio::test]
async fn an_older_relay_host_settle_is_tried_once() {
    // A relay too old to know the request reports Skipped: the
    // queue must try it once, not retry for good.
    struct OldRelay;
    #[async_trait]
    impl HostOpencodeSettle for OldRelay {
        async fn settle(
            &self,
            _host: &quark_core::HostId,
            _session: &str,
            _deadline: Option<std::time::SystemTime>,
            _cancel: &std::sync::atomic::AtomicBool,
        ) -> SettleOutcome {
            OLD_RELAY_CALLS.with(|c| c.set(c.get() + 1));
            SettleOutcome::Skipped
        }
    }
    thread_local! {
        static OLD_RELAY_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    let env = Env::new();
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_hosts(Arc::new(OneHost {
            place: Arc::new(LocalHost {
                root: env.dir.path().join("host"),
                cancelled: Arc::default(),
                session_gone: Arc::default(),
                start_fresh: Arc::default(),
                slow_cancel: Arc::default(),
                cancel_started: Arc::default(),
                cancel_done: Arc::default(),
                slow_every: Arc::default(),
                fail_cancel: Arc::default(),
                session_checks: Arc::default(),
                fail_prepare: Arc::default(),
                read_fails: Arc::default(),
            }),
        }))
        .with_host_settle(Arc::new(OldRelay));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.cancel(&p, &t).await.unwrap();
    eventually("older relay tried", async || {
        OLD_RELAY_CALLS.with(|c| c.get() > 0)
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(OLD_RELAY_CALLS.with(|c| c.get()), 1);
}

/// A host settle that waits for its cancel, like the relay's does
/// after the cancel file appears.
struct BlockingHostSettle(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl HostOpencodeSettle for BlockingHostSettle {
    async fn settle(
        &self,
        _host: &quark_core::HostId,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.lock().unwrap().push(format!("started:{session}"));
        while !cancel.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        self.0.lock().unwrap().push(format!("cancelled:{session}"));
        SettleOutcome::Cancelled
    }
}

#[tokio::test]
async fn a_cancel_during_a_host_settle_stops_it() {
    let env = Env::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_hosts(Arc::new(OneHost {
            place: Arc::new(LocalHost {
                root: env.dir.path().join("host"),
                cancelled: Arc::default(),
                session_gone: Arc::default(),
                start_fresh: Arc::default(),
                slow_cancel: Arc::default(),
                cancel_started: Arc::default(),
                cancel_done: Arc::default(),
                slow_every: Arc::default(),
                fail_cancel: Arc::default(),
                session_checks: Arc::default(),
                fail_prepare: Arc::default(),
                read_fails: Arc::default(),
            }),
        }))
        .with_host_settle(Arc::new(BlockingHostSettle(calls.clone())));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("host settle running", async || {
        calls
            .lock()
            .unwrap()
            .contains(&format!("started:{session}"))
    })
    .await;
    sup.wait_or_cancel_settle_on(
        Some(&quark_core::HostId::from("m1")),
        &session,
        std::time::Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(
        calls
            .lock()
            .unwrap()
            .contains(&format!("cancelled:{session}")),
        "{:?}",
        calls.lock().unwrap()
    );
}

/// A host settle that reports failure at once (the link dropped)
/// while its process on the host keeps running.
struct LostLinkHostSettle(Arc<std::sync::atomic::AtomicBool>);

#[async_trait]
impl HostOpencodeSettle for LostLinkHostSettle {
    async fn settle(
        &self,
        _host: &quark_core::HostId,
        _session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        SettleOutcome::Failed
    }
}

#[tokio::test]
async fn a_resume_after_a_lost_link_waits_for_the_host_settle() {
    let env = Env::new();
    let remote_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_host_settle(Arc::new(LostLinkHostSettle(remote_running.clone())));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("settle reported over, remote still running", async || {
        remote_running.load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;
    // No local attempt is active any more, but the host still
    // runs a settle: the wait must ask the host and stop it.
    sup.wait_or_cancel_settle_on(
        Some(&quark_core::HostId::from("m1")),
        &session,
        std::time::Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(
        place.cancelled.lock().unwrap().contains(&session),
        "the host was never asked to stop its settle"
    );
    // The wait asked the host even though no local attempt was
    // active: the link had counted the settle over while the
    // relay's process kept running there.
}

#[tokio::test]
async fn a_resume_on_a_host_whose_session_is_gone_starts_fresh() {
    // The host's relay answers "no" for the session (the default
    // HostPlace answers not-proven, which is fresh at once): the
    // worker starts a new conversation instead of resuming the
    // gone id.
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_conversations(Arc::new(AlwaysConversations));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let old = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // Waking asks the host whether the session still exists; the
    // host says gone, so a new conversation starts instead of
    // resuming the gone id.
    place
        .session_gone
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(sup.wake_now(&p, &t, None).await.unwrap());
    eventually("new generation", async || {
        sup.tick().await.unwrap();
        agent_session(&sup, &p, &t) != old
    })
    .await;
}

#[tokio::test]
async fn a_host_resume_on_the_dummy_model_starts_fresh() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_conversations(Arc::new(AlwaysConversations));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let old = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // The cancel says the session is on the dummy model: the
    // wake must start a new conversation, not resume on it.
    place
        .start_fresh
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(sup.wake_now(&p, &t, None).await.unwrap());
    eventually("new generation", async || {
        sup.tick().await.unwrap();
        agent_session(&sup, &p, &t) != old
    })
    .await;
    assert!(
        !place.cancelled.lock().unwrap().is_empty(),
        "the wake never asked the host to cancel a settle"
    );
}

#[tokio::test]
async fn a_slow_host_cancel_does_not_hold_up_another_tasks_recovery() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let pty = Arc::new(PtySupervisor::new());
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_conversations(Arc::new(AlwaysConversations));
    let (p, t1) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let old = agent_session(&sup, &p, &t1);
    sup.steer(&p, &t1, "ship it", None).await.unwrap();
    eventually("host worker parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t1).unwrap().1.parked_since().is_some()
    })
    .await;
    place
        .slow_cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // A waiting message makes the next pass attempt the wake.
    sup.steer(&p, &t1, "fix the failing check", None)
        .await
        .unwrap();
    // A second, local task whose worker then dies: its recovery must
    // not wait on the first task's slow host cancel.
    let (p2, t2) = ids("t2");
    sup.spawn(env.request("t2")).await.unwrap();
    let t2_session = sup.task(&p2, &t2).unwrap().1.current.unwrap().session;
    pty.kill(&t2_session).await.unwrap();
    // One pass: the host task's wake defers on the slow cancel,
    // and the second task recovers in the same pass.
    let started = std::time::Instant::now();
    let _ = sup.tick().await.unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "pass waited on the slow host"
    );
    assert!(
        sup.task(&p, &t1).unwrap().1.parked_since().is_some(),
        "the host task was launched beside its settle"
    );
    assert!(
        place
            .cancel_started
            .load(std::sync::atomic::Ordering::SeqCst),
        "the host was never asked to stop its settle"
    );
    assert!(
        !place.cancel_done.load(std::sync::atomic::Ordering::SeqCst),
        "the slow cancel finished early"
    );
    // Recovery now runs as a background job: the pass only started
    // it, and the second task recovers without waiting for the host.
    eventually("second task recovered", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.session != t2_session)
    })
    .await;
    assert!(
        !place.cancel_done.load(std::sync::atomic::Ordering::SeqCst),
        "recovery waited for the slow host cancel"
    );
    // A message for the recovered task is delivered on the next pass,
    // still before the host cancel finishes.
    sup.steer(&p2, &t2, "hello again", None).await.unwrap();
    let generation = sup.task(&p2, &t2).unwrap().1.current.unwrap().id;
    eventually("message delivered", async || {
        sup.tick().await.unwrap();
        common::received(&env, "t2", &generation)
            .iter()
            .any(|line| line.contains("hello again"))
    })
    .await;
    assert!(
        !place.cancel_done.load(std::sync::atomic::Ordering::SeqCst),
        "delivery waited for the slow host cancel"
    );
    // Once the host answers, the parked worker resumes its session.
    eventually("host worker resumed", async || {
        let _ = sup.wake_now(&p, &t1, None).await.unwrap();
        sup.task(&p, &t1).unwrap().1.parked_since().is_none()
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t1), old);
}

#[tokio::test]
async fn a_slow_local_settle_does_not_hold_up_another_tasks_recovery() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let pty = Arc::new(PtySupervisor::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(SlowToStopSettle(calls.clone())));
    let (p, t1) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let old = agent_session(&sup, &p, &t1);
    sup.steer(&p, &t1, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t1).unwrap().1.parked_since().is_some()
    })
    .await;
    // Parking queued a settle that takes 2 s to stop once cancelled.
    eventually("settle running", async || {
        calls.lock().unwrap().contains(&format!("started:{old}"))
    })
    .await;
    let (p2, t2) = ids("t2");
    sup.spawn(env.request("t2")).await.unwrap();
    let t2_session = sup.task(&p2, &t2).unwrap().1.current.unwrap().session;
    pty.kill(&t2_session).await.unwrap();
    // One pass: the parked wake defers on the slow settle, and the
    // second task recovers in the same pass.
    let started = std::time::Instant::now();
    let _ = sup.tick().await.unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "pass waited on the slow local settle"
    );
    assert!(
        sup.task(&p, &t1).unwrap().1.parked_since().is_some(),
        "the parked task was launched beside its settle"
    );
    assert!(
        !calls.lock().unwrap().contains(&format!("stopped:{old}")),
        "the local settle stopped early"
    );
    // Recovery now runs as a background job: the pass only started
    // it, and the second task recovers without waiting for the settle.
    eventually("second task recovered", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.session != t2_session)
    })
    .await;
    assert!(
        !calls.lock().unwrap().contains(&format!("stopped:{old}")),
        "recovery waited for the slow local settle"
    );
    // Once it stops, the parked worker resumes its own session.
    eventually("parked worker resumed", async || {
        let _ = sup.wake_now(&p, &t1, None).await.unwrap();
        sup.task(&p, &t1).unwrap().1.parked_since().is_none()
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t1), old);
}

#[tokio::test]
async fn a_cancel_during_a_settle_wait_is_respected() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(SlowToStopSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    eventually("settle running", async || {
        calls
            .lock()
            .unwrap()
            .contains(&format!("started:{session}"))
    })
    .await;
    // A pass defers the wake on the slow settle; cancelling before
    // it stops must not be undone by a later wake of the cancelled
    // task, and the session must be settled again (the deferred
    // wake had already cancelled the running settle).
    sup.tick().await.unwrap();
    assert!(
        sup.task(&p, &t).unwrap().1.parked_since().is_some(),
        "the wake did not defer"
    );
    sup.cancel(&p, &t).await.unwrap();
    assert!(!sup.wake_now(&p, &t, None).await.unwrap());
    sup.tick().await.unwrap();
    assert_eq!(agent_session(&sup, &p, &t), session);
    assert!(
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::Cancelled,
        "the task was not left cancelled"
    );
    eventually("session settled again after cancel", async || {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == &format!("started:{session}"))
            .count()
            >= 2
    })
    .await;
}

/// A restore that takes 3 s every time and starts over if the
/// caller drops it, as a private-server restore does. The job must
/// run it once, to completion, not restart it on every pass.
struct SlowRestoreSettle(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl OpencodeSettle for SlowRestoreSettle {
    async fn settle(
        &self,
        _session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        SettleOutcome::Skipped
    }
    async fn restore_if_dummy(&self, session: &str) -> quark_supervisor::DummyRestore {
        self.0.lock().unwrap().push(session.to_string());
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        quark_supervisor::DummyRestore::Restored
    }
}

#[tokio::test]
async fn an_opened_terminal_wake_that_defers_is_remembered_by_ticks() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(SlowToStopSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    eventually("settle running", async || {
        calls
            .lock()
            .unwrap()
            .contains(&format!("started:{session}"))
    })
    .await;
    // Opening the terminal defers on the slow settle. No further
    // wake_now is called: ticks alone must wake the worker, which
    // only happens if the opening was remembered.
    assert!(!sup.wake_now(&p, &t, None).await.unwrap());
    eventually("woken by ticks alone", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t), session);
}

#[tokio::test]
async fn a_slow_restore_runs_once_to_completion_and_resumes() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(SlowRestoreSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // A pass defers while the restore runs in the background.
    sup.tick().await.unwrap();
    assert!(
        sup.task(&p, &t).unwrap().1.parked_since().is_some(),
        "the wake did not defer on the slow restore"
    );
    // The job finishes in the background; a later wake uses its
    // result, the same session resumes, and the restore ran once.
    eventually("woken", async || {
        sup.wake_now(&p, &t, None).await.unwrap()
            && sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t), session);
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| **c == session)
            .count(),
        1,
        "restore ran more than once: {:?}",
        calls.lock().unwrap()
    );
}

#[tokio::test]
async fn a_message_to_a_finished_worker_waits_for_the_settle_and_arrives_once() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = Arc::new(
        env.supervisor_with(pty.clone(), env.config())
            .await
            .with_conversations(Arc::new(AlwaysConversations))
            .with_settle(Arc::new(SlowToStopSettle(calls.clone()))),
    );
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let old = agent_session(&sup, &p, &t);
    // Unpushed work keeps the worktree, so the finished task can
    // be started again.
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "none meant", None).await.unwrap();
    eventually("task done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::Done
    })
    .await;
    let g = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    let _ = pty.kill(&g.session).await;
    eventually("exited and settle running", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .unwrap()
            .exited
            .is_some()
            && calls.lock().unwrap().contains(&format!("started:{old}"))
    })
    .await;
    // A person's message restarts the finished worker; it waits
    // for the settle job instead of erroring.
    let steer_task = sup.clone();
    let (p2, t2) = ids("t2");
    sup.spawn(env.request("t2")).await.unwrap();
    let t2_before = sup.task(&p2, &t2).unwrap().1.current.unwrap().id;
    let t2_session = sup.task(&p2, &t2).unwrap().1.current.unwrap().session;
    pty.kill(&t2_session).await.unwrap();
    let handle = tokio::spawn({
        let p = p.clone();
        let t = t.clone();
        async move {
            steer_task
                .steer(&p, &t, "fix the failing check", None)
                .await
        }
    });
    // Another task recovers while the person's restart waits.
    eventually("second task recovered", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.id != t2_before && g.exited.is_none())
    })
    .await;
    let id = handle.await.unwrap().unwrap();
    assert!(!id.is_empty());
    eventually("message delivered to the new generation", async || {
        let generation = sup.task(&p, &t).unwrap().1.current.unwrap().id;
        common::received(&env, "t1", &generation)
            .iter()
            .filter(|line| line.contains("fix the failing check"))
            .count()
            == 1
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t), old);
}

#[tokio::test]
async fn a_restart_during_a_settle_wait_still_recovers_the_task() {
    // A running settle-cancel job lives in the supervisor's
    // process, so a quarkd restart drops it: the new supervisor
    // starts a fresh job and asks again (idempotent), and the task
    // is still recovered, never beside a settle.
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let pty = Arc::new(PtySupervisor::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let session = {
        let sup = env
            .supervisor_with(pty.clone(), config)
            .await
            .with_conversations(Arc::new(AlwaysConversations))
            .with_settle(Arc::new(SlowToStopSettle(calls.clone())));
        let (p, t) = ids("t1");
        sup.spawn(oc_request(&env, "t1")).await.unwrap();
        let session = agent_session(&sup, &p, &t);
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("parked", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().1.parked_since().is_some()
        })
        .await;
        eventually("settle running", async || {
            calls
                .lock()
                .unwrap()
                .contains(&format!("started:{session}"))
        })
        .await;
        // Start a settle-cancel job, then restart the supervisor.
        sup.tick().await.unwrap();
        session
    };
    let sup2 = env
        .supervisor_with(pty, env.config())
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(SlowToStopSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup2.recover().await.unwrap();
    eventually("recovered after restart", async || {
        let _ = sup2.wake_now(&p, &t, None).await.unwrap();
        sup2.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    assert_eq!(agent_session(&sup2, &p, &t), session);
}

#[tokio::test]
async fn a_host_cancel_slow_every_time_makes_one_host_call() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_conversations(Arc::new(AlwaysConversations));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    place
        .slow_every
        .store(true, std::sync::atomic::Ordering::SeqCst);
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    // Several passes while the one host call runs: still one call.
    for _ in 0..3 {
        sup.tick().await.unwrap();
    }
    assert_eq!(
        place.cancelled.lock().unwrap().len(),
        1,
        "host asked more than once: {:?}",
        place.cancelled.lock().unwrap()
    );
    assert!(
        sup.task(&p, &t).unwrap().1.parked_since().is_some(),
        "the wake did not defer on the slow host cancel"
    );
    eventually("resumed after the host answers", async || {
        let _ = sup.wake_now(&p, &t, None).await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t), session);
    assert_eq!(
        place.cancelled.lock().unwrap().len(),
        1,
        "host asked again after the job finished: {:?}",
        place.cancelled.lock().unwrap()
    );
}

/// A host OpenCode task finished (unpushed work keeps its
/// worktree), with its session still existing on the host.
async fn host_finished(
    env: &Env,
    sup: &Supervisor,
    place: &Arc<LocalHost>,
) -> (ProjectId, TaskId, String) {
    let (p, t) = ids("t1");
    let mut req = oc_request(env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let session = agent_session(sup, &p, &t);
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "none meant", None).await.unwrap();
    eventually("task done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::Done
    })
    .await;
    let _ = place;
    (p, t, session)
}

async fn host_supervisor(
    env: &Env,
    config: quark_supervisor::Config,
    place: Arc<LocalHost>,
) -> (Supervisor, Arc<Mutex<Vec<(String, String)>>>) {
    let host_calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_conversations(Arc::new(AlwaysConversations))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    (sup, host_calls)
}
#[tokio::test]
async fn a_stale_job_failure_does_not_lock_out_a_finished_task() {
    let env = Env::new();
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let (sup, _host_calls) = host_supervisor(&env, env.config(), place.clone()).await;
    let (p, t, session) = host_finished(&env, &sup, &place).await;
    place
        .fail_cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // First message: the job fails. The message is taken back, so
    // it is not left queued to be delivered twice.
    assert!(sup.steer(&p, &t, "first try", None).await.is_err());
    assert!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .all(|s| !s.text.contains("first try")),
        "failed message stayed queued"
    );
    // Second message, inside the failure's growing wait: a person
    // gets a new try, not the recorded error.
    place
        .fail_cancel
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(sup.steer(&p, &t, "second try", None).await.is_ok());
    assert_eq!(agent_session(&sup, &p, &t), session);
    let generation = sup.task(&p, &t).unwrap().1.current.unwrap().id;
    let received = |env: &Env| {
        let path = env
            .dir
            .path()
            .join("host")
            .join("p")
            .join("t1")
            .join(&generation)
            .join("received");
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    for _ in 0..200 {
        if received(&env)
            .iter()
            .filter(|line| line.contains("second try"))
            .count()
            == 1
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        received(&env)
            .iter()
            .filter(|line| line.contains("second try"))
            .count(),
        1,
        "second message was not delivered exactly once"
    );
    assert!(
        !received(&env).iter().any(|line| line.contains("first try")),
        "the taken-back message was delivered"
    );
}

#[tokio::test]
async fn a_failed_job_deferrs_passes_without_host_work() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let (sup, _host_calls) = host_supervisor(&env, config, place.clone()).await;
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    place
        .fail_cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    // The wake's job fails; later passes defer inside its wait
    // without asking the host again or re-checking the session.
    eventually("job failed once", async || {
        sup.tick().await.unwrap();
        place.cancelled.lock().unwrap().len() == 1
    })
    .await;
    let checks = place
        .session_checks
        .load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..2 {
        sup.tick().await.unwrap();
    }
    assert_eq!(
        place.cancelled.lock().unwrap().len(),
        1,
        "a failed job was retried inside its wait"
    );
    assert_eq!(
        place
            .session_checks
            .load(std::sync::atomic::Ordering::SeqCst),
        checks,
        "host work repeated inside a failed job's wait"
    );
    assert!(
        sup.task(&p, &t).unwrap().1.parked_since().is_some(),
        "the worker woke on a failed job"
    );
}

/// A settle that stops as soon as it is cancelled, and a restore
/// that then takes 2 s: the job is still running, with no settle
/// active, when the cancel arrives.
struct QuickSettleSlowRestore(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl OpencodeSettle for QuickSettleSlowRestore {
    async fn settle(
        &self,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.lock().unwrap().push(format!("started:{session}"));
        while !cancel.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        SettleOutcome::Cancelled
    }
    async fn restore_if_dummy(&self, _session: &str) -> quark_supervisor::DummyRestore {
        self.0.lock().unwrap().push("restoring".to_string());
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        quark_supervisor::DummyRestore::Restored
    }
}

#[tokio::test]
async fn cancelling_while_a_job_runs_still_settles_locally() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(QuickSettleSlowRestore(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // Start the job; it cancels the settle at once, then runs its
    // 2 s restore, so no settle is active when the cancel arrives.
    // A waiting message makes the next pass attempt the wake.
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    eventually("restore running", async || {
        sup.tick().await.unwrap();
        calls.lock().unwrap().contains(&"restoring".to_string())
    })
    .await;
    sup.cancel(&p, &t).await.unwrap();
    eventually("settle ran again after the job ended", async || {
        sup.tick().await.unwrap();
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == &format!("started:{session}"))
            .count()
            >= 2
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t), session);
}

#[tokio::test]
async fn cancelling_while_a_job_runs_still_settles_on_a_host() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let host_calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_conversations(Arc::new(AlwaysConversations))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    place
        .slow_every
        .store(true, std::sync::atomic::Ordering::SeqCst);
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    // Wait until the job's host cancel has started, so the job
    // is running when the cancel arrives.
    eventually("host cancel started", async || {
        !place.cancelled.lock().unwrap().is_empty()
    })
    .await;
    let before = host_calls.lock().unwrap().len();
    // The job is running (3 s host cancel); cancel now.
    sup.cancel(&p, &t).await.unwrap();
    eventually("host settle ran again after the job ended", async || {
        sup.tick().await.unwrap();
        host_calls.lock().unwrap().len() > before
    })
    .await;
    assert_eq!(agent_session(&sup, &p, &t), session);
}

#[tokio::test]
async fn an_unused_clear_result_is_dropped_and_the_settle_queued() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let host_calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneHost {
            place: place.clone(),
        }))
        .with_conversations(Arc::new(AlwaysConversations))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let old = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    place
        .slow_every
        .store(true, std::sync::atomic::Ordering::SeqCst);
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    // The job becomes clear while nobody uses it: relaunch fresh
    // in the meantime, so no current generation holds the session.
    let before = host_calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(host, s)| host == "m1" && s == &old)
        .count();
    sup.relaunch(&p, &t, Default::default()).await.unwrap();
    assert_ne!(agent_session(&sup, &p, &t), old);
    // The sweep drops the unused result and queues the settle
    // again (the parking settle already ran once, before this).
    eventually("old session settled again after the sweep", async || {
        sup.tick().await.unwrap();
        host_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(host, s)| host == "m1" && s == &old)
            .count()
            > before
    })
    .await;
}

#[tokio::test]
async fn a_failed_message_to_a_finished_task_still_settles_the_session() {
    let env = Env::new();
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let (sup, host_calls) = host_supervisor(&env, env.config(), place.clone()).await;
    let (p, t, session) = host_finished(&env, &sup, &place).await;
    eventually("initial settle ran", async || {
        host_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(host, s)| host == "m1" && s == &session)
    })
    .await;
    let before = host_calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(host, s)| host == "m1" && s == &session)
        .count();
    place
        .fail_cancel
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(sup.steer(&p, &t, "please fix", None).await.is_err());
    // The failed job ended the hold without a launch using it:
    // the settle is queued again, so the session is settled.
    eventually("session settled after the failed message", async || {
        sup.tick().await.unwrap();
        host_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(host, s)| host == "m1" && s == &session)
            .count()
            > before
    })
    .await;
}

#[tokio::test]
async fn a_launch_failing_after_the_gate_still_settles_the_session() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let place = Arc::new(LocalHost {
        root: env.dir.path().join("host"),
        cancelled: Arc::default(),
        session_gone: Arc::default(),
        start_fresh: Arc::default(),
        slow_cancel: Arc::default(),
        cancel_started: Arc::default(),
        cancel_done: Arc::default(),
        slow_every: Arc::default(),
        fail_cancel: Arc::default(),
        session_checks: Arc::default(),
        fail_prepare: Arc::default(),
        read_fails: Arc::default(),
    });
    let (sup, host_calls) = host_supervisor(&env, config, place.clone()).await;
    let (p, t) = ids("t1");
    let mut req = oc_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    eventually("parking settle ran", async || {
        host_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(host, s)| host == "m1" && s == &session)
    })
    .await;
    let before = host_calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(host, s)| host == "m1" && s == &session)
        .count();
    // The gate clears, then the launch fails preparing the
    // harness: the hold ends without a launch using the session.
    place
        .fail_prepare
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(!sup.wake_now(&p, &t, None).await.unwrap());
    eventually("session settled after the failed launch", async || {
        sup.tick().await.unwrap();
        host_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(host, s)| host == "m1" && s == &session)
            .count()
            > before
    })
    .await;
}

#[tokio::test]
async fn a_second_failure_waits_longer_than_the_first() {
    // A parked worker with a message waiting, so ticks retry it.
    // The retry base is shortened to 400 ms for the test; the
    // first failure waits one base, the second two bases.
    quark_supervisor::RESUME_RETRY_BASE_MS.store(400, std::sync::atomic::Ordering::Relaxed);
    let result = async {
        let env = Env::new();
        let mut config = env.config();
        config.park_after = Some(std::time::Duration::ZERO);
        let place = Arc::new(LocalHost {
            root: env.dir.path().join("host"),
            cancelled: Arc::default(),
            session_gone: Arc::default(),
            start_fresh: Arc::default(),
            slow_cancel: Arc::default(),
            cancel_started: Arc::default(),
            cancel_done: Arc::default(),
            slow_every: Arc::default(),
            fail_cancel: Arc::default(),
            session_checks: Arc::default(),
            fail_prepare: Arc::default(),
            read_fails: Arc::default(),
        });
        let (sup, _host_calls) = host_supervisor(&env, config, place.clone()).await;
        let (p, t) = ids("t1");
        let mut req = oc_request(&env, "t1");
        req.assignment.host = Some(quark_core::HostId::from("m1"));
        sup.spawn(req).await.unwrap();
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("parked", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().1.parked_since().is_some()
        })
        .await;
        place
            .fail_cancel
            .store(true, std::sync::atomic::Ordering::SeqCst);
        sup.steer(&p, &t, "fix the failing check", None)
            .await
            .unwrap();
        eventually("first failure", async || {
            sup.tick().await.unwrap();
            place.cancelled.lock().unwrap().len() == 1
        })
        .await;
        // Past the first wait: a tick starts the second try.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        eventually("second failure", async || {
            sup.tick().await.unwrap();
            place.cancelled.lock().unwrap().len() == 2
        })
        .await;
        // Past one base again, but the second failure waits two:
        // no third try yet.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        sup.tick().await.unwrap();
        assert_eq!(
            place.cancelled.lock().unwrap().len(),
            2,
            "the second failure waited only as long as the first"
        );
    }
    .await;
    quark_supervisor::RESUME_RETRY_BASE_MS.store(30 * 1000, std::sync::atomic::Ordering::Relaxed);
    result
}

/// A settle that, like the real one, only clears the mark when the
/// claim is accepted for the deadline it was given: a settle asked
/// with a deadline later than another server's claim would clear
/// that server's mark.
type SettleCall = (String, Option<std::time::SystemTime>, bool);

struct ClaimSettle {
    db: std::path::PathBuf,
    calls: Arc<Mutex<Vec<SettleCall>>>,
}

#[async_trait]
impl OpencodeSettle for ClaimSettle {
    async fn settle(
        &self,
        session: &str,
        deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        let claim = {
            let Ok(con) = rusqlite::Connection::open(&self.db) else {
                return SettleOutcome::Settled;
            };
            con.query_row(
                "SELECT time_busy FROM session_v2 WHERE id = ?1",
                rusqlite::params![session],
                |r| r.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
        };
        let accepted =
            quark_supervisor::opencode_settle::claim_accepted(claim, deadline, None, None);
        self.calls
            .lock()
            .unwrap()
            .push((session.to_string(), deadline, accepted));
        if accepted {
            if let Ok(con) = rusqlite::Connection::open(&self.db) {
                let _ = con.execute(
                    "UPDATE session_v2 SET time_suspended = NULL WHERE id = ?1",
                    rusqlite::params![session],
                );
            }
        }
        SettleOutcome::Settled
    }
}

async fn held_sup(
    env: &Env,
) -> (
    Supervisor,
    Arc<Mutex<Vec<SettleCall>>>,
    std::sync::Arc<std::sync::Mutex<quark_harness::opencode::ServerState>>,
    std::path::PathBuf,
) {
    use std::sync::Mutex as StdMutex;
    let db = env.dir.path().join("opencode.db");
    let probe = std::sync::Arc::new(StdMutex::new(quark_harness::opencode::ServerState::Present));
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = std::time::Duration::ZERO;
    config.unknown_hold = std::time::Duration::from_secs(2);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(ClaimSettle {
            db: db.clone(),
            calls: calls.clone(),
        }))
        .with_server_probe({
            let probe = probe.clone();
            Arc::new(move |_| *probe.lock().unwrap())
        });
    (sup, calls, probe, db)
}

fn seed_claim(db: &std::path::Path, session: &str, claim: i64) {
    let con = rusqlite::Connection::open(db).unwrap();
    con.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
    )
    .unwrap();
    con.execute(
        "INSERT OR REPLACE INTO session_v2 VALUES (?1, '/w', ?2, ?2)",
        rusqlite::params![session, claim],
    )
    .unwrap();
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// A settle that blocks until `gate` opens (or is cancelled), so a
/// test can hold one running while another entry waits behind it.
/// With `fail_once_for`, the first call for that session fails
/// instead, leaving an entry waiting for its retry.
struct Gate {
    started: Mutex<Vec<String>>,
    calls: Mutex<Vec<(String, Option<std::time::SystemTime>)>>,
    cancelled: Mutex<Vec<String>>,
    gate: std::sync::atomic::AtomicBool,
    fail_once_for: Option<String>,
    failed: Mutex<std::collections::HashSet<String>>,
}

impl Gate {
    fn new(fail_once_for: Option<String>) -> Arc<Gate> {
        Arc::new(Gate {
            started: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            cancelled: Mutex::new(Vec::new()),
            gate: std::sync::atomic::AtomicBool::new(false),
            fail_once_for,
            failed: Mutex::new(std::collections::HashSet::new()),
        })
    }
}

struct GatedSettle(Arc<Gate>);

#[async_trait]
impl OpencodeSettle for GatedSettle {
    async fn settle(
        &self,
        session: &str,
        deadline: Option<std::time::SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> SettleOutcome {
        self.0.started.lock().unwrap().push(session.to_string());
        if self.0.fail_once_for.as_deref() == Some(session)
            && self.0.failed.lock().unwrap().insert(session.to_string())
        {
            self.0
                .calls
                .lock()
                .unwrap()
                .push((session.to_string(), deadline));
            return SettleOutcome::Failed;
        }
        while !self.0.gate.load(std::sync::atomic::Ordering::SeqCst) {
            if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                self.0.cancelled.lock().unwrap().push(session.to_string());
                return SettleOutcome::Cancelled;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        self.0
            .calls
            .lock()
            .unwrap()
            .push((session.to_string(), deadline));
        SettleOutcome::Settled
    }
}

async fn gated_sup(
    env: &Env,
    pty: &Arc<PtySupervisor>,
    probe: &std::sync::Arc<std::sync::Mutex<quark_harness::opencode::ServerState>>,
    unknown_hold: std::time::Duration,
    fail_once_for: Option<String>,
) -> (Supervisor, Arc<Gate>) {
    let db = env.dir.path().join("opencode.db");
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = std::time::Duration::ZERO;
    config.unknown_hold = unknown_hold;
    let gate = Gate::new(fail_once_for);
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(GatedSettle(gate.clone())))
        .with_server_probe({
            let probe = probe.clone();
            Arc::new(move |_| *probe.lock().unwrap())
        });
    (sup, gate)
}

/// Spawn a worker, read a steer into `InReview`, and kill its
/// session out from under the supervisor, so a fresh supervisor's
/// start sweep queues the session for settling.
async fn killed_in_review_worker(
    env: &Env,
    pty: &Arc<PtySupervisor>,
) -> (ProjectId, TaskId, quark_supervisor::Generation, i64) {
    let sup = env.supervisor_with(pty.clone(), env.config()).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .unwrap()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    pty.kill(&first.session).await.unwrap();
    drop(sup);
    (p, t, first, last_turn)
}

async fn wait_exited(sup: &Supervisor, p: &ProjectId, t: &TaskId) {
    eventually("exit recorded", async || {
        sup.tick().await.unwrap();
        sup.task(p, t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
}

/// A settle entry queued before the hold is not run while held,
/// and runs once after the release, with the end of the run as
/// its deadline.
#[tokio::test]
async fn a_pending_settle_is_not_run_while_live_held() {
    use std::sync::Mutex as StdMutex;
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let probe = std::sync::Arc::new(StdMutex::new(quark_harness::opencode::ServerState::Present));
    let (p, t, first, last_turn) = killed_in_review_worker(&env, &pty).await;
    let session = first.agent_session.clone().unwrap();
    let db = env.dir.path().join("opencode.db");
    // Claim in between the last turn and the exit: "cannot tell".
    seed_claim(&db, &session, last_turn + 1000);
    // Let the claim fall before the exit is recorded, so the
    // decision is "cannot tell", not live.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    // Long enough to outlast the sweep wait below, so the entry
    // is still held when it is picked.
    let (sup, gate) = gated_sup(&env, &pty, &probe, std::time::Duration::from_secs(5), None).await;
    // Occupy the settle loop with another session first, so the
    // sweep's entry for `session` waits behind it.
    sup.queue_settle("other-session", None);
    eventually("other settle running", async || {
        gate.started
            .lock()
            .unwrap()
            .contains(&"other-session".to_string())
    })
    .await;
    sup.recover().await.unwrap();
    // Let the start sweep queue the session behind the running
    // settle before any tick records the exit and sets the hold,
    // or the queue itself refuses it.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    wait_exited(&sup, &p, &t).await;
    // The hold is set at the exit; the pending entry must not run.
    gate.gate.store(true, std::sync::atomic::Ordering::SeqCst);
    eventually("other settle done", async || {
        sup.tick().await.unwrap();
        gate.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _)| s == "other-session")
    })
    .await;
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        !gate.started.lock().unwrap().contains(&session),
        "pending settle started while live-held: {:?}",
        gate.started.lock().unwrap()
    );
    let run_end = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited_at;
    eventually("settled after the release", async || {
        sup.tick().await.unwrap();
        gate.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _)| s == &session)
    })
    .await;
    let call = gate
        .calls
        .lock()
        .unwrap()
        .iter()
        .find(|(s, _)| s == &session)
        .cloned()
        .expect("no settle call for the session");
    assert_eq!(call.1, run_end, "deadline is not the run end");
    assert_eq!(
        gate.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s == &session)
            .count(),
        1,
        "settled more than once"
    );
}

/// A settle already running when the hold is set is cancelled,
/// and the session is settled once after the release, with the
/// end of the run as its deadline.
#[tokio::test]
async fn a_running_settle_is_cancelled_when_live_held() {
    use std::sync::Mutex as StdMutex;
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let probe = std::sync::Arc::new(StdMutex::new(quark_harness::opencode::ServerState::Present));
    let (p, t, first, last_turn) = killed_in_review_worker(&env, &pty).await;
    let session = first.agent_session.clone().unwrap();
    let db = env.dir.path().join("opencode.db");
    seed_claim(&db, &session, last_turn + 1000);
    // Let the claim fall before the exit is recorded, so the
    // decision is "cannot tell", not live.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let (sup, gate) = gated_sup(&env, &pty, &probe, std::time::Duration::from_secs(2), None).await;
    sup.recover().await.unwrap();
    eventually("settle running", async || {
        sup.tick().await.unwrap();
        gate.started.lock().unwrap().contains(&session)
    })
    .await;
    wait_exited(&sup, &p, &t).await;
    eventually("running settle cancelled", async || {
        sup.tick().await.unwrap();
        gate.cancelled.lock().unwrap().contains(&session)
    })
    .await;
    assert!(
        !gate
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _)| s == &session),
        "settled while live-held"
    );
    gate.gate.store(true, std::sync::atomic::Ordering::SeqCst);
    let run_end = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited_at;
    eventually("settled after the release", async || {
        sup.tick().await.unwrap();
        gate.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _)| s == &session)
    })
    .await;
    let call = gate
        .calls
        .lock()
        .unwrap()
        .iter()
        .find(|(s, _)| s == &session)
        .cloned()
        .expect("no settle call for the session");
    assert_eq!(call.1, run_end, "deadline is not the run end");
    assert_eq!(
        gate.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s == &session)
            .count(),
        1,
        "settled more than once"
    );
}

/// A settle waiting for its retry is not run while held, and is
/// settled once after the release, with the end of the run as
/// its deadline. The hold outlasts the retry wait.
#[tokio::test]
async fn a_retry_waiting_settle_is_not_run_while_live_held() {
    use std::sync::Mutex as StdMutex;
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let probe = std::sync::Arc::new(StdMutex::new(quark_harness::opencode::ServerState::Present));
    let (p, t, first, last_turn) = killed_in_review_worker(&env, &pty).await;
    let session = first.agent_session.clone().unwrap();
    let db = env.dir.path().join("opencode.db");
    seed_claim(&db, &session, last_turn + 1000);
    // Let the claim fall before the exit is recorded, so the
    // decision is "cannot tell", not live.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let (sup, gate) = gated_sup(
        &env,
        &pty,
        &probe,
        std::time::Duration::from_secs(65),
        Some(session.clone()),
    )
    .await;
    gate.gate.store(true, std::sync::atomic::Ordering::SeqCst);
    sup.recover().await.unwrap();
    eventually("first settle failed", async || {
        sup.tick().await.unwrap();
        gate.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _)| s == &session)
    })
    .await;
    let started_at = std::time::Instant::now();
    wait_exited(&sup, &p, &t).await;
    // The retry wait is 60 s; wait past it, still inside the hold.
    while started_at.elapsed() < std::time::Duration::from_secs(61) {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(
        gate.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s == &session)
            .count(),
        1,
        "retry ran while live-held"
    );
    let run_end = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited_at;
    // The hold runs out at 65 s from its start; poll until then.
    // Snapshot the calls once per pass: taking the lock twice
    // inside one `if let` would deadlock on the first guard.
    let mut settled = None;
    for _ in 0..100 {
        sup.tick().await.unwrap();
        let calls = gate.calls.lock().unwrap().clone();
        if calls.iter().filter(|(s, _)| s == &session).count() == 2 {
            // The second call: the first was the failed attempt,
            // queued by the sweep before the exit was recorded.
            settled = calls.into_iter().filter(|(s, _)| s == &session).nth(1);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let call = settled.expect("not settled after the hold ran out");
    assert_eq!(call.1, run_end, "deadline is not the run end");
}

#[tokio::test]
async fn a_proven_live_elsewhere_session_is_not_settled() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    seed_claim(&db, &session, now_ms() + 60_000);
    sup.tick().await.unwrap(); // Present baseline.
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "settled while live elsewhere: {:?}",
        calls.lock().unwrap()
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

#[tokio::test]
async fn a_cannot_tell_session_is_settled_only_after_the_hold() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    sup.steer(&p, &t, "resume now", None).await.unwrap();
    eventually("the steer read", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .any(|s| s.read_at.is_some())
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .unwrap()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // Claim after the last turn but before the first Gone: cannot tell.
    seed_claim(&db, &session, last_turn + 1000);
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    for _ in 0..5 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited
        .is_some());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(calls.lock().unwrap().is_empty(), "settled during the hold");
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    // The mark the other server relies on is still set.
    let con = rusqlite::Connection::open(&db).unwrap();
    let suspended: Option<i64> = con
        .query_row(
            "SELECT time_suspended FROM session_v2 WHERE id = ?1",
            rusqlite::params![session],
            |r| r.get(0),
        )
        .unwrap();
    assert!(suspended.is_some(), "the hold's mark was cleared");
    // After the hold the worker recovers; the settle queued then
    // is taken over by the resume job, as at a normal exit. The
    // hold is over, so cancelling the new worker settles again.
    eventually("recovered after the hold", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    sup.cancel(&p, &t).await.unwrap();
    eventually("settled once the hold is over", async || {
        !calls.lock().unwrap().is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_held_session_is_not_settled_after_a_restart() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    seed_claim(&db, &session, now_ms() + 60_000);
    sup.tick().await.unwrap();
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    // quarkd restarts during the hold, with the exit already recorded.
    let (sup2, calls2, probe2, _) = held_sup(&env).await;
    *probe2.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    let _ = probe;
    let _ = db;
    sup2.recover().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    for _ in 0..3 {
        sup2.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "settled after a restart during the hold"
    );
    assert!(
        calls2.lock().unwrap().is_empty(),
        "settled by the restarted supervisor during the hold"
    );
    assert_eq!(
        sup2.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

#[tokio::test]
async fn a_held_session_is_not_settled_when_cancelled() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    seed_claim(&db, &session, now_ms() + 60_000);
    sup.tick().await.unwrap();
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    sup.cancel(&p, &t).await.unwrap();
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "settled while cancelled and live elsewhere"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// In review with an "cannot tell" exit: not settled during the
/// hold, settled after it, and no new worker is started.
#[tokio::test]
async fn an_in_review_unknown_exit_is_settled_after_the_hold() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .unwrap()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    seed_claim(&db, &session, last_turn + 1000);
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    for _ in 0..5 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited
        .is_some());
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    assert!(calls.lock().unwrap().is_empty(), "settled during the hold");
    eventually("settled after the hold", async || {
        sup.tick().await.unwrap();
        !calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// Held as "cannot tell" by the server check, then the exit
/// decides `NotLive`: the settle is queued at the exit.
#[tokio::test]
async fn an_in_review_exit_decided_not_live_after_a_cannot_tell_hold_is_settled() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .unwrap()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    seed_claim(&db, &session, last_turn + 1000);
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    // The check holds it as "cannot tell" and ends the screen.
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    // Before the exit is recorded, the claim becomes this
    // worker's own: the exit decides `NotLive`.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_busy = ?2 WHERE id = ?1",
            rusqlite::params![session, last_turn],
        )
        .unwrap();
    }
    eventually("settled at the exit", async || {
        sup.tick().await.unwrap();
        !calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// Cancelled while only "cannot tell": not settled at once,
/// settled once the hold runs out.
#[tokio::test]
async fn a_cancelled_unknown_hold_is_settled_after_the_hold() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    sup.steer(&p, &t, "resume now", None).await.unwrap();
    eventually("the steer read", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .any(|s| s.read_at.is_some())
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .unwrap()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    seed_claim(&db, &session, last_turn + 1000);
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    for _ in 0..5 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited
        .is_some());
    sup.cancel(&p, &t).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        calls.lock().unwrap().is_empty(),
        "settled at cancel, before the hold ran out"
    );
    eventually("settled after the hold", async || {
        sup.tick().await.unwrap();
        !calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// Proven live in review: still not settled, and settled once the
/// other server's mark clears.
#[tokio::test]
async fn a_proven_live_in_review_session_is_settled_only_when_the_mark_clears() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let session = first.agent_session.clone().unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    seed_claim(&db, &session, now_ms() + 60_000);
    sup.tick().await.unwrap();
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    for _ in 0..5 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "settled while proven live"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_suspended = NULL WHERE id = ?1",
            rusqlite::params![session],
        )
        .unwrap();
    }
    eventually("settled when the mark clears", async || {
        sup.tick().await.unwrap();
        !calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
}

/// Proven live in review, across a restart of quarkd: the new
/// supervisor holds the session at start, settles it when the
/// mark clears, and starts no new worker.
#[tokio::test]
async fn a_proven_live_in_review_session_survives_a_restart() {
    use std::sync::Mutex as StdMutex;
    let env = Env::new();
    let db = env.dir.path().join("opencode.db");
    let probe = std::sync::Arc::new(StdMutex::new(quark_harness::opencode::ServerState::Present));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = std::time::Duration::ZERO;
    config.unknown_hold = std::time::Duration::from_secs(2);
    let (p, t) = ids("t1");
    let first = {
        let sup = env
            .supervisor_with(pty.clone(), config.clone())
            .await
            .with_conversations(Arc::new(AlwaysConversations))
            .with_settle(Arc::new(ClaimSettle {
                db: db.clone(),
                calls: calls.clone(),
            }))
            .with_server_probe({
                let probe = probe.clone();
                Arc::new(move |_| *probe.lock().unwrap())
            });
        let first = sup
            .spawn(oc_request(&env, "t1"))
            .await
            .unwrap()
            .current
            .unwrap();
        let session = first.agent_session.clone().unwrap();
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("review", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
        })
        .await;
        seed_claim(&db, &session, now_ms() + 60_000);
        sup.tick().await.unwrap();
        *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
        eventually("reported live elsewhere", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t)
                .unwrap()
                .1
                .health()
                .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
                && sup
                    .task(&p, &t)
                    .unwrap()
                    .1
                    .current
                    .as_ref()
                    .is_some_and(|g| g.exited.is_some())
        })
        .await;
        assert!(calls.lock().unwrap().is_empty(), "settled during the hold");
        first
    };
    // A fresh supervisor on the same log, as at quarkd start.
    let sup = env
        .supervisor_with(pty, config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(ClaimSettle {
            db: db.clone(),
            calls: calls.clone(),
        }))
        .with_server_probe({
            let probe = probe.clone();
            Arc::new(move |_| *probe.lock().unwrap())
        });
    sup.recover().await.unwrap();
    for _ in 0..5 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "settled after the restart while the mark is set"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id,
        "a new worker was started after the restart"
    );
    let session = first.agent_session.clone().unwrap();
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_suspended = NULL WHERE id = ?1",
            rusqlite::params![session],
        )
        .unwrap();
    }
    eventually("settled when the mark clears", async || {
        sup.tick().await.unwrap();
        !calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// Held as "cannot tell", then relaunched onto a fresh session:
/// the old session is settled, the new one is not touched.
#[tokio::test]
async fn a_relaunched_held_session_is_settled_on_the_old_session() {
    let env = Env::new();
    let (sup, calls, probe, db) = held_sup(&env).await;
    let (p, t) = ids("t1");
    let first = sup
        .spawn(oc_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let old = first.agent_session.clone().unwrap();
    sup.steer(&p, &t, "resume now", None).await.unwrap();
    eventually("the steer read", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .any(|s| s.read_at.is_some())
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .unwrap()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    seed_claim(&db, &old, last_turn + 1000);
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    *probe.lock().unwrap() = quark_harness::opencode::ServerState::Gone;
    for _ in 0..5 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited
        .is_some());
    let run_end = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited_at;
    assert!(run_end.is_some(), "no end recorded for the old run");
    assert!(calls.lock().unwrap().is_empty(), "settled during the hold");
    let new = sup.relaunch(&p, &t, Default::default()).await.unwrap();
    let new_session = new.agent_session.clone().unwrap();
    assert_ne!(old, new_session);
    eventually("old session settled", async || {
        sup.tick().await.unwrap();
        calls.lock().unwrap().iter().any(|(s, _, _)| s == &old)
    })
    .await;
    // The settle gets the end of the old generation's run as its
    // deadline, not none: a later claim is another server's, and
    // the fake settle accepts only a claim at or before it. The
    // hold was marked before the exit was recorded and filled in
    // afterwards, and re-marking it did not lengthen it past
    // `unknown_hold` from the first mark.
    let old_call = calls
        .lock()
        .unwrap()
        .iter()
        .find(|(s, _, _)| s == &old)
        .cloned()
        .expect("no settle call for the old session");
    assert_eq!(old_call.1, run_end, "settle deadline is not the run end");
    assert!(old_call.2, "settle was not handed an accepted deadline");
    assert!(
        !calls
            .lock()
            .unwrap()
            .iter()
            .any(|(s, _, _)| s == &new_session),
        "the new session was settled"
    );
}

#[tokio::test]
async fn a_worker_lost_in_review_with_a_round_open_is_held_when_live_elsewhere() {
    use std::sync::Mutex as StdMutex;
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let first = {
        let sup = env.supervisor(pty.clone()).await;
        let first = sup
            .spawn(oc_request(&env, "t1"))
            .await
            .unwrap()
            .current
            .unwrap();
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("review", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
        })
        .await;
        sup.steer(&p, &t, "resume the review work", None)
            .await
            .unwrap();
        eventually("a round open", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().1.round_open()
        })
        .await;
        sup.steer(&p, &t, "fix the last comment", None)
            .await
            .unwrap();
        eventually("the unread steer", async || {
            sup.tick().await.unwrap();
            common::received(&env, "t1", &first.id)
                .iter()
                .any(|l| l == "fix the last comment")
        })
        .await;
        pty.kill(&first.session).await.unwrap();
        first
    };
    let session = first.agent_session.clone().unwrap();
    let db = env.dir.path().join("opencode.db");
    let probe = Arc::new(StdMutex::new(quark_harness::opencode::ServerState::Present));
    let (sup, gate) = gated_sup(&env, &pty, &probe, std::time::Duration::from_secs(5), None).await;
    gate.gate.store(true, std::sync::atomic::Ordering::SeqCst);
    wait_exited(&sup, &p, &t).await;
    // Another server claims the session after the exit: held,
    // told once, not started.
    seed_claim(&db, &session, now_ms() + 1000);
    eventually("held live", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    // Told exactly once in the log, before the restart.
    assert_eq!(live_unhealthy_events(&env).await, 1);
    // A restart forgets nothing: several passes, still held,
    // still told exactly once.
    let (sup2, gate2) =
        gated_sup(&env, &pty, &probe, std::time::Duration::from_secs(5), None).await;
    gate2.gate.store(true, std::sync::atomic::Ordering::SeqCst);
    for _ in 0..3 {
        sup2.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        sup2.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    assert_eq!(live_unhealthy_events(&env).await, 1);
    // The mark clears: started again on the same conversation.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "DELETE FROM session_v2 WHERE id = ?1",
            rusqlite::params![session],
        )
        .unwrap();
    }
    eventually("recovered after the hold", async || {
        sup2.tick().await.unwrap();
        sup2.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    assert_eq!(
        sup2.task(&p, &t).unwrap().1.current.unwrap().cause,
        quark_supervisor::Cause::Recover
    );
}

/// How many `supervisor.unhealthy` events with the live-elsewhere
/// reason are in the log.
async fn live_unhealthy_events(env: &Env) -> usize {
    env.log()
        .read(quark_core::Seq::ZERO, 100_000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind.as_str() == "supervisor.unhealthy"
                && e.payload.get("reason").and_then(|v| v.as_str())
                    == Some(quark_supervisor::Supervisor::LIVE_REASON)
        })
        .count()
}
