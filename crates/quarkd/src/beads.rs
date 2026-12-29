//! A Project's Beads database (<https://beads.gascity.com>): its issues,
//! decision beads and memories, read and written through `bd --json`.
//!
//! Each Project gets one database, in server mode so Quark, the coordinator
//! and every worker can write at once:
//!
//! ```text
//! <home>/beads/<project-id>/
//!   .beads/              the database (`bd init --server`); Dolt runs a sql-server for it
//!   quark-beads.json     what Quark knows about it: prefix, remote, GitHub repo, last sync
//! ```
//!
//! The database belongs to the Project, not to any of its repos: Quark never
//! reads or writes a repo's own `.beads`. Agents reach it through
//! `BEADS_DIR`, which the coordinator is started with and hands on to every
//! worker, and which wins over a `.beads` a repo may track.
//!
//! Nothing syncs with an issue tracker until the Project has a
//! [`SyncRule`] for it; see [`Beads::sync`].
//!
//! Live updates come from Beads' events journal (`bd events tail --follow`):
//! each burst of journal records becomes one `beads.changed` event. The
//! journal does not record syncs or memories, so Quark emits `beads.changed`
//! itself after those.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quark_systems::{
    BeadsChanged, BeadsMemory, BeadsState, BeadsStatus, DraftIssue, EventType, Issue, IssueComment,
    IssueDetail, IssueLinkKind, IssuePatch, IssueRef, MemoryProposalState, Project, RelatedIssue,
    SyncDirection, SyncRule, SyncTracker, TrackerSync, WriteSyncRule,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::task::JoinHandle;

use crate::memory_book;
use crate::store::{BookEntry, Store};

mod decisions;
pub mod firstmate;
pub use decisions::{
    answer_note, record_description, record_title, rule_memory, DecisionBead, REF_PREFIX,
    RULE_KEY_PREFIX,
};

/// Quark's notes about a database, next to its `.beads`.
const SIDECAR: &str = "quark-beads.json";

/// Longest a `bd` call may run before it is killed.
const BD_TIMEOUT: Duration = Duration::from_secs(120);

/// Longest a `bd import` may run: it upserts every issue of a Project.
const IMPORT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The waits before running a `bd import` again that lost to another
/// writer of the same database.
const IMPORT_RETRIES: [Duration; 5] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// How long the journal must be quiet before a burst becomes one event.
const COALESCE: Duration = Duration::from_millis(300);

/// How often a Project's enabled sync rules run on their own.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Pause before tailing the journal again after `bd` exits.
const RETAIL_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum BeadsError {
    /// The Project has no database yet.
    #[error("the Project has no Beads database yet")]
    Missing,
    #[error("{0}")]
    Unavailable(String),
    /// `bd` ran and failed.
    #[error("bd {args}: {message}")]
    Bd { args: String, message: String },
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
}

/// What Quark keeps about a database it set up.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Sidecar {
    prefix: Option<String>,
    #[serde(default)]
    sync_rules: Vec<SyncRule>,
    last_sync: Option<TrackerSync>,
}

/// Beads for every Project of this daemon: where each database lives, the
/// `bd` binary, and the journal tails and sync loops that run per database.
pub struct Beads {
    bd: PathBuf,
    /// The daemon's base URL, for the coordinator to send drafts back to.
    api_base: String,
    /// Setup progress and failures, which have no file to read them from.
    transient: Mutex<HashMap<String, BeadsStatus>>,
    watchers: Mutex<HashMap<String, Vec<JoinHandle<()>>>>,
    /// One sync run or rule change at a time, so neither loses the other's
    /// sidecar write.
    syncing: tokio::sync::Mutex<()>,
    /// Whether a new Project gets its database at once. The daemon turns it
    /// on; tests that build an `AppState` leave it off.
    auto_setup: bool,
}

impl Default for Beads {
    fn default() -> Self {
        Beads::new(
            None,
            format!("http://127.0.0.1:{}", crate::config::DEFAULT_PORT),
        )
    }
}

impl Drop for Beads {
    fn drop(&mut self) {
        for (_, tasks) in self.watchers.get_mut().unwrap().drain() {
            tasks.iter().for_each(JoinHandle::abort);
        }
    }
}

/// The database directory of a Project under Quark's home.
pub fn dir_of(home: &Path, project_id: &str) -> PathBuf {
    home.join("beads").join(project_id)
}

/// `BEADS_DIR=<the Project's .beads>`, for the coordinator's launch; the
/// engine hands it on to every worker the coordinator starts.
pub fn agent_env(home: &Path, project_id: &str) -> (String, String) {
    (
        "BEADS_DIR".into(),
        beads_dir(home, project_id).display().to_string(),
    )
}

/// The `BEADS_DIR` the Project's agents run with: its database's `.beads`,
/// set even before setup finishes, since `bd` reads it only when run.
pub fn beads_dir(home: &Path, project_id: &str) -> PathBuf {
    dir_of(home, project_id).join(".beads")
}

/// Longest a read of the memories for a session may take.
const MEMORIES_TIMEOUT: Duration = Duration::from_secs(15);

/// How long one read of a Project's memories serves: a brief or a `recall`
/// asks for them more than once.
const MEMORIES_FRESH: Duration = Duration::from_secs(2);

/// The Project's Beads memories (key to text) for its agents, read from
/// the Project's database whatever repo the worker is in: workers run with no
/// `BEADS_DIR`, so a repo's own Beads database stays the repo's.
///
/// With a store, a team Project's memories also hold its program office's
/// (the group's memory); the team's own win where both have a key.
///
/// The store also knows how each memory ages and is used, so
/// [`relevant`](quark_worker::ProjectMemory::relevant) ranks by more than
/// words ([`crate::memory_book`]).
pub struct WorkerMemory {
    bd: PathBuf,
    home: PathBuf,
    store: Option<std::sync::Arc<crate::store::Store>>,
    read: Mutex<HashMap<String, (std::time::Instant, Vec<BookEntry>)>>,
}

impl WorkerMemory {
    /// `bd` from `PATH` unless given.
    pub fn new(bd: Option<PathBuf>, home: PathBuf) -> Self {
        Self {
            bd: bd.unwrap_or_else(|| PathBuf::from("bd")),
            home,
            store: None,
            read: Mutex::default(),
        }
    }

    /// Read the group's memory too, finding a Project's parent in `store`.
    pub fn with_store(mut self, store: std::sync::Arc<crate::store::Store>) -> Self {
        self.store = Some(store);
        self
    }

    /// The parent of `project`, when it has one and the store is known.
    async fn parent(&self, project: &str) -> Option<String> {
        let store = self.store.clone()?;
        let id = project.to_string();
        tokio::task::spawn_blocking(move || store.get_project(&id).ok()?.parent_id)
            .await
            .ok()
            .flatten()
    }

    /// The memories a session of `project` has: its own, and its program
    /// office's under keys it has none of its own for. `None` without a
    /// store.
    async fn book(&self, project: &str) -> quark_core::Result<Option<Vec<BookEntry>>> {
        let Some(store) = &self.store else {
            return Ok(None);
        };
        if let Some((at, entries)) = self.read.lock().unwrap().get(project) {
            if at.elapsed() < MEMORIES_FRESH {
                return Ok(Some(entries.clone()));
            }
        }
        let read = |id: String| async move {
            let entries = memory_book::current(store, &self.bd, &self.home, &id).await?;
            crate::memory_embed::catch_up(store, &id, &entries);
            Ok::<_, quark_core::CoreError>(entries)
        };
        let mut own = read(project.to_string()).await?;
        if let Some(parent) = self.parent(project).await {
            match read(parent.clone()).await {
                Ok(group) => {
                    let has: HashSet<String> = own.iter().map(|e| e.key.clone()).collect();
                    own.extend(group.into_iter().filter(|e| !has.contains(&e.key)));
                }
                Err(e) => {
                    tracing::warn!(%project, %parent, error = %e, "the group's memories were not read")
                }
            }
        }
        self.read.lock().unwrap().insert(
            project.to_string(),
            (std::time::Instant::now(), own.clone()),
        );
        Ok(Some(own))
    }

    /// The memories that share at least two rare words with `text`, or are
    /// close to it in meaning: worth a session's attention without it
    /// asking.
    pub async fn telling(
        &self,
        project: &str,
        text: &str,
        limit: usize,
    ) -> quark_core::Result<Vec<quark_worker::memory::Memory>> {
        let Some(book) = self.book(project).await? else {
            return Ok(Vec::new());
        };
        if book.is_empty() {
            return Ok(Vec::new());
        }
        let now = time::OffsetDateTime::now_utc();
        Ok(memory_book::rank(&book, text, None, now, usize::MAX)
            .into_iter()
            .filter(|h| h.rare >= 2)
            .take(limit)
            .map(|h| (h.entry.key.clone(), h.entry.text.clone()))
            .collect())
    }
}

#[async_trait::async_trait]
impl quark_worker::ProjectMemory for WorkerMemory {
    async fn memories(
        &self,
        project: &quark_core::ProjectId,
    ) -> quark_core::Result<BTreeMap<String, String>> {
        match self.book(project.as_str()).await? {
            Some(book) => Ok(book.into_iter().map(|e| (e.key, e.text)).collect()),
            None => read_memories(&self.bd, &self.home, project.as_str()).await,
        }
    }

