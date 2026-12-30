//! A slow worker host must not hold up a supervision pass: recovery,
//! wake and a resumed spawn run as a background job per task, so one
//! host's slow step only holds up its own workers. The host is a fake
//! whose steps sleep; the supervisor's retry wait is its `Config`.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::{eventually, Env};
use quark_core::isolation::IsolationMode;
use quark_core::session::{SessionBackend, SessionId, SessionInfo, SessionSpec, TermSize};
use quark_core::worktree::{
    ProviderStatus, ReturnOutcome, Worktree, WorktreeProvider, WorktreeRequest,
};
use quark_core::{CoreError, HostId, ProjectId, Result, TaskId};
use quark_sessions::pty::PtySupervisor;
use quark_supervisor::{
    Assignment, Generation, HostPlace, SpawnRequest, Supervisor, WorkerHosts, WorkerUrls,
};

fn ids(task: &str) -> (ProjectId, TaskId) {
    (ProjectId::from("p"), TaskId::from(task))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlowStep {
    Ready,
    Worktree,
    Restore,
    SessionCheck,
    Prepare,
    Create,
    /// Sleep after the backend has created the session, before
    /// the launch records it: a crash here leaves an orphan.
    AfterCreate,
}

/// A worker host whose one chosen step sleeps 2 s; every other step
/// answers at once. `delay` is how long the slow step sleeps.
struct SlowHost {
    root: std::path::PathBuf,
    step: Arc<Mutex<Option<SlowStep>>>,
    delay: Duration,
    /// Panic in `prepare` while set: a job dropped by a panic must
    /// clear its `running` flag and be retried.
    panic_prepare: Arc<Mutex<bool>>,
    /// Fail the next `prepare` once, then answer normally.
    fail_prepare_once: Arc<Mutex<bool>>,
    /// Answer "unknown" to the next session-existence check.
    unknown_session: Arc<Mutex<bool>>,
    /// Fail the next host-ready call once, then answer normally.
    fail_ready_once: Arc<Mutex<bool>>,
    /// Fail every host-ready call while set.
    fail_ready_always: Arc<Mutex<bool>>,
    /// How many host-ready calls have been made.
    ready_attempts: Arc<Mutex<usize>>,
    /// How many `prepare` calls have been made, by worktree folder
    /// name (e.g. `wt-t1`): a recovery or wake job has started when
    /// its task's count rises, before the slow step holds it.
    prepare_calls: Arc<Mutex<BTreeMap<String, usize>>>,
}

impl SlowHost {
    fn prepare_count(&self, task: &str) -> usize {
        self.prepare_calls
            .lock()
            .unwrap()
            .get(&format!("wt-{task}"))
            .copied()
            .unwrap_or(0)
    }
}

async fn maybe_slow(host: &SlowHost, step: SlowStep) {
    if *host.step.lock().unwrap() == Some(step) {
        tokio::time::sleep(host.delay).await;
    }
}

#[async_trait]
impl HostPlace for SlowHost {
    fn state_dir(&self) -> std::path::PathBuf {
        self.root.clone()
    }
    fn worker_urls(&self) -> WorkerUrls {
        WorkerUrls {
            base: "http://127.0.0.1:1".into(),
        }
    }
    async fn write_private(&self, path: &std::path::Path, bytes: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
        Ok(())
    }
    async fn read_from(&self, path: &std::path::Path, offset: u64) -> Result<(u64, Vec<u8>)> {
        match std::fs::read(path) {
            Ok(bytes) => Ok((offset, bytes[offset as usize..].to_vec())),
            Err(_) => Ok((offset, vec![])),
        }
    }
    async fn remove(&self, path: &std::path::Path) -> Result<()> {
        let _ = std::fs::remove_file(path);
        Ok(())
    }
    async fn restore_conversation(
        &self,
        _manifest: &quark_core::HarnessManifest,
        _cwd: &std::path::Path,
        _since: Option<std::time::SystemTime>,
    ) -> Result<bool> {
        maybe_slow(self, SlowStep::Restore).await;
        Ok(false)
    }
    async fn has_conversation(
        &self,
        _manifest: &quark_core::HarnessManifest,
        _cwd: &std::path::Path,
        _since: Option<std::time::SystemTime>,
    ) -> Result<bool> {
        Ok(true)
    }
    async fn opencode_session_exists(
        &self,
        _session: &str,
    ) -> Result<Option<quark_harness::opencode::SessionState>> {
        maybe_slow(self, SlowStep::SessionCheck).await;
        if *self.unknown_session.lock().unwrap() {
            return Ok(None);
        }
        Ok(Some(quark_harness::opencode::SessionState::Present))
    }
    async fn opencode_config_set(&self) -> Result<Option<quark_harness::opencode::ConfigPresence>> {
        Ok(None)
    }
    async fn unpushed_commits(
        &self,
        worktree: &quark_core::worktree::Worktree,
    ) -> Result<quark_supervisor::Unpushed> {
        Ok(
            quark_worktree::checks::unpushed_commits_in(&worktree.path, Some(&worktree.repo))
                .await
                .map(quark_supervisor::Unpushed::Known)
                .unwrap_or(quark_supervisor::Unpushed::Unknown),
        )
    }

    async fn prepare(
        &self,
        _manifest: &quark_core::HarnessManifest,
        folder: &std::path::Path,
        _env: &BTreeMap<String, String>,
    ) -> Result<Option<bool>> {
        // Count on entry, before the slow step: the call proves a job
        // for this task is under way even while it is still held.
        if let Some(name) = folder.file_name().and_then(|n| n.to_str()) {
            *self
                .prepare_calls
                .lock()
                .unwrap()
                .entry(name.to_string())
                .or_insert(0) += 1;
        }
        if *self.panic_prepare.lock().unwrap() {
            panic!("prepare blew up");
        }
        maybe_slow(self, SlowStep::Prepare).await;
        if *self.fail_prepare_once.lock().unwrap() {
            *self.fail_prepare_once.lock().unwrap() = false;
            return Err(CoreError::Backend("prepare is unreachable".into()));
        }
        Ok(None)
    }
}

struct OneSlowHost {
    place: Arc<SlowHost>,
    /// Whether `connected` reports the host; set false to take it
    /// away, true to bring it back.
    connected: Arc<Mutex<bool>>,
}

#[async_trait]
impl WorkerHosts for OneSlowHost {
    async fn ready(&self, _host: &HostId) -> Result<Arc<dyn HostPlace>> {
        *self.place.ready_attempts.lock().unwrap() += 1;
        if *self.place.fail_ready_always.lock().unwrap() {
            return Err(CoreError::Backend("host not ready".into()));
        }
        if *self.place.fail_ready_once.lock().unwrap() {
            *self.place.fail_ready_once.lock().unwrap() = false;
            return Err(CoreError::Backend("host not ready".into()));
        }
        maybe_slow(self.place.as_ref(), SlowStep::Ready).await;
        Ok(self.place.clone())
    }
    fn connected(&self, _host: &HostId) -> Option<Arc<dyn HostPlace>> {
        (*self.connected.lock().unwrap()).then(|| self.place.clone() as Arc<dyn HostPlace>)
    }
    fn wake(&self, _host: &HostId) {}
}

/// Worktree provider that sleeps before taking a worker host's clone.
struct SlowWorktrees {
    inner: Arc<common::GitWorktrees>,
    step: Arc<Mutex<Option<SlowStep>>>,
    delay: Duration,
}

#[async_trait]
impl WorktreeProvider for SlowWorktrees {
    async fn get(&self, request: &WorktreeRequest) -> Result<Worktree> {
        if request.host.is_some() && *self.step.lock().unwrap() == Some(SlowStep::Worktree) {
            tokio::time::sleep(self.delay).await;
        }
        self.inner.get(request).await
    }
    async fn return_worktree(&self, wt: &Worktree) -> Result<ReturnOutcome> {
        self.inner.return_worktree(wt).await
    }
    async fn return_merged(&self, wt: &Worktree) -> Result<ReturnOutcome> {
        self.inner.return_merged(wt).await
    }
    async fn discard_worktree(&self, wt: &Worktree) -> Result<ReturnOutcome> {
        self.inner.discard_worktree(wt).await
    }
    async fn lease(&self, request: &WorktreeRequest, owner: &str) -> Result<Worktree> {
        self.inner.lease(request, owner).await
    }
    async fn status(&self) -> Result<ProviderStatus> {
        self.inner.status().await
    }
}

/// Sessions that sleep before creating a worker host's session.

#[async_trait]
impl SessionBackend for SlowSessions {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    async fn attach(&self, id: &SessionId) -> Result<Box<dyn quark_core::session::OutputStream>> {
        self.inner.attach(id).await
    }
    async fn resize(&self, id: &SessionId, size: TermSize) -> Result<()> {
        self.inner.resize(id, size).await
    }
    async fn create(&self, spec: &SessionSpec) -> Result<SessionInfo> {
        if spec.host.is_some() && *self.step.lock().unwrap() == Some(SlowStep::Create) {
            tokio::time::sleep(self.delay).await;
        }
        let info = self.inner.create(spec).await?;
        if spec.host.is_some() && *self.step.lock().unwrap() == Some(SlowStep::AfterCreate) {
            tokio::time::sleep(self.delay).await;
        }
        Ok(info)
    }
    async fn input(&self, id: &SessionId, bytes: &[u8]) -> Result<()> {
        self.inner.input(id, bytes).await
    }
    async fn snapshot(&self, id: &SessionId) -> Result<quark_core::session::Snapshot> {
        self.inner.snapshot(id).await
    }
    async fn kill(&self, id: &SessionId) -> Result<()> {
        if *self.hang_kill.lock().unwrap() {
            tokio::time::sleep(self.delay).await;
        }
        self.inner.kill(id).await
    }
    async fn list(&self) -> Result<Vec<SessionInfo>> {
        // When `fail_relist` is set, the first list misses every
        // session and the second fails: the pass's snapshot and
        // its re-list, in that order.
        let planned = {
            let plan = self.list_plan.lock().unwrap();
            if !*plan {
                None
            } else {
                let mut calls = self.list_calls.lock().unwrap();
                let call = *calls;
                *calls += 1;
                Some(call)
            }
        };
        match planned {
            Some(1) => return Err(CoreError::Backend("list failed".into())),
            Some(0) => return Ok(vec![]),
            _ => self.inner.list().await,
        }
    }
}

/// Sessions with a plan for `list`: see [`SlowSessions::list`].
struct SlowSessions {
    inner: Arc<PtySupervisor>,
    step: Arc<Mutex<Option<SlowStep>>>,
    delay: Duration,
    list_plan: Arc<Mutex<bool>>,
    list_calls: Arc<Mutex<usize>>,
    /// Sleep in `kill` while set, to hold a launch's cleanup.
    hang_kill: Arc<Mutex<bool>>,
}

/// A supervisor over a slow host, with a parked host worker and a
/// local worker whose session then dies. `step` slows one host step.
async fn slow_setup(
    env: &Env,
    slow_step: SlowStep,
    max_workers: Option<usize>,
    harness: &str,
) -> (Supervisor, Arc<PtySupervisor>, Arc<Mutex<Option<SlowStep>>>) {
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.max_workers = max_workers;
    let step = Arc::new(Mutex::new(None));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_secs(2),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let pty = Arc::new(PtySupervisor::new());
    let sessions: Arc<dyn SessionBackend> = Arc::new(SlowSessions {
        inner: pty.clone(),
        step: step.clone(),
        delay: Duration::from_secs(2),
        list_plan: Arc::new(Mutex::new(false)),
        list_calls: Arc::new(Mutex::new(0)),
        hang_kill: Arc::new(Mutex::new(false)),
    });
    let worktrees: Arc<dyn WorktreeProvider> = Arc::new(SlowWorktrees {
        inner: env.worktrees.clone(),
        step: step.clone(),
        delay: Duration::from_secs(2),
    });
    let sup = Supervisor::open(
        env.log(),
        env.manifests.clone(),
        worktrees,
        sessions,
        Arc::new(common::NativeOnly),
        config,
    )
    .await
    .unwrap()
    .with_hosts(Arc::new(OneSlowHost {
        place: host,
        connected: Arc::new(Mutex::new(true)),
    }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    req.assignment.harness = harness.into();
    if harness == "ses" {
        req.assignment.model = Some("genesis/glimmer".into());
        req.assignment.effort = None;
    }
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("host worker parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    *step.lock().unwrap() = Some(slow_step);
    // A local worker, then its session dies: its recovery must not
    // wait on the host worker's slow wake.
    let (p2, t2) = ids("t2");
    sup.spawn(env.request("t2")).await.unwrap();
    let t2_session = sup.task(&p2, &t2).unwrap().1.current.unwrap().session;
    pty.kill(&t2_session).await.unwrap();
    (sup, pty, step)
}

/// One pass starts the host wake as a job and recovers the local
/// worker without waiting for the slow step.
async fn slow_step_does_not_hold_up_the_pass(step: SlowStep, harness: &str) {
    let env = Env::new();
    let (sup, _pty, _step) = slow_setup(&env, step, None, harness).await;
    let (p, t) = ids("t1");
    let (p2, t2) = ids("t2");
    let t2_session = sup.task(&p2, &t2).unwrap().1.current.unwrap().session;
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let _ = sup.tick().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "pass waited on the slow {step:?} step"
    );
    assert!(
        sup.task(&p, &t).unwrap().1.parked_since().is_some(),
        "host worker launched beside its slow step"
    );
    eventually("local worker recovered", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.session != t2_session)
    })
    .await;
    eventually("host worker woken", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
}

#[tokio::test]
async fn slow_host_ready_does_not_hold_up_the_pass() {
    slow_step_does_not_hold_up_the_pass(SlowStep::Ready, "fake").await;
}

#[tokio::test]
async fn slow_worktree_retake_does_not_hold_up_the_pass() {
    slow_step_does_not_hold_up_the_pass(SlowStep::Worktree, "fake").await;
}

#[tokio::test]
async fn slow_conversation_restore_does_not_hold_up_the_pass() {
    slow_step_does_not_hold_up_the_pass(SlowStep::Restore, "fake").await;
}

#[tokio::test]
async fn slow_prepare_does_not_hold_up_the_pass() {
    slow_step_does_not_hold_up_the_pass(SlowStep::Prepare, "fake").await;
}

#[tokio::test]
async fn slow_session_create_does_not_hold_up_the_pass() {
    slow_step_does_not_hold_up_the_pass(SlowStep::Create, "fake").await;
}

#[tokio::test]
async fn slow_session_check_does_not_hold_up_the_pass() {
    slow_step_does_not_hold_up_the_pass(SlowStep::SessionCheck, "ses").await;
}

/// Cancelling while a wake job is on a slow host step leaves no
/// worker running: the cancel waits for the job, then stops what it
/// made, and the task ends cancelled.
#[tokio::test]
async fn cancelling_during_a_wake_job_leaves_no_worker() {
    let env = Env::new();
    let (sup, _pty, _step) = slow_setup(&env, SlowStep::Prepare, None, "fake").await;
    let (p, t) = ids("t1");
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    sup.tick().await.unwrap();
    sup.cancel(&p, &t).await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::Cancelled
    );
    assert!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_none_or(|g| g.exited.is_some()),
        "a worker was left running after the cancel"
    );
}

