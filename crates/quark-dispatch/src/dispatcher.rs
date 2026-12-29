//! [`Dispatcher`]: from a task's request to a worker on a host.
//!
//! 1. [`Dispatcher::submit`] records the request, resolves the agent from
//!    the Project's rules (classifier, quota, selection), and picks an
//!    account from the profile's pool. A clear resolution is `chosen`;
//!    anything else is `escalated` until the coordinator calls
//!    [`Dispatcher::choose`].
//! 2. [`Dispatcher::tick`] places chosen tasks, oldest first: the merge
//!    guard must allow dispatch (red main), then admission control picks a
//!    host or holds the task. A placed task goes to that host's
//!    [`Spawner`]. The same pass prunes idle worktrees on hosts short of
//!    disk and raises a decision for a host unhealthy too long.
//!
//! Every step is a `dispatch.*` event before it is acted on, and the
//! dispatcher's state is folded from the log, so a new dispatcher on the
//! same log resumes where a crashed one stopped: a request never resolved
//! is resolved, and a placement never confirmed is checked against the
//! host and spawned if the host does not have it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use quark_core::event::kinds;
use quark_core::host::{Health, HostRegistry};
use quark_core::task::TaskEvent;
use quark_core::telemetry::HostSample;
use quark_core::{
    CoreError, Event, EventLog, HostId, MergeGuard, NewEvent, ProjectId, Result, Seq, TaskId,
};
use quark_supervisor::{Assignment, SpawnRequest, Supervisor};
use time::OffsetDateTime;
use tokio::sync::Mutex;

use crate::admission::{self, Admission, HostView, Limits};
use crate::classify::{Classifier, DEFAULT_CHOICE};
use crate::events::{Choice, Controls, Decider, DispatchEvent, Request, PREFIX};
use crate::pools::{self, Accounts};
use crate::quota::{ProviderFamilies, QuotaSource};
use crate::resolve::{self, Resolution, Status};
use crate::rules::{ClassifierSettings, DispatchConfig, Profile};

/// Hands a placed task to the supervisor on its host.
#[async_trait]
pub trait Spawner: Send + Sync {
    async fn spawn(&self, host: &HostId, request: SpawnRequest) -> Result<()>;

    /// Whether the host's supervisor already has the task (a spawn a crash
    /// interrupted may have reached it).
    async fn has(&self, host: &HostId, project: &ProjectId, task: &TaskId) -> Result<bool>;
}

/// This machine's supervisor, which also runs workers on the worker hosts
/// it serves (`docs/engine/remote-workers.md`). Placements on any other
/// host are refused.
pub struct LocalSpawner {
    pub host: HostId,
    pub supervisor: Arc<Supervisor>,
    /// Worker hosts this supervisor's sessions and worktrees reach.
    pub remotes: Arc<std::sync::RwLock<std::collections::BTreeSet<HostId>>>,
}

impl LocalSpawner {
    pub fn new(host: HostId, supervisor: Arc<Supervisor>) -> Self {
        Self {
            host,
            supervisor,
            remotes: Arc::default(),
        }
    }

    fn serves(&self, host: &HostId) -> bool {
        host == &self.host || self.remotes.read().unwrap().contains(host)
    }
}

#[async_trait]
impl Spawner for LocalSpawner {
    async fn spawn(&self, host: &HostId, mut request: SpawnRequest) -> Result<()> {
        if !self.serves(host) {
            return Err(CoreError::Unsupported(format!("spawning on host {host}")));
        }
        request.assignment.host = (host != &self.host).then(|| host.clone());
        self.supervisor.spawn(request).await.map(drop)
    }

    async fn has(&self, host: &HostId, project: &ProjectId, task: &TaskId) -> Result<bool> {
        if !self.serves(host) {
            return Err(CoreError::Unsupported(format!("host {host}")));
        }
        Ok(self
            .supervisor
            .task(project, task)
            .is_some_and(|(_, w)| w.assignment.host.as_ref().unwrap_or(&self.host) == host))
    }
}

/// Frees disk on a host by pruning its idle pool worktrees.
#[async_trait]
pub trait IdlePool: Send + Sync {
    /// What was pruned, for a person.
    async fn prune_idle(&self, host: &HostId) -> Result<String>;
}

/// A Project's dispatch rules.
#[async_trait]
pub trait Configs: Send + Sync {
    async fn config(&self, project: &ProjectId) -> std::result::Result<DispatchConfig, String>;
}

/// The same rules for every Project.
pub struct FixedConfig(pub DispatchConfig);

#[async_trait]
impl Configs for FixedConfig {
    async fn config(&self, _: &ProjectId) -> std::result::Result<DispatchConfig, String> {
        Ok(self.0.clone())
    }
}

/// Says why no worker may start now, or `None` when they may. The reason
/// should read the same each time: a waiting task records a new one only.
pub type Hold = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// What the dispatcher is built from.
pub struct Parts {
    pub log: Arc<dyn EventLog>,
    /// This host, which stamps the events.
    pub host: HostId,
    pub configs: Arc<dyn Configs>,
    pub classifier: Arc<dyn Classifier>,
    pub quota: Arc<dyn QuotaSource>,
    pub families: ProviderFamilies,
    pub accounts: Arc<dyn Accounts>,
    pub hosts: Arc<dyn HostRegistry>,
    pub spawner: Arc<dyn Spawner>,
    /// The red-main guard; `None` allows every dispatch.
    pub guard: Option<Arc<dyn MergeGuard>>,
    /// Why nothing may start now, asked at each placement (quarkd's own
    /// sandbox is almost out of memory); `None` never holds.
    pub hold: Option<Hold>,
    pub pool: Option<Arc<dyn IdlePool>>,
    /// This machine's overload signal (`/proc/pressure` on Linux);
    /// `None` never holds new workers for pressure.
    pub pressure: Option<Arc<dyn crate::machine_pressure::PressureSource>>,
}