    async fn relevant(
        &self,
        project: &quark_core::ProjectId,
        query: &str,
        limit: usize,
    ) -> quark_core::Result<Vec<quark_worker::memory::Memory>> {
        let Some(book) = self.book(project.as_str()).await? else {
            let all = self.memories(project).await?;
            return Ok(quark_worker::memory::by_words(all, query, limit));
        };
        let embedded = if query.trim().is_empty() || book.iter().all(|e| e.embedding.is_none()) {
            None
        } else {
            crate::memory_embed::question(query).await
        };
        let now = time::OffsetDateTime::now_utc();
        let q = embedded.as_ref().map(|(m, v)| (m.as_str(), v.as_slice()));
        Ok(memory_book::rank(&book, query, q, now, limit)
            .into_iter()
            .map(|h| (h.entry.key.clone(), h.entry.text.clone()))
            .collect())
    }

    async fn charter(&self, project: &quark_core::ProjectId) -> Option<String> {
        let (store, pid) = (self.store.clone()?, project.to_string());
        tokio::task::spawn_blocking(move || crate::memory_curator::charter_text(&store, &pid))
            .await
            .ok()
            .flatten()
    }

    async fn was_read(
        &self,
        project: &quark_core::ProjectId,
        task: Option<&quark_core::TaskId>,
        keys: &[String],
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let parent = self.parent(project.as_str()).await;
        let (own, keys) = (project.as_str().to_string(), keys.to_vec());
        let task = task.map(|t| t.as_str().to_string());
        let counted = tokio::task::spawn_blocking(move || {
            // A key of the Project's own hides the group's.
            let (mine, theirs): (Vec<_>, Vec<_>) = {
                let has: HashSet<String> = store
                    .memory_book(&own)?
                    .into_iter()
                    .filter(|e| e.archived.is_none())
                    .map(|e| e.key)
                    .collect();
                keys.into_iter().partition(|k| has.contains(k))
            };
            store.record_memory_reads(&own, &mine, task.as_deref())?;
            if let Some(p) = parent.filter(|_| !theirs.is_empty()) {
                store.record_memory_reads(&p, &theirs, task.as_deref())?;
            }
            Ok::<_, crate::store::StoreError>(())
        })
        .await;
        if let Ok(Err(e)) = counted {
            tracing::warn!(%project, error = %e, "reads of memories were not counted");
        }
    }
}

/// One Project's own memories, as `bd` at `bd` reads them; empty before it
/// has a database.
pub async fn read_memories(
    bd: &Path,
    home: &Path,
    project: &str,
) -> quark_core::Result<BTreeMap<String, String>> {
    let dir = dir_of(home, project);
    if !dir.join(".beads").join("metadata.json").is_file() {
        return Ok(BTreeMap::new());
    }
    let (key, value) = agent_env(home, project);
    let mut cmd = Command::new(bd);
    cmd.args(["memories", "--json"])
        .current_dir(&dir)
        .env(key, value)
        .env("BD_NON_INTERACTIVE", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let backend = |m: String| quark_core::CoreError::Backend(format!("bd memories: {m}"));
    let out = match tokio::time::timeout(MEMORIES_TIMEOUT, output_retrying_busy(&mut cmd)).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(backend(e.to_string())),
        Err(_) => {
            return Err(backend(format!(
                "no answer in {}s",
                MEMORIES_TIMEOUT.as_secs()
            )))
        }
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(backend(err.lines().next().unwrap_or("failed").to_string()));
    }
    parse_memories(&out.stdout).map_err(|e| backend(format!("unreadable output: {e}")))
}

/// `cmd.output()`, tried again briefly on `ETXTBSY`: a `bd` written just
/// now (as tests do) can be busy while another thread's freshly forked
/// child still holds its write handle (as in `quark_runtime`'s local runs).
async fn output_retrying_busy(cmd: &mut Command) -> std::io::Result<std::process::Output> {
    const TEXT_FILE_BUSY: i32 = 26;
    let mut tries = 0u64;
    loop {
        match cmd.output().await {
            Err(e) if e.raw_os_error() == Some(TEXT_FILE_BUSY) && tries < 20 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(10 * tries)).await;
            }
            r => return r,
        }
    }
}

/// `bd memories --json`: an object of key to text. Empty output is no
/// memories.
fn parse_memories(stdout: &[u8]) -> Result<BTreeMap<String, String>, serde_json::Error> {
    if stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(BTreeMap::new());
    }
    let raw: BTreeMap<String, serde_json::Value> = serde_json::from_slice(stdout)?;
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?.to_string())))
        .collect())
}

impl Beads {
    /// `bd` from `PATH` unless given; `api_base` is where the daemon listens.
    pub fn new(bd: Option<PathBuf>, api_base: String) -> Self {
        Beads {
            bd: bd.unwrap_or_else(|| PathBuf::from("bd")),
            api_base,
            transient: Mutex::new(HashMap::new()),
            watchers: Mutex::new(HashMap::new()),
            syncing: tokio::sync::Mutex::new(()),
            auto_setup: false,
        }
    }

    /// Sets up a database for each new Project as it is created.
    pub fn with_auto_setup(mut self) -> Self {
        self.auto_setup = true;
        self
    }

    pub fn bd_path(&self) -> &Path {
        &self.bd
    }

