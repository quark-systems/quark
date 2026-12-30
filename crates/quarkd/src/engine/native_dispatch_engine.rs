//! Native dispatch (slice 5) for the native engine: starting a task with no
//! firstmate.
//!
//! [`NativeDispatch`] puts a [`quark_dispatch::Dispatcher`] in front of the
//! native [`Supervisor`]:
//!
//! - [`NativeDispatch::start`] creates the task, records its request, and
//!   resolves its agent from the Project's dispatch rules (classifier,
//!   quota, selection), or takes the agent the caller named. A clear
//!   resolution chooses an account from the profile's pool; anything else
//!   escalates until [`NativeDispatch::choose`] picks one.
//! - A chosen task is placed at once if admission control finds a host with
//!   room, and its worker spawned there by the supervisor in an isolated
//!   worktree; otherwise it waits, and the dispatcher's own timer
//!   ([`NativeDispatch::run`]) places it when a host frees up.
//!
//! Layout, in the Project workspace (`WorkspaceRef::root`):
//!
//! - `repos/<name>` is each source repo's primary checkout, the one task
//!   worktrees are cut from. In a workspace firstmate seeded the clone
//!   stays in `projects/<name>` and `repos/<name>` links to it (the home
//!   format migration, [`crate::home_format`]); the link is followed, so
//!   worktrees keep the path they were cut from.
//! - `config/crew-dispatch.json` holds the dispatch rules
//!   ([`NativeDispatch::set_config`]), the same file firstmate reads.
//!
//! Every decision is a `dispatch.*` event, so a restarted daemon resumes
//! dispatch where the last one stopped.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use quark_core::{
    replay, CoreError, Event, EventLog, HostId, HostRegistry, IsolationMode, ProjectId, ReadModel,
    Seq, TaskId,
};
use quark_dispatch::events::PREFIX;
use quark_dispatch::{
    Accounts, Choice, Classifier, Configs, Controls, DispatchConfig, DispatchEvent, Dispatcher,
    LocalSpawner, NoAccounts, Parts, Pending, PoolAccount, Profile, ProviderFamilies, QuotaSource,
    Request, Resolution, Settings, Spawner, Stage, Status,
};
use quark_supervisor::{SpawnRequest, Supervisor};
use quark_systems::{
    AgentConfig, DispatchCandidate, DispatchChoice, DispatchRule, DispatchStatus, TaskState,
};

use super::{
    EngineError, EngineResolution, EngineTask, NewTask, ReviewRequest, ReviewStage, ReviewerChoice,
    StartOutcome, TaskStart, WorkspaceRef,
};

/// Where a Project workspace keeps its source repos' primary checkouts.
pub const REPOS_DIR: &str = "repos";
/// The dispatch rules, relative to the workspace root.
pub const CONFIG_FILE: &str = "config/crew-dispatch.json";
/// How often waiting tasks are offered to admission control again.
pub const TICK: Duration = Duration::from_secs(5);
/// Account variables the native supervisor sets on a worker's launch: every
/// built-in harness's that has one.
pub const ACCOUNT_ENVS: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    // Claude Code token accounts: the token's reference.
    "QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN",
    "CODEX_HOME",
    "GROK_HOME",
    "PI_CODING_AGENT_DIR",
    // IBM Bob key accounts: the key's reference and its team.
    "QUARK_SECRET_BOB_API_KEY",
    // Bob's other key variable, cleared so an inherited one can't conflict.
    "BOBSHELL_API_KEY",
    // Kiro CLI keys, the default login's included.
    "QUARK_SECRET_KIRO_API_KEY",
    // Codex key accounts: the OpenAI API key's reference.
    "QUARK_SECRET_OPENAI_API_KEY",
    // Claude Code key accounts: the Anthropic API key's reference.
    "QUARK_SECRET_ANTHROPIC_API_KEY",
    // Codex signed in with a person's ChatGPT plan on Quark Cloud: its
    // placeholder login, for a worker host to write.
    "QUARK_CODEX_CHATGPT_AUTH",
    // Kiro signed in with a person's Builder ID on Quark Cloud: its
    // placeholder login, written into Kiro's store before launch.
    "QUARK_KIRO_SSO_LOGIN",
    "BOB_TEAM_ID",
];
/// Longest task id made from a title, before any `-<n>` suffix.
const MAX_SLUG: usize = 40;
/// Most `-<n>` suffixes tried for a free task id.
const MAX_SUFFIX: usize = 100;
const REPLAY_BATCH: usize = 512;

/// The queue's backlog: the last 6 hours in steps of 5 minutes.
const BACKLOG_STEP: Duration = Duration::from_secs(5 * 60);
const BACKLOG_STEPS: u32 = 72;

type Key = (ProjectId, TaskId);

/// What [`NativeDispatch`] is built from, besides the supervisor.
pub struct DispatchParts {
    pub log: Arc<dyn EventLog>,
    /// This host: it stamps the events, and its supervisor spawns.
    pub host: HostId,
    pub hosts: Arc<dyn HostRegistry>,
    pub classifier: Arc<dyn Classifier>,
    pub quota: Arc<dyn QuotaSource>,
    pub families: ProviderFamilies,
    pub settings: Settings,
    /// Frees disk on a host running low by pruning idle pool worktrees.
    pub pool: Option<Arc<dyn quark_dispatch::IdlePool>>,
    /// Why no worker may start now ([`crate::memory_guard`]).
    pub hold: Option<quark_dispatch::Hold>,
    /// This machine's overload signal; `None` never holds new
    /// workers for pressure (tests, and hosts without `/proc`).
    pub pressure: Option<Arc<dyn quark_dispatch::PressureSource>>,
}