/// A limit does not stop recovery: every worker of a full Project
/// that crashes together comes back, and a limit lowered below their
/// number does not leave them dead. The slow `Prepare` step holds
/// each recovery job long enough to prove, per task, that its own
/// job was started while the other's was still under way: the
/// `prepare` count for each task rises before the step holds it,
/// and neither task has a new generation yet at that point.
async fn all_crashed_workers_come_back(max_before: Option<usize>, lower_after: bool) {
    let env = Env::new();
    let mut config = env.config();
    config.restart_retry_base = Duration::from_millis(10);
    config.max_workers = max_before;
    let step = Arc::new(Mutex::new(Some(SlowStep::Prepare)));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_secs(3),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host.clone(),
            connected: Arc::new(Mutex::new(true)),
        }));
    // Spawn both and prove both are running before anything dies:
    // no message is sent, so no task can report `done` and leave
    // review with no open round, where no recovery would be needed.
    let mut generations = Vec::new();
    for task in ["t1", "t2"] {
        let (p, t) = ids(task);
        let mut req = env.request(task);
        req.assignment.host = Some(HostId::from("m1"));
        sup.spawn(req).await.unwrap();
        generations.push(sup.task(&p, &t).unwrap().1.current.unwrap());
    }
    eventually("both workers running", async || {
        sup.tick().await.unwrap();
        ["t1", "t2"].iter().all(|task| {
            let (p, t) = ids(task);
            let (record, worker) = sup.task(&p, &t).unwrap();
            record.state == quark_systems::TaskState::Running
                && worker.current.is_some_and(|g| g.exited.is_none())
        })
    })
    .await;
    let baseline: Vec<usize> = ["t1", "t2"]
        .iter()
        .map(|task| host.prepare_count(task))
        .collect();
    if lower_after {
        sup.with_worker_limit(Arc::new(FixedLimit(1)));
    }
    // Both sessions die; a pass must start both recovery jobs.
    for gen in &generations {
        pty.kill(&gen.session).await.unwrap();
    }
    // A killed session may take a pass to be noticed: wait, by
    // polling, until each task's own `prepare` has been entered
    // while neither task has yet a new generation, so both jobs
    // are under way at the same time and neither has finished.
    // A task whose job was not started never raises its count.
    eventually("both recovery jobs under way", async || {
        sup.tick().await.unwrap();
        ["t1", "t2"]
            .iter()
            .zip(&baseline)
            .zip(&generations)
            .all(|((task, &base), gen)| {
                let (p, t) = ids(task);
                host.prepare_count(task) > base
                    && sup
                        .task(&p, &t)
                        .unwrap()
                        .1
                        .current
                        .is_some_and(|g| g.id == gen.id)
            })
    })
    .await;
    for (task, gen) in ["t1", "t2"].into_iter().zip(&generations) {
        let (p, t) = ids(task);
        eventually("worker recovered", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t)
                .unwrap()
                .1
                .current
                .is_some_and(|g| g.exited.is_none() && g.id != gen.id)
        })
        .await;
    }
}