    pub fn auto_setup(&self) -> bool {
        self.auto_setup
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// Where the Project's database stands.
    pub async fn status(&self, home: &Path, project_id: &str) -> BeadsStatus {
        if let Some(s) = self.transient.lock().unwrap().get(project_id) {
            return s.clone();
        }
        let dir = dir_of(home, project_id);
        if !dir.join(".beads").join("metadata.json").is_file() {
            let mut s = self.blank(project_id, BeadsState::Missing);
            if let Err(why) = self.installed().await {
                s.state = BeadsState::Unavailable;
                s.detail = Some(why);
            }
            return s;
        }
        let side = read_sidecar(&dir);
        BeadsStatus {
            project_id: project_id.to_string(),
            state: BeadsState::Ready,
            detail: None,
            dir: Some(dir.display().to_string()),
            prefix: side.prefix,
            sync_rules: side.sync_rules,
            last_sync: side.last_sync,
        }
    }

    fn blank(&self, project_id: &str, state: BeadsState) -> BeadsStatus {
        BeadsStatus {
            project_id: project_id.to_string(),
            state,
            detail: None,
            dir: None,
            prefix: None,
            sync_rules: Vec::new(),
            last_sync: None,
        }
    }

    /// Why `bd` or `dolt` cannot run here, if so. Server mode starts a Dolt
    /// sql-server, so both are needed.
    async fn installed(&self) -> Result<(), String> {
        let bd = Command::new(&self.bd).arg("version").output().await;
        if !matches!(bd, Ok(ref o) if o.status.success()) {
            return Err(format!(
                "bd is not installed ({}); install the latest bd from https://beads.gascity.com",
                self.bd.display()
            ));
        }
        let dolt_bin = std::env::var_os("BEADS_DOLT_BIN").unwrap_or_else(|| "dolt".into());
        let dolt = Command::new(&dolt_bin).arg("version").output().await;
        if !matches!(dolt, Ok(ref o) if o.status.success()) {
            return Err(
                "dolt is not installed; Beads needs it to run the Project's database in server mode \
                 (https://docs.dolthub.com/introduction/installation)"
                    .into(),
            );
        }
        Ok(())
    }

    /// Runs `bd <args>` in `dir` and returns its stdout. JSON output is
    /// asked for with `--json` in `args`.
    async fn bd(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Result<String, BeadsError> {
        self.bd_within(BD_TIMEOUT, dir, args, env).await
    }

    async fn bd_within(
        &self,
        limit: Duration,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Result<String, BeadsError> {
        let mut cmd = Command::new(&self.bd);
        cmd.args(args)
            .current_dir(dir)
            .env("BD_NON_INTERACTIVE", "1")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if std::env::var_os("BEADS_ACTOR").is_none() {
            cmd.env("BEADS_ACTOR", "quark");
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        let shown = args.join(" ");
        let out = match tokio::time::timeout(limit, output_retrying_busy(&mut cmd)).await {
            Err(_) => {
                return Err(BeadsError::Bd {
                    args: shown,
                    message: format!("no answer in {}s", limit.as_secs()),
                })
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(BeadsError::Unavailable(format!(
                    "bd is not installed ({})",
                    self.bd.display()
                )))
            }
            Ok(Err(e)) => {
                return Err(BeadsError::Bd {
                    args: shown,
                    message: e.to_string(),
                })
            }
            Ok(Ok(out)) => out,
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let text = if err.trim().is_empty() {
                String::from_utf8_lossy(&out.stdout).into_owned()
            } else {
                err.into_owned()
            };
            return Err(BeadsError::Bd {
                args: shown,
                message: tail(&text, 600),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// `bd --json` in the Project's database, parsed.
    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        dir: &Path,
        args: &[&str],
    ) -> Result<T, BeadsError> {
        self.json_env(dir, args, &[]).await
    }

    async fn json_env<T: serde::de::DeserializeOwned>(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Result<T, BeadsError> {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.bd(dir, &all, env).await?;
        serde_json::from_str(&out).map_err(|e| BeadsError::Bd {
            args: args.join(" "),
            message: format!("unreadable output: {e}"),
        })
    }

    fn ready_dir(home: &Path, project_id: &str) -> Result<PathBuf, BeadsError> {
        let dir = dir_of(home, project_id);
        if dir.join(".beads").join("metadata.json").is_file() {
            Ok(dir)
        } else {
            Err(BeadsError::Missing)
        }
    }

    fn set_transient(&self, store: &Store, status: Option<BeadsStatus>, project_id: &str) {
        let mut t = self.transient.lock().unwrap();
        match &status {
            Some(s) => {
                t.insert(project_id.to_string(), s.clone());
            }
            None => {
                t.remove(project_id);
            }
        }
        drop(t);
        if let Some(s) = status {
            publish(store, &s);
        }
    }

    /// Creates the Project's database, or adopts the one its first repo
    /// syncs with, in the background. Returns the status to show now.
    pub async fn start_setup(
        self: &Arc<Self>,
        store: Arc<Store>,
        home: PathBuf,
        project: Project,
    ) -> BeadsStatus {
        let current = self.status(&home, &project.id).await;
        if matches!(
            current.state,
            BeadsState::Ready | BeadsState::SettingUp | BeadsState::Unavailable
        ) {
            return current;
        }
        let mut s = self.blank(&project.id, BeadsState::SettingUp);
        s.detail = Some("Creating the Beads database".into());
        self.set_transient(&store, Some(s.clone()), &project.id);
        let this = self.clone();
        tokio::spawn(async move {
            let pid = project.id.clone();
            match this.setup(&store, &home, &project).await {
                Ok(()) => {
                    this.set_transient(&store, None, &pid);
                    let ready = this.status(&home, &pid).await;
                    publish(&store, &ready);
                    changed(&store, &pid, None, "setup");
                    this.watch(store.clone(), home.clone(), pid);
                }
                Err(e) => {
                    tracing::warn!(project = %pid, error = %e, "setting up Beads failed");
                    let mut failed = this.blank(&pid, BeadsState::Failed);
                    failed.detail = Some(e.to_string());
                    this.set_transient(&store, Some(failed), &pid);
                }
            }
        });
        s
    }

    async fn setup(&self, store: &Store, home: &Path, project: &Project) -> Result<(), BeadsError> {
        self.installed().await.map_err(BeadsError::Unavailable)?;
        let dir = dir_of(home, &project.id);
        let prefix = prefix_for(&project.name);

        // A failed earlier attempt may have left a partial database.
        if dir.exists() && !dir.join(".beads").join("metadata.json").is_file() {
            std::fs::remove_dir_all(&dir).map_err(|e| BeadsError::Invalid(e.to_string()))?;
        }
        std::fs::create_dir_all(&dir).map_err(|e| BeadsError::Invalid(e.to_string()))?;
        let step = |detail: &str| {
            let mut s = self.blank(&project.id, BeadsState::SettingUp);
            s.detail = Some(detail.to_string());
            self.set_transient(store, Some(s), &project.id);
        };

        self.bd(
            &dir,
            &[
                "init",
                "--server",
                "--prefix",
                &prefix,
                "--non-interactive",
                "--skip-agents",
                "--skip-hooks",
                "--quiet",
            ],
            &[],
        )
        .await?;
        step("Turning on the events journal");
        self.bd(&dir, &["config", "set", "events-journal", "true"], &[])
            .await?;
        write_sidecar(
            &dir,
            &Sidecar {
                prefix: Some(prefix),
                ..Sidecar::default()
            },
        )
        .map_err(BeadsError::Invalid)
    }

    /// Sets up a database for every Project that has none, in the
    /// background. Called once at daemon start, so Projects made before
    /// Beads was created with them get one too.
    pub async fn setup_missing(self: &Arc<Self>, store: Arc<Store>, home: PathBuf) {
        let Ok(projects) = store.list_projects() else {
            return;
        };
        for p in projects {
            if self.status(&home, &p.id).await.state == BeadsState::Missing {
                self.start_setup(store.clone(), home.clone(), p).await;
            }
        }
    }

    /// Starts tailing the journal (and running sync rules) for every
    /// Project that has a database. Called once at daemon start.
    pub fn watch_all(self: &Arc<Self>, store: Arc<Store>, home: PathBuf) {
        let Ok(projects) = store.list_projects() else {
            return;
        };
        for p in projects {
            if Self::ready_dir(&home, &p.id).is_ok() {
                self.watch(store.clone(), home.clone(), p.id);
            }
        }
    }

    /// Starts tailing one Project's journal again (after it is unarchived),
    /// when its database is ready.
    pub fn watch_project(self: &Arc<Self>, store: Arc<Store>, home: PathBuf, project_id: &str) {
        if Self::ready_dir(&home, project_id).is_ok() {
            self.watch(store, home, project_id.to_string());
        }
    }

    /// Stops tailing the Project's journal and running its sync rules.
    pub fn unwatch(&self, project_id: &str) {
        if let Some(tasks) = self.watchers.lock().unwrap().remove(project_id) {
            tasks.iter().for_each(JoinHandle::abort);
        }
    }

    /// Removes a deleted Project's database: stops watching it, asks `bd`
    /// to stop its Dolt server, then deletes `<home>/beads/<project id>`.
    pub async fn remove(&self, home: &Path, project_id: &str) -> Result<(), BeadsError> {
        self.unwatch(project_id);
        let dir = dir_of(home, project_id);
        if !dir.exists() {
            return Ok(());
        }
        if dir.join(".beads").is_dir() {
            // Best effort: a server that is not running, or a bd without
            // `dolt stop`, leaves nothing to stop.
            if let Err(e) = self.bd(&dir, &["dolt", "stop"], &[]).await {
                tracing::debug!(project = %project_id, error = %e, "bd dolt stop");
            }
        }
        tokio::fs::remove_dir_all(&dir)
            .await
            .map_err(|e| BeadsError::Invalid(format!("removing {}: {e}", dir.display())))
    }

    /// Tails one database's journal and runs its enabled sync rules
    /// periodically,
    /// until the daemon stops.
    fn watch(self: &Arc<Self>, store: Arc<Store>, home: PathBuf, project_id: String) {
        let mut watchers = self.watchers.lock().unwrap();
        if watchers.contains_key(&project_id) {
            return;
        }
        let dir = dir_of(&home, &project_id);
        let tail = tokio::spawn(tail_journal(
            self.bd.clone(),
            dir,
            store.clone(),
            project_id.clone(),
        ));
        let this = Arc::downgrade(self);
        let (h, pid) = (home.clone(), project_id.clone());
        let sync = tokio::spawn(async move {
            loop {
                tokio::time::sleep(SYNC_INTERVAL).await;
                let Some(this) = this.upgrade() else { return };
                let rules = this.status(&h, &pid).await.sync_rules;
                // A Project on an external tracker keeps no issues here.
                let builtin = store.issue_tracking(&pid).map_or(true, |t| t.is_builtin());
                if builtin && rules.iter().any(|r| r.enabled) {
                    if let Err(e) = this.sync(&store, &h, &pid).await {
                        tracing::info!(project = %pid, error = %e, "issue sync failed");
                    }
                }
            }
        });
        watchers.insert(project_id, vec![tail, sync]);
    }

    /// Replaces the Project's sync rules. Each rule is checked first, and
    /// a rule kept from before keeps its last outcome.
    pub async fn set_sync_rules(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        rules: Vec<WriteSyncRule>,
    ) -> Result<BeadsStatus, BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        let _turn = self.syncing.lock().await;
        let mut side = read_sidecar(&dir);
        side.sync_rules = sync_rules(&side.sync_rules, rules).map_err(BeadsError::Invalid)?;
        write_sidecar(&dir, &side).map_err(BeadsError::Invalid)?;
        let status = self.status(home, project_id).await;
        publish(store, &status);
        Ok(status)
    }

    /// Runs every enabled sync rule once, pulls before pushes, and records
    /// each rule's outcome whether or not it worked. A Project without an
    /// enabled rule has nothing to sync.
    pub async fn sync(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
    ) -> Result<BeadsStatus, BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        let _turn = self.syncing.lock().await;
        let mut side = read_sidecar(&dir);
        if !side.sync_rules.iter().any(|r| r.enabled) {
            return Err(BeadsError::Invalid(
                "no sync rule is turned on; add one in the Project's settings".into(),
            ));
        }
        let mut messages = Vec::new();
        let mut ok = true;
        for rule in side.sync_rules.iter_mut().filter(|r| r.enabled) {
            let outcome = self.sync_rule(&dir, rule).await;
            ok &= outcome.is_ok();
            let message = match &outcome {
                Ok(m) => m.clone(),
                Err(e) => e.to_string(),
            };
            messages.push(format!("{}: {message}", rule.repository));
            rule.last_sync = Some(TrackerSync {
                at: crate::now_rfc3339(),
                ok: outcome.is_ok(),
                message,
            });
        }
        side.last_sync = Some(TrackerSync {
            at: crate::now_rfc3339(),
            ok,
            message: messages.join("; "),
        });
        write_sidecar(&dir, &side).map_err(BeadsError::Invalid)?;
        let status = self.status(home, project_id).await;
        publish(store, &status);
        changed(store, project_id, None, "sync");
        Ok(status)
    }

    async fn sync_rule(&self, dir: &Path, rule: &SyncRule) -> Result<String, BeadsError> {
        let SyncTracker::Github = rule.tracker;
        let token = github_token().await.map_err(|why| {
            BeadsError::Unavailable(format!(
                "no GitHub token: set GITHUB_TOKEN or sign in with `gh auth login` ({why})"
            ))
        })?;
        let (owner, repo) = rule
            .repository
            .split_once('/')
            .ok_or_else(|| BeadsError::Invalid(format!("{} is not owner/repo", rule.repository)))?;
        // bd reads the repository from its config before the environment;
        // Quark never sets it there, so each rule names its own.
        let env = [
            ("GITHUB_TOKEN", token.as_str()),
            ("GITHUB_OWNER", owner),
            ("GITHUB_REPO", repo),
        ];
        let mut said = Vec::new();
        if matches!(rule.direction, SyncDirection::Pull | SyncDirection::Both) {
            let out = self
                .bd(dir, &["github", "sync", "--pull-only"], &env)
                .await?;
            said.extend(last_line(&out));
        }
        if matches!(rule.direction, SyncDirection::Push | SyncDirection::Both) {
            let issues = self.raw_issues(dir).await?;
            let push = pushed_by(rule, &issues);
            if !push.is_empty() {
                let ids = push.join(",");
                let out = self
                    .bd(
                        dir,
                        &["github", "sync", "--push-only", "--issues", &ids],
                        &env,
                    )
                    .await?;
                said.extend(last_line(&out));
            }
        }
        Ok(if said.is_empty() {
            "nothing to sync".into()
        } else {
            said.join("; ")
        })
    }

    async fn raw_issues(&self, dir: &Path) -> Result<Vec<BdIssue>, BeadsError> {
        self.json(dir, &["list", "--all", "--include-gates", "--limit", "0"])
            .await
    }

    /// Every bead in the Project's database, highest priority first.
    pub async fn issues(&self, home: &Path, project_id: &str) -> Result<Vec<Issue>, BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        Ok(to_issues(self.raw_issues(&dir).await?))
    }

    /// One bead with its links and comments.
    pub async fn issue(
        &self,
        home: &Path,
        project_id: &str,
        id: &str,
    ) -> Result<IssueDetail, BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        let raw = self.raw_issues(&dir).await?;
        let shown: Vec<BdShown> = match self.json(&dir, &["show", "--id", id]).await {
            Ok(s) => s,
            Err(BeadsError::Bd { .. }) if !raw.iter().any(|i| i.id == id) => {
                return Err(BeadsError::NotFound(format!("no issue {id}")))
            }
            Err(e) => return Err(e),
        };
        let comments: Vec<BdComment> = self.json(&dir, &["comments", id]).await.unwrap_or_default();
        let shown = shown.into_iter().next();
        detail(raw, id, shown, comments)
    }

    /// Creates the drafted beads in one transaction. Returns the new ids by
    /// draft key.
    pub async fn create(
        &self,
        home: &Path,
        project_id: &str,
        drafts: &[DraftIssue],
        actor: Option<&str>,
    ) -> Result<BTreeMap<String, String>, BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        let plan = graph_plan(drafts)?;
        let file = tempfile::Builder::new()
            .prefix("quark-plan-")
            .suffix(".json")
            .tempfile_in(&dir)
            .map_err(|e| BeadsError::Invalid(e.to_string()))?;
        std::fs::write(file.path(), plan.to_string())
            .map_err(|e| BeadsError::Invalid(e.to_string()))?;
        let path = file.path().to_string_lossy().into_owned();
        let env: Vec<(&str, &str)> = actor.map(|a| ("BEADS_ACTOR", a)).into_iter().collect();
        let out: GraphResult = self
            .json_env(&dir, &["create", "--graph", &path], &env)
            .await?;
        Ok(out.ids)
    }

    /// The Project's memories, with where each came from when Quark
    /// accepted it.
    pub async fn memories(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
    ) -> Result<Vec<BeadsMemory>, BeadsError> {
        Self::ready_dir(home, project_id)?;
        let live = memory_book::current(store, &self.bd, home, project_id)
            .await
            .map_err(|e| BeadsError::Unavailable(e.to_string()))?;
        let book = store.memory_book(project_id).unwrap_or_default();
        let replaced = memory_book::replaced_by(&book);
        let now = time::OffsetDateTime::now_utc();
        let accepted = store
            .list_memory_proposals(project_id, Some(MemoryProposalState::Accepted))
            .unwrap_or_default();
        Ok(live
            .into_iter()
            .map(|e| {
                let details = Some(memory_book::details(&e, &replaced, now));
                let (key, value) = (e.key, e.text);
                let from = accepted
                    .iter()
                    .filter_map(|p| p.entry.as_ref())
                    .find(|e| e.beads_key.as_deref() == Some(&key));
                BeadsMemory {
                    evidence: from.map(|e| e.evidence.clone()),
                    source: from.and_then(|e| e.source),
                    accepted_at: from.and_then(|e| e.accepted_at.clone()),
                    accepted_by: from.and_then(|e| e.accepted_by.clone()),
                    key,
                    value,
                    details,
                }
            })
            .collect())
    }

    /// The Project's memories, key to text.
    pub async fn raw_memories(
        &self,
        home: &Path,
        project_id: &str,
    ) -> Result<BTreeMap<String, String>, BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        let raw: BTreeMap<String, serde_json::Value> = self.json(&dir, &["memories"]).await?;
        Ok(raw
            .into_iter()
            .filter_map(|(k, v)| Some((k, v.as_str()?.to_string())))
            .collect())
    }

    /// Commits what the database holds. With a server, `bd` leaves each
    /// write in the working set, where a push does not take it and a reset
    /// loses it. An older `bd` without the command changes nothing.
    async fn commit(&self, dir: &Path) {
        if let Err(e) = self
            .bd(dir, &["dolt", "commit", "-m", "Project memory"], &[])
            .await
        {
            tracing::debug!(error = %e, "the memories' database was not committed");
        }
    }

    /// Stores `text` under `key`, whether or not it is there.
    pub async fn put_memory(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        key: &str,
        text: &str,
    ) -> Result<(), BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        self.bd(&dir, &["remember", "--key", key, "--", text], &[])
            .await?;
        self.commit(&dir).await;
        changed(store, project_id, None, "memory");
        Ok(())
    }

    /// Every issue (with its labels, dependencies and comments) and every
    /// memory, as `bd export --include-memories` writes them to `out`: one
    /// JSON object per line, memories marked `"_type":"memory"`.
    pub async fn export_jsonl(
        &self,
        home: &Path,
        project_id: &str,
        out: &Path,
    ) -> Result<(), BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        let path = out.to_string_lossy();
        self.bd(&dir, &["export", "--include-memories", "-o", &path], &[])
            .await?;
        Ok(())
    }