impl DispatchParts {
    /// The daemon's: System One, quarkd's own quota readers,
    /// the host registry in the
    /// event log, and the harness manifests in `<home>/harnesses`.
    pub fn for_daemon(config: &crate::config::Config, log: Arc<dyn EventLog>) -> Self {
        let host = crate::host();
        let key = std::env::var(quark_dispatch::classify::KEY_ENV).is_ok_and(|k| !k.is_empty());
        Self {
            hosts: Arc::new(quark_hosts::EventHosts::new(log.clone(), host.clone())),
            log,
            host,
            // The daemon's own secret store, so a classifier's
            // `keychain:` credential on Linux resolves the same way
            // every other secret does (system keyring or sealed file).
            // On macOS SystemOne keeps reading `security` directly, so
            // an item the user stored themselves keeps working.
            classifier: Arc::new(
                quark_dispatch::SystemOne::default()
                    .with_secrets(Arc::new(crate::secrets::default_store())),
            ),
            quota: Arc::new(crate::native_dispatch::quota(config)),
            families: crate::native_dispatch::families(config),
            settings: Settings {
                key_present: key,
                ..Settings::default()
            },
            pool: None,
            hold: None,
            pressure: Some(Arc::new(quark_dispatch::FilePressureSource::default())),
        }
    }
}

/// The host registry as a data plane's core places workers: without the
/// core itself, which runs coordinators and leaves workers to its nodes.
pub struct WorkerHostsOnly {
    pub inner: Arc<dyn HostRegistry>,
    pub this: HostId,
}

#[async_trait]
impl HostRegistry for WorkerHostsOnly {
    async fn hosts(&self) -> quark_core::Result<Vec<quark_core::Host>> {
        let mut all = self.inner.hosts().await?;
        all.retain(|h| h.id != self.this);
        Ok(all)
    }

    async fn register(&self, host: quark_core::Host) -> quark_core::Result<()> {
        self.inner.register(host).await
    }

    async fn set_health(
        &self,
        id: &HostId,
        health: quark_core::host::Health,
    ) -> quark_core::Result<()> {
        self.inner.set_health(id, health).await
    }
}

/// Native dispatch for the native engine. See the module docs.
pub struct NativeDispatch {
    dispatcher: Arc<Dispatcher>,
    supervisor: Arc<Supervisor>,
    log: Arc<dyn EventLog>,
    roots: Arc<Roots>,
    spawner: Arc<RecordingSpawner>,
    accounts: Arc<LateAccounts>,
    recorded: Recorded,
}

#[async_trait::async_trait]
impl quark_supervisor::WorkerLimit for NativeDispatch {
    async fn max_workers(&self, project: &ProjectId) -> Option<usize> {
        self.dispatcher
            .max_workers(project)
            .await
            .map(|n| n as usize)
    }

    async fn machine_max_workers(&self) -> Option<usize> {
        self.dispatcher
            .machine_max_workers()
            .await
            .map(|n| n as usize)
    }
}

impl NativeDispatch {
    /// A dispatcher over `parts.log`, caught up with it, spawning on
    /// `supervisor`.
    pub async fn open(
        parts: DispatchParts,
        supervisor: Arc<Supervisor>,
    ) -> Result<Arc<Self>, EngineError> {
        let roots = Arc::new(Roots::default());
        let accounts = Arc::new(LateAccounts::default());
        let spawner = Arc::new(RecordingSpawner {
            inner: LocalSpawner::new(parts.host.clone(), supervisor.clone()),
            failures: Mutex::default(),
        });
        let dispatcher = Dispatcher::open(
            Parts {
                log: parts.log.clone(),
                host: parts.host,
                configs: roots.clone(),
                classifier: parts.classifier,
                quota: parts.quota,
                families: parts.families,
                accounts: accounts.clone(),
                hosts: parts.hosts,
                spawner: spawner.clone(),
                // The red-main guard comes with native verification (slice 2).
                guard: None,
                hold: parts.hold,
                pool: parts.pool,
                pressure: parts.pressure,
            },
            parts.settings,
        )
        .await
        .map_err(engine_error)?;
        Ok(Arc::new(Self {
            dispatcher: Arc::new(dispatcher),
            supervisor,
            log: parts.log,
            roots,
            spawner,
            accounts,
            recorded: Recorded::default(),
        }))
    }

    /// Where pool accounts come from. Until it is set, every worker runs
    /// under its harness's default configuration.
    /// Hosts besides this one that tasks may be spawned on.
    pub fn worker_hosts(&self) -> Arc<std::sync::RwLock<std::collections::BTreeSet<HostId>>> {
        self.spawner.inner.remotes.clone()
    }

    pub fn set_accounts(&self, accounts: Arc<dyn Accounts>) {
        if self.accounts.0.set(accounts).is_err() {
            tracing::warn!("dispatch accounts were already set");
        }
    }

