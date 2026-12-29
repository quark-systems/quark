//! Pulls engine state through the adapter and projects it into the store.
//!
//! Each refresh of a workspace reads its snapshot (the board), tails every
//! task's status log (task activity) and reads its holds (decisions). Refreshes
//! run on a timer and, when the adapter names directories to watch, as soon as
//! a task file changes there, so the board moves while a worker reports.
//! Each refresh also hands the engine the verification gates the Project
//! repo's `project.yaml` declares and the dispatch profiles its
//! `dispatch.yaml` declares, whenever either declaration changes, turns
//! what finished tasks learned into memory proposals, and records why each
//! newly spawned worker got its agent ([`crate::dispatch`]). A worker whose
//! session log ends at a rate limit is handed to [`Failover`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{EventKind, PollWatcher, RecursiveMode, Watcher};
use quark_systems::{DispatchTrigger, MemoryEvidence};
use quark_transcript::{ApiError, RateLimit, SessionRoots};
use tokio::sync::mpsc;

use crate::sessions::{Sessions, TaskTarget};

use crate::dispatch::{self, Resolved};
use crate::engine::{EngineAdapter, EngineError, EngineTask, WorkspaceRef};
use crate::failover::Failover;

use crate::memory;
use crate::store::{NewProposal, Store, TranscriptSource};
use crate::transcripts::{Reader, TranscriptTap};

/// How long to wait after a file change for the rest of a burst (an atomic
/// rename, several status lines) before refreshing.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// How often coordinator conversations are read between full refreshes, so
/// what the user sends and the coordinator answers shows up promptly.
const COORDINATOR_TAP: Duration = Duration::from_millis(750);

pub struct Projector {
    store: Arc<Store>,
    engine: Arc<dyn EngineAdapter>,
    transcripts: Arc<TranscriptTap>,
    sessions: Option<Sessions>,
    /// Moves rate-limited workers to another account, when set.
    failover: Option<Arc<Failover>>,
    /// Workers to ask to carry on after a passing API error.
    nudges: Arc<crate::nudge::Nudges>,
    /// Command-center workspace whose secondmates are the coordinators.
    command: Option<PathBuf>,
    /// Coordinator targets last handed to the session layer, by Project id.
    coordinators: Mutex<HashMap<String, Option<String>>>,
    /// The Project repo declaration last applied as gate config, by Project id.
    gates: Mutex<HashMap<String, String>>,
    /// The dispatch rules in effect and user-level settings last applied as
    /// dispatch profiles, by Project id.
    dispatch: Mutex<HashMap<String, (String, String)>>,
    /// The user-level settings file whose `classifier` block is the default
    /// for every Project.
    user_config: Option<PathBuf>,
    /// The default dispatch rules, for Projects that list none of their own.
    defaults: Option<crate::dispatch_defaults::Source>,
    /// How often to read the watched directories for changes, instead of
    /// waiting for the OS to report them.
    watch_poll: Option<Duration>,
    /// Connected worker hosts, where a host worker's session log is read.
    places: Option<crate::worker_hosts::Places>,
    /// Reads the files workers publish.
    files: crate::worker_files::WorkerFiles,
}

impl Projector {
    pub fn new(store: Arc<Store>, engine: Arc<dyn EngineAdapter>) -> Self {
        let transcripts = Arc::new(TranscriptTap::new(store.clone(), SessionRoots::from_env()));
        Self {
            store,
            engine,
            transcripts,
            sessions: None,
            failover: None,
            nudges: Arc::default(),
            command: None,
            coordinators: Mutex::default(),
            gates: Mutex::default(),
            dispatch: Mutex::default(),
            user_config: None,
            defaults: None,
            watch_poll: None,
            places: None,
            files: Default::default(),
        }
    }

    /// Takes each Project's default classifier from the settings file at
    /// `path` (`~/.quark/config.yaml`).
    pub fn with_user_config(mut self, path: PathBuf) -> Self {
        self.user_config = Some(path);
        self
    }

    /// Applies the default dispatch rules from `source` to every Project
    /// whose `dispatch.yaml` lists no rules of its own.
    pub fn with_dispatch_defaults(mut self, source: crate::dispatch_defaults::Source) -> Self {
        self.defaults = Some(source);
        self
    }

    /// Reads harness session logs from `roots` instead of the current user's
    /// default harness directories.
    pub fn with_session_roots(self, roots: SessionRoots) -> Self {
        let bob_db = self.transcripts.bob_db().to_path_buf();
        let opencode_db = self.transcripts.opencode_db().map(Path::to_path_buf);
        self.with_tap(roots, bob_db, opencode_db)
    }

    fn with_tap(
        mut self,
        roots: SessionRoots,
        bob_db: PathBuf,
        opencode_db: Option<PathBuf>,
    ) -> Self {
        let tap = TranscriptTap::new(self.store.clone(), roots)
            .with_bob_db(bob_db)
            .with_opencode_db(opencode_db);
        self.transcripts = Arc::new(tap);
        self
    }

