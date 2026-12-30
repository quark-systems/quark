//! The native engine: quarkd's own engine, with no firstmate behind it.
//!
//! [`NativeEngine`] serves the adapter seam from the native slices:
//!
//! - reads (`snapshot`, `status_tail`, `holds`) come from the event log:
//!   task state from the [`quark_eventlog::TaskLedger`] the supervisor
//!   writes, workers from its [`quark_supervisor::Fleet`], and each task's
//!   messages from the `worker.message` events the worker protocol records
//!   ([`WorkerLines`]); a running worker's endpoint is its PTY session,
//!   which [`crate::sessions`] streams as the task's terminal;
//! - steering, answers and lifecycle control go to the native
//!   [`Supervisor`] (slice 4);
//! - merges, standing approval and the verification gates go to
//!   [`NativeVerify`] (slice 2).
//! - adding a repo, seeding a Project workspace and starting its
//!   coordinator go to [`ProjectSetup`], when the engine has one.
//!
//! Operations whose native slice is not wired here yet are refused with
//! [`EngineError::Invalid`] naming the slice, never silently ignored.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use quark_core::worker::{WorkerEnvelope, WorkerMessage};
use quark_core::worktree::ReturnOutcome;
use quark_core::{replay, CoreError, Event, EventLog, ProjectId, ReadModel, Seq, TaskId};
use quark_eventlog::TaskRecord;
use quark_supervisor::{Relaunch, Supervisor, Worker};
use quark_systems::{
    AgentConfig, DeliveryPolicy, Evidence, MergeMethod, TaskKind, TaskMessage, TaskMessageStatus,
    TaskState,
};

use super::native_dispatch_engine::{self, NativeDispatch};
use super::native_project::ProjectSetup;
use super::native_verify::NativeVerify;
use super::{
    EngineAdapter, EngineBrief, EngineError, EngineResolution, EngineSpawn, EngineTask,
    FleetSnapshot, Hold, LocalWork, NewTask, Review, ReviewRequest, ReviewStage, SourceRepo,
    StatusEntry, StatusTail, TaskControl, TaskStart, WorkspacePlan, WorkspaceRef, WorktreeRelease,
};

/// `state_source` of every task this engine reports.
pub const SOURCE: &str = "native";
/// The name of the PTY session backend ([`quark_sessions::pty`]), whose
/// sessions the app's worker terminals show.
const PTY_BACKEND: &str = "pty";
const REPLAY_BATCH: usize = 512;
/// The task part of the red-main decision's hold id, `red-main:<decision>`.
/// Task ids never contain this exact word followed by a colon.
pub const RED_MAIN: &str = "red-main";
/// The answer that overrides the red-main guardrail.
pub const MERGE_ANYWAY: &str = "merge anyway";

fn red_main_brief() -> quark_systems::DecisionBrief {
    quark_systems::DecisionBrief {
        context: Some(
            "Merges wait while main is red, except a change that fixes it. \
             Overriding lets every green, verified pull request merge until \
             the named failures are repaired on main."
                .into(),
        ),
        options: vec![quark_systems::DecisionOption {
            label: MERGE_ANYWAY.into(),
            consequence: Some(
                "Green pull requests merge until the named failures are repaired.".into(),
            ),
        }],
        asked_by: Some("merge guard".into()),
        ..Default::default()
    }
}

pub struct NativeEngine {
    log: Arc<dyn EventLog>,
    supervisor: Arc<Supervisor>,
    lines: WorkerLines,
    dispatch: Option<Arc<NativeDispatch>>,
    verify: NativeVerify,
    /// Project setup and coordinator start; refused without it.
    project: Option<Arc<ProjectSetup>>,
}

impl NativeEngine {
    /// Reads and merges GitHub through `gh`.
    pub fn new(log: Arc<dyn EventLog>, supervisor: Arc<Supervisor>) -> Self {
        Self::with_forge(log, supervisor, Arc::new(quark_verify::GhForge::default()))
    }

    pub fn with_forge(
        log: Arc<dyn EventLog>,
        supervisor: Arc<Supervisor>,
        forge: Arc<dyn quark_verify::Forge>,
    ) -> Self {
        let host = supervisor.config().host.clone();
        Self {
            verify: NativeVerify::new(forge, log.clone(), host),
            log,
            supervisor,
            lines: WorkerLines::default(),
            dispatch: None,
            project: None,
        }
    }

    /// Start tasks and resolve dispatch through `dispatch` (slice 5).
    pub fn with_dispatch(mut self, dispatch: Arc<NativeDispatch>) -> Self {
        self.dispatch = Some(dispatch);
        self
    }

    /// Records each rebase Quark pushes before the push, in the store.
    pub fn with_rebased_recorder(
        mut self,
        recorder: Arc<dyn quark_verify::RebasedRecorder>,
    ) -> Self {
        self.verify = self.verify.with_rebased_recorder(recorder);
        self
    }

    fn dispatch(&self) -> Result<&NativeDispatch, EngineError> {
        self.dispatch
            .as_deref()
            .map_or_else(|| Self::refuse("starting a task", "dispatch (slice 5)"), Ok)
    }

    pub fn verify(&self) -> &NativeVerify {
        &self.verify
    }

    /// Creates Projects and starts their coordinators with `setup`.
    pub fn with_project_setup(mut self, setup: Arc<ProjectSetup>) -> Self {
        self.project = Some(setup);
        self
    }

    pub fn supervisor(&self) -> &Arc<Supervisor> {
        &self.supervisor
    }

    async fn tasks(&self, ws: &WorkspaceRef) -> Result<Vec<(TaskRecord, Worker)>, EngineError> {
        self.supervisor
            .tasks(&project(ws))
            .await
            .map_err(engine_error)
    }

    async fn catch_up(&self) -> Result<(), EngineError> {
        replay(self.log.as_ref(), &self.lines, REPLAY_BATCH)
            .await
            .map(drop)
            .map_err(engine_error)
    }

    fn refuse<T>(op: &str, slice: &str) -> Result<T, EngineError> {
        Err(EngineError::Invalid(format!(
            "{op} needs {slice}, which the native engine does not serve yet"
        )))
    }
}

fn project(ws: &WorkspaceRef) -> ProjectId {
    ProjectId::new(ws.project_id.clone())
}