    /// Upserts the issues and memories in `file`, JSONL as
    /// [`Beads::export_jsonl`] writes it, keeping their ids: what
    /// `bd import` does. An issue changed here since keeps this copy, unless
    /// `replace` takes the file's. An import that conflicts with another
    /// writer runs again: what it committed stays, and it converges.
    pub async fn import_jsonl(
        &self,
        home: &Path,
        project_id: &str,
        file: &Path,
        replace: bool,
    ) -> Result<(), BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        let path = file.to_string_lossy();
        let mut args = vec!["import", &path];
        if replace {
            args.push("--allow-stale");
        }
        let mut waits = IMPORT_RETRIES.iter();
        loop {
            match self.bd_within(IMPORT_TIMEOUT, &dir, &args, &[]).await {
                Err(BeadsError::Bd { message, .. }) if lost_to_another(&message) => {
                    let Some(wait) = waits.next() else {
                        return Err(BeadsError::Bd {
                            args: args.join(" "),
                            message,
                        });
                    };
                    tracing::info!(project = %project_id, "bd import met another writer; trying again");
                    tokio::time::sleep(*wait).await;
                }
                r => return r.map(drop),
            }
        }
    }

    /// Stores `text` as a new memory and returns its key, unique among the
    /// Project's memories and the ones in its archive, which stay as they were.
    pub async fn remember(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        text: &str,
    ) -> Result<String, BeadsError> {
        let dir = Self::ready_dir(home, project_id)?;
        let raw: BTreeMap<String, serde_json::Value> = self.json(&dir, &["memories"]).await?;
        let book = store
            .memory_book(project_id)
            .map_err(|e| BeadsError::Invalid(e.to_string()))?;
        let key = memory_key(text, |k| {
            raw.contains_key(k) || book.iter().any(|e| e.key == k)
        });
        self.bd(&dir, &["remember", "--key", &key, "--", text], &[])
            .await?;
        self.commit(&dir).await;
        changed(store, project_id, None, "memory");
        Ok(key)
    }

    /// The issue's status (`open`, `in_progress`, `closed`...).
    pub async fn issue_status(
        &self,
        home: &Path,
        project_id: &str,
        id: &str,
    ) -> Result<String, BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        let raw = self.raw_issues(&dir).await?;
        raw.into_iter()
            .find(|i| i.id == id)
            .map(|i| i.status)
            .ok_or_else(|| BeadsError::NotFound(format!("no issue {id}")))
    }

    /// The issue's children that are not closed: Beads refuses to close an
    /// issue that has any.
    pub async fn open_children(
        &self,
        home: &Path,
        project_id: &str,
        id: &str,
    ) -> Result<Vec<String>, BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        let raw = self.raw_issues(&dir).await?;
        Ok(raw
            .into_iter()
            .filter(|i| i.status != CLOSED)
            .filter(|i| {
                i.dependencies
                    .iter()
                    .any(|d| d.kind == "parent-child" && d.depends_on_id == id)
            })
            .map(|i| i.id)
            .collect())
    }

    /// Sets the issue's status: `in_progress` to claim it, `open` to give
    /// it back.
    pub async fn set_issue_status(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
        status: &str,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        self.bd(&dir, &["update", id, "--status", status], &[])
            .await?;
        changed(store, project_id, Some(id.to_string()), "update");
        Ok(())
    }

    /// Closes the issue with `reason`, because its work is done: an issue
    /// that open issues still block is closed too, since the blocker no
    /// longer holds the work back.
    pub async fn close_issue(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
        reason: &str,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        match self.bd(&dir, &["close", id, "--reason", reason], &[]).await {
            Err(BeadsError::Bd { message, .. }) if is_blocked(&message) => {
                tracing::info!(project = %project_id, issue = %id, "closing a blocked issue whose work is done");
                self.bd(&dir, &["close", id, "--force", "--reason", reason], &[])
                    .await?;
            }
            r => {
                r?;
            }
        }
        changed(store, project_id, Some(id.to_string()), "close");
        Ok(())
    }

    /// Closes an issue that now lives in another Project, whatever Beads
    /// would keep it open for here, such as a child that did not go with it.
    pub async fn close_moved(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
        reason: &str,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        self.bd(&dir, &["close", id, "--force", "--reason", reason], &[])
            .await?;
        changed(store, project_id, Some(id.to_string()), "close");
        Ok(())
    }

    /// Applies `patch` to the issue: fields first, then a comment, then
    /// closing. `actor` is who the change is recorded as.
    pub async fn update_issue(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
        patch: &IssuePatch,
        actor: Option<&str>,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        validate_patch(patch).map_err(BeadsError::Invalid)?;
        let dir = Self::ready_dir(home, project_id)?;
        let env: Vec<(&str, &str)> = actor.map(|a| ("BEADS_ACTOR", a)).into_iter().collect();
        let args = update_args(id, patch);
        if args.len() > 2 {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            self.bd(&dir, &args, &env).await?;
        }
        if let Some(text) = patch.comment.as_deref() {
            self.bd(&dir, &["comments", "add", id, "--", text.trim()], &env)
                .await?;
        }
        if let Some(reason) = patch.close.as_deref() {
            // Closing says the work is settled, so an open blocker does not
            // keep it open (as for `close_issue`).
            let reason = reason.trim();
            match self
                .bd(&dir, &["close", id, "--reason", reason], &env)
                .await
            {
                Err(BeadsError::Bd { message, .. }) if is_blocked(&message) => {
                    self.bd(&dir, &["close", id, "--force", "--reason", reason], &env)
                        .await?;
                }
                r => {
                    r?;
                }
            }
        }
        changed(store, project_id, Some(id.to_string()), "update");
        Ok(())
    }

    /// Records where the issue is mirrored or moved to (`external_ref`).
    pub async fn set_external_ref(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
        url: &str,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        let flag = format!("--external-ref={url}");
        self.bd(&dir, &["update", id, &flag], &[]).await?;
        changed(store, project_id, Some(id.to_string()), "update");
        Ok(())
    }

    /// Links the issue to `to`: it waits for `to`, `to` is its parent, or
    /// they are related.
    pub async fn link(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
        kind: IssueLinkKind,
        to: &str,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        valid_id(to)?;
        if id == to {
            return Err(BeadsError::Invalid("an issue cannot link to itself".into()));
        }
        let dir = Self::ready_dir(home, project_id)?;
        self.bd(&dir, &["dep", "add", id, to, "--type", dep_type(kind)], &[])
            .await?;
        changed(store, project_id, Some(id.to_string()), "dep_add");
        Ok(())
    }

    /// Removes the link from the issue to `to`.
    pub async fn unlink(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
        to: &str,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        valid_id(to)?;
        let dir = Self::ready_dir(home, project_id)?;
        self.bd(&dir, &["dep", "remove", id, to], &[]).await?;
        changed(store, project_id, Some(id.to_string()), "dep_remove");
        Ok(())
    }

    /// Holds `blocks` out of the ready list with a gate titled `title`,
    /// until [`Self::resolve_gate`]. Returns the gate's id.
    pub async fn gate(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        blocks: &str,
        title: &str,
        reason: &str,
    ) -> Result<String, BeadsError> {
        valid_id(blocks)?;
        let dir = Self::ready_dir(home, project_id)?;
        let (title, reason) = (format!("--title={title}"), format!("--reason={reason}"));
        let out = self
            .bd(
                &dir,
                &[
                    "gate", "create", "--blocks", blocks, &title, &reason, "--json",
                ],
                &[],
            )
            .await?;
        let id = serde_json::from_str::<serde_json::Value>(&out)
            .ok()
            .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_string))
            .ok_or_else(|| BeadsError::Bd {
                args: "gate create".into(),
                message: "no gate id in its answer".into(),
            })?;
        changed(store, project_id, Some(blocks.to_string()), "dep_add");
        Ok(id)
    }

    /// Resolves (closes) gate `id`, freeing the issue it held.
    pub async fn resolve_gate(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        id: &str,
    ) -> Result<(), BeadsError> {
        valid_id(id)?;
        let dir = Self::ready_dir(home, project_id)?;
        self.bd(&dir, &["gate", "resolve", id], &[]).await?;
        changed(store, project_id, Some(id.to_string()), "close");
        Ok(())
    }

    /// Replaces the text of the existing memory `key`.
    pub async fn revise(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        key: &str,
        text: &str,
    ) -> Result<(), BeadsError> {
        if key.is_empty()
            || key.len() > 200
            || key.starts_with('-')
            || key.chars().any(char::is_control)
        {
            return Err(BeadsError::Invalid("not a memory key".into()));
        }
        let dir = Self::ready_dir(home, project_id)?;
        let raw: BTreeMap<String, serde_json::Value> = self.json(&dir, &["memories"]).await?;
        if !raw.contains_key(key) {
            return Err(BeadsError::NotFound(format!("no memory {key}")));
        }
        self.bd(&dir, &["remember", "--key", key, "--", text], &[])
            .await?;
        self.commit(&dir).await;
        changed(store, project_id, None, "memory");
        Ok(())
    }

    pub async fn forget(
        &self,
        store: &Store,
        home: &Path,
        project_id: &str,
        key: &str,
    ) -> Result<(), BeadsError> {
        if key.is_empty()
            || key.len() > 200
            || key.starts_with('-')
            || key.chars().any(char::is_control)
        {
            return Err(BeadsError::Invalid("not a memory key".into()));
        }
        let dir = Self::ready_dir(home, project_id)?;
        let raw: BTreeMap<String, serde_json::Value> = self.json(&dir, &["memories"]).await?;
        if !raw.contains_key(key) {
            return Err(BeadsError::NotFound(format!("no memory {key}")));
        }
        self.bd(&dir, &["forget", key], &[]).await?;
        self.commit(&dir).await;
        changed(store, project_id, None, "memory");
        Ok(())
    }
}