struct FixedLimit(usize);

#[async_trait]
impl quark_supervisor::WorkerLimit for FixedLimit {
    async fn max_workers(&self, _project: &ProjectId) -> Option<usize> {
        Some(self.0)
    }
}

#[tokio::test]
async fn all_workers_of_a_full_project_crash_together_and_come_back() {
    all_crashed_workers_come_back(Some(2), false).await;
}

#[tokio::test]
async fn workers_come_back_after_the_limit_is_lowered_below_them() {
    all_crashed_workers_come_back(Some(2), true).await;
}

/// A job running for a task in another Project takes no room: a
/// finished task in this Project still restarts under a limit of one.
#[tokio::test]
async fn a_job_in_another_project_takes_no_room() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(10);
    config.max_workers = Some(1);
    let step = Arc::new(Mutex::new(None));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_secs(2),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    // A host worker in another Project, parked and woken slowly.
    let (qp, qt) = (ProjectId::from("q"), TaskId::from("t1"));
    let mut req = env.request("t1");
    req.project = qp.clone();
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&qp, &qt, "ship it", None).await.unwrap();
    eventually("host worker parked", async || {
        sup.tick().await.unwrap();
        sup.task(&qp, &qt).unwrap().1.parked_since().is_some()
    })
    .await;
    // A finished task here, with its worktree kept.
    let (p, t) = ids("t2");
    sup.spawn(env.request("t2")).await.unwrap();
    sup.complete(&p, &t).await.unwrap();
    *step.lock().unwrap() = Some(SlowStep::Prepare);
    sup.steer(&qp, &qt, "wake it", None).await.unwrap();
    // The wake job is still running on the slow step; restarting the
    // finished task must not count it against this Project's limit.
    // No tick in between: a pass would give the finished task's
    // worktree back.
    let started = std::time::Instant::now();
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    eventually("finished task restarted", async || {
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_none())
    })
    .await;
}

