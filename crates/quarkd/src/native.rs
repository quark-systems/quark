//! The native supervisor (slice 4), which the native engine runs on.
//!
//! With `--engine native`, quarkd:
//!
//! - starts the PTY supervisor (`quark-ptyd` from [`PTYD_ENV`], else this
//!   binary as `quarkd ptyd`) on
//!   `run/ptyd.sock`, or reuses the one already listening when it runs this
//!   build, so worker sessions outlive a daemon crash; one of another build
//!   keeps its sessions until they end, and new ones start on a fresh one
//!   ([`PtyPool`]);
//! - builds a [`Supervisor`] over the event log, the native worktree pool
//!   (or treehouse, `QUARK_WORKTREE_POOL`; see [`crate::native_worktrees`]), the
//!   harness manifests in `<home>/harnesses`, and the host's sandbox;
//! - adopts the sessions that survived the last daemon and supervises on a
//!   timer, resuming a lost worker's conversation when its harness logged
//!   one ([`Transcripts`]);
//! - serves the worker protocol (MCP and hooks) under [`WORKER_PREFIX`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Context;
use quark_core::harness::HarnessManifest;
use quark_core::EventLog;
use quark_harness::ManifestRegistry;
use quark_isolation::HostIsolation;
use quark_runtime::{RoutedSessions, RoutedWorktrees};
use quark_sessions::pty::PtyPool;
use quark_supervisor::{Conversations, Supervisor, WorkerUrls};
use quark_transcript::{locate_since, SessionFormat, SessionRoots};
use quark_worktree::TreehouseProvider;

use crate::config::Config;

/// Path of the `quark-ptyd` binary, when it is not next to `quarkd`.
pub const PTYD_ENV: &str = "QUARK_PTYD";
/// Where the worker protocol's routes are nested.
pub const WORKER_PREFIX: &str = "/v1/worker";
/// How often the supervisor looks at its workers.
pub const TICK: Duration = Duration::from_secs(2);
/// How often a PTY supervisor of an older build is checked for sessions
/// still running, and stopped when none are.
const REAP_EVERY: Duration = Duration::from_secs(30);

/// The PTY supervisor to start: the program and the arguments before
/// `--socket <path>`. [`PTYD_ENV`] names a `quark-ptyd` binary; otherwise
/// this binary runs it as `quarkd ptyd`, so `cargo run -p quarkd` needs no
/// second binary built.
pub fn ptyd_command() -> (PathBuf, Vec<&'static str>) {
    if let Some(p) = std::env::var_os(PTYD_ENV) {
        return (PathBuf::from(p), Vec::new());
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("quarkd"));
    (exe, vec!["ptyd"])
}

/// A running native supervisor.
pub struct NativeSupervision {
    pub supervisor: Arc<Supervisor>,
    /// The supervisor's terminals, by host.
    pub sessions: Arc<RoutedSessions>,
    /// The supervisor's worktrees, by host.
    pub worktrees: Arc<RoutedWorktrees>,
    /// Where the supervisor launches workers on worker hosts.
    pub places: crate::worker_hosts::Places,
    /// Reads the files workers publish, here or on worker hosts.
    pub files: crate::worker_files::WorkerFiles,
    task: tokio::task::JoinHandle<()>,
    reaper: tokio::task::JoinHandle<()>,
}