fn publish(store: &Store, status: &BeadsStatus) {
    let payload = serde_json::to_value(status).unwrap_or_default();
    if let Err(e) = store.emit(Some(&status.project_id), EventType::BeadsStatus, payload) {
        tracing::warn!(error = %e, "recording a beads.status event failed");
    }
}

/// Tells the app the Project's memories changed.
pub fn memories_changed(store: &Store, project_id: &str) {
    changed(store, project_id, None, "memory");
}

fn changed(store: &Store, project_id: &str, issue_id: Option<String>, op: &str) {
    let payload = serde_json::to_value(BeadsChanged {
        project_id: project_id.to_string(),
        issue_id,
        op: op.to_string(),
    })
    .unwrap_or_default();
    if let Err(e) = store.emit(Some(project_id), EventType::BeadsChanged, payload) {
        tracing::warn!(error = %e, "recording a beads.changed event failed");
    }
}

/// Follows the journal and turns each burst of records into one
/// `beads.changed` event; starts again after `bd` exits.
async fn tail_journal(bd: PathBuf, dir: PathBuf, store: Arc<Store>, project_id: String) {
    let mut since: i64 = 0;
    loop {
        let child = Command::new(&bd)
            .args(["events", "tail", "--follow", "--json", "--since"])
            .arg(since.to_string())
            .current_dir(&dir)
            .env("BD_NON_INTERACTIVE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        if let Ok(mut child) = child {
            let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
            // The first records replay what happened before; they still
            // count, since the app may have missed them.
            let mut pending: Option<Burst> = None;
            loop {
                let next = if pending.is_some() {
                    match tokio::time::timeout(COALESCE, lines.next_line()).await {
                        Ok(l) => l,
                        Err(_) => {
                            flush(&store, &project_id, pending.take());
                            continue;
                        }
                    }
                } else {
                    lines.next_line().await
                };
                let Ok(Some(line)) = next else { break };
                let Ok(rec) = serde_json::from_str::<JournalRecord>(&line) else {
                    continue;
                };
                since = since.max(rec.seq);
                let burst = pending.get_or_insert_with(|| Burst {
                    issue: rec.issue_id.clone(),
                    op: rec.op.clone(),
                    one_issue: true,
                });
                burst.one_issue &= burst.issue == rec.issue_id;
                burst.op = rec.op;
            }
            flush(&store, &project_id, pending.take());
            let _ = child.kill().await;
        }
        tokio::time::sleep(RETAIL_DELAY).await;
    }
}

/// Journal records that arrived together.
struct Burst {
    issue: Option<String>,
    /// The last record's operation.
    op: String,
    /// Every record touched `issue`.
    one_issue: bool,
}

/// One event for a burst: about its issue when it touched only one, else a
/// `batch`.
fn flush(store: &Store, project_id: &str, burst: Option<Burst>) {
    match burst {
        Some(b) if b.one_issue => changed(store, project_id, b.issue, &b.op),
        Some(_) => changed(store, project_id, None, "batch"),
        None => {}
    }
}