/// A job that panics clears `running` as a failed attempt: the task
/// is retried after the growing wait and comes back.
#[tokio::test]
async fn a_panicking_wake_job_is_retried_not_left_running() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(10);
    let step = Arc::new(Mutex::new(None));
    let panic_prepare = Arc::new(Mutex::new(false));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_millis(10),
        panic_prepare: panic_prepare.clone(),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    *panic_prepare.lock().unwrap() = true;
    sup.steer(&p, &t, "wake it", None).await.unwrap();
    sup.tick().await.unwrap();
    // Let the attempt panic, then stop panicking so the retry can run.
    tokio::time::sleep(Duration::from_millis(300)).await;
    *panic_prepare.lock().unwrap() = false;
    // The first attempt panics; a steer must not hang on a stuck
    // `running` flag, and the retry must bring the worker back.
    let got = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            sup.tick().await.unwrap();
            if sup.task(&p, &t).unwrap().1.parked_since().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        got.is_ok(),
        "woken worker never came back after a panicking job"
    );
}

/// A wake job shut down by killing its runtime mid-flight, then a
/// fresh supervisor over the same log: exactly one new generation
/// is recorded and current. `after_create` shuts down after the
/// session exists but before the launch records it; the session
/// left over there is known and the same as on main (nothing in
/// the log names it, so it is not cleaned up here), so only the
/// recorded generation is checked in that case.
async fn reopen_after_runtime_shutdown(after_create: bool) {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(10);
    let pty = Arc::new(PtySupervisor::new());
    // First supervisor, in its own runtime, so shutting the
    // runtime down really ends the job (dropping the Supervisor
    // does not: the job holds its own clone).
    let first_id = {
        let log = env.log();
        let manifests = env.manifests.clone();
        let worktrees = env.worktrees.clone();
        let repo = env.repo.clone();
        let host_root = env.dir.path().join("host");
        let config = config.clone();
        let pty = pty.clone();
        let handle = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let first_id = runtime.block_on(async move {
                let step = Arc::new(Mutex::new(None));
                let host = Arc::new(SlowHost {
                    root: host_root,
                    step: step.clone(),
                    delay: Duration::from_secs(3),
                    panic_prepare: Arc::new(Mutex::new(false)),
                    fail_prepare_once: Arc::new(Mutex::new(false)),
                    unknown_session: Arc::new(Mutex::new(false)),
                    fail_ready_once: Arc::new(Mutex::new(false)),
                    fail_ready_always: Arc::new(Mutex::new(false)),
                    ready_attempts: Arc::new(Mutex::new(0)),
                    prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
                });
                let sessions: Arc<dyn SessionBackend> = Arc::new(SlowSessions {
                    inner: pty.clone(),
                    step: step.clone(),
                    delay: Duration::from_secs(3),
                    list_plan: Arc::new(Mutex::new(false)),
                    list_calls: Arc::new(Mutex::new(0)),
                    hang_kill: Arc::new(Mutex::new(false)),
                });
                let worktrees: Arc<dyn WorktreeProvider> = Arc::new(SlowWorktrees {
                    inner: worktrees,
                    step: step.clone(),
                    delay: Duration::from_secs(3),
                });
                let sup = Supervisor::open(
                    log,
                    manifests,
                    worktrees,
                    sessions,
                    Arc::new(common::NativeOnly),
                    config,
                )
                .await
                .unwrap()
                .with_hosts(Arc::new(OneSlowHost {
                    place: host,
                    connected: Arc::new(Mutex::new(true)),
                }));
                let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
                let req = SpawnRequest {
                    project: p.clone(),
                    task: t.clone(),
                    assignment: Assignment {
                        title: "task t1".into(),
                        brief: "Fix the parser.".into(),
                        repo,
                        branch: "quark/t1".into(),
                        base: None,
                        harness: "fake".into(),
                        model: None,
                        effort: Some("high".into()),
                        isolation: IsolationMode::Native,
                        policy: Default::default(),
                        env: std::collections::BTreeMap::new(),
                        host: Some(HostId::from("m1")),
                    },
                };
                let first_id = sup.spawn(req).await.unwrap().current.unwrap().id.clone();
                sup.steer(&p, &t, "ship it", None).await.unwrap();
                eventually("host worker parked", async || {
                    sup.tick().await.unwrap();
                    sup.task(&p, &t).unwrap().1.parked_since().is_some()
                })
                .await;
                *step.lock().unwrap() = Some(if after_create {
                    SlowStep::AfterCreate
                } else {
                    SlowStep::Prepare
                });
                sup.steer(&p, &t, "fix the failing check", None)
                    .await
                    .unwrap();
                sup.tick().await.unwrap();
                // Let the job reach the slow step, then stop the
                // runtime: the job is aborted mid-flight.
                tokio::time::sleep(Duration::from_millis(500)).await;
                first_id
            });
            runtime.shutdown_background();
            first_id
        });
        handle.join().unwrap()
    };
    let (p, t) = ids("t1");
    let sup2 = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: Arc::new(SlowHost {
                root: env.dir.path().join("host"),
                step: Arc::new(Mutex::new(None)),
                delay: Duration::from_secs(2),
                panic_prepare: Arc::new(Mutex::new(false)),
                fail_prepare_once: Arc::new(Mutex::new(false)),
                unknown_session: Arc::new(Mutex::new(false)),
                fail_ready_once: Arc::new(Mutex::new(false)),
                fail_ready_always: Arc::new(Mutex::new(false)),
                ready_attempts: Arc::new(Mutex::new(0)),
                prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
            }),
            connected: Arc::new(Mutex::new(true)),
        }));
    eventually("worker back after shutdown", async || {
        sup2.tick().await.unwrap();
        sup2.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_none() && g.id != first_id)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let launched = env
        .log()
        .read(quark_core::Seq::ZERO, 1000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.task.as_ref() == Some(&t) && e.kind.as_str() == "supervisor.launched")
        .count();
    assert_eq!(launched, 2, "the initial launch plus exactly one recovery");
    let current = sup2.task(&p, &t).unwrap().1.current.clone().unwrap();
    assert!(current.exited.is_none());
    assert_ne!(current.id, first_id);
    if !after_create {
        let live = pty
            .list()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.task.as_ref() == Some(&t) && s.alive)
            .count();
        assert_eq!(live, 1, "one live session, nothing left over");
    }
}