impl NativeSupervision {
    /// Start everything, recover, and begin supervising.
    pub async fn start(
        config: &Config,
        log: Arc<dyn EventLog>,
        store: Arc<crate::store::Store>,
    ) -> anyhow::Result<Self> {
        let host = crate::host();
        let socket = config.run_dir().join("ptyd.sock");
        let (ptyd, args) = ptyd_command();
        // A supervisor of another build (left by quarkd before an update or
        // a rebuild) keeps its sessions but gets no new ones; a fresh one of
        // this build takes the socket ([`PtyPool`]).
        let ptys = Arc::new(
            PtyPool::start(&config.run_dir(), &ptyd, &args)
                .await
                .with_context(|| format!("starting the PTY supervisor ({})", ptyd.display()))?,
        );
        let reaper = {
            let ptys = ptys.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(REAP_EVERY);
                loop {
                    tick.tick().await;
                    ptys.reap().await;
                }
            })
        };
        let pool = crate::native_worktrees::pool(log.clone(), host.clone()).await;
        // Workers on worker hosts get their terminals and clones there
        // ([`crate::worker_hosts`]); everything else stays on this machine.
        let worktrees = Arc::new(RoutedWorktrees::new(Arc::new(
            TreehouseProvider::new(pool).with_events(log.clone(), host.clone()),
        )));
        let sessions = Arc::new(RoutedSessions::new(ptys));
        let places = crate::worker_hosts::Places::default();
        let files = crate::worker_files::WorkerFiles::default()
            .with_hosts({
                let places = places.clone();
                Arc::new(move |h| places.exec(h))
            })
            .with_kept(config.home.join("artifact-files"));
        let (manifests, errors) = ManifestRegistry::load(&config.home.join("harnesses"));
        for e in errors {
            tracing::warn!(path = %e.path.display(), error = %e.error, "harness manifest skipped");
        }
        let mut sup_config = quark_supervisor::Config::new(host, config.home.join("workers"));
        sup_config.worker_urls = Some(WorkerUrls {
            base: format!("http://{}{WORKER_PREFIX}", config.listen),
        });
        sup_config.harness_defaults = Some(quark_harness::defaults::path(&config.home));
        sup_config.process_only_file = Some(quark_supervisor::process_only::path(&config.home));
        sup_config.consents = Some(quark_harness::consents::path(&config.home));
        sup_config.opencode_db = quark_transcript::opencode::db_from_env();
        let opencode_db = sup_config.opencode_db.clone();
        sup_config.park_after = park_after_from_env();
        // What the deployment gives every agent, kept current on a Quark
        // Cluster's core ([`crate::agent_sidecar`]); empty elsewhere.
        sup_config.deployment_env = crate::agent_sidecar::deployment_env();
        let supervisor = Arc::new(
            Supervisor::open(
                log,
                Arc::new(manifests),
                worktrees.clone(),
                sessions.clone(),
                Arc::new(HostIsolation::detect().await),
                sup_config,
            )
            .await?
            .with_settle(Arc::new(quark_supervisor::ProductionSettle {
                db: opencode_db,
                state_file: Some(
                    config
                        .home
                        .join("workers")
                        .join("opencode-settle-state.json"),
                ),
            }))
            .with_host_settle(Arc::new(crate::worker_hosts::RelayHostSettle {
                places: Arc::new(places.clone()),
            }))
            .with_conversations(Arc::new(Transcripts::from_env()))
            .with_launched(Arc::new(crate::project_secrets::LaunchedSecrets))
            .with_hosts(Arc::new(places.clone()))
            .with_secrets(Arc::new(crate::secrets::default_store()))
            .with_memory(Arc::new(
                crate::beads::WorkerMemory::new(
                    std::env::var_os("QUARK_BD").map(Into::into),
                    config.home.clone(),
                )
                .with_store(store.clone()),
            ))
            .with_recovered_hook({
                let home = config.home.clone();
                Arc::new(move |tasks: &[quark_core::TaskId]| {
                    crate::startup_notice::note_restarted(
                        &home,
                        tasks.iter().map(|t| t.to_string()).collect(),
                    );
                })
            })
            .with_pull_request_lookup(Arc::new(crate::pr_discovery::PrLookup::new(Arc::new(
                crate::forge::GhForge::default(),
            ))))
            .with_artifacts(Arc::new(crate::artifacts::WorkerArtifacts {
                store,
                files: files.clone(),
            })),
        );
        let orphans = supervisor.recover().await?;
        tracing::info!(socket = %socket.display(), orphans, "native supervisor running");
        let task = tokio::spawn(supervisor.clone().run(TICK));
        Ok(Self {
            supervisor,
            sessions,
            worktrees,
            places,
            files,
            task,
            reaper,
        })
    }

    /// The worker protocol's routes, to nest under [`WORKER_PREFIX`].
    pub fn worker_router(&self) -> axum::Router {
        quark_worker::router(self.supervisor.recorder())
    }

    /// Stop supervising. Worker sessions keep running in `quark-ptyd`.
    pub fn stop(self) {
        self.task.abort();
        self.reaper.abort();
    }
}