#[derive(Debug, Deserialize)]
struct JournalRecord {
    seq: i64,
    op: String,
    issue_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphResult {
    ids: BTreeMap<String, String>,
}

/// A bead as `bd list --json` prints it.
#[derive(Debug, Clone, Deserialize)]
struct BdIssue {
    id: String,
    title: String,
    #[serde(default)]
    description: String,
    status: String,
    #[serde(default)]
    priority: u8,
    #[serde(default)]
    issue_type: String,
    #[serde(default)]
    labels: Vec<String>,
    assignee: Option<String>,
    owner: Option<String>,
    created_by: Option<String>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    closed_at: Option<String>,
    external_ref: Option<String>,
    #[serde(default)]
    dependencies: Vec<BdDep>,
}

#[derive(Debug, Clone, Deserialize)]
struct BdDep {
    depends_on_id: String,
    #[serde(rename = "type")]
    kind: String,
}

/// The fields of `bd show --json` that `bd list` leaves out.
#[derive(Debug, Clone, Default, Deserialize)]
struct BdShown {
    notes: Option<String>,
    design: Option<String>,
    acceptance_criteria: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct BdComment {
    #[serde(default)]
    author: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    created_at: String,
}

const CLOSED: &str = "closed";

/// Ids of the beads each one waits for (`blocks` dependencies).
fn blockers(i: &BdIssue) -> Vec<String> {
    i.dependencies
        .iter()
        .filter(|d| d.kind == "blocks")
        .map(|d| d.depends_on_id.clone())
        .collect()
}

fn to_issues(raw: Vec<BdIssue>) -> Vec<Issue> {
    let open: HashSet<&str> = raw
        .iter()
        .filter(|i| i.status != CLOSED)
        .map(|i| i.id.as_str())
        .collect();
    let mut out: Vec<Issue> = raw
        .iter()
        .map(|i| {
            let blocked_by = blockers(i);
            let blocked =
                i.status != CLOSED && blocked_by.iter().any(|b| open.contains(b.as_str()));
            Issue {
                id: i.id.clone(),
                title: i.title.clone(),
                description: i.description.clone(),
                status: i.status.clone(),
                priority: i.priority,
                issue_type: i.issue_type.clone(),
                labels: i.labels.clone(),
                assignee: i.assignee.clone(),
                owner: i.owner.clone(),
                created_by: i.created_by.clone(),
                created_at: i.created_at.clone(),
                updated_at: i.updated_at.clone(),
                closed_at: i.closed_at.clone(),
                external_ref: i.external_ref.clone(),
                ready: i.status == "open" && !blocked,
                blocked: blocked || i.status == "blocked",
                blocked_by,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (a.status == CLOSED)
            .cmp(&(b.status == CLOSED))
            .then(a.priority.cmp(&b.priority))
            .then(b.updated_at.cmp(&a.updated_at))
            .then(a.id.cmp(&b.id))
    });
    out
}

fn as_ref(i: &BdIssue) -> IssueRef {
    IssueRef {
        id: i.id.clone(),
        title: i.title.clone(),
        status: i.status.clone(),
        issue_type: i.issue_type.clone(),
    }
}

fn detail(
    raw: Vec<BdIssue>,
    id: &str,
    shown: Option<BdShown>,
    comments: Vec<BdComment>,
) -> Result<IssueDetail, BeadsError> {
    let by_id: HashMap<&str, &BdIssue> = raw.iter().map(|i| (i.id.as_str(), i)).collect();
    let this = *by_id
        .get(id)
        .ok_or_else(|| BeadsError::NotFound(format!("no issue {id}")))?;
    let refer = |other: &str| {
        by_id.get(other).map(|i| as_ref(i)).unwrap_or(IssueRef {
            id: other.to_string(),
            title: String::new(),
            status: String::new(),
            issue_type: String::new(),
        })
    };
    let blocked_by_issues = blockers(this).iter().map(|b| refer(b)).collect();
    let mut related_issues: Vec<RelatedIssue> = this
        .dependencies
        .iter()
        .filter(|d| d.kind != "blocks")
        .map(|d| RelatedIssue {
            issue: refer(&d.depends_on_id),
            kind: if d.kind == "parent-child" {
                "parent".into()
            } else {
                d.kind.clone()
            },
        })
        .collect();
    let mut blocks_issues = Vec::new();
    for other in &raw {
        for d in other.dependencies.iter().filter(|d| d.depends_on_id == id) {
            match d.kind.as_str() {
                "blocks" => blocks_issues.push(as_ref(other)),
                "parent-child" => related_issues.push(RelatedIssue {
                    issue: as_ref(other),
                    kind: "child".into(),
                }),
                "related" => related_issues.push(RelatedIssue {
                    issue: as_ref(other),
                    kind: "related".into(),
                }),
                _ => {}
            }
        }
    }
    let shown = shown.unwrap_or_default();
    let issue = to_issues(raw.clone())
        .into_iter()
        .find(|i| i.id == id)
        .expect("listed above");
    Ok(IssueDetail {
        issue,
        notes: shown.notes.filter(|s| !s.is_empty()),
        design: shown.design.filter(|s| !s.is_empty()),
        acceptance_criteria: shown.acceptance_criteria.filter(|s| !s.is_empty()),
        blocked_by_issues,
        blocks_issues,
        related_issues,
        comments: comments
            .into_iter()
            .map(|c| IssueComment {
                author: c.author,
                text: c.text,
                created_at: c.created_at,
            })
            .collect(),
    })
}

/// Longest title or description accepted from a draft, in bytes.
const MAX_FIELD_BYTES: usize = 64 * 1024;

/// Most beads one draft may create.
pub const MAX_DRAFT_ISSUES: usize = 50;

/// Checks drafted beads before they are stored or created.
pub fn validate_drafts(drafts: &[DraftIssue]) -> Result<(), String> {
    if drafts.len() > MAX_DRAFT_ISSUES {
        return Err(format!("at most {MAX_DRAFT_ISSUES} issues in one draft"));
    }
    let mut keys = HashSet::new();
    for d in drafts {
        if d.key.trim().is_empty() || !keys.insert(d.key.as_str()) {
            return Err(format!(
                "each draft needs its own key; {:?} is empty or repeated",
                d.key
            ));
        }
        if d.title.trim().is_empty() {
            return Err(format!("draft {} has no title", d.key));
        }
        if d.title.len() > 500 || d.description.len() > MAX_FIELD_BYTES {
            return Err(format!("draft {} is too long", d.key));
        }
        if d.priority > 4 {
            return Err(format!("draft {}: priority is 0 to 4", d.key));
        }
        if d.issue_type.trim().is_empty()
            || d.issue_type
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        {
            return Err(format!(
                "draft {}: {:?} is not an issue type",
                d.key, d.issue_type
            ));
        }
    }
    Ok(())
}

/// Beads' dependency type for a link kind.
fn dep_type(kind: IssueLinkKind) -> &'static str {
    match kind {
        IssueLinkKind::BlockedBy => "blocks",
        IssueLinkKind::Parent => "parent-child",
        IssueLinkKind::Related => "related",
    }
}

/// Statuses a patch may set; closing goes through `close`.
const PATCH_STATUSES: &[&str] = &["open", "in_progress", "blocked", "deferred"];

/// Checks a patch before any of it is written.
pub fn validate_patch(p: &IssuePatch) -> Result<(), String> {
    if p.is_empty() {
        return Err("the change is empty".into());
    }
    if let Some(t) = &p.title {
        if t.trim().is_empty() || t.len() > 500 {
            return Err("a title is 1 to 500 characters".into());
        }
    }
    if p.description
        .as_ref()
        .is_some_and(|d| d.len() > MAX_FIELD_BYTES)
        || p.comment
            .as_ref()
            .is_some_and(|c| c.len() > MAX_FIELD_BYTES)
    {
        return Err("the text is too long".into());
    }
    if p.comment.as_ref().is_some_and(|c| c.trim().is_empty()) {
        return Err("the comment is empty".into());
    }
    if p.priority.is_some_and(|n| n > 4) {
        return Err("priority is 0 to 4".into());
    }
    if let Some(s) = &p.status {
        if !PATCH_STATUSES.contains(&s.as_str()) {
            return Err(format!(
                "status is one of {}; close an issue with `close` and a reason",
                PATCH_STATUSES.join(", ")
            ));
        }
        if p.close.is_some() {
            return Err("give `status` or `close`, not both".into());
        }
    }
    if let Some(r) = &p.close {
        if r.trim().is_empty() || r.len() > 1000 {
            return Err("closing needs a reason of at most 1000 characters".into());
        }
    }
    for l in p.add_labels.iter().chain(&p.remove_labels) {
        valid_label(l)?;
    }
    Ok(())
}

/// A label `bd` takes as one value.
pub fn valid_label(l: &str) -> Result<(), String> {
    if l.trim().is_empty()
        || l.len() > 100
        || l.contains(',')
        || l.starts_with('-')
        || l.chars().any(char::is_control)
    {
        return Err(format!("{l:?} is not a label"));
    }
    Ok(())
}

/// `bd update` arguments for the patch's fields; just `update <id>` when
/// it changes none.
fn update_args(id: &str, p: &IssuePatch) -> Vec<String> {
    let mut a = vec!["update".to_string(), id.to_string()];
    // `--flag=value`, so a value starting with `-` is never read as a flag.
    let mut put = |flag: &str, v: String| a.push(format!("{flag}={v}"));
    if let Some(t) = &p.title {
        put("--title", t.trim().to_string());
    }
    if let Some(d) = &p.description {
        put("--description", d.trim().to_string());
    }
    if let Some(n) = p.priority {
        put("--priority", n.to_string());
    }
    if let Some(s) = &p.status {
        put("--status", s.clone());
    }
    for l in &p.add_labels {
        put("--add-label", l.trim().to_string());
    }
    for l in &p.remove_labels {
        put("--remove-label", l.trim().to_string());
    }
    a
}

/// `bd create --graph` input for the drafts: a draft's `blocked_by` names
/// another draft by key or an existing bead by id. Each link is an edge
/// from the blocked draft to its blocker (`to_key` for a draft, `to_id`
/// for a bead); bd 1.1 drops a per-node `deps` list without linking.
fn graph_plan(drafts: &[DraftIssue]) -> Result<serde_json::Value, BeadsError> {
    validate_drafts(drafts).map_err(BeadsError::Invalid)?;
    if drafts.is_empty() {
        return Err(BeadsError::Invalid(
            "the draft has no issues to create".into(),
        ));
    }
    let keys: HashSet<&str> = drafts.iter().map(|d| d.key.as_str()).collect();
    let nodes: Vec<serde_json::Value> = drafts
        .iter()
        .map(|d| {
            let mut node = serde_json::json!({
                "key": d.key,
                "title": d.title.trim(),
                "type": d.issue_type,
                "priority": d.priority,
                "labels": d.labels,
            });
            if !d.description.trim().is_empty() {
                node["description"] = d.description.trim().into();
            }
            node
        })
        .collect();
    let edges: Vec<serde_json::Value> = drafts
        .iter()
        .flat_map(|d| {
            let keys = &keys;
            d.blocked_by.iter().map(move |t| {
                let to = if keys.contains(t.as_str()) {
                    "to_key"
                } else {
                    "to_id"
                };
                serde_json::json!({ "from_key": d.key, to: t, "type": "blocks" })
            })
        })
        .collect();
    Ok(serde_json::json!({
        "commit_message": "quark: create issues from a New issue draft",
        "nodes": nodes,
        "edges": edges,
    }))
}

fn valid_id(id: &str) -> Result<(), BeadsError> {
    if id.is_empty()
        || id.starts_with('-')
        || id.len() > 128
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(BeadsError::NotFound(format!("no issue {id}")));
    }
    Ok(())
}

/// A memory key from the first words of `text`, made unique with a number
/// when `taken`.
pub fn memory_key(text: &str, taken: impl Fn(&str) -> bool) -> String {
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(6)
        .map(str::to_ascii_lowercase)
        .collect();
    let mut base = words.join("-");
    base.truncate(48);
    let base = base.trim_matches('-').to_string();
    let base = if base.is_empty() {
        "memory".to_string()
    } else {
        base
    };
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|k| !taken(k))
        .expect("an unused key exists")
}