/// Shut down mid-job before the session is created.
#[tokio::test]
async fn reopening_before_session_created_brings_the_worker_back_once() {
    reopen_after_runtime_shutdown(false).await;
}

/// Shut down mid-job just after the session is created, before the
/// launch is recorded.
#[tokio::test]
async fn reopening_after_session_created_brings_the_worker_back_once() {
    reopen_after_runtime_shutdown(true).await;
}

/// The re-list after a missed session fails: no exit is recorded
/// and no second worker starts beside the live one.
#[tokio::test]
async fn a_failed_relist_records_no_exit() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    let step = Arc::new(Mutex::new(None));
    let list_plan = Arc::new(Mutex::new(false));
    let list_calls = Arc::new(Mutex::new(0));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_millis(10),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let pty = Arc::new(PtySupervisor::new());
    let sessions: Arc<dyn SessionBackend> = Arc::new(SlowSessions {
        inner: pty.clone(),
        step: step.clone(),
        delay: Duration::from_millis(10),
        list_plan: list_plan.clone(),
        list_calls: list_calls.clone(),
        hang_kill: Arc::new(Mutex::new(false)),
    });
    let sup = Supervisor::open(
        env.log(),
        env.manifests.clone(),
        env.worktrees.clone(),
        sessions,
        Arc::new(common::NativeOnly),
        config,
    )
    .await
    .unwrap()
    .with_hosts(Arc::new(OneSlowHost {
        place: host,
        connected: Arc::new(Mutex::new(true)),
    }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    // The next tick's snapshot misses the session and the re-list
    // fails: the pass must leave the live worker alone.
    *list_calls.lock().unwrap() = 0;
    *list_plan.lock().unwrap() = true;
    assert_eq!(sup.tick().await.unwrap().exited, 0);
    let w = sup.task(&p, &t).unwrap().1;
    let current = w.current.clone().unwrap();
    assert_eq!(current.id, first.id);
    assert!(current.exited.is_none());
    // With the plan off, the next pass sees it alive as before.
    *list_plan.lock().unwrap() = false;
    assert_eq!(sup.tick().await.unwrap().exited, 0);
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, first.id);
}