    /// Reads OpenCode workers' conversations from `db` instead of its own
    /// place.
    pub fn with_opencode_db(self, db: PathBuf) -> Self {
        let roots = self.transcripts.roots().clone();
        let bob_db = self.transcripts.bob_db().to_path_buf();
        self.with_tap(roots, bob_db, Some(db))
    }

    /// Reads Bob workers' conversations from `db` instead of
    /// `~/.bob/db/bob.db`.
    pub fn with_bob_db(self, db: PathBuf) -> Self {
        let roots = self.transcripts.roots().clone();
        let opencode_db = self.transcripts.opencode_db().map(Path::to_path_buf);
        self.with_tap(roots, db, opencode_db)
    }

    /// Notices task-file changes by reading the watched directories every
    /// `every`, instead of waiting for the OS to report them. Every file in
    /// them is read each time, so this suits small directories.
    ///
    /// The OS can be late: macOS hands file events over through `fseventsd`,
    /// and while that daemon is saturated they arrive a minute late or not at
    /// all. Tests use this so they do not depend on it.
    pub fn with_polled_watches(mut self, every: Duration) -> Self {
        self.watch_poll = Some(every);
        self
    }

    /// Also maps each refreshed workspace's tmux windows and PTY sessions
    /// to its tasks.
    pub fn with_sessions(mut self, sessions: Sessions) -> Self {
        self.sessions = Some(sessions);
        self
    }

    /// Reads the session logs of workers on worker hosts through `places`.
    pub fn with_places(mut self, places: crate::worker_hosts::Places) -> Self {
        self.places = Some(places);
        self
    }

    /// Reads the files workers publish through `files`.
    pub fn with_worker_files(mut self, files: crate::worker_files::WorkerFiles) -> Self {
        self.files = files;
        self
    }

    /// Also fails workers over to another pool account on rate limits.
    pub fn with_failover(mut self, failover: Arc<Failover>) -> Self {
        self.failover = Some(failover);
        self
    }

    /// Also maps each Project's coordinator window, read from the
    /// command-center workspace at `command`.
    pub fn with_command(mut self, command: impl Into<PathBuf>) -> Self {
        self.command = Some(command.into());
        self
    }

    /// Refreshes every Project that has a workspace attached and returns those
    /// workspaces. Adapter failures are recorded and logged per Project, never
    /// retried silently.
    pub async fn refresh_all(&self) -> anyhow::Result<Vec<WorkspaceRef>> {
        let store = self.store.clone();
        let projects = tokio::task::spawn_blocking(move || store.list_projects()).await??;
        let ids: Vec<_> = projects
            .iter()
            .filter(|p| p.workspace_path.is_some())
            .map(|p| p.id.clone())
            .collect();
        self.sync_coordinators(&ids).await;
        let defaults = match &self.defaults {
            Some(source) => match source.load().await {
                Ok(d) => Some(d),
                Err(e) => {
                    tracing::warn!(error = %e, "default dispatch rules unreadable");
                    None
                }
            },
            None => None,
        };
        let mut workspaces = Vec::new();
        for project in projects {
            let Some(path) = project.workspace_path else {
                continue;
            };
            let ws = WorkspaceRef {
                project_id: project.id.clone(),
                root: PathBuf::from(path),
            };
            self.refresh(&ws).await;
            if let Some(repo) = &project.project_repo_path {
                self.sync_gates(&ws, PathBuf::from(repo)).await;
                self.sync_dispatch(&ws, PathBuf::from(repo), defaults.as_ref())
                    .await;
            }
            workspaces.push(ws);
        }
        Ok(workspaces)
    }

    /// Refreshes one workspace: board, task activity, then decisions.
    pub async fn refresh(&self, ws: &WorkspaceRef) {
        let started = Instant::now();
        let snapshot = self.engine.snapshot(ws).await;
        self.record(ws, "snapshot", started, snapshot.as_ref().err())
            .await;
        let mut tasks = Vec::new();
        if let Ok(snapshot) = snapshot {
            tasks = snapshot.tasks.clone();
            let terminals: Vec<(String, String)> = snapshot
                .tasks
                .iter()
                .filter_map(|t| Some((t.id.clone(), t.terminal.clone()?)))
                .collect();
            let store = self.store.clone();
            let project_id = ws.project_id.clone();
            let res =
                tokio::task::spawn_blocking(move || store.apply_snapshot(&project_id, &snapshot))
                    .await;
            log_apply(ws, "snapshot", res);
            self.sync_sessions(ws, terminals).await;
            let models = self.record_dispatches(ws, &tasks).await;
            self.sync_agents(ws, &tasks, models).await;
        }
        self.tap_transcripts(ws, tasks).await;

        self.tail_statuses(ws).await;
        self.propose_learnings(ws).await;
        self.publish_artifacts(ws).await;

        let started = Instant::now();
        // Taken before the read, so the store can tell this read from one
        // that saw the engine before an answer landed.
        let observed_at = crate::now_rfc3339();
        let holds = self.engine.holds(ws).await;
        self.record(ws, "holds", started, holds.as_ref().err())
            .await;
        if let Ok(holds) = holds {
            let store = self.store.clone();
            let project_id = ws.project_id.clone();
            let res = tokio::task::spawn_blocking(move || {
                store.apply_holds(&project_id, &holds, &observed_at)
            })
            .await;
            log_apply(ws, "holds", res);
        }
    }