/// An issue prefix from the Project's name: its first word, lower case.
pub fn prefix_for(name: &str) -> String {
    let p: String = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| !w.is_empty())
        .unwrap_or("q")
        .to_ascii_lowercase()
        .chars()
        .take(12)
        .collect();
    p
}

/// The issues `rule` pushes: those that came from its repository, and
/// those made in Beads that carry its label. Decisions, and the gates
/// holding them, stay in Quark.
fn pushed_by<'a>(rule: &SyncRule, issues: &'a [BdIssue]) -> Vec<&'a str> {
    let home = format!("https://github.com/{}/issues/", rule.repository);
    issues
        .iter()
        .filter(|i| i.issue_type != "decision" && i.issue_type != "gate")
        .filter(|i| match &i.external_ref {
            Some(r) if !r.is_empty() => r.starts_with(&home),
            _ => i.labels.iter().any(|l| l == &rule.label),
        })
        .map(|i| i.id.as_str())
        .collect()
}

/// The rule list `wanted` asks for, checked, with each kept rule's last
/// outcome carried over from `current`.
fn sync_rules(current: &[SyncRule], wanted: Vec<WriteSyncRule>) -> Result<Vec<SyncRule>, String> {
    let mut out: Vec<SyncRule> = Vec::new();
    for w in wanted {
        let repository = w.repository.trim().trim_end_matches(".git").to_string();
        let name = match repository.split_once('/') {
            Some((o, r)) if valid_part(o) && valid_part(r) => r.to_string(),
            _ => {
                return Err(format!(
                    "{:?} is not a GitHub repository as owner/repo",
                    w.repository
                ))
            }
        };
        let label = w
            .label
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| format!("repo:{name}"));
        if label.contains(',') || label.chars().any(char::is_control) {
            return Err(format!("the label {label:?} cannot hold a comma"));
        }
        if out
            .iter()
            .any(|r| r.repository.eq_ignore_ascii_case(&repository))
        {
            return Err(format!("{repository} has two rules; keep one"));
        }
        let kept = match &w.id {
            Some(id) => Some(
                current
                    .iter()
                    .find(|r| &r.id == id)
                    .ok_or_else(|| format!("no sync rule {id}"))?,
            ),
            None => None,
        };
        out.push(SyncRule {
            id: kept.map_or_else(
                || format!("sync_{}", uuid::Uuid::now_v7().simple()),
                |r| r.id.clone(),
            ),
            tracker: w.tracker,
            repository,
            direction: w.direction,
            label,
            enabled: w.enabled,
            last_sync: kept.and_then(|r| r.last_sync.clone()),
        });
    }
    Ok(out)
}