/// A parked worker nobody needs starts no wake job, so it holds no
/// worker slot: a finished task restarts under a limit of one.
#[tokio::test]
async fn a_parked_worker_nobody_needs_starts_no_job() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(10);
    config.max_workers = Some(1);
    let step = Arc::new(Mutex::new(None));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_secs(2),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    *step.lock().unwrap() = Some(SlowStep::Prepare);
    // A pass over the unneeded parked worker must not start a job
    // that would count against the limit of one.
    sup.tick().await.unwrap();
    let (p2, t2) = ids("t2");
    sup.spawn(env.request("t2")).await.unwrap();
    sup.complete(&p2, &t2).await.unwrap();
    // No tick between complete and steer: a pass would give the
    // finished task's worktree back.
    sup.steer(&p2, &t2, "carry on", None).await.unwrap();
    assert!(
        sup.task(&p, &t).unwrap().1.parked_since().is_some(),
        "the unneeded parked worker woke"
    );
    eventually("finished task restarted", async || {
        sup.task(&p2, &t2)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_none())
    })
    .await;
}

/// `wake_now` after a wake job that found no need still wakes:
/// the job's `Wake { opened: false }` hit an "unknown" session
/// check, and the opening makes the worker needed.
#[tokio::test]
async fn wake_now_wakes_after_a_job_that_found_no_need() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(10);
    let step = Arc::new(Mutex::new(Some(SlowStep::SessionCheck)));
    let unknown_session = Arc::new(Mutex::new(false));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_secs(2),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: unknown_session.clone(),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    req.assignment.harness = "ses".into();
    req.assignment.model = Some("genesis/glimmer".into());
    req.assignment.effort = None;
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // A message starts a wake job that blocks on the slow, unknown
    // session check and finds no need. The opening, made while
    // the job is in flight, must still wake it.
    *unknown_session.lock().unwrap() = true;
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    let wake = tokio::spawn({
        let sup = sup.clone();
        let (p, t) = (p.clone(), t.clone());
        async move { sup.wake_now(&p, &t, None).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    *unknown_session.lock().unwrap() = false;
    assert!(wake.await.unwrap().unwrap(), "wake_now did not wake");
    eventually("woken", async || {
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
}

/// A steer during a retry wait wakes at once instead of waiting
/// out the wait left by a failed attempt.
#[tokio::test]
async fn a_steer_during_the_retry_wait_wakes_at_once() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_secs(60);
    let step = Arc::new(Mutex::new(None));
    let fail_ready_once = Arc::new(Mutex::new(false));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_millis(10),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        fail_ready_once: fail_ready_once.clone(),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    *fail_ready_once.lock().unwrap() = true;
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    // The attempt fails once; the entry waits a minute. A new
    // message must clear that wait.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = std::time::Instant::now();
    sup.steer(&p, &t, "please now", None).await.unwrap();
    eventually("woken by the second message", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// A host that is back does not wait out the rest of a retry wait:
/// the next pass over its parked worker tries at once.
#[tokio::test]
async fn a_host_coming_back_does_not_wait_out_the_retry_wait() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_secs(60);
    let step = Arc::new(Mutex::new(None));
    let fail_ready_once = Arc::new(Mutex::new(false));
    let connected = Arc::new(Mutex::new(true));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_millis(10),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: fail_ready_once.clone(),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: connected.clone(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    *fail_ready_once.lock().unwrap() = true;
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    *connected.lock().unwrap() = false;
    sup.tick().await.unwrap();
    assert!(
        sup.task(&p, &t).unwrap().1.parked_since().is_some(),
        "woken while its host was away"
    );
    *connected.lock().unwrap() = true;
    for i in 0..20 {
        let tick = sup.tick().await.unwrap();
        let w = sup.task(&p, &t).unwrap().1;
        eprintln!(
            "back tick {i}: exited={} parked={:?} current={:?}",
            tick.exited,
            w.parked_since(),
            w.current.as_ref().map(|g| g.exited)
        );
        if w.parked_since().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
}

/// A host that stays connected but fails at every attempt keeps
/// its retry wait: attempts space out instead of one per pass.
#[tokio::test]
async fn a_connected_host_that_keeps_failing_waits_longer_each_time() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(300);
    let step = Arc::new(Mutex::new(None));
    let fail_ready_always = Arc::new(Mutex::new(false));
    let ready_attempts = Arc::new(Mutex::new(0));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_millis(10),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: Arc::new(Mutex::new(false)),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: fail_ready_always.clone(),
        ready_attempts: ready_attempts.clone(),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    *ready_attempts.lock().unwrap() = 0;
    *fail_ready_always.lock().unwrap() = true;
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    // Two and a half seconds of passes: with a 300 ms base and
    // doubling, at most four attempts fit. Clearing the wait on
    // every pass (the host is connected) would try on every tick.
    for _ in 0..12 {
        sup.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let attempts = *ready_attempts.lock().unwrap();
    assert!(
        (1..=4).contains(&attempts),
        "expected a handful of spaced attempts, saw {attempts}"
    );
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    *fail_ready_always.lock().unwrap() = false;
    eventually("woken once the host answers again", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
}

/// A host worker whose session just died, with a recovery job
/// held on the slow `Prepare` step. Returns the supervisor, the
/// pty backend, and the dead generation.
async fn crashed_host_worker_held(
    step: SlowStep,
) -> (
    Env,
    Supervisor,
    Arc<PtySupervisor>,
    Generation,
    Arc<Mutex<bool>>,
    Arc<Mutex<bool>>,
) {
    let env = Env::new();
    let mut config = env.config();
    config.restart_retry_base = Duration::from_millis(10);
    let slow_step = Arc::new(Mutex::new(None));
    let fail_prepare_once = Arc::new(Mutex::new(false));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: slow_step.clone(),
        delay: Duration::from_secs(2),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: fail_prepare_once.clone(),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let pty = Arc::new(PtySupervisor::new());
    let hang_kill = Arc::new(Mutex::new(false));
    let sessions: Arc<dyn SessionBackend> = Arc::new(SlowSessions {
        inner: pty.clone(),
        step: slow_step.clone(),
        delay: Duration::from_secs(2),
        list_plan: Arc::new(Mutex::new(false)),
        list_calls: Arc::new(Mutex::new(0)),
        hang_kill: hang_kill.clone(),
    });
    let worktrees: Arc<dyn WorktreeProvider> = Arc::new(SlowWorktrees {
        inner: env.worktrees.clone(),
        step: slow_step.clone(),
        delay: Duration::from_secs(2),
    });
    let sup = Supervisor::open(
        env.log(),
        env.manifests.clone(),
        worktrees,
        sessions,
        Arc::new(common::NativeOnly),
        config,
    )
    .await
    .unwrap()
    .with_hosts(Arc::new(OneSlowHost {
        place: host,
        connected: Arc::new(Mutex::new(true)),
    }));
    let (_p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    let gen = sup.spawn(req).await.unwrap().current.unwrap();
    let _ = t;
    pty.kill(&gen.session).await.unwrap();
    *slow_step.lock().unwrap() = Some(step);
    sup.tick().await.unwrap();
    (env, sup, pty, gen, fail_prepare_once, hang_kill)
}

fn append_status(gen: &Generation, line: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(gen.status_file())
        .unwrap();
    writeln!(f, "{line}").unwrap();
}

/// A late `done` with a pull request, reported while a recovery
/// job is held on the host: the task goes done and the job
/// starts no worker.
#[tokio::test]
async fn a_late_done_with_a_pull_request_stays_done_during_recovery() {
    let (_env, sup, pty, gen, _fail, _hang) = crashed_host_worker_held(SlowStep::Prepare).await;
    let (p, t) = ids("t1");
    append_status(&gen, "done: PR https://github.com/o/r/pull/7 checks green");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, gen.id);
    assert_eq!(
        pty.list()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.task.as_ref() == Some(&t) && s.alive)
            .count(),
        0,
        "a worker was started beside a finished task"
    );
}

/// A late `done` without a pull request goes into review, and
/// the recovery job starts no worker.
#[tokio::test]
async fn a_late_done_without_a_pull_request_stays_in_review_during_recovery() {
    let (_env, sup, pty, gen, _fail, _hang) = crashed_host_worker_held(SlowStep::Prepare).await;
    let (p, t) = ids("t1");
    append_status(&gen, "done: finished");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::Done
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, gen.id);
    assert_eq!(
        pty.list()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.task.as_ref() == Some(&t) && s.alive)
            .count(),
        0
    );
}

/// A late `failed` while a recovery job is held fails the task;
/// the job starts no worker.
#[tokio::test]
async fn a_late_failed_stays_failed_during_recovery() {
    let (_env, sup, pty, gen, _fail, _hang) = crashed_host_worker_held(SlowStep::Prepare).await;
    let (p, t) = ids("t1");
    append_status(&gen, "failed: giving up");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::Failed
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, gen.id);
    assert_eq!(
        pty.list()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.task.as_ref() == Some(&t) && s.alive)
            .count(),
        0
    );
}

/// The late report arrives after the session was created but
/// before the launch records it: the session just created is
/// ended and no generation is recorded.
#[tokio::test]
async fn a_late_done_after_session_created_before_record_starts_no_worker() {
    let (_env, sup, pty, gen, _fail, _hang) = crashed_host_worker_held(SlowStep::AfterCreate).await;
    let (p, t) = ids("t1");
    append_status(&gen, "done: PR https://github.com/o/r/pull/7 checks green");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, gen.id);
    assert_eq!(
        pty.list()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.task.as_ref() == Some(&t) && s.alive)
            .count(),
        0,
        "the session created before the record was left behind"
    );
}