    /// Compile the Project repo's gate declaration and hand it to the engine
    /// when it changed since the last success. A failure is recorded and
    /// retried next tick.
    pub async fn sync_gates(&self, ws: &WorkspaceRef, repo: PathBuf) {
        let started = Instant::now();
        let declared = {
            let repo = repo.clone();
            tokio::task::spawn_blocking(move || crate::gates::read_declared(&repo)).await
        };
        let declared = match declared {
            Ok(Ok(Some(d))) => d,
            Ok(Ok(None)) => return,
            Ok(Err(e)) => {
                let err = EngineError::Command(e);
                self.record(ws, "gates", started, Some(&err)).await;
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "gates read task panicked");
                return;
            }
        };
        if self.gates.lock().unwrap().get(&ws.project_id) == Some(&declared.blob) {
            return;
        }
        let config =
            crate::gates::compile(&declared.project_yaml, &repo, &declared.holdout_sources)
                .and_then(|c| serde_json::to_string(&c).map_err(|e| e.to_string()));
        // A declaration that does not compile is recorded once and waits for
        // the next change; an engine failure is retried.
        let (res, done) = match config {
            Ok(json) => {
                let res = self.engine.set_gates(ws, &json).await;
                let ok = res.is_ok();
                (res, ok)
            }
            Err(e) => (Err(EngineError::Parse(e)), true),
        };
        self.record(ws, "gates", started, res.as_ref().err()).await;
        if done {
            self.gates
                .lock()
                .unwrap()
                .insert(ws.project_id.clone(), declared.blob);
        }
    }

    /// Compile the Project repo's `dispatch.yaml` and hand it to the engine
    /// when it, the default rules it follows, or the user-level default
    /// classifier changed since it was last applied. A file that lists no
    /// rules of its own, or no file, takes `defaults` when given. A file that does not compile,
    /// or that the engine refuses as invalid, is recorded once and waits for
    /// the next change, leaving the last good config in place; any other
    /// engine failure is recorded and retried next tick.
    pub async fn sync_dispatch(
        &self,
        ws: &WorkspaceRef,
        repo: PathBuf,
        defaults: Option<&crate::dispatch_defaults::Defaults>,
    ) {
        let started = Instant::now();
        let declared =
            tokio::task::spawn_blocking(move || crate::crew_dispatch::read_declared(&repo)).await;
        let declared = match declared {
            Ok(Ok(Some(d))) => Some(d),
            Ok(Ok(None)) if defaults.is_some() => None,
            Ok(Ok(None)) => return,
            Ok(Err(e)) => {
                let err = EngineError::Command(e);
                self.record(ws, "dispatch", started, Some(&err)).await;
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "dispatch read task panicked");
                return;
            }
        };
        let user = match &self.user_config {
            Some(path) => crate::classifier::read_user_file(path),
            None => Ok(String::new()),
        };
        let project = declared.as_ref().map(|d| d.dispatch_yaml.as_str());
        let text = match defaults {
            Some(d) => {
                crate::crew_dispatch::effective(project, d.for_projects()).map(|(text, _)| text)
            }
            None => Ok(project.unwrap_or_default().to_string()),
        };
        // An unreadable settings file is applied as its error, once. The
        // rules are keyed by the text in effect, which covers the defaults.
        let applied = (
            match &text {
                Ok(t) => t.clone(),
                Err(e) => format!("\0{e}"),
            },
            user.clone().unwrap_or_else(|e| format!("\0{e}")),
        );
        if self.dispatch.lock().unwrap().get(&ws.project_id) == Some(&applied) {
            return;
        }
        let res = match user
            .and_then(|text| crate::classifier::user_default(&text))
            .and_then(|user| text.and_then(|t| crate::crew_dispatch::compile(&t, user.as_ref())))
            .and_then(|c| serde_json::to_string(&c).map_err(|e| e.to_string()))
        {
            Ok(json) => self.engine.set_crew_dispatch(ws, &json).await,
            Err(e) => Err(EngineError::Invalid(e)),
        };
        self.record(ws, "dispatch", started, res.as_ref().err())
            .await;
        if matches!(res, Ok(()) | Err(EngineError::Invalid(_))) {
            self.dispatch
                .lock()
                .unwrap()
                .insert(ws.project_id.clone(), applied);
        }
    }

    /// Records each worker spawn not yet recorded: a task's first spawn with
    /// the engine's dispatch resolution of its brief, when the spawn is fresh,
    /// and each later relaunch as such. One adapter-call record covers the
    /// pass and carries the first failure. Returns the model each spawned
    /// task's worker was started with.
    async fn record_dispatches(
        &self,
        ws: &WorkspaceRef,
        tasks: &[EngineTask],
    ) -> HashMap<String, Option<String>> {
        let mut models = HashMap::new();
        let spawned: Vec<String> = tasks
            .iter()
            .filter(|t| t.harness.is_some())
            .map(|t| t.id.clone())
            .collect();
        if spawned.is_empty() {
            return models;
        }
        let store = self.store.clone();
        let project_id = ws.project_id.clone();
        let known = tokio::task::spawn_blocking(move || {
            Ok((
                store.task_ids_by_engine(&project_id)?,
                store.dispatch_generations(&project_id)?,
            ))
        })
        .await;
        let (ids, recorded) = match known {
            Ok(Ok(k)) => k,
            res => {
                log_apply(ws, "dispatch_record", res.map(|r| r.map(|_| ())));
                return models;
            }
        };

        let started = Instant::now();
        let mut first_err = None;
        for engine_id in spawned {
            let Some(task_id) = ids.get(&engine_id) else {
                continue;
            };
            let spawn = match self.engine.spawn(ws, &engine_id).await {
                Ok(Some(s)) => s,
                Ok(None) => continue,
                Err(e) => {
                    first_err.get_or_insert(e);
                    continue;
                }
            };
            models.insert(engine_id.clone(), spawn.model.clone());
            let seen = recorded.get(task_id).map(Vec::as_slice).unwrap_or_default();
            if seen.contains(&spawn.generation) {
                continue;
            }
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            let (trigger, resolved) = if !seen.is_empty() {
                (
                    DispatchTrigger::Relaunch,
                    Resolved::NotRun("relaunched in the same worktree".into()),
                )
            } else if !dispatch::fresh(&spawn, now) {
                (
                    DispatchTrigger::Spawn,
                    Resolved::NotRun(
                        "The worker started before Quark saw it, so the dispatch resolution was not run"
                            .into(),
                    ),
                )
            } else {
                let project = spawn.project.as_deref();
                let resolved = match self.engine.resolve_dispatch(ws, &engine_id, project).await {
                    Ok(Some(r)) => Resolved::Ran(Box::new(r)),
                    Ok(None) => Resolved::NotRun(
                        "The engine reported no dispatch resolution for this task".into(),
                    ),
                    Err(e) => Resolved::Failed(e.to_string()),
                };
                (DispatchTrigger::Spawn, resolved)
            };
            let record = dispatch::build(task_id, &ws.project_id, &spawn, trigger, resolved);
            let store = self.store.clone();
            let res = tokio::task::spawn_blocking(move || {
                store.record_dispatch(&record, &spawn.generation).map(drop)
            })
            .await;
            log_apply(ws, "dispatch_record", res);
        }
        self.record(ws, "dispatch_record", started, first_err.as_ref())
            .await;
        models
    }

    /// Records each task's configured model (from `models`) and the branch
    /// its working copy has out. A task whose spawn could not be read keeps
    /// the model it had.
    async fn sync_agents(
        &self,
        ws: &WorkspaceRef,
        tasks: &[EngineTask],
        models: HashMap<String, Option<String>>,
    ) {
        let store = self.store.clone();
        let project_id = ws.project_id.clone();
        let tasks: Vec<(String, Option<PathBuf>, Option<String>)> = tasks
            .iter()
            .filter(|t| models.contains_key(&t.id))
            .map(|t| (t.id.clone(), t.worktree.clone(), t.host.clone()))
            .collect();
        let res = tokio::task::spawn_blocking(move || {
            for (id, worktree, host) in tasks {
                // A worker host's clone is not on this disk.
                let branch = worktree
                    .as_deref()
                    .filter(|_| host.is_none())
                    .and_then(crate::worktree::current_branch);
                let model = models.get(&id).cloned().flatten();
                store.set_task_agent(
                    &project_id,
                    &id,
                    model.as_deref(),
                    branch.as_deref(),
                    host.as_deref(),
                )?;
            }
            Ok::<_, crate::store::StoreError>(())
        })
        .await;
        log_apply(ws, "task_agents", res);
    }

    /// What a read of a worker's session log means for it: an API error
    /// to nudge past, progress, its sign-in's health, a rate limit.
    #[allow(clippy::too_many_arguments)]
    fn polled_worker(
        project_id: &str,
        task_id: &str,
        engine_id: &str,
        polled: anyhow::Result<crate::transcripts::Polled>,
        nudges: &crate::nudge::Nudges,
        now: std::time::Instant,
        limited: &mut Vec<(String, RateLimit)>,
        health: &mut Vec<(String, Option<ApiError>)>,
    ) {
        match polled {
            Ok(polled) => {
                if let Some(error) = polled.api_error {
                    nudges.stopped(
                        crate::nudge::Due {
                            project_id: project_id.to_string(),
                            task_id: task_id.to_string(),
                            engine_id: engine_id.to_string(),
                            error: error.message.unwrap_or_default(),
                        },
                        now,
                    );
                } else if polled.moved {
                    nudges.progressed(task_id);
                }
                if let Some(error) = polled.auth_error {
                    health.push((engine_id.to_string(), Some(error)));
                } else if polled.agent_wrote {
                    health.push((engine_id.to_string(), None));
                }
                if let Some(limit) = polled.rate_limit {
                    limited.push((task_id.to_string(), limit));
                }
            }
            Err(e) => {
                tracing::warn!(project = %project_id, task = %engine_id, error = %e, "worker transcript")
            }
        }
    }

    /// Projects new coordinator session-log entries only: cheap enough to run
    /// between full refreshes.
    async fn tap_coordinators(&self, workspaces: Vec<WorkspaceRef>) {
        if workspaces.is_empty() {
            return;
        }
        let tap = self.transcripts.clone();
        let res = tokio::task::spawn_blocking(move || {
            for ws in workspaces {
                if let Err(e) = tap.poll_coordinator(&ws.project_id, &ws.root) {
                    tracing::debug!(project = %ws.project_id, error = %e, "coordinator transcript");
                }
            }
        })
        .await;
        if let Err(e) = res {
            tracing::error!(error = %e, "coordinator transcript task panicked");
        }
    }

    /// Projects new coordinator and worker session-log entries. A log that
    /// cannot be read is logged and retried next tick. A worker whose log
    /// now ends at a rate limit is failed over.
    async fn tap_transcripts(&self, ws: &WorkspaceRef, tasks: Vec<EngineTask>) {
        let tap = self.transcripts.clone();
        let store = self.store.clone();
        let project = ws.clone();
        let nudges = self.nudges.clone();
        let res = tokio::task::spawn_blocking(move || {
            let ws = project;
            let mut limited: Vec<(String, RateLimit)> = Vec::new();
            let mut health: Vec<(String, Option<ApiError>)> = Vec::new();
            let now = std::time::Instant::now();
            let project_id = &ws.project_id;
            if let Err(e) = tap.poll_coordinator(project_id, &ws.root) {
                tracing::warn!(project = %project_id, error = %e, "coordinator transcript");
            }
            let mut on_hosts = Vec::new();
            for t in tasks {
                let Some(reader) = t.harness.as_deref().and_then(Reader::for_harness) else {
                    continue;
                };
                // OpenCode's conversation is in its database, keyed by the
                // session id, so a released worker's can still be drained
                // after its worktree goes back. Every other reader keys on
                // the worktree.
                let worktree = match reader {
                    Reader::OpenCode => t.worktree.as_deref(),
                    _ => match t.worktree.as_deref() {
                        Some(worktree) => Some(worktree),
                        None => continue,
                    },
                };
                // Its session is known once its first launch is recorded.
                let starting =
                    t.state == quark_systems::TaskState::Queued && t.agent_session.is_none();
                if reader == Reader::OpenCode && starting {
                    continue;
                }
                let task_id = match store.task_id_for_engine(project_id, &t.id) {
                    Ok(Some(id)) => id,
                    Ok(None) => continue,
                    Err(e) => {
                        tracing::error!(project = %project_id, error = %e, "task lookup");
                        continue;
                    }
                };
                // A worker host's log is read there, below.
                if let Some(host) = &t.host {
                    on_hosts.push(HostLog {
                        task_id,
                        engine_id: t.id.clone(),
                        host: quark_core::HostId::from(host.as_str()),
                        worktree: worktree.map(Path::to_path_buf).unwrap_or_default(),
                        reader,
                        since: t.worktree_at,
                        agent_session: t.agent_session,
                        session_ended: t.session_ended,
                    });
                    continue;
                }
                let source = TranscriptSource::Task {
                    task_id: task_id.clone(),
                };
                let polled = match reader {
                    Reader::OpenCode => tap.poll_opencode(
                        project_id,
                        source,
                        t.agent_session.as_deref(),
                        t.session_ended,
                    ),
                    Reader::Log(format) => {
                        let Some(worktree) = worktree else { continue };
                        tap.poll(project_id, source, worktree, &[format], t.worktree_at)
                    }
                    Reader::Bob => {
                        let Some(worktree) = worktree else { continue };
                        tap.poll_bob(project_id, source, worktree, t.worktree_at)
                    }
                };
                Self::polled_worker(
                    project_id,
                    &task_id,
                    &t.id,
                    polled,
                    &nudges,
                    now,
                    &mut limited,
                    &mut health,
                );
            }
            (limited, health, on_hosts)
        })
        .await;
        let (mut limited, mut health, on_hosts) = match res {
            Ok(found) => found,
            Err(e) => {
                tracing::error!(error = %e, "transcript task panicked");
                return;
            }
        };
        if let Some(places) = &self.places {
            let now = std::time::Instant::now();
            for l in on_hosts {
                let source = TranscriptSource::Task {
                    task_id: l.task_id.clone(),
                };
                let (tap, pid) = (&self.transcripts, &ws.project_id);
                let polled = match l.reader {
                    Reader::Log(format) => {
                        tap.poll_host(pid, source, places, &l.host, &l.worktree, format, l.since)
                            .await
                    }
                    Reader::Bob => {
                        tap.poll_bob_host(pid, source, places, &l.host, &l.worktree, l.since)
                            .await
                    }
                    Reader::OpenCode => {
                        let session = l.agent_session.as_deref();
                        tap.poll_opencode_host(
                            pid,
                            source,
                            places,
                            &l.host,
                            session,
                            l.session_ended,
                        )
                        .await
                    }
                };
                Self::polled_worker(
                    &ws.project_id,
                    &l.task_id,
                    &l.engine_id,
                    polled,
                    &self.nudges,
                    now,
                    &mut limited,
                    &mut health,
                );
            }
        }
        for due in self
            .nudges
            .take_due(&ws.project_id, std::time::Instant::now())
        {
            let start_id = crate::generation_recorder::note_quark_start(
                self.store.clone(),
                ws.project_id.clone(),
                due.engine_id.clone(),
                "nudge",
                quark_systems::GenerationCause::Wake,
            )
            .await;
            match self
                .engine
                .send_message(ws, &due.engine_id, crate::nudge::MESSAGE, start_id)
                .await
            {
                Ok(()) => {
                    tracing::info!(project = %due.project_id, task = %due.task_id, error = %due.error, "asked a worker to carry on after an API error")
                }
                Err(e) => {
                    tracing::warn!(project = %due.project_id, task = %due.task_id, error = %e, "could not ask a worker to carry on")
                }
            }
        }
        for (engine_id, error) in health {
            self.report_health(ws, &engine_id, error).await;
        }
        let Some(failover) = &self.failover else {
            return;
        };
        for (task_id, limit) in limited {
            match failover.rate_limited(ws, &task_id, &limit).await {
                Ok(Some(f)) => {
                    tracing::info!(task = %task_id, from = %f.from_account_id, to = ?f.to_account_id, outcome = ?f.outcome, signal = %f.signal, "rate limit")
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::error!(task = %task_id, error = %e, "rate-limit failover failed")
                }
            }
        }
    }

    /// Tells the engine a worker's agent stopped on a refused sign-in
    /// (`error`), or is working again (`None`).
    async fn report_health(&self, ws: &WorkspaceRef, engine_id: &str, error: Option<ApiError>) {
        let res = match &error {
            Some(e) => {
                let reason = auth_reason(e.message.as_deref());
                let written = e.ts.as_deref().and_then(parse_rfc3339);
                self.engine
                    .worker_unhealthy(ws, engine_id, &reason, written)
                    .await
            }
            None => self.engine.worker_healthy(ws, engine_id).await,
        };
        match res {
            Ok(true) if error.is_some() => {
                tracing::warn!(project = %ws.project_id, task = %engine_id, "worker's agent sign-in was refused; marked unhealthy");
                quark_telemetry::capture(quark_telemetry::events::worker_stalled(
                    engine_id,
                    &ws.project_id,
                    "sign_in_refused",
                    None,
                ))
            }
            Ok(true) => {
                tracing::info!(project = %ws.project_id, task = %engine_id, "worker is working again; marked healthy")
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(project = %ws.project_id, task = %engine_id, error = %e, "recording worker health failed")
            }
        }
    }

    /// Hands the workspace's task endpoints (tmux windows, PTY sessions)
    /// to the session layer.
    async fn sync_sessions(&self, ws: &WorkspaceRef, terminals: Vec<(String, String)>) {
        let Some(sessions) = &self.sessions else {
            return;
        };
        let store = self.store.clone();
        let project_id = ws.project_id.clone();
        let ids = match tokio::task::spawn_blocking(move || store.task_ids_by_engine(&project_id))
            .await
        {
            Ok(Ok(ids)) => ids,
            Ok(Err(e)) => {
                tracing::error!(project = %ws.project_id, error = %e, "reading task ids failed");
                return;
            }
            Err(e) => {
                tracing::error!(project = %ws.project_id, error = %e, "task id read panicked");
                return;
            }
        };
        let targets = terminals
            .into_iter()
            .filter_map(|(engine_id, target)| {
                Some(TaskTarget {
                    task_id: ids.get(&engine_id)?.clone(),
                    target,
                })
            })
            .collect();
        if let Err(e) = sessions.sync(&ws.project_id, targets).await {
            tracing::debug!(project = %ws.project_id, error = %e, "terminal sync skipped");
        }
    }

    /// Maps each Project's coordinator window from the command center's
    /// records, so the mapping survives daemon restarts. Only changes reach
    /// the session layer; a failed read leaves the last mapping in place.
    async fn sync_coordinators(&self, project_ids: &[String]) {
        let (Some(sessions), Some(command)) = (&self.sessions, &self.command) else {
            return;
        };
        if sessions.server().is_err() {
            return;
        }
        let mut found = match self.engine.coordinator_terminals(command).await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(error = %e, "reading coordinator windows failed");
                return;
            }
        };
        for id in project_ids {
            let target = found.remove(id);
            let changed = {
                let mut last = self.coordinators.lock().unwrap();
                if last.get(id) == Some(&target) {
                    false
                } else {
                    last.insert(id.clone(), target.clone());
                    true
                }
            };
            if !changed {
                continue;
            }
            if let Err(e) = sessions.set_coordinator(id, target).await {
                tracing::debug!(project = %id, error = %e, "coordinator mapping skipped");
                self.coordinators.lock().unwrap().remove(id);
            }
        }
    }

    /// Reads every task's status log from its stored cursor. One adapter-call
    /// record covers the pass and carries the first failure.
    async fn tail_statuses(&self, ws: &WorkspaceRef) {
        let store = self.store.clone();
        let project_id = ws.project_id.clone();
        let targets =
            match tokio::task::spawn_blocking(move || store.tail_targets(&project_id)).await {
                Ok(Ok(t)) => t,
                res => {
                    log_apply(ws, "status", res.map(|r| r.map(|_| ())));
                    return;
                }
            };

        let started = Instant::now();
        let mut first_err = None;
        for target in targets {
            match self
                .engine
                .status_tail(ws, &target.engine_id, target.offset)
                .await
            {
                Ok(tail) if tail.entries.is_empty() && tail.next_offset == target.offset => {}
                Ok(tail) => {
                    let store = self.store.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        store.apply_status(
                            &target.task_id,
                            target.offset,
                            &tail.entries,
                            tail.next_offset,
                        )
                    })
                    .await;
                    log_apply(ws, "status", res);
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        self.record(ws, "status", started, first_err.as_ref()).await;
    }

    /// Publishes workers' `artifact` lines, and tells a worker still on its
    /// task when one could not be: it believes the file was published.
    async fn publish_artifacts(&self, ws: &WorkspaceRef) {
        let refused =
            crate::artifacts::publish_pending_lines(&self.store, &self.files, &ws.project_id).await;
        for r in refused {
            let Some(task) = r.line.engine_id.as_deref() else {
                continue;
            };
            if r.line.state.is_finished() {
                continue;
            }
            let start_id = crate::generation_recorder::note_quark_start(
                self.store.clone(),
                ws.project_id.clone(),
                task.to_string(),
                "artifact",
                quark_systems::GenerationCause::Wake,
            )
            .await;
            if let Err(e) = self
                .engine
                .send_message(ws, task, &r.message(), start_id)
                .await
            {
                tracing::warn!(%task, error = %e, "could not tell the worker its artifact was not published");
            }
        }
    }

    /// Turns `learned` lines of finished tasks into memory proposals. Files
    /// the line does not name are read from the task's working tree, when it
    /// has one.
    async fn propose_learnings(&self, ws: &WorkspaceRef) {
        let store = self.store.clone();
        let project_id = ws.project_id.clone();
        let pending =
            match tokio::task::spawn_blocking(move || store.pending_learnings(&project_id)).await {
                Ok(Ok(p)) => p,
                res => {
                    log_apply(ws, "memory", res.map(|r| r.map(|_| ())));
                    return;
                }
            };
        for l in pending {
            let learning = memory::parse_learning(&l.note, &l.raw);
            let mut files = learning.files;
            if files.is_empty() {
                if let Some(tree) = &l.worktree {
                    match crate::worktree::changes(std::path::Path::new(tree)).await {
                        Ok(c) => files.extend(
                            c.files
                                .into_iter()
                                .take(memory::MAX_EVIDENCE_FILES)
                                .map(|f| f.path),
                        ),
                        Err(e) => {
                            tracing::debug!(task = %l.task_id, error = %e, "no changed files for a learning")
                        }
                    }
                }
            }
            let proposal = NewProposal {
                task_event_id: Some(l.task_event_id),
                task_id: Some(l.task_id.clone()),
                text: learning.text,
                evidence: MemoryEvidence {
                    task_id: Some(l.task_id),
                    task_title: Some(l.task_title),
                    pull_request_url: l.pull_request_url,
                    files,
                },
                source: learning.source,
                change: quark_systems::MemoryChange::Add,
                target: None,
                reason: None,
                replaces: Vec::new(),
            };
            let store = self.store.clone();
            let project_id = ws.project_id.clone();
            let res = tokio::task::spawn_blocking(move || {
                store.propose_memory(&project_id, proposal).map(drop)
            })
            .await;
            log_apply(ws, "memory", res);
        }
    }

    async fn record(
        &self,
        ws: &WorkspaceRef,
        operation: &'static str,
        started: Instant,
        err: Option<&EngineError>,
    ) {
        let elapsed = started.elapsed().as_millis() as u64;
        let detail = err.map(|e| e.to_string());
        if let Some(d) = &detail {
            tracing::warn!(project = %ws.project_id, operation, error = %d, "engine read failed");
        }
        let store = self.store.clone();
        let project_id = ws.project_id.clone();
        let res = tokio::task::spawn_blocking(move || {
            store.record_adapter_call(
                Some(&project_id),
                operation,
                detail.is_none(),
                elapsed,
                detail.as_deref(),
            )
        })
        .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::error!(error = %e, "could not record adapter call"),
            Err(e) => tracing::error!(error = %e, "adapter-call record task panicked"),
        }
    }

    /// Refreshes on start, every `interval`, and shortly after a task file
    /// changes in a watched workspace, until the task is dropped.
    pub async fn run(self, interval: Duration) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut watches = Watches::new(self.engine.clone(), tx, self.watch_poll);
        let mut workspaces: HashMap<String, WorkspaceRef> = HashMap::new();
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut chat = tokio::time::interval(COORDINATOR_TAP);
        chat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = chat.tick() => self.tap_coordinators(workspaces.values().cloned().collect()).await,
                _ = ticker.tick() => match self.refresh_all().await {
                    Ok(list) => {
                        watches.sync(&list);
                        workspaces = list.into_iter().map(|ws| (ws.project_id.clone(), ws)).collect();
                    }
                    Err(e) => tracing::error!(error = %e, "projection refresh failed"),
                },
                Some(project_id) = rx.recv() => {
                    tokio::time::sleep(DEBOUNCE).await;
                    let mut due = HashSet::from([project_id]);
                    while let Ok(p) = rx.try_recv() {
                        due.insert(p);
                    }
                    for ws in due.iter().filter_map(|p| workspaces.get(p)) {
                        self.refresh(ws).await;
                    }
                }
            }
        }
    }
}