/// Tunables.
#[derive(Debug, Clone)]
pub struct Settings {
    pub limits: Limits,
    /// How long a host may stay unhealthy before a person is asked.
    pub unhealthy_after: Duration,
    /// Whether a classifier API key is in the environment, for rules files
    /// without a `classifier` block.
    pub key_present: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            unhealthy_after: Duration::from_secs(600),
            key_present: false,
        }
    }
}

/// Where a request is.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// Recorded, not yet resolved.
    Requested,
    Escalated {
        reason: String,
    },
    Chosen {
        choice: Choice,
    },
    Placed {
        choice: Choice,
        host: HostId,
    },
}

/// One request still in the dispatcher's hands.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub project: ProjectId,
    pub task: TaskId,
    pub request: Request,
    pub stage: Stage,
    pub resolution: Option<Resolution>,
    /// Why it waits for a host, while it does.
    pub held: Option<String>,
    seq: Seq,
}

/// Why a task waits while dispatch is paused.
pub const PAUSED: &str = "Dispatch is paused";

/// How long the dispatcher remembers tasks joining and leaving the queue.
const DEPTH_KEPT: time::Duration = time::Duration::hours(24);

/// What holds dispatch back, and how many tasks waited for a worker lately.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Queue {
    /// Dispatch is paused for every Project.
    pub paused: bool,
    /// Every Project whose own controls were ever set.
    pub projects: BTreeMap<ProjectId, Controls>,
    /// The most tasks waiting in each step of the window asked for, oldest
    /// first, each with the step's start.
    pub backlog: Vec<(OffsetDateTime, u32)>,
}

/// What a [`Dispatcher::tick`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tick {
    pub resolved: usize,
    pub placed: usize,
    pub held: usize,
    pub spawned: usize,
    pub failed: usize,
    pub pruned: usize,
    pub alerts: usize,
}

type Key = (ProjectId, TaskId);

#[derive(Default)]
struct State {
    cursor: Seq,
    pending: BTreeMap<Key, Pending>,
    /// Tasks taken back before they were placed, by their last pending
    /// form. Kept so a caller can still report them (as cancelled) after
    /// the queue forgets them; replaying the log rebuilds it.
    withdrawn: BTreeMap<Key, Pending>,
    /// Every task ever requested, so a second request is refused.
    known: HashSet<Key>,
    /// Running tasks and the host they run on, from task transitions.
    active: HashMap<Key, HostId>,
    /// Where each task was last placed. Task events carry the recording
    /// host (this machine's supervisor), not the worker host it runs on.
    placed: HashMap<Key, HostId>,
    /// Active tasks whose worker is parked: stopped while it waits, so it
    /// holds no worker slot until a launch wakes it.
    parked: HashSet<Key>,
    samples: HashMap<HostId, HostSample>,
    /// Hosts with an open unhealthy decision.
    reported: HashSet<HostId>,
    /// Hosts pruned in the current low-disk episode.
    pruned: HashSet<HostId>,
    /// When each unhealthy host was first seen unhealthy (not durable: the
    /// clock restarts after a crash).
    unhealthy_since: HashMap<HostId, OffsetDateTime>,
    /// What holds dispatch back, per Project; the engine project's hold
    /// for all of them.
    controls: BTreeMap<ProjectId, Controls>,
    /// Tasks joining (+1) and leaving (-1) the queue in the last
    /// [`DEPTH_KEPT`], oldest first.
    depth: VecDeque<(OffsetDateTime, ProjectId, i64)>,
}

impl State {
    fn moved(&mut self, at: OffsetDateTime, project: ProjectId, by: i64) {
        while self
            .depth
            .front()
            .is_some_and(|(t, _, _)| *t < at - DEPTH_KEPT)
        {
            self.depth.pop_front();
        }
        self.depth.push_back((at, project, by));
    }

    /// The most tasks waiting in each of `steps` steps of `step` up to
    /// `now`, counted back from how many wait now.
    fn backlog(
        &self,
        project: Option<&ProjectId>,
        now: OffsetDateTime,
        step: time::Duration,
        steps: u32,
    ) -> Vec<(OffsetDateTime, u32)> {
        let ours = |p: &ProjectId| project.is_none_or(|x| x == p);
        let mut waiting = self.pending.values().filter(|p| ours(&p.project)).count() as i64;
        let mut moves = self
            .depth
            .iter()
            .rev()
            .filter(|(_, p, _)| ours(p))
            .peekable();
        let mut out = Vec::with_capacity(steps as usize);
        for i in 1..=steps {
            let start = now - step * i;
            let mut most = waiting;
            while let Some((_, _, by)) = moves.next_if(|(t, _, _)| *t >= start) {
                waiting -= by;
                most = most.max(waiting);
            }
            out.push((start, most.max(0) as u32));
        }
        out.reverse();
        out
    }

    fn paused(&self, project: &ProjectId) -> bool {
        [&ProjectId::engine(), project]
            .iter()
            .any(|p| self.controls.get(p).is_some_and(|c| c.paused))
    }