/// A late `done` with unpushed commits during a recovery job
/// queues its nudge without waiting for the job: the pass
/// returns at once, and the message is delivered once after.
#[tokio::test]
async fn an_unpushed_done_during_a_job_does_not_wait_for_it() {
    let (_env, sup, _pty, gen, _fail, _hang) = crashed_host_worker_held(SlowStep::Prepare).await;
    let (p, t) = ids("t1");
    // One unpushed commit, so the late `done` draws a nudge.
    let wt = sup.task(&p, &t).unwrap().1.worktree.clone().unwrap();
    std::fs::write(wt.path.join("file.txt"), "x\n").unwrap();
    common::git(&wt.path, &["add", "."]);
    common::git(&wt.path, &["commit", "-qm", "x"]);
    let started = std::time::Instant::now();
    append_status(&gen, "done: finished");
    sup.tick().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the pass waited on the recovery job"
    );
    eventually("recovered worker", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_none() && g.id != gen.id)
    })
    .await;
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    // Host workers keep their files under the host root, not in
    // the local state dir `received()` reads.
    let received_lines = || {
        std::fs::read_to_string(new.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    for _ in 0..10 {
        sup.tick().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        if received_lines()
            .iter()
            .filter(|l| l.contains("You reported done, but"))
            .count()
            == 1
        {
            break;
        }
    }
    eprintln!(
        "received={:?} undelivered={:?}",
        received_lines(),
        sup.task(&p, &t).unwrap().1.undelivered().count()
    );
    assert_eq!(
        received_lines()
            .iter()
            .filter(|l| l.contains("You reported done, but"))
            .count(),
        1
    );
}

/// A relaunch still starts a worker from a finished task.
#[tokio::test]
async fn a_relaunch_starts_a_worker_from_a_finished_task() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.complete(&p, &t).await.unwrap();
    let gen = sup
        .relaunch(&p, &t, quark_supervisor::Relaunch::default())
        .await
        .unwrap();
    assert_ne!(gen.id, first.id);
    assert!(gen.exited.is_none());
}

