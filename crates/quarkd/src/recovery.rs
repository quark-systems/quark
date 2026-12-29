//! Coordinator recovery: every ready Project's coordinator comes back after
//! the tmux server it runs on is lost, or after a reboot.
//!
//! Coordinators run on the daemon's shared tmux server (see
//! [`crate::sessions`]). When that server dies (`tmux kill-server`, an OOM
//! kill, a tmux upgrade), or the machine restarts, every coordinator's
//! window goes with it while the engine's records of them stay. Each pass
//! here:
//!
//! 1. starts the server again when it is not running, so terminals and new
//!    Projects work without a daemon restart;
//! 2. reads each coordinator's recorded window from the engine and, for a
//!    ready Project whose window the server confidently does not have,
//!    starts the coordinator again under the account it already holds,
//!    resuming its latest conversation. When the engine cannot resume it,
//!    the coordinator starts fresh from its charter, which beats leaving the
//!    Project without one.
//!
//! A Project whose relaunch fails is retried after [`FIRST_RETRY`], doubling
//! up to [`MAX_RETRY`], so a coordinator that cannot start does not relaunch
//! in a loop while one that hit a passing race comes back quickly. A window that is listed
//! is never touched, whatever runs in it: only a missing window is proof
//! the agent is gone, so recovery never starts a second coordinator.
//! Worker windows are the coordinator's to recover once it is back.
//!
//! [`CoordinatorRecovery::adopting`] also starts the coordinator of a ready
//! Project the engine has no record of, when no window of the engine's
//! coordinator name is listed. quarkd turns it on for the start that
//! upgrades a home made before 0.1 ([`crate::home_format`]), so a Project
//! created under firstmate gets a native coordinator.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quark_systems::{Project, ProjectStatus};

use crate::accounts::{Accounts, Holder};
use crate::engine::{EngineAdapter, WorkspaceRef};
use crate::sessions::Sessions;
use crate::store::Store;

/// How often recovery looks for a lost server or coordinator.
pub const INTERVAL: Duration = Duration::from_secs(3);
/// How long a Project waits after a failed relaunch before the next one.
pub const FIRST_RETRY: Duration = Duration::from_secs(5);
/// The longest wait between relaunches of one Project.
pub const MAX_RETRY: Duration = Duration::from_secs(60);

/// When a Project's coordinator may be relaunched next, and the last wait
/// after a failure (zero after a success).
struct Backoff {
    next: Instant,
    wait: Duration,
}

pub struct CoordinatorRecovery {
    store: Arc<Store>,
    engine: Arc<dyn EngineAdapter>,
    accounts: Arc<Accounts>,
    sessions: Sessions,
    command: PathBuf,
    /// Quark's home, where each Project's Beads database lives.
    home: PathBuf,
    attempts: Mutex<HashMap<String, Backoff>>,
    /// The coordinator window name prefix for Projects with no record; see
    /// [`CoordinatorRecovery::adopting`].
    adopt: Option<String>,
    /// Set after the first pass. What that pass restarts was stopped with
    /// the daemon, so it is resumed, not recovered from a loss.
    started: AtomicBool,
}

impl CoordinatorRecovery {
    pub fn new(
        store: Arc<Store>,
        engine: Arc<dyn EngineAdapter>,
        accounts: Arc<Accounts>,
        sessions: Sessions,
        command: PathBuf,
        home: PathBuf,
    ) -> Self {
        Self {
            store,
            engine,
            accounts,
            sessions,
            command,
            home,
            attempts: Mutex::new(HashMap::new()),
            adopt: None,
            started: AtomicBool::new(false),
        }
    }

    /// Also start the coordinator of a ready Project the engine has no
    /// record of, unless a window named `<prefix><Project id>` is listed.
    pub fn adopting(mut self, prefix: &str) -> Self {
        self.adopt = Some(prefix.to_string());
        self
    }