    /// Places waiting tasks every `every`, until aborted.
    pub fn run(&self, every: Duration) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.dispatcher.clone().run(every))
    }

    /// One placement pass now, as [`NativeDispatch::run`] makes on its
    /// timer.
    pub async fn place(&self) -> Result<(), EngineError> {
        self.dispatcher.tick().await.map(drop).map_err(engine_error)
    }

    /// What holds dispatch back, and the backlog over the last 6 hours.
    pub async fn queue(
        &self,
        project_id: Option<&str>,
    ) -> Result<quark_systems::DispatchQueue, EngineError> {
        let project = project_id.map(ProjectId::from);
        let q = self
            .dispatcher
            .queue(project.as_ref(), BACKLOG_STEP, BACKLOG_STEPS)
            .await
            .map_err(engine_error)?;
        let rfc3339 = time::format_description::well_known::Rfc3339;
        Ok(quark_systems::DispatchQueue {
            paused: q.paused,
            machine_max_workers: self.dispatcher.machine_max_workers().await,
            pressure_hold: self.dispatcher.pressure_hold(),
            projects: q
                .projects
                .into_iter()
                .map(|(p, c)| quark_systems::ProjectQueue {
                    project_id: p.to_string(),
                    paused: c.paused,
                    max_workers: c.max_workers,
                })
                .collect(),
            backlog: q
                .backlog
                .into_iter()
                .map(|(at, waiting)| quark_systems::BacklogPoint {
                    at: at.format(&rfc3339).unwrap_or_default(),
                    waiting,
                })
                .collect(),
        })
    }

    /// Set what holds dispatch back for one Project, or for all of them,
    /// and place what may start now.
    pub async fn set_queue(
        &self,
        project_id: Option<&str>,
        controls: quark_systems::QueueControls,
    ) -> Result<(), EngineError> {
        let project = project_id.map_or_else(ProjectId::engine, ProjectId::from);
        if project_id.is_some() && controls.machine_max_workers.is_some() {
            return Err(EngineError::Invalid(
                "machine_max_workers is set for every Project".into(),
            ));
        }
        // A field absent from the request keeps the stored limit;
        // only an explicit value or `null` changes it, so an older
        // app that never sends the field cannot clear it.
        let existing = self.dispatcher.controls(&project).await;
        let controls = Controls {
            paused: controls.paused,
            max_workers: controls.max_workers.unwrap_or(existing.max_workers),
            machine_max_workers: controls
                .machine_max_workers
                .unwrap_or(existing.machine_max_workers),
        };
        self.dispatcher
            .set_controls(&project, controls)
            .await
            .map_err(engine_error)?;
        self.place().await
    }

    /// Why new workers wait on this machine's overload, from the
    /// dispatcher's gate.
    pub fn pressure_hold(&self) -> Option<String> {
        self.dispatcher.pressure_hold()
    }

    /// Lift the overload hold for a while, then place what may start.
    pub fn start_anyway(&self) {
        self.dispatcher.start_anyway();
    }

    /// Create the task, resolve its agent, and start it if a host has room.
    pub async fn start(&self, ws: &WorkspaceRef, task: &NewTask) -> Result<TaskStart, EngineError> {
        if task.title.trim().is_empty() || task.brief.trim().is_empty() {
            return Err(EngineError::Invalid(
                "a task needs a title and a brief".into(),
            ));
        }
        let mut env = BTreeMap::new();
        if let Some(skill) = &task.skill {
            if !quark_supervisor::skills::names().any(|n| n == skill) {
                return Err(EngineError::Invalid(format!(
                    "Quark ships no skill {skill:?}; it has {}",
                    quark_supervisor::skills::names()
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            env.insert(quark_supervisor::skills::ENV.to_string(), skill.clone());
        }
        let p = self.roots.remember(ws);
        let repo = source_repo(&ws.root, task.repo.as_deref())?;
        let profile = task.agent.as_ref().map(profile_of);
        let base = slug(&task.title);
        let pending = self.dispatcher.pending().await.map_err(engine_error)?;
        for n in 1..=MAX_SUFFIX {
            let id = match n {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            };
            let t = TaskId::from(id.as_str());
            let taken = self.supervisor.task(&p, &t).is_some()
                || pending.iter().any(|x| x.project == p && x.task == t);
            if taken {
                continue;
            }
            let request = Request {
                title: task.title.trim().to_string(),
                brief: task.brief.clone(),
                repo: repo.clone(),
                branch: format!("quark/{id}"),
                base: None,
                isolation: IsolationMode::Native,
                policy: Default::default(),
                env: env.clone(),
                profile: profile.clone(),
            };
            let submitted = match (&profile, task.rule.as_deref()) {
                (None, Some(rule)) => {
                    self.dispatcher
                        .submit_rule(p.clone(), t.clone(), request, rule)
                        .await
                }
                _ => self.dispatcher.submit(p.clone(), t.clone(), request).await,
            };
            match submitted {
                Ok(stage) => return self.settle(&p, &t, stage).await,
                // Dispatched before and gone: a withdrawn or failed task.
                Err(CoreError::Invalid(m)) if m.contains("already dispatched") => continue,
                Err(e) => return Err(engine_error(e)),
            }
        }
        Err(EngineError::Invalid(format!(
            "no free task id for {base:?}; give the task another title"
        )))
    }

    /// Start a reviewer of `author`'s pull request: a review task in a
    /// worktree of the author's repo at the pull request's branch. When the
    /// first agent has no account to run under, the next one is tried.
    pub async fn start_review(
        &self,
        ws: &WorkspaceRef,
        author: &TaskId,
        review: &ReviewRequest,
    ) -> Result<String, EngineError> {
        let p = self.roots.remember(ws);
        let (_, worker) = self
            .supervisor
            .task(&p, author)
            .ok_or_else(|| EngineError::TaskNotFound(author.to_string()))?;
        let mut agents = match &review.reviewer {
            ReviewerChoice::Agent(a) => vec![profile_of(a)],
            ReviewerChoice::Any { cross_model } => {
                let g = worker.current.as_ref();
                let a = &worker.assignment;
                let by = Profile {
                    harness: g.map_or(&a.harness, |g| &g.harness).clone(),
                    model: g.map_or(&a.model, |g| &g.model).clone(),
                    ..Profile::default()
                };
                let config = self.roots.config(&p).await.unwrap_or_default();
                reviewers(&config, &by, *cross_model)
            }
        }
        .into_iter();
        let prefix = format!("{}{author}.", TaskId::REVIEW);
        let pending = self.dispatcher.pending().await.map_err(engine_error)?;
        let mut n = 0;
        let earlier = (self.supervisor.fleet().all().into_iter())
            .map(|w| (w.project, w.task))
            .chain(pending.into_iter().map(|x| (x.project, x.task)))
            .filter(|(q, _)| q == &p);
        for (_, t) in earlier {
            if let Some(k) = t.as_str().strip_prefix(&prefix) {
                n = n.max(k.parse::<usize>().unwrap_or(0));
                self.end_review(ws, &t).await?;
            }
        }
        let first = agents.next();
        let mut submitted = None;
        // An id whose task was withdrawn is in neither list above.
        for k in n + 1..=n + MAX_SUFFIX {
            let t = TaskId::new(format!("{prefix}{k}"));
            let request = Request {
                title: review.title.clone(),
                brief: review.brief.clone(),
                repo: worker.assignment.repo.clone(),
                branch: format!("quark/{t}"),
                base: Some(review.branch.clone()),
                isolation: IsolationMode::Native,
                policy: Default::default(),
                env: BTreeMap::new(),
                profile: first.clone(),
            };
            match self.dispatcher.submit(p.clone(), t.clone(), request).await {
                Ok(stage) => {
                    submitted = Some((t, stage));
                    break;
                }
                Err(CoreError::Invalid(m)) if m.contains("already dispatched") => continue,
                Err(e) => return Err(engine_error(e)),
            }
        }
        let Some((t, mut stage)) = submitted else {
            return Err(EngineError::Invalid(format!(
                "no free review id for {author}"
            )));
        };
        while let Stage::Escalated { reason } = &stage {
            let Some(next) = agents.next() else {
                let reason = format!("no agent could review: {reason}");
                self.end_review(ws, &t).await?;
                return Err(EngineError::Command(reason));
            };
            stage = (self.dispatcher.choose(&p, &t, next).await).map_err(engine_error)?;
        }
        match self.settle(&p, &t, stage).await {
            Ok(_) => Ok(t.to_string()),
            Err(e) => {
                let _ = self.end_review(ws, &t).await;
                Err(e)
            }
        }
    }

    /// Where a review the supervisor does not have stands.
    pub async fn review_waits(
        &self,
        p: &ProjectId,
        t: &TaskId,
    ) -> Result<ReviewStage, EngineError> {
        let pending = self.dispatcher.pending().await.map_err(engine_error)?;
        if pending.iter().any(|x| &x.project == p && &x.task == t) {
            return Ok(ReviewStage::Running {
                harness: None,
                model: None,
            });
        }
        Ok(ReviewStage::Failed(self.spawner.failure(p, t).map_or_else(
            || "the reviewer is gone".into(),
            |e| format!("the reviewer did not start: {e}"),
        )))
    }

    /// Stop a review task wherever it is, and give its worktree back.
    pub async fn end_review(&self, ws: &WorkspaceRef, t: &TaskId) -> Result<(), EngineError> {
        let p = self.roots.remember(ws);
        if !t.is_review() {
            return Err(EngineError::Invalid(format!("{t} is not a review")));
        }
        match self.dispatcher.withdraw(&p, t).await {
            // It is with the supervisor, or gone.
            Ok(()) | Err(CoreError::NotFound(_)) | Err(CoreError::Invalid(_)) => {}
            Err(e) => return Err(engine_error(e)),
        }
        let Some((record, worker)) = self.supervisor.task(&p, t) else {
            return Ok(());
        };
        if !record.state.is_finished() {
            self.supervisor.cancel(&p, t).await.map_err(engine_error)?;
        }
        if !worker.is_released() {
            // Its changes are nobody's: a reviewer delivers findings.
            self.supervisor
                .discard_teardown(&p, t)
                .await
                .map_err(engine_error)?;
        }
        Ok(())
    }

    /// The coordinator's agent for a task whose dispatch escalated.
    pub async fn choose(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        agent: &AgentConfig,
    ) -> Result<TaskStart, EngineError> {
        let p = self.roots.remember(ws);
        let t = task_id(task)?;
        let stage = self
            .dispatcher
            .choose(&p, &t, profile_of(agent))
            .await
            .map_err(engine_error)?;
        self.settle(&p, &t, stage).await
    }

    /// The dispatch rule the coordinator matched a task whose dispatch
    /// escalated to, resolved as a classifier's answer would be, or that
    /// rule's `candidate` (numbered from 1) taken as it is.
    pub async fn choose_rule(
        &self,
        ws: &WorkspaceRef,
        task: &str,
        rule: &str,
        candidate: Option<usize>,
    ) -> Result<TaskStart, EngineError> {
        let p = self.roots.remember(ws);
        let t = task_id(task)?;
        let stage = match candidate {
            Some(n) => self.dispatcher.choose_candidate(&p, &t, rule, n).await,
            None => self.dispatcher.choose_rule(&p, &t, rule).await,
        }
        .map_err(engine_error)?;
        self.settle(&p, &t, stage).await
    }

    /// Place a chosen task now, and say where it stands.
    async fn settle(
        &self,
        p: &ProjectId,
        t: &TaskId,
        stage: Stage,
    ) -> Result<TaskStart, EngineError> {
        let account = match &stage {
            Stage::Escalated { reason } => {
                return Ok(started(
                    t,
                    StartOutcome::Escalated {
                        reason: reason.clone(),
                    },
                ))
            }
            Stage::Chosen { choice } | Stage::Placed { choice, .. } => choice.account.clone(),
            Stage::Requested => None,
        };
        self.dispatcher.tick().await.map_err(engine_error)?;
        if let Some((_, w)) = self.supervisor.task(p, t) {
            let a = &w.assignment;
            let g = w.current.as_ref();
            return Ok(started(
                t,
                StartOutcome::Started {
                    harness: g.map_or_else(|| a.harness.clone(), |g| g.harness.clone()),
                    model: g.map_or_else(|| a.model.clone(), |g| g.model.clone()),
                    effort: g.map_or_else(|| a.effort.clone(), |g| g.effort.clone()),
                    account,
                },
            ));
        }
        let pending = self.dispatcher.pending().await.map_err(engine_error)?;
        if let Some(x) = pending.iter().find(|x| &x.project == p && &x.task == t) {
            return Ok(started(t, waiting(x)));
        }
        let reason = self
            .spawner
            .failure(p, t)
            .unwrap_or_else(|| "its spawn was not recorded".into());
        Err(EngineError::Command(format!(
            "the worker for {t} did not start: {reason}"
        )))
    }

    /// The resolution that dispatched the task, as recorded; for a task
    /// dispatch has no record of, the rules run on its brief now. `None`
    /// for a task this engine does not know.
    pub async fn resolution(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Option<EngineResolution>, EngineError> {
        let p = self.roots.remember(ws);
        let t = task_id(task)?;
        replay(self.log.as_ref(), &self.recorded, REPLAY_BATCH)
            .await
            .map_err(engine_error)?;
        if let Some((resolution, choice)) = self.recorded.get(&p, &t) {
            return Ok(Some(recorded_resolution(
                resolution.as_ref(),
                choice.as_ref(),
            )));
        }
        let brief = match self.supervisor.task(&p, &t) {
            Some((_, w)) => Some(w.assignment.brief),
            None => self
                .dispatcher
                .pending()
                .await
                .map_err(engine_error)?
                .into_iter()
                .find(|x| x.project == p && x.task == t)
                .map(|x| x.request.brief),
        };
        Ok(match brief {
            Some(b) => Some(engine_resolution(&self.dispatcher.resolution(&p, &b).await)),
            None => None,
        })
    }

    /// The Project's rules resolved on `description`, with nothing recorded.
    pub async fn describe(&self, ws: &WorkspaceRef, description: &str) -> EngineResolution {
        let p = self.roots.remember(ws);
        engine_resolution(&self.dispatcher.resolution(&p, description).await)
    }

    /// Replace the Project's dispatch rules. Rules that do not parse are
    /// refused and the old ones stay.
    pub async fn set_config(&self, ws: &WorkspaceRef, config: &str) -> Result<(), EngineError> {
        if !ws.root.is_dir() {
            return Err(EngineError::WorkspaceNotFound(ws.root.clone()));
        }
        DispatchConfig::parse_for_save(config)
            .map_err(|e| EngineError::Invalid(format!("crew dispatch config refused: {e}")))?;
        let path = ws.root.join(CONFIG_FILE);
        let text = config.to_string();
        tokio::task::spawn_blocking(move || write_atomic(&path, &text))
            .await
            .map_err(|e| EngineError::Command(e.to_string()))??;
        self.roots.remember(ws);
        Ok(())
    }

    /// Cancel a task dispatch still holds. `true` when it was taken back
    /// here (or already had been) and never started; `false` when it is
    /// with the supervisor or unknown, for the caller to cancel there.
    /// Decided under the dispatcher's lock, as in
    /// [`Dispatcher::withdraw`]: a placement and its spawn happen under
    /// the same lock, so a withdraw either wins and the spawn never
    /// runs, or waits and then finds no pending task to take back.
    pub async fn cancel_queued(&self, ws: &WorkspaceRef, task: &str) -> Result<bool, EngineError> {
        let p = self.roots.remember(ws);
        let t = task_id(task)?;
        match self.dispatcher.withdraw(&p, &t).await {
            Ok(()) => Ok(true),
            // The supervisor has the worker (placed and started, or
            // already spawned), or the task was never pending: its
            // cancel is the one that applies. A placed task the host
            // does not have was withdrawn above instead.
            Err(CoreError::NotFound(_)) | Err(CoreError::Invalid(_)) => self
                .dispatcher
                .withdrawn()
                .await
                .map(|w| w.iter().any(|x| x.project == p && x.task == t))
                .map_err(engine_error),
            Err(e) => Err(engine_error(e)),
        }
    }

    /// The refusal for steering or relaunching a task dispatch still
    /// holds, or `None` when it is not queued. A really unknown task
    /// stays unknown for the supervisor to report.
    pub async fn queued_refusal(
        &self,
        ws: &WorkspaceRef,
        task: &str,
    ) -> Result<Option<EngineError>, EngineError> {
        let p = self.roots.remember(ws);
        let t = task_id(task)?;
        let Some(x) = self
            .dispatcher
            .pending_task(&p, &t)
            .await
            .map_err(engine_error)?
        else {
            return Ok(None);
        };
        Ok(Some(EngineError::Queued(format!(
            "this task is waiting in the queue and has not started; its worker does not exist yet ({}); cancel it and start it again with other instructions",
            note(&x)
        ))))
    }

    /// The Project's tasks still in dispatch's hands, as queued tasks,
    /// and those taken back before they were placed, as cancelled,
    /// except those in `skip` (which the supervisor already reports).
    /// Both lists come from one hold of the dispatcher's lock, so a
    /// task cancelled between the reads appears exactly once. The
    /// withdrawn ones stay in the snapshot after the queue forgets
    /// them, so the stored row ends as cancelled and survives a
    /// restart, instead of staying queued for ever.
    pub async fn queued_tasks(
        &self,
        ws: &WorkspaceRef,
        skip: &HashSet<String>,
    ) -> Result<Vec<EngineTask>, EngineError> {
        let p = ProjectId::new(ws.project_id.clone());
        let (pending, withdrawn) = self
            .dispatcher
            .pending_and_withdrawn()
            .await
            .map_err(engine_error)?;
        let ours = |x: &Pending| x.project == p && !skip.contains(x.task.as_str());
        Ok(pending
            .into_iter()
            .filter(|x| ours(x))
            .map(|x| queued_task(&x))
            .chain(
                withdrawn
                    .into_iter()
                    .filter(|x| ours(x))
                    .map(|x| cancelled_task(&x)),
            )
            .collect())
    }
}

/// The Project's agents in the order they are asked to review `by`'s work.
/// First the ones dispatch would have picked instead of `by` (the same
/// rule's), then the default's, then every other rule's. With `cross_model`
/// another harness comes before another model of `by`'s own, and `by`
/// itself is last.
fn reviewers(config: &DispatchConfig, by: &Profile, cross_model: bool) -> Vec<Profile> {
    let harness = |p: &Profile| super::engine_harness(&p.harness).to_string();
    let own = harness(by);
    let same = |p: &Profile| harness(p) == own && p.model == by.model;
    let (peers, others): (Vec<_>, Vec<_>) = config
        .rules
        .iter()
        .partition(|r| r.profiles.iter().any(same));
    let mut out: Vec<Profile> = Vec::new();
    let all = peers
        .iter()
        .flat_map(|r| &r.profiles)
        .chain(&config.default)
        .chain(others.iter().flat_map(|r| &r.profiles))
        .chain(std::iter::once(by));
    for p in all {
        let seen = |q: &Profile| q.harness == p.harness && q.model == p.model && q.pool == p.pool;
        if !out.iter().any(seen) {
            out.push(p.clone());
        }
    }
    if cross_model {
        out.sort_by_key(|p| (harness(p) == own, same(p)));
    }
    out
}

fn started(t: &TaskId, outcome: StartOutcome) -> TaskStart {
    TaskStart {
        task_id: t.to_string(),
        outcome,
    }
}

fn waiting(p: &Pending) -> StartOutcome {
    match &p.stage {
        Stage::Escalated { reason } => StartOutcome::Escalated {
            reason: reason.clone(),
        },
        _ => StartOutcome::Waiting { reason: note(p) },
    }
}

/// Where a pending task stands, for a person.
fn note(p: &Pending) -> String {
    match &p.stage {
        Stage::Requested => "resolving its agent".into(),
        Stage::Escalated { reason } => format!("waiting for its agent to be chosen: {reason}"),
        Stage::Chosen { .. } => p
            .held
            .clone()
            .unwrap_or_else(|| "waiting for a host".into()),
        Stage::Placed { host, .. } => format!("starting on host {host}"),
    }
}

fn queued_task(p: &Pending) -> EngineTask {
    let harness = match &p.stage {
        Stage::Chosen { choice } | Stage::Placed { choice, .. } => {
            Some(choice.profile.harness.clone())
        }
        _ => None,
    };
    EngineTask {
        id: p.task.to_string(),
        title: p.request.title.clone(),
        kind: Some(super::native::kind_of(&p.task)),
        state: TaskState::Queued,
        state_note: Some(note(p)),
        state_source: Some(super::native::SOURCE.to_string()),
        harness,
        pull_request_url: None,
        pull_request_urls: Vec::new(),
        terminal: None,
        worktree: None,
        worktree_at: None,
        agent_session: None,
        host: None,
        unhealthy: None,
        warnings: Vec::new(),
        unanswered_since: None,
        steer_working_since: None,
        parked_at: None,
        process_only: quark_systems::ProcessOnly::unknown(),
        started_at: None,
        no_sign_of_life_since: None,
        session_ended: false,
    }
}

fn cancelled_task(p: &Pending) -> EngineTask {
    let mut task = queued_task(p);
    task.state = TaskState::Cancelled;
    task.state_note = Some(format!("cancelled while waiting in the queue: {}", note(p)));
    task
}

fn profile_of(agent: &AgentConfig) -> Profile {
    Profile {
        harness: agent.harness.clone(),
        model: agent.model.clone(),
        effort: agent.effort.clone(),
        pool: agent.pool.clone(),
        ..Profile::default()
    }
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

/// A task id made from `title`: lowercase letters, digits and dashes, at
/// most [`MAX_SLUG`] long, `task` when nothing is left. It always passes
/// [`super::valid_task_id`].
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= MAX_SLUG {
            break;
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "task".into()
    } else {
        out.to_string()
    }
}

/// The primary checkout of the source repo `name` in the workspace at
/// `root` (see the module docs), or of its only repo when `name` is `None`.
pub fn source_repo(root: &Path, name: Option<&str>) -> Result<PathBuf, EngineError> {
    let dir = root.join(REPOS_DIR);
    if let Some(name) = name {
        if !super::valid_task_id(name) {
            return Err(EngineError::Invalid(format!("{name:?} is not a repo name")));
        }
        let p = dir.join(name);
        return if p.join(".git").exists() {
            Ok(linked_checkout(p))
        } else {
            Err(EngineError::Invalid(format!(
                "no repo {name} in {}",
                dir.display()
            )))
        };
    }
    let mut found = checkouts(&dir);
    match found.len() {
        1 => Ok(found.remove(0).1),
        0 => Err(EngineError::Invalid(format!(
            "the workspace has no repo in {}",
            dir.display()
        ))),
        _ => Err(EngineError::Invalid(format!(
            "name the repo: one of {}",
            found
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Each git checkout directly in `dir`, by name, sorted, with links followed
/// ([`linked_checkout`]).
pub fn checkouts(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join(".git").exists())
        .filter_map(|p| Some((p.file_name()?.to_str()?.to_string(), linked_checkout(p))))
        .collect();
    out.sort();
    out
}

/// The path a checkout link names, or `p` itself when it is not a link. A
/// workspace firstmate seeded links `repos/<name>` to its `projects/<name>`
/// clone, and worktrees already cut from that clone know it by that path.
pub fn linked_checkout(p: PathBuf) -> PathBuf {
    match std::fs::read_link(&p) {
        Ok(target) if target.is_absolute() => target,
        Ok(target) => p.parent().map_or(target.clone(), |d| d.join(&target)),
        Err(_) => p,
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<(), EngineError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The neutral form of a resolution.
pub fn engine_resolution(r: &Resolution) -> EngineResolution {
    EngineResolution {
        status: match r.status {
            Status::Clear => DispatchStatus::Clear,
            Status::Ambiguous => DispatchStatus::Ambiguous,
            Status::Escalate => DispatchStatus::Escalate,
            Status::Error => DispatchStatus::Error,
            Status::Off => DispatchStatus::Off,
        },
        rule: r.rule.as_ref().map(|id| DispatchRule {
            id: id.clone(),
            when: r.rule_when.clone(),
        }),
        reason: r.reason.clone(),
        notes: r.notes.clone(),
        candidates: r
            .candidates
            .iter()
            .map(|c| DispatchCandidate {
                harness: c.profile.harness.clone(),
                model: c.profile.model.clone(),
                passed: c.verdict.eligible(),
                reason: c.verdict.reason(),
                evidence: c.evidence(),
            })
            .collect(),
        profile: r.profile().map(|p| choice_of(p, None)),
        fallback: r.fallback.clone(),
        selected: r.selected.clone(),
        classifier_consulted: r.answer.is_some(),
        classifier_model: r.answer.as_ref().and_then(|a| a.model.clone()),
        confidence: r.answer.as_ref().map(|a| a.confidence),
        output: None,
    }
}

fn choice_of(p: &Profile, account: Option<&str>) -> DispatchChoice {
    DispatchChoice {
        harness: p.harness.clone(),
        model: p.model.clone(),
        effort: p.effort.clone(),
        account: account.map(str::to_string),
    }
}

/// A task's recorded dispatch: the resolution, when the rules ran, and the
/// agent and account chosen.
fn recorded_resolution(
    resolution: Option<&Resolution>,
    choice: Option<&Choice>,
) -> EngineResolution {
    let mut r = match resolution {
        Some(r) => engine_resolution(r),
        None => EngineResolution {
            status: DispatchStatus::NotConsulted,
            reason: Some("the agent was named when the task was started".into()),
            ..engine_resolution(&Resolution::off())
        },
    };
    if let Some(c) = choice {
        if r.status == DispatchStatus::Clear {
            r.profile = Some(choice_of(&c.profile, c.account.as_deref()));
        } else {
            r.notes
                .push(format!("the coordinator chose {}", c.profile.label()));
        }
    }
    r
}

/// Each Project's workspace root, learned from the calls that name it, and
/// the dispatch rules read from it.
#[derive(Default)]
struct Roots(Mutex<HashMap<ProjectId, PathBuf>>);

impl Roots {
    fn remember(&self, ws: &WorkspaceRef) -> ProjectId {
        let p = ProjectId::new(ws.project_id.clone());
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(p.clone(), ws.root.clone());
        p
    }
}

#[async_trait]
impl Configs for Roots {
    async fn config(&self, project: &ProjectId) -> Result<DispatchConfig, String> {
        let root = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(project)
            .cloned();
        let Some(root) = root else {
            return Err(format!("no workspace is known for Project {project}"));
        };
        match tokio::fs::read_to_string(root.join(CONFIG_FILE)).await {
            Ok(text) => DispatchConfig::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DispatchConfig::default()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// The local supervisor, remembering why a spawn failed.
struct RecordingSpawner {
    inner: LocalSpawner,
    failures: Mutex<HashMap<Key, String>>,
}

impl RecordingSpawner {
    fn failure(&self, p: &ProjectId, t: &TaskId) -> Option<String> {
        self.failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(p.clone(), t.clone()))
            .cloned()
    }
}

#[async_trait]
impl Spawner for RecordingSpawner {
    async fn spawn(&self, host: &HostId, mut request: SpawnRequest) -> quark_core::Result<()> {
        let key = (request.project.clone(), request.task.clone());
        // The Project's cloud account (on a worker host the supervisor drops
        // it: this core's loopback isn't that host's).
        request
            .assignment
            .env
            .extend(crate::cloud_credentials::env_for(request.project.as_str()));
        // Its custom secrets: a stand-in for one at the edge, a reference
        // the supervisor resolves for one with the real value. A started
        // worker is stamped by the supervisor's Launched hook.
        request
            .assignment
            .env
            .extend(crate::project_secrets::env_for(request.project.as_str()));
        let res = self.inner.spawn(host, request).await;
        if let Err(e) = &res {
            self.failures
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, e.to_string());
        }
        res
    }

    async fn has(
        &self,
        host: &HostId,
        project: &ProjectId,
        task: &TaskId,
    ) -> quark_core::Result<bool> {
        self.inner.has(host, project, task).await
    }
}

/// Pool accounts, once the daemon has them.
#[derive(Default)]
struct LateAccounts(OnceLock<Arc<dyn Accounts>>);

#[async_trait]
impl Accounts for LateAccounts {
    async fn accounts(&self, harness: &str) -> Result<Vec<PoolAccount>, String> {
        match self.0.get() {
            Some(a) => a.accounts(harness).await,
            None => NoAccounts.accounts(harness).await,
        }
    }

    async fn accounts_for(&self, harness: &str, project: &str) -> Result<Vec<PoolAccount>, String> {
        match self.0.get() {
            Some(a) => a.accounts_for(harness, project).await,
            None => NoAccounts.accounts(harness).await,
        }
    }
}

/// The daemon's accounts and pools ([`crate::accounts`]) as dispatch sees
/// them.
pub struct StoreAccounts(pub Arc<crate::accounts::Accounts>);

#[async_trait]
impl Accounts for StoreAccounts {
    async fn accounts(&self, harness: &str) -> Result<Vec<PoolAccount>, String> {
        self.0
            .pool_accounts(harness, None)
            .await
            .map_err(|e| e.to_string())
    }

    async fn accounts_for(&self, harness: &str, project: &str) -> Result<Vec<PoolAccount>, String> {
        self.0
            .pool_accounts(harness, Some(project))
            .await
            .map_err(|e| e.to_string())
    }
}

/// Each task's recorded resolution and choice, folded from `dispatch.*`
/// events.
#[derive(Default)]
struct Recorded(Mutex<RecordedInner>);

type Dispatched = (Option<Resolution>, Option<Choice>);

#[derive(Default)]
struct RecordedInner {
    applied: Seq,
    tasks: HashMap<Key, Dispatched>,
}

impl Recorded {
    fn lock(&self) -> std::sync::MutexGuard<'_, RecordedInner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, p: &ProjectId, t: &TaskId) -> Option<Dispatched> {
        self.lock().tasks.get(&(p.clone(), t.clone())).cloned()
    }
}

#[async_trait]
impl ReadModel for Recorded {
    async fn applied_through(&self) -> quark_core::Result<Seq> {
        Ok(self.lock().applied)
    }

    async fn apply(&self, event: &Event) -> quark_core::Result<()> {
        let mut inner = self.lock();
        if event.seq <= inner.applied {
            return Ok(());
        }
        inner.applied = event.seq;
        let Some(task) = event.task.clone().filter(|_| event.kind.prefix() == PREFIX) else {
            return Ok(());
        };
        let key = (event.project.clone(), task);
        match event.decode::<DispatchEvent>() {
            Ok(DispatchEvent::Resolved { resolution }) => {
                inner.tasks.entry(key).or_default().0 = Some(resolution);
            }
            Ok(DispatchEvent::Chosen { choice }) => {
                inner.tasks.entry(key).or_default().1 = Some(choice);
            }
            _ => {}
        }
        Ok(())
    }

    async fn reset(&self) -> quark_core::Result<()> {
        *self.lock() = RecordedInner::default();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Two;

    #[async_trait]
    impl HostRegistry for Two {
        async fn hosts(&self) -> quark_core::Result<Vec<quark_core::Host>> {
            Ok(["local", "node-1"]
                .into_iter()
                .map(|id| quark_core::Host {
                    id: HostId::from(id),
                    name: id.into(),
                    runtime: quark_core::host::RuntimeKind::Local,
                    platform: quark_core::host::Platform {
                        os: "linux".into(),
                        arch: "aarch64".into(),
                    },
                    capacity: Default::default(),
                    health: quark_core::host::Health::Healthy,
                    projects: Vec::new(),
                    tasks: Vec::new(),
                })
                .collect())
        }
        async fn register(&self, _: quark_core::Host) -> quark_core::Result<()> {
            Ok(())
        }
        async fn set_health(
            &self,
            _: &HostId,
            _: quark_core::host::Health,
        ) -> quark_core::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_core_places_workers_only_on_its_worker_hosts() {
        let only = WorkerHostsOnly {
            inner: Arc::new(Two),
            this: HostId::from("local"),
        };
        let ids: Vec<String> = only
            .hosts()
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.id.to_string())
            .collect();
        assert_eq!(ids, ["node-1"]);
    }

    #[test]
    fn slugs_are_valid_task_ids() {
        for (title, want) in [
            ("Fix the parser", "fix-the-parser"),
            ("  --Hello, World!!  ", "hello-world"),
            ("日本語", "task"),
            ("", "task"),
        ] {
            let s = slug(title);
            assert_eq!(s, want);
            assert!(crate::engine::valid_task_id(&s));
        }
        let long = slug(&"word ".repeat(30));
        assert!(long.len() <= MAX_SLUG && !long.ends_with('-'), "{long}");
    }

    #[test]
    fn repos_come_from_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(source_repo(root, None).is_err());
        std::fs::create_dir_all(root.join("repos/app/.git")).unwrap();
        assert_eq!(source_repo(root, None).unwrap(), root.join("repos/app"));
        // A clone left where firstmate made it is reached through its link,
        // and known by its own path.
        std::fs::create_dir_all(root.join("projects/site/.git")).unwrap();
        assert_eq!(source_repo(root, None).unwrap(), root.join("repos/app"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("projects/site"), root.join("repos/site"))
                .unwrap();
            let both = source_repo(root, None).unwrap_err().to_string();
            assert!(both.contains("app, site"), "{both}");
            assert_eq!(
                source_repo(root, Some("site")).unwrap(),
                root.join("projects/site")
            );
        }
        assert!(source_repo(root, Some("nope")).is_err());
        assert!(source_repo(root, Some("../app")).is_err());
    }

    #[test]
    fn another_harness_reviews_first_and_the_author_last() {
        let config = DispatchConfig::parse(
            r#"{"rules":[
                {"when":"small","use":{"harness":"pi"}},
                {"when":"big","use":[{"harness":"claude","model":"opus"},{"harness":"codex"}]}],
              "default":[{"harness":"claude","model":"sonnet"},{"harness":"codex"}]}"#,
        )
        .unwrap();
        let by = Profile {
            harness: "claude-code".into(),
            model: Some("opus".into()),
            ..Profile::default()
        };
        let order = |cross| -> Vec<String> {
            let all = reviewers(&config, &by, cross);
            all.iter().map(Profile::label).collect()
        };
        assert_eq!(
            order(true)[..3],
            ["codex:-", "pi:-", "claude:sonnet"].map(String::from)
        );
        assert_eq!(order(false)[0], "claude:opus");
    }
}