/// A message to a finished task still starts its worker.
#[tokio::test]
async fn a_message_to_a_finished_task_starts_a_worker() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.complete(&p, &t).await.unwrap();
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    eventually("worker restarted by the message", async || {
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.id != first.id && g.exited.is_none())
    })
    .await;
}

/// A late `done` with a pull request, handled while a recovery's
/// prepare is still running, stays in review when that prepare
/// then fails: the failure must not overwrite the report.
#[tokio::test]
async fn a_late_done_with_a_pull_request_stays_in_review_when_prepare_then_fails() {
    let (_env, sup, pty, gen, fail_prepare_once, _hang) =
        crashed_host_worker_held(SlowStep::Prepare).await;
    let (p, t) = ids("t1");
    // The job is held in `prepare`; make it fail once it gets out.
    // Safe: prepare sleeps before checking the flag.
    *fail_prepare_once.lock().unwrap() = true;
    append_status(&gen, "done: PR https://github.com/o/r/pull/7 checks green");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, gen.id);
    assert_eq!(
        pty.list()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.task.as_ref() == Some(&t) && s.alive)
            .count(),
        0
    );
}

/// Another task's worker reporting while this wake's prepare runs
/// does not stop this task failing once, with the cause.
#[tokio::test]
async fn another_tasks_report_does_not_stop_a_failing_wake() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(10);
    let step = Arc::new(Mutex::new(None));
    let fail_prepare_once = Arc::new(Mutex::new(false));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_secs(2),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: fail_prepare_once.clone(),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: Arc::new(Mutex::new(0)),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    let (p2, t2) = ids("t2");
    sup.spawn(env.request("t2")).await.unwrap();
    *step.lock().unwrap() = Some(SlowStep::Prepare);
    *fail_prepare_once.lock().unwrap() = true;
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    // Another task's worker reports while the wake's prepare runs.
    sup.steer(&p2, &t2, "ship it", None).await.unwrap();
    eventually("other task reported", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    eventually("wake failed the task once", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::Failed
    })
    .await;
    let failed = env
        .log()
        .read(quark_core::Seq::ZERO, 1000)
        .await
        .unwrap()
        .into_iter()
        .find_map(|e| {
            e.decode::<quark_core::TaskEvent>()
                .ok()
                .and_then(|ev| match ev {
                    quark_core::TaskEvent::Failed { reason } => Some(reason),
                    _ => None,
                })
        });
    assert!(
        failed
            .as_deref()
            .is_some_and(|r| r.contains("could not prepare")),
        "failed with the prepare cause: {failed:?}"
    );
}

/// A late `done` of this task during a wake whose prepare then
/// fails stays in review.
#[tokio::test]
async fn a_late_done_during_a_failing_wake_stays_in_review() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(Duration::ZERO);
    config.restart_retry_base = Duration::from_millis(10);
    let step = Arc::new(Mutex::new(None));
    let fail_prepare_once = Arc::new(Mutex::new(false));
    let ready_attempts = Arc::new(Mutex::new(0));
    let host = Arc::new(SlowHost {
        root: env.dir.path().join("host"),
        step: step.clone(),
        delay: Duration::from_secs(2),
        panic_prepare: Arc::new(Mutex::new(false)),
        fail_prepare_once: fail_prepare_once.clone(),
        unknown_session: Arc::new(Mutex::new(false)),
        fail_ready_once: Arc::new(Mutex::new(false)),
        fail_ready_always: Arc::new(Mutex::new(false)),
        ready_attempts: ready_attempts.clone(),
        prepare_calls: Arc::new(Mutex::new(BTreeMap::new())),
    });
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(OneSlowHost {
            place: host,
            connected: Arc::new(Mutex::new(true)),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    let gen = sup.task(&p, &t).unwrap().1.current.unwrap();
    *ready_attempts.lock().unwrap() = 0;
    *step.lock().unwrap() = Some(SlowStep::Prepare);
    *fail_prepare_once.lock().unwrap() = true;
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    // Wait until the wake has reached the host (its position is
    // captured before that), so the report lands during it.
    eventually("wake reached the host", async || {
        *ready_attempts.lock().unwrap() > 0
    })
    .await;
    append_status(&gen, "done: PR https://github.com/o/r/pull/9 checks green");
    sup.tick().await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, gen.id);
}

/// The kill after a session created for a task that ended does
/// not hold the transition lock: a report arriving while it
/// hangs is handled and the pass returns at once.
#[tokio::test]
async fn a_hanging_kill_does_not_block_the_pass() {
    let (_env, sup, pty, gen, _fail, hang_kill) =
        crashed_host_worker_held(SlowStep::AfterCreate).await;
    let (p, t) = ids("t1");
    *hang_kill.lock().unwrap() = true;
    append_status(&gen, "done: PR https://github.com/o/r/pull/7 checks green");
    let started = std::time::Instant::now();
    sup.tick().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the pass waited on the hanging kill"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::InReview
    );
    // The create delay (2 s) plus the hanging kill (2 s).
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, gen.id);
    assert_eq!(
        pty.list()
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.task.as_ref() == Some(&t) && s.alive)
            .count(),
        0,
        "the session created before the record was left behind"
    );
}