fn task_id(task: &str) -> Result<TaskId, EngineError> {
    if !super::valid_task_id(task) {
        return Err(EngineError::TaskNotFound(task.into()));
    }
    Ok(TaskId::from(task))
}

fn engine_error(e: CoreError) -> EngineError {
    match e {
        CoreError::NotFound(m) => EngineError::TaskNotFound(m),
        CoreError::Invalid(m) | CoreError::Refused(m) | CoreError::Unsupported(m) => {
            EngineError::Invalid(m)
        }
        CoreError::Unreachable(m) => EngineError::Unreachable(m),
        other => EngineError::Command(other.to_string()),
    }
}

/// What a parked worker's task says: its worker was stopped while it
/// waited, and what starts it again.
pub const PARKED_NOTE: &str =
    "Parked while it waits. A message, failed checks or an answer wakes it.";
/// What a worker parked after stopping before reporting done says:
/// it did not wait, it stopped mid-round and the coordinator was told.
pub const PARKED_STOPPED_MID_NOTE: &str =
    "Parked after it stopped before reporting done. A message wakes it.";

/// Native tasks have no scout kind yet: all but the review loop's deliver a
/// change.
pub(super) fn kind_of(task: &TaskId) -> TaskKind {
    if task.is_review() {
        TaskKind::Review
    } else {
        TaskKind::Ship
    }
}

fn engine_task(
    record: &TaskRecord,
    worker: &Worker,
    last: Option<&StatusEntry>,
    no_sign_of_life: Option<std::time::SystemTime>,
) -> EngineTask {
    let current = worker.current.as_ref();
    // The state is always the ledger's: an in-review task stays
    // in review until the worker reports again, in the store and the
    // API alike. What says the worker is working on a new message is
    // the note and `steer_working_since`, not a flipped state.
    let working = worker.working_steer();
    EngineTask {
        id: worker.task.to_string(),
        title: record
            .title
            .clone()
            .unwrap_or_else(|| worker.assignment.title.clone()),
        kind: Some(kind_of(&worker.task)),
        state: record.state,
        // An unhealthy worker's reason says more than its last message,
        // which it wrote before it stopped; so does a parked one's.
        // A worker working on a steer is said so, not left with the
        // note of the report that put it in review.
        state_note: worker
            .health()
            .map(|u| u.reason.clone())
            .or_else(|| {
                worker.parked.as_ref().map(|p| {
                    if p.stopped_mid {
                        PARKED_STOPPED_MID_NOTE.to_string()
                    } else {
                        PARKED_NOTE.to_string()
                    }
                })
            })
            .or_else(|| working.map(|_| "Working on a new message.".to_string()))
            .or_else(|| last.map(|e| e.note.clone()).filter(|n| !n.is_empty())),
        state_source: Some(SOURCE.to_string()),
        harness: Some(
            current
                .map(|g| g.harness.clone())
                .unwrap_or_else(|| worker.assignment.harness.clone()),
        ),
        pull_request_url: record.pull_request.clone(),
        pull_request_urls: record.pull_requests.clone(),
        // The current generation's PTY session while its program runs; a
        // relaunch names the new one, and the terminal follows it.
        terminal: current
            .filter(|g| g.backend == PTY_BACKEND && g.exited.is_none())
            .map(|g| crate::sessions::pty::target(&g.session)),
        worktree: worker
            .worktree
            .as_ref()
            .filter(|_| !worker.is_released())
            .map(|w| w.path.clone()),
        worktree_at: worker.worktree_at,
        agent_session: current.and_then(|g| g.agent_session.clone()),
        session_ended: current.is_some_and(|g| g.exited.is_some()),
        host: worker.assignment.host.as_ref().map(|h| h.to_string()),
        unhealthy: worker.health().map(|u| u.reason.clone()),
        // A finished task has no worker to warn about: the warnings
        // belong to a generation that is over.
        warnings: if record.state.is_finished() {
            Vec::new()
        } else {
            worker
                .warnings()
                .into_iter()
                .map(|w| quark_systems::TaskWarning {
                    reason: w.reason.clone(),
                    kind: match w.kind {
                        quark_supervisor::WarningKind::Launch => quark_systems::WarningKind::Launch,
                        quark_supervisor::WarningKind::Retry => quark_systems::WarningKind::Retry,
                        quark_supervisor::WarningKind::OpenCodeConfig => {
                            quark_systems::WarningKind::OpenCodeConfig
                        }
                    },
                })
                .collect()
        },
        // One or the other: a steer counts as unanswered here whenever
        // the worker is not working on it, so a steer that was read
        // (busy) but then had its turn ended by a stale status-file
        // line is flagged, not lost between the two groups.
        unanswered_since: if working.is_some() {
            None
        } else {
            worker.unanswered().and_then(|s| s.delivered_at)
        },
        steer_working_since: working.and_then(|s| s.read_at),
        parked_at: worker.parked_since(),
        process_only: process_only_of(current),
        started_at: current.and_then(|g| g.started_at),
        no_sign_of_life_since: if record.state.is_finished()
            || worker.parked_since().is_some()
            || current.is_some_and(|g| g.exited.is_some())
        {
            None
        } else {
            no_sign_of_life
        },
    }
}

/// How a generation was started, for the API: wrapped, unwrapped
/// because the setting was off, unwrapped although it was on (with
/// the reason recorded at the start), or unknown (no generation, a
/// worker host, or a generation recorded before the start was
/// recorded). `off` needs the start to have recorded the setting
/// as off: an older version records `process_only: false` for a
/// fallback too, so a missing reason alone does not mean off.
fn process_only_of(current: Option<&quark_supervisor::Generation>) -> quark_systems::ProcessOnly {
    let Some(g) = current else {
        return quark_systems::ProcessOnly::unknown();
    };
    quark_systems::process_only_from_start(
        g.process_only,
        g.process_only_fallback.clone(),
        g.process_only_setting,
    )
}