    pub async fn run(self, interval: Duration) {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            self.pass().await;
        }
    }

    /// One look: restart a lost server, then relaunch missing coordinators.
    pub async fn pass(&self) {
        let Ok(server) = self.sessions.server() else {
            return;
        };
        let resuming = !self.started.swap(true, Ordering::Relaxed);
        if !server.is_running().await {
            if resuming {
                tracing::info!("no tmux server yet; starting it");
            } else {
                tracing::warn!("the tmux server is gone; starting it again");
            }
            if let Err(e) = self.sessions.ensure_server().await {
                tracing::warn!(error = %e, "could not start the tmux server again");
                return;
            }
        }
        let store = self.store.clone();
        let projects = match tokio::task::spawn_blocking(move || store.list_projects()).await {
            Ok(Ok(p)) => p,
            res => {
                tracing::warn!(?res, "coordinator recovery could not list Projects");
                return;
            }
        };
        // A switch's driver owns its coordinator until the switch ends.
        let store = self.store.clone();
        let switching: HashSet<String> =
            match tokio::task::spawn_blocking(move || store.switching_projects()).await {
                Ok(Ok(p)) => p.into_iter().collect(),
                res => {
                    tracing::warn!(?res, "coordinator recovery could not read open switches");
                    return;
                }
            };
        let ready: Vec<Project> = projects
            .into_iter()
            .filter(|p| {
                !switching.contains(&p.id)
                    && p.status == ProjectStatus::Ready
                    && p.workspace_path.is_some()
                    && p.agent_config.is_some()
            })
            .collect();
        if ready.is_empty() {
            return;
        }
        let recorded = match self.engine.coordinator_terminals(&self.command).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "coordinator recovery could not read coordinator windows");
                return;
            }
        };
        // A failed listing proves nothing, so nothing is relaunched on one.
        let listed: HashSet<String> = match server.list_panes().await {
            Ok(panes) => panes.into_iter().map(|p| p.target).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "coordinator recovery could not list tmux windows");
                return;
            }
        };
        for project in ready {
            let target = match (recorded.get(&project.id), &self.adopt) {
                (Some(target), _) => {
                    if listed.contains(target) {
                        continue;
                    }
                    target.clone()
                }
                (None, Some(prefix)) => {
                    let window = format!("{prefix}{}", project.id);
                    let up = listed
                        .iter()
                        .any(|t| t.split_once(':').is_some_and(|(_, w)| w == window));
                    if up {
                        continue;
                    }
                    window
                }
                (None, None) => continue,
            };
            if !self.due(&project.id) {
                continue;
            }
            let ok = self.relaunch(&project, &target, resuming).await;
            self.record(&project.id, ok);
        }
    }

    /// Whether `project_id`'s coordinator may be relaunched now.
    fn due(&self, project_id: &str) -> bool {
        self.attempts
            .lock()
            .unwrap()
            .get(project_id)
            .is_none_or(|b| Instant::now() >= b.next)
    }

    /// Records how a relaunch went. A failure waits [`FIRST_RETRY`], then
    /// twice as long each time. A success waits [`MAX_RETRY`] before the
    /// next relaunch, should the window still not be listed, and starts the
    /// failure waits over.
    fn record(&self, project_id: &str, ok: bool) {
        let mut attempts = self.attempts.lock().unwrap();
        let (after, wait) = if ok {
            (MAX_RETRY, Duration::ZERO)
        } else {
            let wait = match attempts.get(project_id) {
                Some(b) if !b.wait.is_zero() => (b.wait * 2).min(MAX_RETRY),
                _ => FIRST_RETRY,
            };
            (wait, wait)
        };
        attempts.insert(
            project_id.to_string(),
            Backoff {
                next: Instant::now() + after,
                wait,
            },
        );
    }

    /// Whether the coordinator is running again.
    /// `resuming`: the daemon just started, so the coordinator stopped with
    /// it rather than being lost.
    async fn relaunch(&self, project: &Project, target: &str, resuming: bool) -> bool {
        let (Some(agent), Some(root)) = (&project.agent_config, &project.workspace_path) else {
            return false;
        };
        // The server can go between the check above and the engine's spawn
        // (a dying server still answers for a moment), and the spawn needs it.
        if let Err(e) = self.sessions.ensure_server().await {
            tracing::warn!(error = %e, "could not start the tmux server again");
            return false;
        }
        let ws = WorkspaceRef {
            project_id: project.id.clone(),
            root: PathBuf::from(root),
        };
        if resuming {
            tracing::info!(project = %project.id, %target, "resuming the coordinator after a daemon start");
        } else {
            tracing::warn!(project = %project.id, %target, "coordinator window is gone; starting the coordinator again");
        }
        // The lease the coordinator already holds, so it keeps its account.
        let lease = match self
            .accounts
            .lease(&Holder::Coordinator(project.id.clone()), agent)
            .await
        {
            Ok(lease) => {
                self.accounts
                    .coordinator_env(lease.map(|l| l.env).unwrap_or_default())
                    .await
            }
            Err(e) => Err(e),
        };
        let env = match lease {
            Ok(mut env) => {
                env.push(crate::beads::agent_env(&self.home, &project.id));
                env.extend(crate::credentials::git_env(&self.store, &project.id));
                env.extend(crate::cloud_credentials::env_for(&project.id));
                env
            }
            Err(e) => {
                tracing::warn!(project = %project.id, error = %e, "coordinator recovery could not choose an account");
                return false;
            }
        };
        match self
            .engine
            .start_coordinator(&self.command, &ws, agent, &env, true)
            .await
        {
            Ok(()) => {
                tracing::info!(project = %project.id, "coordinator relaunched in its conversation");
                crate::generation_recorder::record_coordinator(
                    self.store.clone(),
                    project.id.clone(),
                    quark_systems::GenerationCause::Recover,
                    None,
                    false,
                    true,
                    Some(agent.harness.clone()),
                    agent.model.clone(),
                )
                .await;
                return true;
            }
            Err(e) => {
                tracing::warn!(project = %project.id, error = %e, "coordinator could not resume; starting it fresh");
            }
        }
        match self
            .engine
            .start_coordinator(&self.command, &ws, agent, &env, false)
            .await
        {
            Ok(()) => {
                tracing::info!(project = %project.id, "coordinator relaunched fresh");
                crate::generation_recorder::record_coordinator(
                    self.store.clone(),
                    project.id.clone(),
                    quark_systems::GenerationCause::Recover,
                    None,
                    false,
                    true,
                    Some(agent.harness.clone()),
                    agent.model.clone(),
                )
                .await;
                true
            }
            Err(e) => {
                tracing::warn!(project = %project.id, error = %e, "coordinator relaunch failed");
                false
            }
        }
    }
}