/// Finds a worker's conversation in its harness's own session logs, as the
/// harness would to continue it: the manifest's transcript format, under the
/// account's config directory when the worker runs on one, else the
/// harness's default. IBM Bob keeps its conversations in a database
/// instead, `~/.bob/db/bob.db`; Kiro CLI one directory per session under
/// `~/.kiro/sessions`; the Antigravity CLI one per conversation under
/// `~/.gemini/antigravity-cli/brain`.
pub struct Transcripts {
    pub bob_db: PathBuf,
    /// OpenCode's database (`$XDG_DATA_HOME/opencode/opencode.db`, else
    /// `~/.local/share/opencode/opencode.db`), where its sessions live.
    pub opencode_db: PathBuf,
    /// Each harness's default session roots.
    pub roots: SessionRoots,
}

impl Transcripts {
    /// The databases and roots under `$HOME` (and `$XDG_DATA_HOME`).
    pub fn from_env() -> Self {
        Self {
            bob_db: std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".bob").join("db").join("bob.db"))
                .unwrap_or_default(),
            // The same database the Transcript view reads, so a resume
            // check and a transcript read never disagree about where
            // OpenCode's sessions live (including `OPENCODE_DB`).
            opencode_db: quark_transcript::opencode::db_from_env().unwrap_or_default(),
            roots: SessionRoots::from_env(),
        }
    }
}