fn rfc3339(t: Option<std::time::SystemTime>) -> Option<String> {
    let t = time::OffsetDateTime::from(t?);
    t.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

fn task_message(s: &quark_supervisor::Steer) -> TaskMessage {
    use quark_supervisor::SteerStatus;
    TaskMessage {
        id: s.id.clone(),
        text: s.text.clone(),
        status: match s.status() {
            SteerStatus::Queued => TaskMessageStatus::Queued,
            SteerStatus::Delivered => TaskMessageStatus::Delivered,
            SteerStatus::Read => TaskMessageStatus::Read,
            SteerStatus::Answered => TaskMessageStatus::Answered,
        },
        sent_at: rfc3339(s.sent_at),
        delivered_at: rfc3339(s.delivered_at),
        read_at: rfc3339(s.read_at),
        answered_at: rfc3339(s.answered_at),
    }
}

#[async_trait]
impl EngineAdapter for NativeEngine {
    fn name(&self) -> &'static str {
        "native"
    }

    fn switches_coordinators(&self) -> bool {
        true
    }

    async fn snapshot(&self, ws: &WorkspaceRef) -> Result<FleetSnapshot, EngineError> {
        self.catch_up().await?;
        let p = project(ws);
        let mut tasks: Vec<EngineTask> = self
            .tasks(ws)
            .await?
            .iter()
            .map(|(r, w)| {
                engine_task(
                    r,
                    w,
                    self.lines.last(&p, &w.task).as_ref(),
                    self.supervisor.no_sign_of_life(&w.project, &w.task),
                )
            })
            .collect();
        if let Some(d) = &self.dispatch {
            let running = tasks.iter().map(|t| t.id.clone()).collect();
            tasks.extend(d.queued_tasks(ws, &running).await?);
        }
        Ok(FleetSnapshot { tasks })
    }

    async fn status_tail(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        offset: u64,
    ) -> Result<StatusTail, EngineError> {
        let task = task_id(task)?;
        self.catch_up().await?;
        let lines = self.lines.get(&project(ws), &task);
        let start = (offset as usize).min(lines.len());
        Ok(StatusTail {
            entries: lines[start..].to_vec(),
            next_offset: lines.len() as u64,
        })
    }

    async fn holds(&self, ws: &WorkspaceRef) -> Result<Vec<Hold>, EngineError> {
        self.catch_up().await?;
        let p = project(ws);
        let mut holds = Vec::new();
        for (record, worker) in self.tasks(ws).await? {
            // A finished, failed or cancelled task asks nothing more: its
            // questions close, and a relaunch asks them again.
            if record.state.is_finished() {
                continue;
            }
            for key in &record.open_decisions {
                let question = self
                    .lines
                    .question(&p, &worker.task, key)
                    .unwrap_or_else(|| format!("{} is waiting on {key}", worker.task));
                holds.push(Hold {
                    id: format!("{}:{key}", worker.task),
                    task_id: Some(worker.task.to_string()),
                    question,
                    answer: None,
                    answered_by: None,
                    brief: super::worker_brief(worker.task.as_str()),
                });
            }
        }
        if let Some((decision, question)) = self.verify.red_main_question(&p).await? {
            holds.push(Hold {
                id: format!("{RED_MAIN}:{decision}"),
                task_id: None,
                question,
                answer: None,
                answered_by: None,
                brief: red_main_brief(),
            });
        }
        Ok(holds)
    }

    async fn send_message(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        text: &str,
        start_id: Option<String>,
    ) -> Result<(), EngineError> {
        if let Some(d) = &self.dispatch {
            if let Some(e) = d.queued_refusal(ws, task).await? {
                return Err(e);
            }
        }
        self.supervisor
            .steer(&project(ws), &task_id(task)?, text, start_id.as_deref())
            .await
            .map(drop)
            .map_err(engine_error)
    }

    async fn send_message_now(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        text: &str,
        start_id: Option<String>,
    ) -> Result<(), EngineError> {
        if let Some(d) = &self.dispatch {
            if let Some(e) = d.queued_refusal(ws, task).await? {
                return Err(e);
            }
        }
        self.supervisor
            .steer_now(&project(ws), &task_id(task)?, text, start_id.as_deref())
            .await
            .map(drop)
            .map_err(engine_error)
    }

    async fn worker_can_answer(&self, ws: &WorkspaceRef, task: &str) -> Result<bool, EngineError> {
        self.catch_up().await?;
        let project = project(ws);
        let wanted = task_id(task)?;
        let Some(w) = self.supervisor.fleet().get(&project, &wanted) else {
            return Ok(false);
        };
        let state = self.supervisor.task_state(&project, &wanted);
        Ok(can_answer(state, w.is_released()))
    }

    async fn open_decisions(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Vec<String>, EngineError> {
        self.catch_up().await?;
        let Some((record, _)) = self.supervisor.task(&project(ws), &task_id(task)?) else {
            return Ok(Vec::new());
        };
        Ok(record.open_decisions.iter().cloned().collect())
    }

    async fn worker_working_after_done(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<bool, EngineError> {
        self.catch_up().await?;
        let Some(w) = self.supervisor.fleet().get(&project(ws), &task_id(task)?) else {
            return Ok(false);
        };
        // Only a `working` report after a `done`: unanswered
        // messages are counted by `merge_holds` itself, with its
        // automatic-message and before-merge exclusions, which a
        // broader round-open test would override.
        Ok(w.working_after_done())
    }

    async fn worker_read_unanswered(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Vec<TaskMessage>, EngineError> {
        self.catch_up().await?;
        let Some(w) = self.supervisor.fleet().get(&project(ws), &task_id(task)?) else {
            return Err(EngineError::TaskNotFound(task.to_string()));
        };
        // All of them, not only the newest: pr_center applies the
        // automatic-message and before-merge exclusions itself.
        Ok(w.steers
            .iter()
            .filter(|s| s.is_read_unanswered())
            .map(task_message)
            .collect())
    }

    async fn messages(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Vec<TaskMessage>, EngineError> {
        self.catch_up().await?;
        let Some(w) = self.supervisor.fleet().get(&project(ws), &task_id(task)?) else {
            return Err(EngineError::TaskNotFound(task.to_string()));
        };
        Ok(w.steers.iter().map(task_message).collect())
    }

    async fn withdraw_message(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        message_id: &str,
    ) -> Result<(), EngineError> {
        self.supervisor
            .withdraw(&project(ws), &task_id(task)?, message_id)
            .await
            .map_err(engine_error)
    }

    async fn queue(
        &self,
        project_id: Option<&str>,
    ) -> Result<Option<quark_systems::DispatchQueue>, EngineError> {
        match &self.dispatch {
            Some(d) => d.queue(project_id).await.map(Some),
            None => Ok(None),
        }
    }

    async fn set_queue(
        &self,
        project_id: Option<&str>,
        controls: quark_systems::QueueControls,
    ) -> Result<bool, EngineError> {
        match &self.dispatch {
            Some(d) => d.set_queue(project_id, controls).await.map(|()| true),
            None => Ok(false),
        }
    }

    async fn start_anyway(&self) -> Result<bool, EngineError> {
        match &self.dispatch {
            Some(d) => {
                d.start_anyway();
                d.place().await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn worker_unhealthy(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        reason: &str,
        written_at: Option<std::time::SystemTime>,
    ) -> Result<bool, EngineError> {
        self.supervisor
            .mark_unhealthy(&project(ws), &task_id(task)?, reason, written_at)
            .await
            .map_err(engine_error)
    }

    async fn screen(&self, ws: &WorkspaceRef, task: &str) -> Result<String, EngineError> {
        self.supervisor
            .screen(&project(ws), &task_id(task)?)
            .await
            .map_err(engine_error)
    }

    async fn worker_healthy(&self, ws: &WorkspaceRef, task: &str) -> Result<bool, EngineError> {
        self.supervisor
            .mark_healthy(&project(ws), &task_id(task)?)
            .await
            .map_err(engine_error)
    }

    async fn answer(
        &self,
        ws: &WorkspaceRef,
        hold_id: &str,
        answer: &str,
        _answered_by: &str,
        start_id: Option<String>,
    ) -> Result<(), EngineError> {
        let (task, key) = hold_id
            .split_once(':')
            .ok_or_else(|| EngineError::Invalid(format!("hold id {hold_id} is not task:key")))?;
        if task == RED_MAIN {
            // Only an explicit "merge anyway" overrides the guardrail;
            // waiting needs nothing, so the question stays until main is
            // green.
            if !answer.trim().to_lowercase().starts_with(MERGE_ANYWAY) {
                return Err(EngineError::Invalid(format!(
                    "answer \"{MERGE_ANYWAY}\" to override a red main; it clears when the named failures are repaired"
                )));
            }
            return self.verify.override_red_main(key).await;
        }
        self.supervisor
            .answer(
                &project(ws),
                &task_id(task)?,
                key,
                answer,
                _answered_by,
                start_id.as_deref(),
            )
            .await
            .map(drop)
            .map_err(engine_error)
    }

    async fn queued_refusal(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Option<EngineError>, EngineError> {
        match &self.dispatch {
            Some(d) => d.queued_refusal(ws, task).await,
            None => Ok(None),
        }
    }

    async fn control(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        action: &TaskControl,
    ) -> Result<(), EngineError> {
        let (p, t) = (project(ws), task_id(task)?);
        // A queued task has no worker for the supervisor to act on: take
        // it back from dispatch first. When dispatch no longer holds it
        // (started, or never queued) the supervisor's cancel applies, as
        // before; the two never both run for one task, because a spawn
        // and a withdraw are decided under the dispatcher's one lock.
        if matches!(action, TaskControl::Cancel) {
            if let Some(d) = &self.dispatch {
                if d.cancel_queued(ws, task).await? {
                    return Ok(());
                }
            }
        }
        if matches!(
            action,
            TaskControl::Relaunch { .. } | TaskControl::Interrupt | TaskControl::Wake { .. }
        ) {
            if let Some(d) = &self.dispatch {
                if let Some(e) = d.queued_refusal(ws, task).await? {
                    return Err(e);
                }
            }
        }
        match action {
            TaskControl::Cancel => self.supervisor.cancel(&p, &t).await,
            TaskControl::Interrupt => self.supervisor.interrupt(&p, &t).await,
            TaskControl::Wake { start_id } => self
                .supervisor
                .wake_now(&p, &t, start_id.as_deref())
                .await
                .map(drop),
            TaskControl::Relaunch {
                harness,
                model,
                effort,
                note,
                account_env,
                start_id,
            } => self
                .supervisor
                .relaunch(
                    &p,
                    &t,
                    Relaunch {
                        harness: harness.clone(),
                        model: model.clone(),
                        effort: effort.clone(),
                        note: note.clone(),
                        env: (!account_env.is_empty())
                            .then(|| account_env.iter().cloned().collect()),
                        start_id: start_id.clone(),
                    },
                )
                .await
                .map(drop),
        }
        .map_err(engine_error)
    }

    async fn spawn(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Option<EngineSpawn>, EngineError> {
        let (p, t) = (project(ws), task_id(task)?);
        let Some((_, w)) = self.supervisor.task(&p, &t) else {
            return Ok(None);
        };
        Ok(w.current.map(|g| EngineSpawn {
            generation: g.id,
            harness: g.harness,
            model: g.model,
            effort: g.effort,
            spawned_at: None,
            project: w
                .assignment
                .repo
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
        }))
    }

    /// The task's assignment, and the launch brief its current generation
    /// was started with.
    async fn brief(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Option<EngineBrief>, EngineError> {
        let (p, t) = (project(ws), task_id(task)?);
        let Some((_, w)) = self.supervisor.task(&p, &t) else {
            return Ok(None);
        };
        let launch = w.current.and_then(|g| {
            std::fs::read_to_string(g.dir.join(quark_supervisor::launch::BRIEF_FILE)).ok()
        });
        Ok(Some(EngineBrief {
            text: Some(w.assignment.brief),
            launch,
            ..EngineBrief::default()
        }))
    }

    async fn base_clear(
        &self,
        project_id: &str,
        repo: &str,
        base: &str,
    ) -> Result<bool, EngineError> {
        self.verify.base_clear(project_id, repo, base).await
    }

    async fn merge_pull_request(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        url: &str,
        method: Option<MergeMethod>,
    ) -> Result<(), EngineError> {
        self.verify
            .merge(&self.supervisor, ws, &task_id(task)?, url, method)
            .await
    }

    async fn merge_pull_request_with_recheck(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
    ) -> Result<(), EngineError> {
        let recheck = match recheck {
            quark_systems::MergeRecheck::Always => quark_verify::MergeRecheck::Always,
            quark_systems::MergeRecheck::SameFiles => quark_verify::MergeRecheck::SameFiles,
        };
        self.verify
            .merge_with_recheck(
                &self.supervisor,
                ws,
                &task_id(task)?,
                url,
                method,
                recheck,
                exempt.to_vec(),
            )
            .await
    }

    async fn merge_pull_request_with_recheck_expected(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
        expected_head: Option<&str>,
    ) -> Result<(), EngineError> {
        let recheck = match recheck {
            quark_systems::MergeRecheck::Always => quark_verify::MergeRecheck::Always,
            quark_systems::MergeRecheck::SameFiles => quark_verify::MergeRecheck::SameFiles,
        };
        self.verify
            .merge_with_recheck_expected(
                &self.supervisor,
                ws,
                &task_id(task)?,
                url,
                method,
                recheck,
                exempt.to_vec(),
                expected_head.map(str::to_string),
            )
            .await
    }

    async fn merge_untasked_pull_request_with_recheck_expected(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
        expected_head: Option<&str>,
    ) -> Result<(), EngineError> {
        let recheck = match recheck {
            quark_systems::MergeRecheck::Always => quark_verify::MergeRecheck::Always,
            quark_systems::MergeRecheck::SameFiles => quark_verify::MergeRecheck::SameFiles,
        };
        self.verify
            .merge_untasked_with_recheck_expected(
                ws,
                url,
                method,
                recheck,
                exempt.to_vec(),
                expected_head.map(str::to_string),
            )
            .await
    }

    async fn merge_untasked_pull_request(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
    ) -> Result<(), EngineError> {
        self.verify.merge_untasked(ws, url, method).await
    }

    async fn merge_untasked_pull_request_with_recheck(
        &self,
        ws: &WorkspaceRef,
        url: &str,
        method: Option<MergeMethod>,
        recheck: quark_systems::MergeRecheck,
        exempt: &[String],
    ) -> Result<(), EngineError> {
        let recheck = match recheck {
            quark_systems::MergeRecheck::Always => quark_verify::MergeRecheck::Always,
            quark_systems::MergeRecheck::SameFiles => quark_verify::MergeRecheck::SameFiles,
        };
        self.verify
            .merge_untasked_with_recheck(ws, url, method, recheck, exempt.to_vec())
            .await
    }

    async fn pull_request_merged(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        url: &str,
    ) -> Result<(), EngineError> {
        self.pull_request_merged_with_left(ws, task, url, &[]).await
    }

    async fn pull_request_merged_with_left(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        url: &str,
        left: &[String],
    ) -> Result<(), EngineError> {
        self.verify
            .merged_outside_with_left(&self.supervisor, ws, &task_id(task)?, url, left)
            .await
    }

    async fn local_work(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<LocalWork, EngineError> {
        let project = project(ws);
        let wanted = task_id(task)?;
        let Some((_, worker)) = self
            .supervisor
            .tasks(&project)
            .await
            .map_err(engine_error)?
            .into_iter()
            .find(|(_, w)| w.task == wanted)
        else {
            return Ok(LocalWork::default());
        };
        let Some(worktree) = worker.worktree.as_ref() else {
            return Ok(LocalWork::default());
        };
        if worker.assignment.host.is_some() {
            // The clone is on a worker host, not this machine: ask it,
            // without waking it. The supervisor reuses its last answer
            // for this head while the host is away; with none kept, a
            // host that cannot be asked is a typed HostUnasked error,
            // so the merge hold bounds itself instead of reading
            // "nothing there".
            return match self
                .supervisor
                .local_work_on_host(&worker, head_sha, query)
                .await
            {
                Ok(Some(work)) => Ok(work),
                Ok(None) => Err(EngineError::HostUnasked(format!(
                    "worker host could not be asked about head {head_sha}"
                ))),
                Err(e) => Err(engine_error(e)),
            };
        }
        Ok(quark_worktree::checks::local_work_with(&worktree.path, head_sha, query).await)
    }

    async fn warm_host_local_work(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<Option<LocalWork>, EngineError> {
        let project = project(ws);
        let wanted = task_id(task)?;
        let Some((_, worker)) = self
            .supervisor
            .tasks(&project)
            .await
            .map_err(engine_error)?
            .into_iter()
            .find(|(_, w)| w.task == wanted)
        else {
            return Ok(None);
        };
        if worker.assignment.host.is_none() {
            return Ok(None);
        }
        // The supervisor asks only while the host is connected and
        // the worker's turn is over, never waking the host, and keeps
        // a trusted answer for this head.
        match self
            .supervisor
            .warm_host_local_work(&worker, head_sha, query)
            .await
        {
            Ok(work) => Ok(work),
            Err(e) => Err(engine_error(e)),
        }
    }

    async fn merge_held(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        url: &str,
        reason: &str,
    ) -> Result<(), EngineError> {
        self.verify
            .merge_held(ws, &task_id(task)?, url, reason)
            .await
    }

    async fn pull_request_base_closed(
        &self,
        ws: &WorkspaceRef,
        task: Option<&str>,
        url: &str,
        base: &str,
        below: &str,
        default_branch: &str,
    ) -> Result<(), EngineError> {
        let task = task.map(task_id).transpose()?;
        self.verify
            .base_closed(
                ws,
                task.as_ref(),
                &quark_verify::BaseClosed {
                    pull_request: url.to_string(),
                    base: base.to_string(),
                    below: below.to_string(),
                    default_branch: default_branch.to_string(),
                },
            )
            .await
    }

    async fn pull_requests_closed(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        urls: &[String],
    ) -> Result<(), EngineError> {
        let reason = match urls {
            [one] => {
                format!("its pull request {one} was closed without merging, or does not exist")
            }
            many => format!(
                "its pull requests {} were all closed without merging, or do not exist",
                many.join(", ")
            ),
        };
        self.supervisor
            .fail(&project(ws), &task_id(task)?, &reason)
            .await
            .map_err(engine_error)
    }

    async fn remove_pull_request(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        url: &str,
    ) -> Result<(), EngineError> {
        self.supervisor
            .remove_pull_request(&project(ws), &task_id(task)?, url)
            .await
            .map(drop)
            .map_err(engine_error)
    }

    async fn pull_request_stranded(
        &self,
        ws: &WorkspaceRef,
        task: Option<&str>,
        url: &str,
        base: &str,
        default_branch: &str,
    ) -> Result<(), EngineError> {
        let task = task.map(task_id).transpose()?;
        self.verify
            .stranded(ws, task.as_ref(), url, base, default_branch)
            .await
    }

    async fn coordinator_pull_request_merged(
        &self,
        ws: &WorkspaceRef,
        url: &str,
    ) -> Result<(), EngineError> {
        self.verify.coordinator_merged(ws, url).await
    }

    async fn set_standing_approval(
        &self,
        ws: &WorkspaceRef,
        repos: &[String],
        on: bool,
    ) -> Result<(), EngineError> {
        self.verify.set_standing_approval(ws, repos, on).await
    }

    async fn set_gates(&self, ws: &WorkspaceRef, config: &str) -> Result<(), EngineError> {
        self.verify.set_gates(ws, config)
    }

    async fn verify_head(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        head: &super::HeadToVerify,
    ) -> Result<Option<Evidence>, EngineError> {
        self.verify
            .verify_head(&self.supervisor, ws, &task_id(task)?, head)
            .await
    }

    async fn start_review(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        request: &ReviewRequest,
    ) -> Result<String, EngineError> {
        self.dispatch()?
            .start_review(ws, &task_id(task)?, request)
            .await
    }

    async fn review(&self, ws: &WorkspaceRef, review: &str) -> Result<ReviewStage, EngineError> {
        let (p, t) = (project(ws), task_id(review)?);
        self.catch_up().await?;
        let Some((record, worker)) = self.supervisor.task(&p, &t) else {
            // Waiting for a host, or never dispatched.
            return self.dispatch()?.review_waits(&p, &t).await;
        };
        let (harness, model) = match worker.current {
            Some(g) => (g.harness, g.model),
            None => (worker.assignment.harness, worker.assignment.model),
        };
        if let Some(review) = self.lines.review(&p, &t) {
            return Ok(ReviewStage::Done {
                review,
                harness,
                model,
            });
        }
        Ok(if record.state.is_finished() {
            let last = self.lines.last(&p, &t).map(|e| e.note);
            ReviewStage::Failed(match last.filter(|n| !n.trim().is_empty()) {
                Some(note) => format!("the reviewer ended without a review: {note}"),
                None => "the reviewer ended without a review".into(),
            })
        } else {
            ReviewStage::Running {
                harness: Some(harness),
                model,
            }
        })
    }

    async fn end_review(&self, ws: &WorkspaceRef, review: &str) -> Result<(), EngineError> {
        self.dispatch()?.end_review(ws, &task_id(review)?).await
    }

    async fn keep_evidence(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        head: &str,
        gate: quark_systems::Gate,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<Evidence, EngineError> {
        self.verify
            .keep_evidence(ws, &task_id(task)?, head, gate, files)
    }

    async fn gate_evidence(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Option<Evidence>, EngineError> {
        self.verify.gate_evidence(ws, &task_id(task)?)
    }

    fn gate_artifact(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        path: &str,
    ) -> Result<PathBuf, EngineError> {
        self.verify.gate_artifact(ws, &task_id(task)?, path)
    }

    /// Delivery is the Project's own setting in the store; the clone does
    /// not carry it.
    async fn add_source(
        &self,
        command: &Path,
        source: &SourceRepo,
        _: DeliveryPolicy,
    ) -> Result<(), EngineError> {
        match &self.project {
            Some(p) => p.add_source(command, source).await,
            None => Self::refuse("adding a repo", "native Project setup"),
        }
    }

    async fn seed_workspace(
        &self,
        command: &Path,
        plan: &WorkspacePlan,
    ) -> Result<PathBuf, EngineError> {
        match &self.project {
            Some(p) => p.seed_workspace(command, plan).await,
            None => Self::refuse("creating a Project", "native Project setup"),
        }
    }

    async fn start_coordinator(
        &self,
        command: &Path,
        ws: &WorkspaceRef,
        agent: &AgentConfig,
        account_env: &[(String, String)],
        resume: bool,
    ) -> Result<(), EngineError> {
        match &self.project {
            Some(p) => {
                p.start_coordinator(command, ws, agent, account_env, resume)
                    .await
            }
            None => Self::refuse(
                "starting the coordinator",
                "the native coordinator (slice 6)",
            ),
        }
    }

    async fn coordinator_terminals(
        &self,
        command: &Path,
    ) -> Result<HashMap<String, String>, EngineError> {
        match &self.project {
            Some(p) => p.coordinator_terminals(command),
            None => Ok(HashMap::new()),
        }
    }

    async fn release_worktree(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<WorktreeRelease, EngineError> {
        match self
            .supervisor
            .teardown(&project(ws), &task_id(task)?)
            .await
        {
            Ok(ReturnOutcome::Returned) | Err(CoreError::NotFound(_)) => {
                Ok(WorktreeRelease::Returned)
            }
            Ok(ReturnOutcome::Kept { work }) => Ok(WorktreeRelease::Kept {
                uncommitted: work.uncommitted,
                unpushed_commits: work.unpushed_commits,
            }),
            Err(e) => Err(engine_error(e)),
        }
    }

    async fn discard_worktree(&self, ws: &WorkspaceRef, task: &str) -> Result<(), EngineError> {
        match self
            .supervisor
            .discard_teardown(&project(ws), &task_id(task)?)
            .await
        {
            Ok(ReturnOutcome::Returned) | Err(CoreError::NotFound(_)) => Ok(()),
            Ok(ReturnOutcome::Kept { .. }) => Err(EngineError::Command(
                "the worktree was kept after discarding its changes".into(),
            )),
            Err(e) => Err(engine_error(e)),
        }
    }

    async fn forget_coordinator(
        &self,
        command: &Path,
        project_id: &str,
    ) -> Result<(), EngineError> {
        match &self.project {
            Some(p) => p.forget_coordinator(command, project_id),
            None => Ok(()),
        }
    }

    fn account_envs(&self) -> &'static [&'static str] {
        native_dispatch_engine::ACCOUNT_ENVS
    }

    async fn start_task(
        &self,
        ws: &WorkspaceRef,
        task: &NewTask,
    ) -> Result<TaskStart, EngineError> {
        self.dispatch()?.start(ws, task).await
    }

    async fn choose_profile(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        agent: &AgentConfig,
    ) -> Result<TaskStart, EngineError> {
        self.dispatch()?.choose(ws, task, agent).await
    }

    async fn choose_rule(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        rule: &str,
        candidate: Option<usize>,
    ) -> Result<TaskStart, EngineError> {
        self.dispatch()?
            .choose_rule(ws, task, rule, candidate)
            .await
    }

    async fn resolve_dispatch(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        _: Option<&str>,
    ) -> Result<Option<EngineResolution>, EngineError> {
        match &self.dispatch {
            Some(d) => d.resolution(ws, task).await,
            None => Ok(None),
        }
    }

    async fn resolve_description(
        &self,
        ws: &WorkspaceRef,
        description: &str,
    ) -> Result<Option<EngineResolution>, EngineError> {
        Ok(match &self.dispatch {
            Some(d) => Some(d.describe(ws, description).await),
            None => None,
        })
    }

    async fn set_crew_dispatch(&self, ws: &WorkspaceRef, config: &str) -> Result<(), EngineError> {
        match &self.dispatch {
            Some(d) => d.set_config(ws, config).await,
            None => Ok(()),
        }
    }
}

type Key = (ProjectId, TaskId);

/// Each task's worker messages, as status lines, folded from
/// `worker.message` events. A line's offset is its index, so a status tail
/// resumes where the last one stopped. Messages from replaced generations
/// are kept: they were said, and the task's history shows them.
#[derive(Default)]
pub struct WorkerLines {
    inner: Mutex<LinesInner>,
}

#[derive(Default)]
struct LinesInner {
    applied: Seq,
    lines: HashMap<Key, Vec<StatusEntry>>,
    questions: HashMap<(Key, String), String>,
    reviews: HashMap<Key, Review>,
}

impl WorkerLines {
    fn lock(&self) -> std::sync::MutexGuard<'_, LinesInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self, project: &ProjectId, task: &TaskId) -> Vec<StatusEntry> {
        self.lock()
            .lines
            .get(&(project.clone(), task.clone()))
            .cloned()
            .unwrap_or_default()
    }

    /// The newest line that says something about the task's state.
    pub fn last(&self, project: &ProjectId, task: &TaskId) -> Option<StatusEntry> {
        self.lock()
            .lines
            .get(&(project.clone(), task.clone()))?
            .last()
            .cloned()
    }

    /// What the review task `task` found, once it said so.
    pub fn review(&self, project: &ProjectId, task: &TaskId) -> Option<Review> {
        self.lock()
            .reviews
            .get(&(project.clone(), task.clone()))
            .cloned()
    }

    /// The latest wording of the question asked under `key`.
    pub fn question(&self, project: &ProjectId, task: &TaskId, key: &str) -> Option<String> {
        self.lock()
            .questions
            .get(&((project.clone(), task.clone()), key.to_string()))
            .cloned()
    }
}

/// The status line a worker message reads as; `None` for harness signals,
/// which say nothing a person reads.
pub fn status_entry(message: &WorkerMessage) -> Option<StatusEntry> {
    let (kind, key, note) = match message {
        WorkerMessage::Report {
            state, note, key, ..
        } => (state.clone(), key.clone(), note.clone()),
        WorkerMessage::PullRequest { note, .. } => ("pr".into(), None, note.clone()),
        WorkerMessage::Ask { key, question } => {
            ("needs-decision".into(), Some(key.clone()), question.clone())
        }
        // `learned`, not `note`: the projector turns lines of this kind
        // into memory proposals.
        WorkerMessage::Learned { fact } => (crate::memory::LEARNED_VERB.into(), None, fact.clone()),
        // `artifact [path=...]`: the projector publishes lines of this kind
        // (`crate::artifacts::publish_pending_lines`), reading the tags.
        WorkerMessage::Artifact {
            path,
            title,
            slug,
            kind,
        } => {
            let mut head = format!("{} [path={path}]", crate::store::ARTIFACT_VERB);
            if let Some(s) = slug {
                head.push_str(&format!(" [slug={s}]"));
            }
            if let Some(k) = kind {
                head.push_str(&format!(" [kind={k}]"));
            }
            let note = title.clone().unwrap_or_default();
            return Some(StatusEntry {
                kind: crate::store::ARTIFACT_VERB.into(),
                decision_key: None,
                raw: format!("{head}: {note}"),
                note,
            });
        }
        m @ WorkerMessage::Done { summary, .. } => (
            "done".into(),
            None,
            match m.pull_requests() {
                prs if prs.is_empty() => summary.clone(),
                prs => format!("PR {} {summary}", prs.join(" PR "))
                    .trim()
                    .to_string(),
            },
        ),
        WorkerMessage::Review { summary, .. } => ("review".into(), None, summary.clone()),
        WorkerMessage::Signal { .. }
        | WorkerMessage::PermissionAsked { .. }
        | WorkerMessage::PermissionReplied { .. }
        | WorkerMessage::FormAsked { .. }
        | WorkerMessage::FormReplied { .. }
        | WorkerMessage::FormCancelled { .. }
        | WorkerMessage::FormReplyFailed { .. } => return None,
    };
    let raw = match &key {
        Some(k) => format!("{kind}: [{k}] {note}"),
        None => format!("{kind}: {note}"),
    };
    Some(StatusEntry {
        kind,
        decision_key: key,
        note,
        raw,
    })
}

#[async_trait]
impl ReadModel for WorkerLines {
    async fn applied_through(&self) -> quark_core::Result<Seq> {
        Ok(self.lock().applied)
    }

    async fn apply(&self, event: &Event) -> quark_core::Result<()> {
        let mut inner = self.lock();
        if event.seq <= inner.applied {
            return Ok(());
        }
        inner.applied = event.seq;
        if event.kind.as_str() != quark_core::event::kinds::WORKER {
            return Ok(());
        }
        // A malformed payload is skipped, not fatal: the log stays readable.
        let Ok(envelope) = event.decode::<WorkerEnvelope>() else {
            return Ok(());
        };
        let key = (event.project.clone(), envelope.task.clone());
        if let WorkerMessage::Ask { key: k, question } = &envelope.message {
            inner
                .questions
                .insert((key.clone(), k.clone()), question.clone());
        }
        if let WorkerMessage::Review {
            summary,
            findings,
            features,
        } = &envelope.message
        {
            inner.reviews.insert(
                key.clone(),
                Review {
                    summary: summary.clone(),
                    findings: findings.clone(),
                    features: features.clone(),
                },
            );
        }
        if let Some(entry) = status_entry(&envelope.message) {
            inner.lines.entry(key).or_default().push(entry);
        }
        Ok(())
    }

    async fn reset(&self) -> quark_core::Result<()> {
        *self.lock() = LinesInner::default();
        Ok(())
    }
}

/// Whether a worker in `state` whose worktree is `released` can still
/// answer a steering message: the task is open (running, in review,
/// parked and wakeable) and its worktree is kept. A generation that has
/// exited still counts while the task is open: crash recovery, a lost
/// worker host or a quarkd restart may bring a worker back, and the
/// hold's thirty-minute report covers one that never does. Finished,
/// failed or cancelled tasks, and released worktrees, cannot answer.
fn can_answer(state: TaskState, released: bool) -> bool {
    !state.is_finished() && state != TaskState::Unknown && !released
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generation(
        process_only: Option<bool>,
        fallback: Option<&str>,
        setting: Option<bool>,
    ) -> quark_supervisor::Generation {
        let mut value: serde_json::Value = serde_json::from_value(serde_json::json!({
            "id": "g1", "session": "s-t1", "backend": "tmux",
            "cause": "spawn", "dir": "/tmp/w", "harness": "fake",
            "model": null, "effort": null, "agent_session": null,
            "token_hash": null, "exited": null, "started_at": null,
            "in_turn": false, "last_turn_at": null
        }))
        .unwrap();
        if let Some(wrapped) = process_only {
            value["process_only"] = serde_json::json!(wrapped);
        }
        if let Some(reason) = fallback {
            value["process_only_fallback"] = serde_json::json!(reason);
        }
        if let Some(setting) = setting {
            value["process_only_setting"] = serde_json::json!(setting);
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn process_only_of_says_how_the_worker_was_started() {
        use quark_systems::ProcessOnlyState as S;
        let of = |po: Option<bool>, fb: Option<&str>, setting: Option<bool>| {
            process_only_of(Some(&generation(po, fb, setting)))
        };
        assert_eq!(of(Some(true), None, Some(true)).state, S::Wrapped);
        assert_eq!(of(Some(false), None, Some(false)).state, S::Off);
        let fallback = of(Some(false), Some("no bubblewrap"), Some(true));
        assert_eq!(fallback.state, S::Fallback);
        assert_eq!(fallback.reason.as_deref(), Some("no bubblewrap"));
        // An older version records `process_only: false` for a
        // fallback too: without a recorded setting it is unknown.
        assert_eq!(of(Some(false), None, None).state, S::Unknown);
        assert_eq!(of(Some(false), None, Some(true)).state, S::Unknown);
        // No process_only recorded: an older version, a worker host.
        assert_eq!(of(None, None, None).state, S::Unknown);
        // No current worker at all.
        assert_eq!(process_only_of(None).state, S::Unknown);
        // A worker that has ended still reports how it was started.
        let mut ended = generation(Some(true), None, Some(true));
        ended.exited = Some(Some(0));
        assert_eq!(process_only_of(Some(&ended)).state, S::Wrapped);
    }

    #[test]
    fn can_answer_needs_an_open_task_and_a_kept_worktree() {
        use TaskState::*;
        for state in [Queued, Running, NeedsDecision, Blocked, Paused, InReview] {
            assert!(can_answer(state, false), "{state:?}");
        }
        for state in [Done, Failed, Cancelled, Unknown] {
            assert!(!can_answer(state, false), "{state:?}");
        }
        // A released worktree cannot answer, whatever the state.
        assert!(!can_answer(Running, true));
        assert!(!can_answer(Paused, true));
    }

    #[test]
    fn a_read_steer_whose_turn_ended_is_unanswered_not_working() {
        // A steer read (busy) whose turn was ended by a stale status-file
        // line is neither working nor answered: engine_task flags it.
        let worker: Worker = serde_json::from_value(serde_json::json!({
            "project": "p", "task": "t1",
            "assignment": {
                "title": "t1", "brief": "do it", "repo": "/tmp/repo",
                "branch": "quark/t1", "base": null, "harness": "fake",
                "model": null, "effort": null, "isolation": "native",
                "policy": {"writable": [], "readable": [], "allowed_hosts": [], "network": false},
                "env": {}, "host": null
            },
            "worktree": null, "worktree_at": null,
            "current": {
                "id": "g1", "session": "s-t1", "backend": "tmux",
                "cause": "spawn", "dir": "/tmp/w", "harness": "fake",
                "model": null, "effort": null, "agent_session": null,
                "token_hash": null, "exited": null, "started_at": null,
                "in_turn": false, "last_turn_at": null
            },
            "recoveries": 0, "host_losses": 0, "last_exit_screen": null,
            "steers": [{
                "id": "s1", "text": "one more thing", "delivered_to": "g1",
                "sent_at": null, "delivered_at": {"secs_since_epoch": 1766880723, "nanos_since_epoch": 0},
                "delivered_seq": 5, "delivered_mark": null,
                "read_at": {"secs_since_epoch": 1766880723, "nanos_since_epoch": 0}, "answered_at": null
            }],
            "unhealthy": null, "parked": null, "resume_pending": null,
            "warnings": [], "prepare_retries": 0, "released": null
        }))
        .unwrap();
        let record = TaskRecord {
            project: ProjectId::from("p"),
            task: TaskId::from("t1"),
            state: TaskState::InReview,
            title: None,
            generation: Some("g1".into()),
            pull_request: None,
            pull_requests: Vec::new(),
            removed_pull_requests: Default::default(),
            open_decisions: Default::default(),
            seq: Seq(0),
            rejected: 0,
        };
        let task = engine_task(&record, &worker, None, None);
        assert_eq!(task.state, TaskState::InReview);
        assert!(task.unanswered_since.is_some());
        assert_eq!(task.steer_working_since, None);
    }

    #[test]
    fn a_worker_learning_is_a_learned_line() {
        let entry = status_entry(&WorkerMessage::Learned {
            fact: "run the gates on the committed head".into(),
        })
        .unwrap();
        assert_eq!(entry.kind, crate::memory::LEARNED_VERB);
        assert_eq!(entry.raw, "learned: run the gates on the committed head");
        let learning = crate::memory::parse_learning(&entry.note, &entry.raw);
        assert_eq!(learning.text, "run the gates on the committed head");
        assert_eq!(learning.source, quark_systems::MemorySource::Worker);
    }
}