fn valid_part(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn read_sidecar(dir: &Path) -> Sidecar {
    std::fs::read_to_string(dir.join(SIDECAR))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_sidecar(dir: &Path, side: &Sidecar) -> Result<(), String> {
    let tmp = dir.join(format!("{SIDECAR}.tmp"));
    let body = serde_json::to_string_pretty(side).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir.join(SIDECAR)).map_err(|e| e.to_string())
}

/// Longest `gh auth token` may take.
const GH_TOKEN_TIMEOUT: Duration = Duration::from_secs(10);

/// `GITHUB_TOKEN`, else the token `gh` is signed in with, else why there is
/// none.
pub(crate) async fn github_token() -> Result<String, String> {
    if let Ok(t) = std::env::var("GITHUB_TOKEN") {
        if !t.trim().is_empty() {
            return Ok(t.trim().to_string());
        }
    }
    let out = quark_gh::Gh::default()
        .run(&["auth", "token"], GH_TOKEN_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.ok && !t.is_empty() {
        return Ok(t);
    }
    Err(out.help.unwrap_or_else(|| "gh is not signed in".into()))
}

fn last_line(s: &str) -> Option<String> {
    s.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(str::to_string)
}

/// Whether `bd close` refused because open issues block the issue.
fn is_blocked(message: &str) -> bool {
    message.contains("cannot close blocked issue")
}

/// The last `max` bytes of `s`, trimmed, on a character boundary.
/// Whether a write was refused only because another one landed first
/// (MySQL's 1213), so the same write can work a moment later.
fn lost_to_another(message: &str) -> bool {
    message.contains("Error 1213") || message.contains("serialization failure")
}

fn tail(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn workers_read_the_projects_memories_not_their_repos() {
        use quark_worker::ProjectMemory;
        let home = tempfile::tempdir().unwrap();
        let bd = home.path().join("bd");
        std::fs::write(
            &bd,
            "#!/bin/sh\n[ \"$*\" = \"memories --json\" ] || exit 1\n\
             case \"$BEADS_DIR\" in */beads/p1/.beads) ;; *) exit 2;; esac\n\
             echo '{\"gates\": \"Run the gates.\", \"n\": 3}'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bd, std::fs::Permissions::from_mode(0o755)).unwrap();
        let memory = WorkerMemory::new(Some(bd), home.path().to_path_buf());
        let p1 = quark_core::ProjectId::from("p1");
        // No database yet: no memories, and bd is not run.
        assert!(memory.memories(&p1).await.unwrap().is_empty());
        let beads = beads_dir(home.path(), "p1");
        std::fs::create_dir_all(&beads).unwrap();
        std::fs::write(beads.join("metadata.json"), "{}").unwrap();
        let m = memory.memories(&p1).await.unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m["gates"], "Run the gates.");
        assert!(parse_memories(b"  \n").unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_teams_workers_also_read_the_groups_memories() {
        use quark_worker::ProjectMemory;
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::store::Store::open_in_memory().unwrap());
        let project = |name: &str| {
            store
                .create_project(quark_systems::CreateProject {
                    name: name.into(),
                    goal: None,
                    workspace_path: None,
                    repos: vec![],
                    agent_config: None,
                    dispatch_preset: None,
                    delivery: None,
                })
                .unwrap()
                .id
        };
        let (office, team) = (project("Tempo"), project("Engine"));
        store.set_project_parent(&team, Some(&office)).unwrap();
        let bd = home.path().join("bd");
        std::fs::write(
            &bd,
            format!(
                "#!/bin/sh\ncase \"$BEADS_DIR\" in\n\
                 */{team}/.beads) echo '{{\"gates\": \"Team gates.\", \"engine\": \"Ours.\"}}';;\n\
                 */{office}/.beads) echo '{{\"gates\": \"Office gates.\", \"push\": \"SSH only.\"}}';;\n\
                 *) exit 2;;\nesac\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bd, std::fs::Permissions::from_mode(0o755)).unwrap();
        for id in [&office, &team] {
            let b = beads_dir(home.path(), id);
            std::fs::create_dir_all(&b).unwrap();
            std::fs::write(b.join("metadata.json"), "{}").unwrap();
        }
        let memory = WorkerMemory::new(Some(bd), home.path().to_path_buf()).with_store(store);
        let m = memory
            .memories(&quark_core::ProjectId::from(team.as_str()))
            .await
            .unwrap();
        // The team's own win; the group's fill in the rest.
        assert_eq!(m["gates"], "Team gates.");
        assert_eq!(m["engine"], "Ours.");
        assert_eq!(m["push"], "SSH only.");
        // The office reads only its own.
        let o = memory
            .memories(&quark_core::ProjectId::from(office.as_str()))
            .await
            .unwrap();
        assert_eq!(o.len(), 2);
        assert_eq!(o["gates"], "Office gates.");
    }

    #[tokio::test]
    async fn an_import_that_meets_another_writer_runs_again() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let log = home.path().join("calls");
        let bd = home.path().join("bd");
        std::fs::write(
            &bd,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 case \"$*\" in\n\
                 *busy*) [ \"$(wc -l < '{log}')\" -ge 3 ] && exit 0\n\
                 echo 'Error: import failed: commit write tx: Error 1213 (40001): serialization failure' >&2; exit 1;;\n\
                 *) echo 'Error: not JSONL' >&2; exit 1;;\n\
                 esac\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bd, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = dir_of(home.path(), "p1").join(".beads");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("metadata.json"), "{}").unwrap();
        let beads = Beads::new(Some(bd), String::new());
        let calls = || std::fs::read_to_string(&log).unwrap().lines().count();
        beads
            .import_jsonl(home.path(), "p1", Path::new("/busy.jsonl"), false)
            .await
            .unwrap();
        assert_eq!(calls(), 3);
        // Any other failure is final.
        beads
            .import_jsonl(home.path(), "p1", Path::new("/bad.jsonl"), false)
            .await
            .unwrap_err();
        assert_eq!(calls(), 4);
    }

    #[tokio::test]
    async fn closing_done_work_overrides_an_open_blocker() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let log = home.path().join("calls");
        let bd = home.path().join("bd");
        std::fs::write(
            &bd,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\n\
                 case \"$*\" in\n\
                 *--force*) exit 0;;\n\
                 'close qk-1 '*) echo 'Error: cannot close blocked issue: qk-1 is blocked by [qk-2] (use --force to override)' >&2; exit 1;;\n\
                 *) echo 'Error: no issue found' >&2; exit 1;;\n\
                 esac\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bd, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = dir_of(home.path(), "p1").join(".beads");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("metadata.json"), "{}").unwrap();
        let store = Store::open_in_memory().unwrap();
        let beads = Beads::new(Some(bd), String::new());
        beads
            .close_issue(&store, home.path(), "p1", "qk-1", "Landed in x")
            .await
            .unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                "close qk-1 --reason Landed in x",
                "close qk-1 --force --reason Landed in x"
            ]
        );
        // Any other refusal is not overridden.
        let e = beads
            .close_issue(&store, home.path(), "p1", "qk-3", "Landed in x")
            .await
            .unwrap_err();
        assert!(matches!(e, BeadsError::Bd { .. }), "{e}");
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 3);
    }

    fn bd(id: &str, status: &str, deps: &[(&str, &str)]) -> BdIssue {
        BdIssue {
            id: id.into(),
            title: format!("title {id}"),
            description: String::new(),
            status: status.into(),
            priority: 2,
            issue_type: "task".into(),
            labels: vec![],
            assignee: None,
            owner: None,
            created_by: None,
            created_at: String::new(),
            updated_at: String::new(),
            closed_at: None,
            external_ref: None,
            dependencies: deps
                .iter()
                .map(|(t, k)| BdDep {
                    depends_on_id: t.to_string(),
                    kind: k.to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn an_issue_is_blocked_only_while_a_blocker_is_open() {
        let issues = to_issues(vec![
            bd("q-1", "open", &[("q-2", "blocks"), ("q-3", "related")]),
            bd("q-2", "open", &[]),
            bd("q-3", "open", &[]),
            bd("q-4", "open", &[("q-5", "blocks")]),
            bd("q-5", "closed", &[]),
        ]);
        let get = |id: &str| issues.iter().find(|i| i.id == id).unwrap();
        assert!(get("q-1").blocked && !get("q-1").ready);
        assert_eq!(get("q-1").blocked_by, vec!["q-2"]);
        assert!(get("q-2").ready);
        assert!(get("q-4").ready && !get("q-4").blocked);
        assert!(!get("q-5").ready, "closed is never ready");
        assert_eq!(issues.last().unwrap().id, "q-5", "closed issues come last");
    }

    #[test]
    fn detail_links_both_ways() {
        let raw = vec![
            bd("q-1", "open", &[("q-2", "blocks"), ("q-3", "related")]),
            bd("q-2", "open", &[]),
            bd("q-3", "open", &[]),
            bd("q-4", "open", &[("q-2", "parent-child")]),
        ];
        let d = detail(raw, "q-2", None, vec![]).unwrap();
        assert_eq!(
            d.blocks_issues.iter().map(|i| &i.id).collect::<Vec<_>>(),
            ["q-1"]
        );
        assert_eq!(d.related_issues.len(), 1);
        assert_eq!(d.related_issues[0].kind, "child");
        assert_eq!(d.related_issues[0].issue.id, "q-4");
        let one = detail(
            vec![
                bd("q-1", "open", &[("q-2", "blocks"), ("q-3", "related")]),
                bd("q-2", "open", &[]),
            ],
            "q-1",
            None,
            vec![],
        )
        .unwrap();
        assert_eq!(one.blocked_by_issues[0].title, "title q-2");
        assert_eq!(one.related_issues[0].issue.id, "q-3");
        assert_eq!(
            one.related_issues[0].issue.title, "",
            "an unknown bead keeps its id"
        );
        assert!(matches!(
            detail(vec![], "q-9", None, vec![]),
            Err(BeadsError::NotFound(_))
        ));
    }

    fn draft(key: &str, blocked_by: &[&str]) -> DraftIssue {
        DraftIssue {
            key: key.into(),
            title: format!("Draft {key}"),
            issue_type: "bug".into(),
            priority: 1,
            labels: vec!["attention".into()],
            description: String::new(),
            blocked_by: blocked_by.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_plan_links_drafts_and_existing_beads() {
        let plan = graph_plan(&[draft("1", &[]), draft("2", &["1", "qk-41"])]).unwrap();
        let nodes = plan["nodes"].as_array().unwrap();
        assert_eq!(
            plan["edges"],
            serde_json::json!([
                {"from_key": "2", "to_key": "1", "type": "blocks"},
                {"from_key": "2", "to_id": "qk-41", "type": "blocks"},
            ])
        );
        assert!(nodes[1].get("deps").is_none());
        assert!(nodes[0].get("description").is_none());
        assert!(graph_plan(&[]).is_err());
        assert!(graph_plan(&[draft("1", &[]), draft("1", &[])]).is_err());
        let mut bad = draft("1", &[]);
        bad.issue_type = "bug; rm".into();
        assert!(graph_plan(&[bad]).is_err());
    }

    #[test]
    fn memory_keys_come_from_the_text_and_never_collide() {
        assert_eq!(
            memory_key(
                "tmux misses pane exits; `run-shell true` reaps them",
                |_| false
            ),
            "tmux-misses-pane-exits-run-shell"
        );
        assert_eq!(memory_key("!!!", |_| false), "memory");
        assert_eq!(
            memory_key("Run tests", |k| k == "run-tests" || k == "run-tests-2"),
            "run-tests-3"
        );
    }

    #[test]
    fn prefixes_come_from_the_project_name() {
        assert_eq!(prefix_for("Quark MVP"), "quark");
    }

    fn rule(repository: &str, direction: SyncDirection) -> WriteSyncRule {
        WriteSyncRule {
            id: None,
            tracker: SyncTracker::Github,
            repository: repository.into(),
            direction,
            label: None,
            enabled: true,
        }
    }

    #[test]
    fn a_rule_pushes_its_own_issues_and_never_decisions() {
        let rules = sync_rules(&[], vec![rule("o/web", SyncDirection::Both)]).unwrap();
        let r = &rules[0];
        assert_eq!(r.label, "repo:web");
        let mut from_web = bd("p-1", "open", &[]);
        from_web.external_ref = Some("https://github.com/o/web/issues/4".into());
        let mut from_api = bd("p-2", "open", &[]);
        from_api.external_ref = Some("https://github.com/o/api/issues/4".into());
        let mut labelled = bd("p-3", "open", &[]);
        labelled.labels = vec!["repo:web".into()];
        let unlabelled = bd("p-4", "open", &[]);
        let mut decision = bd("p-5", "open", &[]);
        decision.issue_type = "decision".into();
        decision.labels = vec!["repo:web".into()];
        let issues = [from_web, from_api, labelled, unlabelled, decision];
        assert_eq!(pushed_by(r, &issues), ["p-1", "p-3"]);
    }

    #[test]
    fn rules_are_checked_and_keep_their_last_outcome() {
        assert!(sync_rules(&[], vec![rule("not a repo", SyncDirection::Pull)]).is_err());
        assert!(sync_rules(
            &[],
            vec![
                rule("o/a", SyncDirection::Pull),
                rule("O/A", SyncDirection::Push)
            ]
        )
        .is_err());
        let mut first = sync_rules(&[], vec![rule("o/a.git", SyncDirection::Pull)]).unwrap();
        assert_eq!(first[0].repository, "o/a");
        first[0].last_sync = Some(TrackerSync {
            at: "t".into(),
            ok: true,
            message: "m".into(),
        });
        let mut again = rule("o/a", SyncDirection::Both);
        again.id = Some(first[0].id.clone());
        again.label = Some("web".into());
        again.enabled = false;
        let next = sync_rules(&first, vec![again]).unwrap();
        assert_eq!(next[0].id, first[0].id);
        assert_eq!(next[0].label, "web");
        assert!(!next[0].enabled);
        assert_eq!(next[0].last_sync, first[0].last_sync);
        let mut unknown = rule("o/b", SyncDirection::Pull);
        unknown.id = Some("sync_x".into());
        assert!(sync_rules(&first, vec![unknown]).is_err());
    }
}