/// Filesystem watchers, one per workspace, that send the Project id when a
/// task file changes.
struct Watches {
    engine: Arc<dyn EngineAdapter>,
    tx: mpsc::UnboundedSender<String>,
    /// How often to read the directories, where the OS's file events are not
    /// used ([`Projector::with_polled_watches`]).
    poll: Option<Duration>,
    by_project: HashMap<String, (Vec<PathBuf>, Box<dyn Watcher + Send>)>,
}

impl Watches {
    fn new(
        engine: Arc<dyn EngineAdapter>,
        tx: mpsc::UnboundedSender<String>,
        poll: Option<Duration>,
    ) -> Self {
        Self {
            engine,
            tx,
            poll,
            by_project: HashMap::new(),
        }
    }

    /// Watches exactly `workspaces`. A workspace whose directories cannot all
    /// be watched yet (not created, say) is retried on the next sync and
    /// meanwhile refreshed by the timer alone.
    fn sync(&mut self, workspaces: &[WorkspaceRef]) {
        let mut keep = HashSet::new();
        for ws in workspaces {
            keep.insert(ws.project_id.clone());
            let dirs = self.engine.watch_dirs(ws);
            if dirs.is_empty() {
                self.by_project.remove(&ws.project_id);
                continue;
            }
            if self
                .by_project
                .get(&ws.project_id)
                .is_some_and(|(watched, _)| *watched == dirs)
            {
                continue;
            }
            self.by_project.remove(&ws.project_id);
            match self.watch(ws, &dirs) {
                Ok(w) => {
                    self.by_project.insert(ws.project_id.clone(), (dirs, w));
                }
                Err(e) => {
                    tracing::debug!(project = %ws.project_id, error = %e, "workspace not watched yet")
                }
            }
        }
        self.by_project.retain(|p, _| keep.contains(p));
    }