    fn apply(&mut self, e: &Event) {
        self.cursor = e.seq;
        let kind = e.kind.as_str();
        if kind == quark_hosts::recorder::SAMPLE {
            if let Ok(s) = e.decode::<HostSample>() {
                let newer = self.samples.get(&s.host).is_none_or(|old| old.ts <= s.ts);
                if newer {
                    self.samples.insert(s.host.clone(), s);
                }
            }
            return;
        }
        let Some(task) = e.task.clone() else {
            if e.kind.prefix() == PREFIX {
                self.apply_engine(e);
            }
            return;
        };
        let key = (e.project.clone(), task);
        if e.kind.prefix() == quark_supervisor::events::PREFIX {
            match e.decode::<quark_supervisor::SupervisorEvent>() {
                Ok(quark_supervisor::SupervisorEvent::Parked { .. }) => {
                    self.parked.insert(key);
                }
                Ok(quark_supervisor::SupervisorEvent::Launched { .. }) => {
                    self.parked.remove(&key);
                }
                _ => {}
            }
            return;
        }
        if kind == kinds::TASK {
            match e.decode::<TaskEvent>() {
                Ok(TaskEvent::Started { .. }) => {
                    let host = self.placed.get(&key).cloned();
                    self.active
                        .insert(key, host.unwrap_or_else(|| e.host.clone()));
                }
                Ok(TaskEvent::Completed | TaskEvent::Failed { .. } | TaskEvent::Cancelled) => {
                    self.active.remove(&key);
                    self.placed.remove(&key);
                    self.parked.remove(&key);
                }
                _ => {}
            }
            return;
        }
        if e.kind.prefix() != PREFIX {
            return;
        }
        let Ok(ev) = e.decode::<DispatchEvent>() else {
            return;
        };
        if let DispatchEvent::Requested { request } = ev {
            if self.known.insert(key.clone()) {
                self.moved(e.ts, key.0.clone(), 1);
                self.pending.insert(
                    key.clone(),
                    Pending {
                        project: key.0,
                        task: key.1,
                        request,
                        stage: Stage::Requested,
                        resolution: None,
                        held: None,
                        seq: e.seq,
                    },
                );
            }
            return;
        }
        let Some(p) = self.pending.get_mut(&key) else {
            return;
        };
        match ev {
            DispatchEvent::Resolved { resolution } => p.resolution = Some(resolution),
            DispatchEvent::Escalated { reason } => p.stage = Stage::Escalated { reason },
            DispatchEvent::Chosen { choice } => {
                p.stage = Stage::Chosen { choice };
                p.held = None;
            }
            DispatchEvent::Held { reason, .. } => p.held = Some(reason),
            DispatchEvent::Placed { host, .. } => {
                self.placed.insert(key.clone(), host.clone());
                if let Stage::Chosen { choice } = &p.stage {
                    p.stage = Stage::Placed {
                        choice: choice.clone(),
                        host,
                    };
                    p.held = None;
                }
            }
            DispatchEvent::Spawned | DispatchEvent::SpawnFailed { .. } => {
                self.pending.remove(&key);
                self.moved(e.ts, key.0, -1);
            }
            DispatchEvent::Withdrawn => {
                if let Some(p) = self.pending.remove(&key) {
                    self.withdrawn.insert(key.clone(), p);
                }
                self.moved(e.ts, key.0, -1);
            }
            _ => {}
        }
    }

    fn apply_engine(&mut self, e: &Event) {
        match e.decode::<DispatchEvent>() {
            Ok(DispatchEvent::HostUnhealthy { host, .. }) => {
                self.reported.insert(host);
            }
            Ok(DispatchEvent::HostRecovered { host }) => {
                self.reported.remove(&host);
            }
            Ok(DispatchEvent::Pruned { host, .. }) => {
                self.pruned.insert(host);
            }
            Ok(DispatchEvent::Controls { controls }) => {
                self.controls.insert(e.project.clone(), controls);
            }
            _ => {}
        }
    }

    /// Workers per host and Project: running tasks plus placements the
    /// host has not started yet. A parked worker holds no slot; one woken
    /// counts again from its launch (a wake is never held for a slot: the
    /// worker has a message to read).
    fn running(&self) -> HashMap<HostId, BTreeMap<ProjectId, u32>> {
        let mut out: HashMap<HostId, BTreeMap<ProjectId, u32>> = HashMap::new();
        for (key, host) in &self.active {
            if self.parked.contains(key) {
                continue;
            }
            let project = &key.0;
            *out.entry(host.clone())
                .or_default()
                .entry(project.clone())
                .or_default() += 1;
        }
        for (key, p) in &self.pending {
            if let Stage::Placed { host, .. } = &p.stage {
                if !self.active.contains_key(key) {
                    *out.entry(host.clone())
                        .or_default()
                        .entry(p.project.clone())
                        .or_default() += 1;
                }
            }
        }
        out
    }
}

/// Dispatches tasks to workers on hosts. See the module docs.
pub struct Dispatcher {
    parts: Parts,
    settings: Settings,
    state: Mutex<State>,
    /// Holds new placements while this machine is overloaded; recovery
    /// and wakes never consult it.
    pressure_gate: Arc<crate::machine_pressure::PressureGate>,
}

impl Dispatcher {
    /// A dispatcher over `parts.log`, caught up with it.
    pub async fn open(parts: Parts, settings: Settings) -> Result<Self> {
        let d = Self {
            parts,
            settings,
            state: Mutex::new(State::default()),
            pressure_gate: Arc::new(crate::machine_pressure::PressureGate::default()),
        };
        d.refresh(&mut *d.state.lock().await).await?;
        Ok(d)
    }

    async fn refresh(&self, s: &mut State) -> Result<()> {
        loop {
            let batch = self.parts.log.read(s.cursor, 1000).await?;
            if batch.is_empty() {
                return Ok(());
            }
            for e in &batch {
                s.apply(e);
            }
        }
    }

    async fn record(
        &self,
        s: &mut State,
        project: &ProjectId,
        task: Option<&TaskId>,
        event: DispatchEvent,
    ) -> Result<()> {
        let e = NewEvent::typed(
            self.parts.host.clone(),
            project.clone(),
            task.cloned(),
            event.kind(),
            &event,
        )?;
        self.parts.log.append(e).await?;
        self.refresh(s).await
    }