/// [`quark_supervisor::PARK_AFTER`], or `QUARK_PARK_AFTER_SECS` when set;
/// `None` (never park) when that is 0.
pub fn park_after_from_env() -> Option<std::time::Duration> {
    let secs = std::env::var("QUARK_PARK_AFTER_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok());
    match secs {
        Some(0) => None,
        Some(s) => Some(std::time::Duration::from_secs(s)),
        None => Some(quark_supervisor::PARK_AFTER),
    }
}

impl Conversations for Transcripts {
    fn exists(
        &self,
        m: &HarnessManifest,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        since: Option<SystemTime>,
    ) -> bool {
        if quark_harness::engine_name(m) == "bob" {
            return quark_dispatch::local::bob::has_task(&self.bob_db, cwd, since);
        }
        let Some(format) = manifest_format(m) else {
            return false;
        };
        let mut roots = self.roots.clone();
        let account = m
            .account
            .as_ref()
            .and_then(|a| a.env.as_ref())
            .and_then(|var| env.get(var));
        if let Some(dir) = account {
            roots.for_format_mut(format).insert(0, PathBuf::from(dir));
        }
        locate_since(format, cwd, &roots, since).is_some()
    }

    fn session_exists(&self, m: &HarnessManifest, session: &str) -> bool {
        self.session_state(m, session) == quark_harness::opencode::SessionState::Present
    }

    fn session_state(
        &self,
        m: &HarnessManifest,
        session: &str,
    ) -> quark_harness::opencode::SessionState {
        if quark_harness::engine_name(m) != "opencode" {
            return quark_harness::opencode::SessionState::Absent;
        }
        quark_harness::opencode::session_state(&self.opencode_db, session)
    }
}

/// The session log format `m`'s conversations are found by. Kiro CLI has no
/// account directory, so no `transcript` locator: its sessions are found
/// under `$KIRO_HOME` by working directory. IBM Bob keeps a database
/// instead, so it has none.
pub fn manifest_format(m: &HarnessManifest) -> Option<SessionFormat> {
    m.transcript
        .as_ref()
        .and_then(|t| session_format(&t.format))
        .or_else(|| match quark_harness::engine_name(m) {
            "kiro" => Some(SessionFormat::Kiro),
            // agy keeps its transcripts under its own app data directory.
            "agy" => Some(SessionFormat::Antigravity),
            _ => None,
        })
}

/// The session log format of a manifest's `transcript.format`.
fn session_format(format: &str) -> Option<SessionFormat> {
    match format {
        "claude-jsonl" => Some(SessionFormat::Claude),
        "codex-rollout" => Some(SessionFormat::Codex),
        "pi-session" => Some(SessionFormat::Pi),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_workers_conversation_under_its_account() {
        let dir = tempfile::tempdir().unwrap();
        let claude = quark_harness::builtin()
            .iter()
            .find(|m| m.id == "claude-code")
            .unwrap();
        let worktree = dir.path().join("wt");
        let account = dir.path().join("account");
        let t = Transcripts {
            bob_db: dir.path().join("bob.db"),
            opencode_db: dir.path().join("opencode.db"),
            roots: SessionRoots::default(),
        };
        let env = BTreeMap::from([(
            "CLAUDE_CONFIG_DIR".to_string(),
            account.to_string_lossy().into_owned(),
        )]);
        assert!(!t.exists(claude, &worktree, &env, None));

        let slug: String = worktree
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let logs = account.join("projects").join(slug);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("s1.jsonl"), "{}\n").unwrap();
        assert!(t.exists(claude, &worktree, &env, None));

        // A harness with no transcript format has nothing to continue.
        let mut none = (**claude).clone();
        none.transcript = None;
        assert!(!t.exists(&none, &worktree, &env, None));
    }

    #[test]
    fn opencode_resumes_only_an_id_its_database_holds() {
        let dir = tempfile::tempdir().unwrap();
        let m = quark_harness::builtin()
            .iter()
            .find(|m| m.id == "opencode")
            .unwrap();
        assert!(m.launch.can_resume());
        let t = Transcripts {
            bob_db: dir.path().join("bob.db"),
            opencode_db: dir.path().join("opencode.db"),
            roots: SessionRoots::default(),
        };
        assert!(!t.session_exists(m, "ses_known"));
        let con = rusqlite::Connection::open(&t.opencode_db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY); \
             INSERT INTO session_v2 VALUES ('ses_known');",
        )
        .unwrap();
        drop(con);
        assert!(t.session_exists(m, "ses_known"));
        assert!(!t.session_exists(m, "ses_missing"));
        // Another harness never resumes by OpenCode's id.
        let claude = quark_harness::builtin()
            .iter()
            .find(|m| m.id == "claude-code")
            .unwrap();
        assert!(!t.session_exists(claude, "ses_known"));
    }

    /// The agents Quark is built around: whichever one a worker runs on, it
    /// gets the same from Quark. A new one goes here once it has all of it.
    const MAIN_AGENTS: [&str; 6] = ["claude-code", "codex", "kiro", "bob", "antigravity", "pi"];

    /// Everything a worker of `id` is started with: its command line, the
    /// files written for it, and its harness's config under `home`.
    fn wiring_of(id: &str, home: &std::path::Path, worktree: &std::path::Path) -> String {
        let reg = quark_harness::ManifestRegistry::builtin();
        let m = reg.get(id).unwrap();
        let (project, task) = ("p".into(), "t1".into());
        let urls = quark_supervisor::WorkerUrls {
            base: "http://127.0.0.1:1/v1/worker".into(),
        };
        let none = BTreeMap::new();
        let plan = quark_supervisor::launch::plan(&quark_supervisor::launch::Inputs {
            manifest: m,
            project: &project,
            task: &task,
            generation: "g1",
            dir: std::path::Path::new("/state/g1"),
            worktree,
            brief: "Do it.",
            memory: None,
            model: None,
            effort: None,
            note: None,
            steers: &[],
            handed_over: &[],
            extra_env: &none,
            inherited: &Default::default(),
            config_unknown: false,
            on_host: false,
            agent_session: None,
            deployment_env: &none,
            urls: Some(&urls),
            token: Some("test-token"),
            resume: false,
        })
        .unwrap();
        quark_harness::prepare_folder(m, worktree, &plan.env, Some(home)).unwrap();
        let mut out = plan.argv.join("\n");
        for (_, text) in &plan.files {
            out.push_str(text);
        }
        let mut dirs = vec![home.to_path_buf(), worktree.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    out.push_str(&std::fs::read_to_string(path).unwrap());
                }
            }
        }
        out
    }

    #[test]
    fn every_main_agents_workers_get_the_same_from_quark() {
        for id in MAIN_AGENTS {
            let home = tempfile::tempdir().unwrap();
            let worktree = tempfile::tempdir().unwrap();
            let wiring = wiring_of(id, home.path(), worktree.path());
            // Quark's tools: by address, or by the variable it is in.
            assert!(
                wiring.contains("/v1/worker/mcp/t1/g1") || wiring.contains("QUARK_MCP_URL"),
                "{id} workers get no Quark tools"
            );
            assert!(
                wiring.contains("QUARK_HOOK_URL"),
                "{id} workers never say when a turn ends"
            );
            let reg = quark_harness::ManifestRegistry::builtin();
            let m = reg.get(id).unwrap();
            assert!(
                manifest_format(m).is_some() || id == "bob",
                "Quark cannot read what {id} workers say"
            );
            assert!(
                m.launch.can_resume(),
                "{id} workers lose their conversation when restarted"
            );
            assert!(
                !m.turn_signals.stall_patterns.is_empty(),
                "Quark cannot see {id} workers stuck on a passing error"
            );
        }
    }

    #[test]
    fn harness_configs_name_every_worker_tool() {
        let tools = quark_worker::mcp::tools();
        let names: Vec<&str> = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, quark_harness::prepare::WORKER_TOOLS);
    }

    #[test]
    fn finds_a_bob_task_in_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let bob = quark_harness::builtin()
            .iter()
            .find(|m| m.id == "bob")
            .unwrap();
        assert!(!bob.launch.resume.is_empty());
        let t = Transcripts {
            bob_db: dir.path().join("bob.db"),
            opencode_db: dir.path().join("opencode.db"),
            roots: SessionRoots::default(),
        };
        let wt = dir.path().join("wt");
        assert!(!t.exists(bob, &wt, &BTreeMap::new(), None));
        let con = rusqlite::Connection::open(&t.bob_db).unwrap();
        con.execute_batch(
            "CREATE TABLE tasks (id TEXT, parent_id TEXT, directory TEXT, task_type TEXT)",
        )
        .unwrap();
        con.execute(
            "INSERT INTO tasks VALUES ('t1', NULL, ?1, 'normal')",
            [wt.to_string_lossy()],
        )
        .unwrap();
        drop(con);
        assert!(t.exists(bob, &wt, &BTreeMap::new(), None));
    }

    #[test]
    fn quarkd_runs_the_pty_supervisor_itself_by_default() {
        if std::env::var_os(PTYD_ENV).is_none() {
            let (program, args) = ptyd_command();
            assert_eq!(program, std::env::current_exe().unwrap());
            assert_eq!(args, ["ptyd"]);
        }
    }

    #[test]
    fn finds_a_kiro_session_in_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let kiro = quark_harness::builtin()
            .iter()
            .find(|m| m.id == "kiro")
            .unwrap();
        assert!(!kiro.launch.resume.is_empty());
        let home = dir.path().join(".kiro");
        let t = Transcripts {
            bob_db: dir.path().join("bob.db"),
            opencode_db: dir.path().join("opencode.db"),
            roots: SessionRoots {
                kiro: vec![home.clone()],
                ..Default::default()
            },
        };
        let wt = dir.path().join("wt");
        assert!(!t.exists(kiro, &wt, &BTreeMap::new(), None));
        let sess = home.join("sessions").join("3f2a").join("sess_1");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(
            sess.join("session.json"),
            serde_json::json!({"id": "sess_1", "workspacePaths": [wt]}).to_string(),
        )
        .unwrap();
        std::fs::write(sess.join("messages.jsonl"), "").unwrap();
        assert!(t.exists(kiro, &wt, &BTreeMap::new(), None));

        // The slot is reused: a task that took it after that session was
        // last written has no conversation of its own to resume.
        std::thread::sleep(Duration::from_millis(20));
        let took = SystemTime::now();
        assert!(!t.exists(kiro, &wt, &BTreeMap::new(), Some(took)));
        std::thread::sleep(Duration::from_millis(20));
        let mine = home.join("sessions").join("3f2a").join("sess_2");
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::write(
            mine.join("session.json"),
            serde_json::json!({"id": "sess_2", "workspacePaths": [wt]}).to_string(),
        )
        .unwrap();
        std::fs::write(mine.join("messages.jsonl"), "").unwrap();
        assert!(t.exists(kiro, &wt, &BTreeMap::new(), Some(took)));
    }
}