    fn watch(
        &self,
        ws: &WorkspaceRef,
        dirs: &[PathBuf],
    ) -> notify::Result<Box<dyn Watcher + Send>> {
        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let project_id = ws.project_id.clone();
        let on_event = move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else {
                return;
            };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if event.paths.iter().any(|p| engine.is_task_change(p)) {
                let _ = tx.send(project_id.clone());
            }
        };
        let mut watcher: Box<dyn Watcher + Send> = match self.poll {
            // Contents are compared because a file's write time is only
            // compared to the second.
            Some(every) => Box::new(PollWatcher::new(
                on_event,
                notify::Config::default()
                    .with_poll_interval(every)
                    .with_compare_contents(true),
            )?),
            None => Box::new(notify::recommended_watcher(on_event)?),
        };
        for dir in dirs {
            // The poller reports no error for a directory that is missing.
            if self.poll.is_some() && !dir.is_dir() {
                return Err(notify::Error::path_not_found().add_path(dir.clone()));
            }
            watcher.watch(dir, RecursiveMode::NonRecursive)?;
        }
        Ok(watcher)
    }
}

fn log_apply(
    ws: &WorkspaceRef,
    what: &str,
    res: Result<crate::store::Result<()>, tokio::task::JoinError>,
) {
    match res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            tracing::error!(project = %ws.project_id, what, error = %e, "projection failed")
        }
        Err(e) => {
            tracing::error!(project = %ws.project_id, what, error = %e, "projection task panicked")
        }
    }
}

/// How an unhealthy worker's task note about a refused sign-in begins.
const AUTH_REASON: &str = "The worker's agent needs signing in again: its sign-in was refused";

/// What an unhealthy worker's task says about a refused sign-in.
pub(crate) fn auth_reason(message: Option<&str>) -> String {
    let said = message.map(|m| format!(" ({m})")).unwrap_or_default();
    format!("{AUTH_REASON}{said}. Sign the account in, then relaunch the worker.")
}

/// Whether a task's note is [`auth_reason`]'s.
pub(crate) fn is_auth_reason(note: &str) -> bool {
    note.starts_with(AUTH_REASON)
}

fn parse_rfc3339(ts: &str) -> Option<std::time::SystemTime> {
    time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(std::time::SystemTime::from)
}

/// A worker on a worker host whose session log is read there.
struct HostLog {
    task_id: String,
    engine_id: String,
    host: quark_core::HostId,
    worktree: PathBuf,
    reader: Reader,
    since: Option<std::time::SystemTime>,
    agent_session: Option<String>,
    session_ended: bool,
}