    /// Requests not yet handed to a host, oldest first.
    pub async fn pending(&self) -> Result<Vec<Pending>> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let mut out: Vec<Pending> = s.pending.values().cloned().collect();
        out.sort_by_key(|p| p.seq);
        Ok(out)
    }

    /// What holds dispatch back, and the backlog of `project` (or of every
    /// Project) over the last `steps` steps of `step`. Tasks that joined or
    /// left over a day ago are not counted back.
    pub async fn queue(
        &self,
        project: Option<&ProjectId>,
        step: Duration,
        steps: u32,
    ) -> Result<Queue> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let step = time::Duration::try_from(step)
            .map_err(|e| CoreError::Invalid(format!("backlog step: {e}")))?;
        let engine = ProjectId::engine();
        Ok(Queue {
            paused: s.paused(&engine),
            projects: s
                .controls
                .iter()
                .filter(|(p, _)| **p != engine && project.is_none_or(|x| x == *p))
                .map(|(p, c)| (p.clone(), *c))
                .collect(),
            backlog: s.backlog(project, OffsetDateTime::now_utc(), step, steps),
        })
    }

    /// The `max_workers` limit for `project` (or the engine-wide one set
    /// for every Project), when one is set. Read by the supervisor so a
    /// message or relaunch that restarts a finished task's worker
    /// respects the same limit dispatch enforces on new tasks.
    pub async fn max_workers(&self, project: &ProjectId) -> Option<u32> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await.ok()?;
        s.controls
            .get(project)
            .or_else(|| s.controls.get(&ProjectId::engine()))
            .and_then(|c| c.max_workers)
    }

    /// Lift the machine-overload hold for [`crate::machine_pressure::OVERRIDE`].
    /// Only new placements wait while overloaded; running workers,
    /// recovery and user answers are never held. The gate re-arms on
    /// the next reading above the entry lines.
    pub fn start_anyway(&self) {
        self.pressure_gate.start_anyway();
    }

    /// Whether new workers currently wait on machine overload, and
    /// the reason if so (a fresh reading).
    pub fn pressure_hold(&self) -> Option<String> {
        self.parts
            .pressure
            .as_ref()
            .and_then(|p| self.pressure_gate.check(p.read()))
    }

    /// The stored controls for `project`, or the default when none
    /// were ever set. Used to keep a field a request omits.
    pub async fn controls(&self, project: &ProjectId) -> Controls {
        let mut s = self.state.lock().await;
        let _ = self.refresh(&mut s).await;
        s.controls.get(project).copied().unwrap_or_default()
    }

    /// The engine-wide machine limit, when one is set.
    pub async fn machine_max_workers(&self) -> Option<u32> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await.ok()?;
        s.controls
            .get(&ProjectId::engine())
            .and_then(|c| c.machine_max_workers)
    }

    /// Set what holds dispatch back for `project`, or for every Project
    /// when it is [`ProjectId::engine`]. Takes effect at the next
    /// [`Dispatcher::tick`]; workers already running carry on.
    pub async fn set_controls(&self, project: &ProjectId, controls: Controls) -> Result<()> {
        if controls.max_workers == Some(0) || controls.machine_max_workers == Some(0) {
            return Err(CoreError::Invalid(
                "workers at once must be at least 1; pause dispatch to start none".into(),
            ));
        }
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        if s.controls.get(project).copied().unwrap_or_default() == controls {
            return Ok(());
        }
        self.record(&mut s, project, None, DispatchEvent::Controls { controls })
            .await
    }

    /// Record a task's request and resolve its agent. Returns where it
    /// stands: chosen (waiting for a host) or escalated to the coordinator.
    pub async fn submit(
        &self,
        project: ProjectId,
        task: TaskId,
        request: Request,
    ) -> Result<Stage> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let key = (project.clone(), task.clone());
        if s.known.contains(&key) {
            return Err(CoreError::Invalid(format!(
                "task {task} was already dispatched"
            )));
        }
        self.record(
            &mut s,
            &project,
            Some(&task),
            DispatchEvent::Requested { request },
        )
        .await?;
        self.resolve_one(&mut s, &key).await
    }

    /// Like [`Dispatcher::submit`], with the dispatch rule the coordinator
    /// matched the task to instead of a classifier's answer (see
    /// [`Dispatcher::choose_rule`]). A configured classifier still decides:
    /// the coordinator's rule is used only when no classifier is on.
    pub async fn submit_rule(
        &self,
        project: ProjectId,
        task: TaskId,
        request: Request,
        rule: &str,
    ) -> Result<Stage> {
        let config = self
            .parts
            .configs
            .config(&project)
            .await
            .map_err(|e| CoreError::Invalid(format!("dispatch rules: {e}")))?;
        if ClassifierSettings::from_config(&config, self.settings.key_present).on {
            return self.submit(project, task, request).await;
        }
        if config.find_rule(rule).is_none() {
            return Err(unknown_rule(rule, &config));
        }
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let key = (project.clone(), task.clone());
        if s.known.contains(&key) {
            return Err(CoreError::Invalid(format!(
                "task {task} was already dispatched"
            )));
        }
        self.record(
            &mut s,
            &project,
            Some(&task),
            DispatchEvent::Requested { request },
        )
        .await?;
        let resolution = self.resolve_rule(&config, rule).await;
        self.apply(&mut s, &key, resolution).await
    }

    /// The coordinator's match for an escalated (or waiting) task: the
    /// dispatch rule `rule` (`rule_N`, a rule's name, or `default`) is
    /// resolved as a confident classifier answer would be, its candidates
    /// judged on quota and selected as the rule says.
    pub async fn choose_rule(
        &self,
        project: &ProjectId,
        task: &TaskId,
        rule: &str,
    ) -> Result<Stage> {
        let config = self
            .parts
            .configs
            .config(project)
            .await
            .map_err(|e| CoreError::Invalid(format!("dispatch rules: {e}")))?;
        if config.find_rule(rule).is_none() {
            return Err(unknown_rule(rule, &config));
        }
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let key = (project.clone(), task.clone());
        let Some(p) = s.pending.get(&key) else {
            return Err(CoreError::NotFound(format!(
                "pending dispatch of task {task}"
            )));
        };
        if matches!(p.stage, Stage::Placed { .. }) {
            return Err(CoreError::Invalid(format!("task {task} is already placed")));
        }
        let escalated = p.resolution.clone().filter(|r| r.status != Status::Off);
        let mut resolution = self.resolve_rule(&config, rule).await;
        // A classifier that was asked and did not decide stays on the
        // record: its answer, and why the coordinator was asked instead.
        if let Some(prior) = escalated {
            resolution.notes.insert(1, resolve::escalated_note(&prior));
            resolution.answer = prior.answer;
        }
        self.apply(&mut s, &key, resolution).await
    }

    /// The coordinator's pick of one of a rule's own candidates for an
    /// escalated task: candidate `n` (1-based, in the rule's order) of rule
    /// `rule` (`rule_N`, a rule's name, or `default`), taken as it is
    /// without judging its quota again. For a rule whose candidate dispatch
    /// could not judge (unverifiable quota) or that needs approval.
    pub async fn choose_candidate(
        &self,
        project: &ProjectId,
        task: &TaskId,
        rule: &str,
        n: usize,
    ) -> Result<Stage> {
        let config = self
            .parts
            .configs
            .config(project)
            .await
            .map_err(|e| CoreError::Invalid(format!("dispatch rules: {e}")))?;
        let Some(profiles) = config.profiles_of(rule) else {
            return Err(unknown_rule(rule, &config));
        };
        let Some(profile) = n.checked_sub(1).and_then(|i| profiles.get(i)) else {
            let listed: Vec<String> = profiles
                .iter()
                .enumerate()
                .map(|(i, p)| format!("{} {}", i + 1, p.label()))
                .collect();
            return Err(CoreError::Invalid(format!(
                "{rule} has no candidate {n}; its candidates are {}",
                if listed.is_empty() {
                    "none".to_string()
                } else {
                    listed.join(", ")
                }
            )));
        };
        self.choose(project, task, profile.clone()).await
    }

    /// `rule` resolved under `config`, with a fresh quota reading.
    async fn resolve_rule(&self, config: &DispatchConfig, rule: &str) -> Resolution {
        let providers = resolve::providers(config, &self.parts.families);
        let quota = self.parts.quota.snapshot(&providers).await;
        resolve::resolve_rule(
            config,
            rule,
            quota.as_ref().map_err(String::as_str),
            &self.parts.families,
        )
    }

    /// The coordinator's pick for an escalated (or waiting) task.
    pub async fn choose(
        &self,
        project: &ProjectId,
        task: &TaskId,
        profile: Profile,
    ) -> Result<Stage> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let key = (project.clone(), task.clone());
        let Some(p) = s.pending.get(&key) else {
            return Err(CoreError::NotFound(format!(
                "pending dispatch of task {task}"
            )));
        };
        if matches!(p.stage, Stage::Placed { .. }) {
            return Err(CoreError::Invalid(format!("task {task} is already placed")));
        }
        self.choose_account(&mut s, &key, profile, Decider::Coordinator)
            .await
    }

    /// The pending form of one task, if dispatch still holds it.
    pub async fn pending_task(
        &self,
        project: &ProjectId,
        task: &TaskId,
    ) -> Result<Option<Pending>> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        Ok(s.pending.get(&(project.clone(), task.clone())).cloned())
    }

    /// The pending and the withdrawn tasks from one hold of the state
    /// lock and one refresh, each oldest first. A task is in exactly
    /// one of the two lists: a withdraw moves it between them under
    /// the same lock, so a caller reading both separately could see
    /// it in both (or neither) if a withdraw lands between the reads.
    pub async fn pending_and_withdrawn(&self) -> Result<(Vec<Pending>, Vec<Pending>)> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let mut pending: Vec<Pending> = s.pending.values().cloned().collect();
        pending.sort_by_key(|p| p.seq);
        let mut withdrawn: Vec<Pending> = s.withdrawn.values().cloned().collect();
        withdrawn.sort_by_key(|p| p.seq);
        Ok((pending, withdrawn))
    }

    /// Tasks taken back before they were placed, oldest first.
    pub async fn withdrawn(&self) -> Result<Vec<Pending>> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let mut out: Vec<Pending> = s.withdrawn.values().cloned().collect();
        out.sort_by_key(|p| p.seq);
        Ok(out)
    }

    /// Take back a task not yet started on a host.
    ///
    /// Holds the state lock for the whole call, as [`Dispatcher::tick`]
    /// does while it places and spawns: a withdraw either records before
    /// the placement and the task never starts, or waits and then sees
    /// the task already spawned (and reports it as not pending, for the
    /// caller to cancel with the supervisor instead).
    ///
    /// A task in `Stage::Placed` may never have reached the supervisor:
    /// quarkd can stop between `dispatch.placed` and `dispatch.spawned`,
    /// and a later pass can then fail to ask the host before spawning.
    /// No spawn is in progress while the lock is held, so the host is
    /// asked: if it has no worker for the task, the withdraw records as
    /// for the other stages; if it does, the caller cancels with the
    /// supervisor instead; if it cannot be told, the error says so
    /// rather than answering as if the task were gone.
    pub async fn withdraw(&self, project: &ProjectId, task: &TaskId) -> Result<()> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        match s
            .pending
            .get(&(project.clone(), task.clone()))
            .map(|p| &p.stage)
        {
            None => Err(CoreError::NotFound(format!(
                "pending dispatch of task {task}"
            ))),
            Some(Stage::Placed { host, .. }) => {
                let host = host.clone();
                match self.parts.spawner.has(&host, project, task).await {
                    Ok(true) => Err(CoreError::Invalid(format!(
                        "task {task} is already placed; cancel it instead"
                    ))),
                    Ok(false) => {
                        self.record(&mut s, project, Some(task), DispatchEvent::Withdrawn)
                            .await
                    }
                    Err(e) => Err(CoreError::Unreachable(format!(
                        "cannot tell whether task {task} has started on host {host} ({e}); the host may be out of reach"
                    ))),
                }
            }
            Some(_) => {
                self.record(&mut s, project, Some(task), DispatchEvent::Withdrawn)
                    .await
            }
        }
    }

    /// Resolve the agent for a requested task.
    async fn resolve_one(&self, s: &mut State, key: &Key) -> Result<Stage> {
        let p =
            s.pending.get(key).cloned().ok_or_else(|| {
                CoreError::NotFound(format!("pending dispatch of task {}", key.1))
            })?;
        if let Some(profile) = p.request.profile.clone() {
            return self
                .choose_account(s, key, profile, Decider::Coordinator)
                .await;
        }
        let resolution = self.resolution(&p.project, &p.request.brief).await;
        self.apply(s, key, resolution).await
    }

    /// Record `resolution` for a task and act on it: a clear one chooses
    /// its profile's account, anything else escalates to the coordinator.
    async fn apply(&self, s: &mut State, key: &Key, resolution: Resolution) -> Result<Stage> {
        let (project, task) = key;
        self.record(
            s,
            project,
            Some(task),
            DispatchEvent::Resolved {
                resolution: resolution.clone(),
            },
        )
        .await?;
        match (resolution.status, resolution.profile()) {
            (Status::Clear, Some(profile)) => {
                self.choose_account(s, key, profile.clone(), Decider::Resolution)
                    .await
            }
            _ => {
                // The rules as they are now, so the coordinator matches the
                // task against them and not against rules it remembers.
                let config = self.parts.configs.config(project).await.ok();
                let reason = escalation_reason(&resolution, config.as_ref());
                self.escalate(s, key, reason).await
            }
        }
    }

    /// The resolution of `brief` under `project`'s rules, never failing:
    /// an unreadable rules file or quota read is an `error` resolution.
    pub async fn resolution(&self, project: &ProjectId, brief: &str) -> Resolution {
        let config = match self.parts.configs.config(project).await {
            Ok(c) => c,
            Err(e) => return Resolution::error(format!("dispatch rules: {e}")),
        };
        let settings = ClassifierSettings::from_config(&config, self.settings.key_present);
        if !settings.on {
            // Nothing to judge: the default profiles are the only rule.
            if config.rules.is_empty() && !config.default.is_empty() {
                let mut r = self.resolve_rule(&config, DEFAULT_CHOICE).await;
                r.notes[0] = resolve::ONLY_DEFAULT.into();
                return r;
            }
            let mut off = Resolution::off();
            off.reason = Some(format!(
                "the coordinator matches the task to a rule: {}",
                config.menu()
            ));
            return off;
        }
        if config.rules.is_empty() {
            return Resolution::no_rules();
        }
        let classification = self
            .parts
            .classifier
            .classify(Some(project.as_str()), brief, &config, &settings)
            .await;
        let providers = resolve::providers(&config, &self.parts.families);
        let quota = self.parts.quota.snapshot(&providers).await;
        resolve::resolve(
            &config,
            &settings,
            Some(&classification),
            quota.as_ref().map_err(String::as_str),
            &self.parts.families,
        )
    }

    async fn escalate(&self, s: &mut State, key: &Key, reason: String) -> Result<Stage> {
        let (project, task) = key;
        self.record(
            s,
            project,
            Some(task),
            DispatchEvent::Escalated {
                reason: reason.clone(),
            },
        )
        .await?;
        Ok(Stage::Escalated { reason })
    }

    async fn choose_account(
        &self,
        s: &mut State,
        key: &Key,
        profile: Profile,
        by: Decider,
    ) -> Result<Stage> {
        let accounts = match self
            .parts
            .accounts
            .accounts_for(&profile.harness, key.0.as_str())
            .await
        {
            Ok(a) => a,
            Err(e) => {
                return self
                    .escalate(s, key, format!("accounts for {}: {e}", profile.harness))
                    .await
            }
        };
        let chosen = match pools::choose(&accounts, profile.pool.as_deref(), None) {
            Ok(a) => a.cloned(),
            Err(e) => return self.escalate(s, key, e.to_string()).await,
        };
        let choice = Choice {
            account: chosen.as_ref().map(|a| a.id.clone()),
            env: chosen.map(|a| a.env).unwrap_or_default(),
            profile,
            by,
        };
        let (project, task) = key;
        self.record(
            s,
            project,
            Some(task),
            DispatchEvent::Chosen {
                choice: choice.clone(),
            },
        )
        .await?;
        Ok(Stage::Chosen { choice })
    }

    /// One pass: finish interrupted work, watch host health, prune hosts
    /// short of disk, and place chosen tasks.
    pub async fn tick(&self) -> Result<Tick> {
        let mut s = self.state.lock().await;
        self.refresh(&mut s).await?;
        let mut out = Tick::default();
        let now = OffsetDateTime::now_utc();

        // Requests a crash left unresolved.
        let requested: Vec<Key> = s
            .pending
            .iter()
            .filter(|(_, p)| p.stage == Stage::Requested)
            .map(|(k, _)| k.clone())
            .collect();
        for key in requested {
            self.resolve_one(&mut s, &key).await?;
            out.resolved += 1;
        }

        let hosts = self.parts.hosts.hosts().await?;
        out.alerts += self.watch_health(&mut s, &hosts, now).await?;

        let running = s.running();
        let mut views: Vec<HostView> = hosts
            .into_iter()
            .map(|h| HostView {
                sample: s.samples.get(&h.id).cloned(),
                running: running.get(&h.id).cloned().unwrap_or_default(),
                host: h,
            })
            .collect();

        out.pruned += self.prune(&mut s, &views, now).await?;

        // Placements a crash left unconfirmed.
        let placed: Vec<(Key, HostId)> = s
            .pending
            .iter()
            .filter_map(|(k, p)| match &p.stage {
                Stage::Placed { host, .. } => Some((k.clone(), host.clone())),
                _ => None,
            })
            .collect();
        for (key, host) in placed {
            if self.parts.spawner.has(&host, &key.0, &key.1).await? {
                self.record(&mut s, &key.0, Some(&key.1), DispatchEvent::Spawned)
                    .await?;
                out.spawned += 1;
            } else if self.spawn(&mut s, &key, &host).await? {
                out.spawned += 1;
            } else {
                out.failed += 1;
            }
        }

        let mut chosen: Vec<(Seq, Key, Option<String>)> = s
            .pending
            .iter()
            .filter(|(_, p)| matches!(p.stage, Stage::Chosen { .. }))
            .map(|(k, p)| (p.seq, k.clone(), p.held.clone()))
            .collect();
        chosen.sort();
        let mut limits = self.settings.limits.clone();
        for (project, c) in &s.controls {
            if c.max_workers.is_some() {
                let mut own = limits.for_project(project);
                own.max_workers = c.max_workers;
                limits.projects.insert(project.clone(), own);
            }
            if *project == ProjectId::engine() && c.machine_max_workers.is_some() {
                limits.machine_max_workers = c.machine_max_workers;
            }
        }
        // One reading per pass: every waiting task sees the same hold,
        // and the gate's hysteresis is not re-rolled per task. Only
        // placements on this machine are held by it; a worker host
        // takes its work as usual. Recovery and wakes never reach
        // this loop, so they are never held.
        let local_hosts: std::collections::HashSet<HostId> = views
            .iter()
            .filter(|v| v.host.runtime == quark_core::host::RuntimeKind::Local)
            .map(|v| v.host.id.clone())
            .collect();
        let pressure = if local_hosts.is_empty() {
            None
        } else {
            self.parts
                .pressure
                .as_ref()
                .and_then(|p| self.pressure_gate.check(p.read()))
        };
        for (_, key, held) in chosen {
            let (project, task) = &key;
            // A person's pause, then what quarkd itself has no room
            // for. Machine overload is applied after admission, to
            // local placements only.
            let hold = if s.paused(project) {
                Some(PAUSED.to_string())
            } else {
                self.parts.hold.as_ref().and_then(|h| h())
            };
            if let Some(reason) = hold {
                if held.as_deref() != Some(reason.as_str()) {
                    self.record(
                        &mut s,
                        project,
                        Some(task),
                        DispatchEvent::Held {
                            reason,
                            refusals: Vec::new(),
                        },
                    )
                    .await?;
                }
                out.held += 1;
                continue;
            }
            if let Some(guard) = &self.parts.guard {
                if let quark_core::Permit::Deny { reason } =
                    guard.may_dispatch(project, task).await?
                {
                    if held.as_deref() != Some(reason.as_str()) {
                        self.record(
                            &mut s,
                            project,
                            Some(task),
                            DispatchEvent::Held {
                                reason,
                                refusals: Vec::new(),
                            },
                        )
                        .await?;
                    }
                    out.held += 1;
                    continue;
                }
            }
            match admission::admit(project, &views, &limits, now) {
                Admission::Hold { reason, refusals } => {
                    if held.as_deref() != Some(reason.as_str()) {
                        self.record(
                            &mut s,
                            project,
                            Some(task),
                            DispatchEvent::Held { reason, refusals },
                        )
                        .await?;
                    }
                    out.held += 1;
                }
                Admission::Place { host, notes } => {
                    if local_hosts.contains(&host) {
                        if let Some(reason) = &pressure {
                            if held.as_deref() != Some(reason.as_str()) {
                                self.record(
                                    &mut s,
                                    project,
                                    Some(task),
                                    DispatchEvent::Held {
                                        reason: reason.clone(),
                                        refusals: Vec::new(),
                                    },
                                )
                                .await?;
                            }
                            out.held += 1;
                            continue;
                        }
                    }
                    self.record(
                        &mut s,
                        project,
                        Some(task),
                        DispatchEvent::Placed {
                            host: host.clone(),
                            notes,
                        },
                    )
                    .await?;
                    out.placed += 1;
                    if let Some(v) = views.iter_mut().find(|v| v.host.id == host) {
                        *v.running.entry(project.clone()).or_default() += 1;
                    }
                    if self.spawn(&mut s, &key, &host).await? {
                        out.spawned += 1;
                    } else {
                        out.failed += 1;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Hand a placed task to its host. `Ok(false)` when the host refused.
    async fn spawn(&self, s: &mut State, key: &Key, host: &HostId) -> Result<bool> {
        let Some(p) = s.pending.get(key).cloned() else {
            return Ok(false);
        };
        let Stage::Placed { choice, .. } = &p.stage else {
            return Ok(false);
        };
        let r = &p.request;
        let mut env = r.env.clone();
        env.extend(choice.env.clone());
        let request = SpawnRequest {
            project: p.project.clone(),
            task: p.task.clone(),
            assignment: Assignment {
                title: r.title.clone(),
                brief: r.brief.clone(),
                repo: r.repo.clone(),
                branch: r.branch.clone(),
                base: r.base.clone(),
                harness: choice.profile.harness.clone(),
                model: choice.profile.model.clone(),
                effort: choice.profile.effort.clone(),
                isolation: r.isolation,
                policy: r.policy.clone(),
                env,
                // The spawner says whether the host is this machine.
                host: None,
            },
        };
        let (project, task) = key;
        match self.parts.spawner.spawn(host, request).await {
            Ok(()) => {
                self.record(s, project, Some(task), DispatchEvent::Spawned)
                    .await?;
                Ok(true)
            }
            Err(e) => {
                tracing::warn!(%task, %host, error = %e, "dispatch spawn failed");
                self.record(
                    s,
                    project,
                    Some(task),
                    DispatchEvent::SpawnFailed {
                        reason: e.to_string(),
                    },
                )
                .await?;
                Ok(false)
            }
        }
    }

    /// Raise one decision per host that stays unhealthy past
    /// `unhealthy_after`, and close it when the host recovers.
    async fn watch_health(
        &self,
        s: &mut State,
        hosts: &[quark_core::Host],
        now: OffsetDateTime,
    ) -> Result<usize> {
        let mut alerts = 0;
        for h in hosts {
            // A sleeping host is not a sick one.
            if matches!(h.health, Health::Healthy | Health::Asleep) {
                s.unhealthy_since.remove(&h.id);
                if s.reported.contains(&h.id) {
                    self.record(
                        s,
                        &ProjectId::engine(),
                        None,
                        DispatchEvent::HostRecovered { host: h.id.clone() },
                    )
                    .await?;
                }
                continue;
            }
            let since = *s.unhealthy_since.entry(h.id.clone()).or_insert(now);
            let secs = (now - since).whole_seconds().max(0) as u64;
            if secs >= self.settings.unhealthy_after.as_secs() && !s.reported.contains(&h.id) {
                self.record(
                    s,
                    &ProjectId::engine(),
                    None,
                    DispatchEvent::HostUnhealthy {
                        host: h.id.clone(),
                        health: h.health.clone(),
                        unhealthy_secs: secs,
                    },
                )
                .await?;
                alerts += 1;
            }
        }
        Ok(alerts)
    }

    /// Prune idle worktrees once per low-disk episode on each host.
    async fn prune(&self, s: &mut State, views: &[HostView], now: OffsetDateTime) -> Result<usize> {
        let low: HashSet<HostId> = admission::low_on_disk(views, &self.settings.limits, now)
            .into_iter()
            .collect();
        // An episode ends when the host has room again.
        s.pruned.retain(|h| low.contains(h));
        let Some(pool) = &self.parts.pool else {
            return Ok(0);
        };
        let mut n = 0;
        for host in low {
            if s.pruned.contains(&host) {
                continue;
            }
            let outcome = match pool.prune_idle(&host).await {
                Ok(o) => o,
                Err(e) => format!("prune failed: {e}"),
            };
            self.record(
                s,
                &ProjectId::engine(),
                None,
                DispatchEvent::Pruned {
                    host: host.clone(),
                    outcome,
                },
            )
            .await?;
            s.pruned.insert(host);
            n += 1;
        }
        Ok(n)
    }

    /// Ticks every `every` until the task is dropped.
    pub async fn run(self: Arc<Self>, every: Duration) {
        let mut ticks = tokio::time::interval(every);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            if let Err(e) = self.tick().await {
                tracing::warn!(error = %e, "dispatch pass failed");
            }
        }
    }
}

/// What the coordinator is told when dispatch could not pick an agent:
/// why, then the Project's rules as they are now (`config`, read when the
/// task escalated), the classifier's leaning when it answered, and the
/// candidates of the rule it matched with their quota verdicts. Without
/// these the coordinator picked from rules and agents it remembered.
pub fn escalation_reason(resolution: &Resolution, config: Option<&DispatchConfig>) -> String {
    let why = match resolution.status {
        Status::Off => "no classifier is configured".to_string(),
        st => format!(
            "dispatch resolution is {}: {}",
            st.as_str(),
            resolution
                .reason
                .as_deref()
                .unwrap_or("no profile selected")
        ),
    };
    let Some(config) = config else {
        return format!(
            "{why}; the Project's dispatch rules could not be read, so call fleet or \
             try choose_profile with `rule` again"
        );
    };
    let mut out = format!(
        "{why}. Match the task to one of the Project's dispatch rules as they are now (they \
         may have changed since an earlier task) and pass it to choose_profile as `rule`: {}.",
        config.menu()
    );
    if let Some(answer) = &resolution.answer {
        let mut leaning: Vec<(&String, &f64)> = answer.probabilities.iter().collect();
        leaning.sort_by(|a, b| b.1.total_cmp(a.1));
        let shown: Vec<String> = if leaning.is_empty() {
            vec![format!(
                "{} {:.2}",
                config.rule_label(&answer.choice),
                answer.confidence
            )]
        } else {
            leaning
                .iter()
                .take(3)
                .map(|(id, p)| format!("{} {p:.2}", config.rule_label(id)))
                .collect()
        };
        out.push_str(&format!(" The classifier leaned to {}.", shown.join(", ")));
    }
    // A matched rule whose candidates could not be judged (unverifiable
    // quota, approval): show them, so the coordinator can take one.
    let matched = resolution
        .rule
        .as_deref()
        .filter(|_| resolution.status == Status::Escalate);
    if let Some(rule) = matched {
        if let Some(profiles) = config.profiles_of(rule).filter(|p| !p.is_empty()) {
            let listed: Vec<String> = profiles
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let effort = p
                        .effort
                        .as_deref()
                        .map(|e| format!(" effort {e}"))
                        .unwrap_or_default();
                    let verdict = resolution
                        .candidates
                        .iter()
                        .find(|c| &c.profile == p)
                        .map(|c| format!(" ({})", c.verdict.reason()))
                        .unwrap_or_default();
                    format!("{} {}{effort}{verdict}", i + 1, p.label())
                })
                .collect();
            out.push_str(&format!(
                " {}'s candidates, in its order: {}. To take one of them, give choose_profile \
                 `rule` and `candidate` (its number).",
                config.rule_label(rule),
                listed.join("; ")
            ));
        }
    }
    out
}

/// The refusal for a rule the Project's rules do not have, listing those
/// they do.
fn unknown_rule(rule: &str, config: &DispatchConfig) -> CoreError {
    CoreError::Invalid(format!(
        "no dispatch rule {rule:?}; the rules are {}",
        config.menu()
    ))
}
