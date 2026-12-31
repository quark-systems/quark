//! Native Project setup and coordinator start, for the native engine.
//!
//! [`ProjectSetup`] creates a Project workspace and runs its coordinator
//! with no firstmate home:
//!
//! - **Adding a repo** clones it into the command-center workspace, at
//!   `<command>/repos/<name>`, the copy every Project seeds from.
//! - **Seeding** claims the Project workspace for its Project
//!   (`.quark/workspace.json`) and clones each source into
//!   `<workspace>/repos/<name>`, from the command center's copy when there
//!   is one, with `origin` pointing at the source URL.
//! - **Starting the coordinator** builds its layered prompt (the built-in
//!   prompt, the Project's persona, the Project and code repo instructions,
//!   memory) into `.quark/coordinator.md`, points the harness at the
//!   coordinator's MCP route and turn-end hook
//!   ([`crate::coordinator_http::install`]), and starts the harness in
//!   a window of quarkd's tmux server, named `coordinator-<Project id>` and
//!   run in the workspace. The prompt reaches the agent as its system prompt.
//!   With `resume`, the agent continues its latest conversation in the
//!   workspace.
//! - **Coordinator terminals** come from one record per started
//!   coordinator in `<command>/coordinators/`, so the app's coordinator
//!   terminal and chat, and coordinator recovery, find each window after a
//!   daemon restart.
//!
//! Every step is safe to run again: a clone already there is checked, not
//! repeated, and a coordinator whose window is up is not started twice.
//!
//! Claude Code, Codex and Pi coordinators are started (see
//! [`crate::coordinator_http::Wiring`] for how each is wired); another
//! harness is refused.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use quark_core::harness::HarnessManifest;
use quark_harness::{LaunchVars, ManifestRegistry};
use quark_systems::AgentConfig;
use quark_transcript::{locate, SessionFormat, SessionRoots};
use serde::{Deserialize, Serialize};

use super::{EngineError, SourceRepo, WorkspacePlan, WorkspaceRef};
use crate::coordinator_http::{
    codex_overrides, install, CoordinatorUrls, Tokens, Wiring, BOB_MODE, BOB_PROMPT,
    COORDINATOR_HARNESSES, KIRO_AGENT, PI_EXTENSION,
};
use crate::project_repo::github_repo;
use crate::provision::Layout;
use crate::sessions::{SessionError, Sessions, WindowSpec};

/// Where code repos are cloned, in the command center and in each Project
/// workspace.
pub const REPOS_DIR: &str = "repos";
/// Quark's own files inside a Project workspace.
pub const STATE_DIR: &str = ".quark";
/// The claim on a Project workspace, inside [`STATE_DIR`].
const WORKSPACE_FILE: &str = "workspace.json";
/// The coordinator's rendered prompt, inside [`STATE_DIR`].
pub const PROMPT_FILE: &str = "coordinator.md";
/// The layered prompt alone, as the running coordinator was launched with
/// it, inside [`STATE_DIR`]: [`PROMPT_FILE`] adds Codex's and Pi's memories
/// and the last switch's handoff, which the layered prompt never has.
pub const LAUNCHED_PROMPT_FILE: &str = "coordinator.launched.md";
/// One record per started coordinator, in the command-center workspace.
const RECORDS_DIR: &str = "coordinators";
/// A coordinator's window is this prefix and its Project id.
pub const WINDOW_PREFIX: &str = "coordinator-";
/// The coordinator's prompt as Codex takes it, a `-c` override, inside
/// [`STATE_DIR`].
const CODEX_PROMPT_FILE: &str = "coordinator.codex";
/// The default coordinator harness.
pub const COORDINATOR_HARNESS: &str = "claude-code";
/// Most bytes of prompt passed as the system prompt: one argument must stay
/// under the kernel's 128 KiB limit.
const MAX_SYSTEM_PROMPT: usize = 100 * 1024;
/// Account variables carried into the coordinator's window: those of the
/// harnesses it runs on.
pub const ACCOUNT_ENVS: &[&str] = &["CLAUDE_CONFIG_DIR", "CODEX_HOME", "PI_CODING_AGENT_DIR"];
/// The variable naming the Project to the coordinator.
const PROJECT_ENV: &str = "QUARK_PROJECT";

/// The claim written into a seeded workspace.
#[derive(Debug, Serialize, Deserialize)]
struct Claim {
    project_id: String,
}

/// A started coordinator, as recorded in the command center.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordinatorRecord {
    pub project_id: String,
    /// The tmux `session:window` target it runs in.
    pub target: String,
    pub workspace: PathBuf,
    pub harness: String,
}

/// Creates Project workspaces and starts their coordinators natively.
pub struct ProjectSetup {
    sessions: Sessions,
    layout: Layout,
    manifests: Arc<ManifestRegistry>,
    tokens: Tokens,
    base_url: String,
    roots: SessionRoots,
    /// The home directory whose default Claude Code config the coordinator
    /// uses when its account names none ([`quark_harness::prepare_folder`]).
    agent_home: Option<PathBuf>,
    /// The memories a Codex or Pi coordinator's prompt carries.
    memory: Option<Arc<dyn quark_worker::ProjectMemory>>,
    /// Coordinator starts take turns, so two never race for one window.
    starts: tokio::sync::Mutex<()>,
}

impl ProjectSetup {
    /// `base_url` is quarkd's own address, for the coordinator's MCP route
    /// and turn-end hook. Harness manifests come from `<home>/harnesses`
    /// over the built-ins.
    pub fn new(sessions: Sessions, layout: Layout, base_url: impl Into<String>) -> Self {
        let (manifests, _) = ManifestRegistry::load(&layout.home.join("harnesses"));
        Self {
            sessions,
            tokens: Tokens::new(&layout.home),
            layout,
            manifests: Arc::new(manifests),
            base_url: base_url.into(),
            roots: SessionRoots::from_env(),
            agent_home: std::env::var_os("HOME").map(PathBuf::from),
            memory: None,
            starts: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_manifests(mut self, manifests: Arc<ManifestRegistry>) -> Self {
        self.manifests = manifests;
        self
    }

    /// Where coordinator conversations are looked for, before `resume`.
    pub fn with_roots(mut self, roots: SessionRoots) -> Self {
        self.roots = roots;
        self
    }

    /// Bob's database, where its conversations are: `~/.bob/db/bob.db`.
    fn bob_db(&self) -> PathBuf {
        self.agent_home
            .as_deref()
            .map(|h| h.join(".bob").join("db").join("bob.db"))
            .unwrap_or_default()
    }

    pub fn with_agent_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.agent_home = Some(home.into());
        self
    }

    /// Where the memories come from that a coordinator without a
    /// session-start hook gets in its prompt.
    pub fn with_memory(mut self, memory: Arc<dyn quark_worker::ProjectMemory>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Clone `source` into the command center. Idempotent for the same name
    /// and URL; another URL under the same name is refused.
    pub async fn add_source(&self, command: &Path, source: &SourceRepo) -> Result<(), EngineError> {
        check_name(&source.name)?;
        let dest = command.join(REPOS_DIR).join(&source.name);
        if dest.join(".git").exists() {
            return check_origin(&dest, source).await;
        }
        clone(&source.url, &dest, upstream(&source.url).await.as_deref()).await
    }

    /// Claim `plan.root` for the Project and clone every source into it.
    pub async fn seed_workspace(
        &self,
        command: &Path,
        plan: &WorkspacePlan,
    ) -> Result<PathBuf, EngineError> {
        check_id(&plan.project_id)?;
        for source in &plan.sources {
            check_name(&source.name)?;
        }
        claim(&plan.root, &plan.project_id)?;
        for source in &plan.sources {
            let dest = plan.root.join(REPOS_DIR).join(&source.name);
            if dest.join(".git").exists() {
                check_origin(&dest, source).await?;
                continue;
            }
            let local = command.join(REPOS_DIR).join(&source.name);
            let upstream = upstream(&source.url).await;
            if local.join(".git").exists() {
                let origin = upstream.as_deref().unwrap_or(&source.url);
                clone(local.as_os_str(), &dest, Some(origin)).await?;
            } else {
                clone(&source.url, &dest, upstream.as_deref()).await?;
            }
        }
        Ok(plan.root.clone())
    }

    /// Start the Project's coordinator with `agent` under `account_env`,
    /// continuing its latest conversation with `resume`. A coordinator whose
    /// window is up is left alone.
    pub async fn start_coordinator(
        &self,
        command: &Path,
        ws: &WorkspaceRef,
        agent: &AgentConfig,
        account_env: &[(String, String)],
        resume: bool,
    ) -> Result<(), EngineError> {
        check_id(&ws.project_id)?;
        let (manifest, wiring) = self.manifest(agent)?;
        if !ws.root.is_dir() {
            return Err(EngineError::WorkspaceNotFound(ws.root.clone()));
        }
        let _turn = self.starts.lock().await;
        let window = format!("{WINDOW_PREFIX}{}", ws.project_id);
        let record = |target: String| CoordinatorRecord {
            project_id: ws.project_id.clone(),
            target,
            workspace: ws.root.clone(),
            harness: manifest.id.clone(),
        };
        if let Some(target) = self.running(&window).await? {
            // Started before (a provisioning retry): keep it, and its record.
            return write_record(command, &record(target));
        }
        let roots = roots_for(&self.roots, account_env);
        let format = SessionFormat::for_harness(&manifest.id).unwrap_or(SessionFormat::Claude);
        let log = match wiring {
            Wiring::Bob => None,
            _ => locate(format, &ws.root, &roots),
        };
        let earlier = match wiring {
            // Bob keeps its conversations in its database, not a log file.
            Wiring::Bob => quark_dispatch::local::bob::has_task(&self.bob_db(), &ws.root, None),
            _ => log.is_some(),
        };
        if let (true, Wiring::Kiro, Some(log), Some(model)) =
            (resume, wiring, &log, launch_model(manifest, agent))
        {
            // A refusal moves a Kiro conversation to a fallback model for
            // good, and a resume stays on it whatever `--model` says: the
            // coordinator would run on the fallback after every relaunch.
            match quark_transcript::set_session_model(log, &model) {
                Ok(false) => {}
                Ok(true) => tracing::info!(
                    project = %ws.project_id, %model,
                    "put the Kiro session back on the coordinator's chosen model"
                ),
                Err(e) => tracing::warn!(
                    project = %ws.project_id, error = %e,
                    "could not put the Kiro session back on the chosen model; the coordinator may resume on another"
                ),
            }
        }
        if resume && !earlier {
            return Err(EngineError::Invalid(format!(
                "the coordinator of {} has no earlier conversation to resume",
                ws.project_id
            )));
        }
        // A first run in a new workspace would open on Claude Code's trust
        // question, where Enter means "No, exit".
        let mut env = launch_env(
            manifest,
            account_env,
            &crate::agent_sidecar::deployment_env().get(),
            &ws.project_id,
        );
        if wiring == Wiring::Antigravity {
            // Tells this start from the last in the hooks' calls.
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            env.push((crate::coordinator_agy::LAUNCH_ENV.into(), nanos.to_string()));
        }
        // One-time agreements a person gave (IBM Bob's license).
        let mut prepared = manifest.clone();
        quark_harness::consents::Consents::load(&quark_harness::consents::path(&self.layout.home))
            .apply(&mut prepared);
        if let Err(e) = quark_harness::prepare_folder(
            &prepared,
            &ws.root,
            &env.iter().cloned().collect(),
            self.agent_home.as_deref(),
        ) {
            tracing::warn!(project = %ws.project_id, error = %e, "could not pre-trust the coordinator's workspace");
        }
        let prompt_file = self.write_prompt(ws, wiring).await?;
        let token = self.tokens.get_or_create(&ws.project_id)?;
        let urls = CoordinatorUrls::new(&self.base_url, &ws.project_id, &token);
        install(&manifest.id, &ws.root, &urls)?;
        let spec = WindowSpec {
            name: window,
            argv: launch_argv(
                manifest,
                wiring,
                agent,
                &ws.root,
                &prompt_file,
                &urls,
                resume,
                &env,
            )?,
            cwd: Some(ws.root.clone()),
            // The tmux server may be an earlier quarkd's, with its variables.
            env: quark_gh::shim::inherited().into_iter().chain(env).collect(),
        };
        let target = self
            .sessions
            .start_window(&spec)
            .await
            .map_err(session_error)?;
        quark_telemetry::capture(quark_telemetry::events::coordinator_started(
            &ws.project_id,
            &manifest.id,
            resume && earlier,
        ));
        write_record(command, &record(target))
    }

    /// Each started coordinator's window target, by Project id.
    pub fn coordinator_terminals(
        &self,
        command: &Path,
    ) -> Result<HashMap<String, String>, EngineError> {
        Ok(read_records(command)?
            .into_iter()
            .map(|r| (r.project_id, r.target))
            .collect())
    }

    /// Drop the record of a deleted Project's coordinator.
    pub fn forget_coordinator(&self, command: &Path, project_id: &str) -> Result<(), EngineError> {
        check_id(project_id)?;
        let path = command.join(RECORDS_DIR).join(format!("{project_id}.json"));
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn manifest(&self, agent: &AgentConfig) -> Result<(&HarnessManifest, Wiring), EngineError> {
        let m = self.manifests.resolve(&agent.harness).ok_or_else(|| {
            EngineError::Invalid(format!("no harness {} is known", agent.harness))
        })?;
        match Wiring::for_harness(&m.id) {
            Some(w) => Ok((m, w)),
            None => Err(EngineError::Invalid(format!(
                "the native coordinator runs on {} only so far \
                 (its tools and turn-end hook are wired for them alone), not {}",
                COORDINATOR_HARNESSES.join(", "),
                m.id
            ))),
        }
    }

    /// The target of `window` when the server has it.
    async fn running(&self, window: &str) -> Result<Option<String>, EngineError> {
        let server = self.sessions.server().map_err(session_error)?;
        let panes = server
            .list_panes()
            .await
            .map_err(|e| EngineError::Command(e.to_string()))?;
        Ok(panes
            .into_iter()
            .map(|p| p.target)
            .find(|t| t.split_once(':').is_some_and(|(_, w)| w == window)))
    }

    /// The Project's memory for a prompt file; `None` when it has none or it
    /// cannot be read now.
    async fn prompt_memory(&self, project: &str) -> Option<String> {
        let memory = self.memory.as_ref()?;
        let pid = quark_core::ProjectId::from(project);
        match memory.relevant(&pid, "", usize::MAX).await {
            Ok(m) => Some(crate::coordinator_http::session_memory(
                &m,
                crate::coordinator_http::MAX_PROMPT_MEMORY_BYTES,
            ))
            .filter(|t| !t.is_empty()),
            Err(e) => {
                tracing::warn!(%project, error = %e, "the coordinator starts without its memories");
                None
            }
        }
    }

    /// Render the coordinator's layered prompt into the workspace.
    async fn write_prompt(
        &self,
        ws: &WorkspaceRef,
        wiring: Wiring,
    ) -> Result<PathBuf, EngineError> {
        let (layout, pid, root) = (self.layout.clone(), ws.project_id.clone(), ws.root.clone());
        // Claude Code and Bob prime themselves from their session-start
        // hook; Codex and Pi have none, and Kiro does not run its again on
        // resume, so their prompt carries the memories as of launch.
        let memories = match wiring {
            Wiring::Claude | Wiring::Bob => None,
            Wiring::Codex | Wiring::Pi | Wiring::Kiro | Wiring::Antigravity => {
                self.prompt_memory(&pid).await
            }
        };
        tokio::task::spawn_blocking(move || {
            let (prompt, _) = crate::native_coordinator::build_prompt(&layout, &pid, &root)
                .map_err(|e| EngineError::Invalid(format!("the coordinator's prompt: {e}")))?;
            let mut text = prompt_text(&prompt);
            write_atomic(
                &root.join(STATE_DIR).join(LAUNCHED_PROMPT_FILE),
                text.as_bytes(),
            )?;
            if let Some(m) = memories {
                text = format!("{}\n\n{}", text.trim_end(), m);
            }
            // The last switch's handoff, until the next one replaces it.
            let handoff = root.join(STATE_DIR).join(crate::switch::HANDOFF_FILE);
            if let Ok(h) = std::fs::read_to_string(&handoff) {
                text = format!("{}\n\n{}", text.trim_end(), h.trim());
            }
            let path = root.join(STATE_DIR).join(PROMPT_FILE);
            write_atomic(&path, text.as_bytes())?;
            if wiring == Wiring::Bob {
                // Bob reads it as its coordinator mode's rules.
                let bob = root.join(BOB_PROMPT);
                write_atomic(&bob, text.as_bytes())?;
                return Ok(bob);
            }
            if wiring != Wiring::Codex {
                return Ok(path);
            }
            // Codex's `developer_instructions` is added beside its own
            // instructions, as Claude Code's appended system prompt is. A
            // JSON string is a TOML basic string.
            let codex = root.join(STATE_DIR).join(CODEX_PROMPT_FILE);
            let arg = format!("developer_instructions={}", serde_json::Value::from(text));
            write_atomic(&codex, arg.as_bytes())?;
            Ok(codex)
        })
        .await
        .map_err(|e| EngineError::Command(e.to_string()))?
    }
}

/// The harness's own command for `agent`, run through `sh` so the prompt
/// is read from `prompt_file` as the system prompt: a tmux command is too
/// small to carry it. Claude Code and Pi append it to their system prompt
/// (`--append-system-prompt`); Codex reads a `-c developer_instructions`
/// override from it. Codex and Pi also get their wiring to `urls` here.
/// Bob has no system-prompt flag: it runs in its coordinator mode, whose
/// rules are the prompt file, so it is started directly; so is Kiro CLI,
/// whose coordinator agent reads the prompt file. `env` is the
/// window's environment, for the manifest's `{env:NAME}` options.
#[allow(clippy::too_many_arguments)]
fn launch_argv(
    m: &HarnessManifest,
    wiring: Wiring,
    agent: &AgentConfig,
    root: &Path,
    prompt_file: &Path,
    urls: &CoordinatorUrls,
    resume: bool,
    env: &[(String, String)],
) -> Result<Vec<String>, EngineError> {
    if let Some(effort) = &agent.effort {
        if !m.efforts.iter().any(|e| e == effort) {
            return Err(EngineError::Invalid(format!(
                "harness {} has no effort {effort}",
                m.id
            )));
        }
    }
    let vars = LaunchVars {
        model: launch_model(m, agent),
        effort: agent.effort.clone(),
        prompt: None,
        prompt_file: None,
        cwd: Some(root.to_string_lossy().into_owned()),
        worker_dir: None,
        agent_session: None,
        env: env.iter().cloned().collect(),
    };
    if wiring == Wiring::Bob {
        let mut argv = quark_harness::argv(m, &vars);
        // A worker's turn cap would end a coordinator that runs for weeks.
        if let Some(i) = argv.iter().position(|a| a == "--max-turns") {
            argv.drain(i..(i + 2).min(argv.len()));
        }
        argv.push("--mode".into());
        argv.push(BOB_MODE.into());
        if resume {
            argv.extend(m.launch.resume.iter().cloned());
        }
        return Ok(argv);
    }
    if wiring == Wiring::Antigravity {
        // The worker's launch less its prompt: `--dangerously-skip-permissions`
        // stays, so the coordinator runs commands and Quark's tools without
        // asking, as a worker does. agy's folder-trust question is answered
        // from the manifest's dialogs (`coordinator_prompt`), and the prompt
        // itself is added by the workspace's `PreInvocation` hook
        // (`coordinator_agy`).
        let mut argv = quark_harness::argv(m, &vars);
        if resume {
            argv.extend(m.launch.resume.iter().cloned());
        }
        return Ok(argv);
    }
    if wiring == Wiring::Kiro {
        // `--trust-all-tools` stays: the coordinator runs commands without
        // asking, as a worker does. Its confirmation and Kiro's folder-trust
        // question are answered from the manifest's dialogs
        // (`coordinator_prompt`).
        let mut argv = quark_harness::argv(m, &vars);
        argv.push("--agent".into());
        argv.push(KIRO_AGENT.into());
        if resume {
            argv.extend(m.launch.resume.iter().cloned());
        }
        return Ok(argv);
    }
    let flag = match wiring {
        Wiring::Claude | Wiring::Pi => "--append-system-prompt",
        Wiring::Codex => "-c",
        Wiring::Bob | Wiring::Kiro | Wiring::Antigravity => unreachable!("started above"),
    };
    let mut argv = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!(r#"p=$1; shift; exec "$@" {flag} "$(cat "$p")""#),
        "quark-coordinator".to_string(),
        prompt_file.to_string_lossy().into_owned(),
    ];
    let mut harness = quark_harness::argv(m, &vars);
    match wiring {
        Wiring::Claude => {
            if resume {
                harness.extend(m.launch.resume.iter().cloned());
            }
        }
        // `codex resume --last` continues the newest conversation in the
        // working directory, and takes the same options as `codex`.
        Wiring::Codex => {
            if resume {
                harness.splice(1..1, ["resume".to_string(), "--last".to_string()]);
            }
            harness.extend(codex_overrides(urls));
            // Codex asks whether to trust a folder it has not seen, even
            // with approvals bypassed; the coordinator's workspace is
            // Quark's own. An override, so `~/.codex` is left alone.
            let mut trusted = vec![root.to_path_buf()];
            if let Ok(real) = root.canonicalize() {
                if real != root {
                    trusted.push(real);
                }
            }
            let table: Vec<String> = trusted
                .iter()
                .map(|p| {
                    format!(
                        "{} = {{ trust_level = \"trusted\" }}",
                        serde_json::Value::from(p.to_string_lossy().into_owned())
                    )
                })
                .collect();
            harness.push("-c".into());
            harness.push(format!("projects={{ {} }}", table.join(", ")));
        }
        // `--continue` continues the newest session for the directory.
        Wiring::Pi => {
            harness.push("-e".into());
            harness.push(root.join(PI_EXTENSION).to_string_lossy().into_owned());
            if resume {
                harness.push("--continue".into());
            }
        }
        Wiring::Bob | Wiring::Kiro | Wiring::Antigravity => unreachable!("started above"),
    }
    argv.extend(harness);
    Ok(argv)
}

/// The model the launch names: the agent's, or the harness's default, unless
/// the harness picks its own.
fn launch_model(m: &HarnessManifest, agent: &AgentConfig) -> Option<String> {
    match m.models.selection.as_str() {
        "automatic" | "none" => None,
        _ => agent.model.clone().or_else(|| m.models.default.clone()),
    }
}

/// The coordinator's environment: the harness's own, the deployment's
/// ([`crate::agent_sidecar`]), then the account's, and its Project, each over
/// the one before, as a worker's (`quark_supervisor::launch::plan`).
fn launch_env(
    m: &HarnessManifest,
    account_env: &[(String, String)],
    deployment_env: &BTreeMap<String, String>,
    project: &str,
) -> Vec<(String, String)> {
    let mut env: BTreeMap<String, String> = m.launch.env.clone();
    env.extend(deployment_env.clone());
    env.extend(account_env.iter().cloned());
    env.insert(PROJECT_ENV.into(), project.into());
    env.into_iter().collect()
}

/// `roots`, with the account's config directory first when the account
/// names one.
fn roots_for(roots: &SessionRoots, account_env: &[(String, String)]) -> SessionRoots {
    let mut roots = roots.clone();
    for (key, dir) in account_env {
        let list = match key.as_str() {
            "CLAUDE_CONFIG_DIR" => &mut roots.claude,
            "CODEX_HOME" => &mut roots.codex,
            "PI_CODING_AGENT_DIR" => &mut roots.pi,
            _ => continue,
        };
        list.insert(0, PathBuf::from(dir));
    }
    roots
}

/// `prompt` as a coordinator is launched with it, which is also what
/// [`LAUNCHED_PROMPT_FILE`] holds for the one that is running.
pub fn prompt_text(prompt: &quark_coordinator::LayeredPrompt) -> String {
    fit(prompt.render(), MAX_SYSTEM_PROMPT)
}

/// `text` cut at `max` bytes on a character boundary, with a note.
fn fit(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let note = "\n\n(The prompt was cut here to fit.)\n";
    let mut end = max - note.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{note}", &text[..end])
}

fn session_error(e: SessionError) -> EngineError {
    EngineError::Command(format!("terminal sessions: {e}"))
}

/// Repo names are path components: `[A-Za-z0-9._-]+`, without a leading
/// dot or dash.
fn check_name(name: &str) -> Result<(), EngineError> {
    let ok = !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(EngineError::Invalid(format!("repo name {name:?}")))
    }
}

/// Project ids name files and tmux windows: `[A-Za-z0-9_-]+`.
fn check_id(id: &str) -> Result<(), EngineError> {
    let ok = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(EngineError::Invalid(format!("Project id {id:?}")))
    }
}

/// Claim `root` for `project_id`. It must not exist yet, be empty, or be
/// claimed by the same Project already.
fn claim(root: &Path, project_id: &str) -> Result<(), EngineError> {
    let file = root.join(STATE_DIR).join(WORKSPACE_FILE);
    match std::fs::read(&file) {
        Ok(bytes) => {
            let claim: Claim = serde_json::from_slice(&bytes)
                .map_err(|e| EngineError::Parse(format!("{}: {e}", file.display())))?;
            if claim.project_id == project_id {
                return Ok(());
            }
            return Err(EngineError::Invalid(format!(
                "{} is the workspace of Project {}",
                root.display(),
                claim.project_id
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if root.exists() && std::fs::read_dir(root)?.next().is_some() {
        return Err(EngineError::Invalid(format!(
            "{} already exists and is not a Quark workspace",
            root.display()
        )));
    }
    write_claim(&file, project_id)
}

/// Claim `root`, a workspace firstmate made and [`crate::firstmate::workspace`]
/// emptied of firstmate, for `project_id`. A claim already there is kept.
pub(crate) fn adopt(root: &Path, project_id: &str) -> Result<(), EngineError> {
    check_id(project_id)?;
    let file = root.join(STATE_DIR).join(WORKSPACE_FILE);
    if file.exists() {
        return Ok(());
    }
    write_claim(&file, project_id)
}

fn write_claim(file: &Path, project_id: &str) -> Result<(), EngineError> {
    let claim = Claim {
        project_id: project_id.to_string(),
    };
    let bytes = serde_json::to_vec_pretty(&claim).map_err(|e| EngineError::Parse(e.to_string()))?;
    write_atomic(file, &bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("quark-tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_record(command: &Path, record: &CoordinatorRecord) -> Result<(), EngineError> {
    let path = command
        .join(RECORDS_DIR)
        .join(format!("{}.json", record.project_id));
    let bytes = serde_json::to_vec_pretty(record).map_err(|e| EngineError::Parse(e.to_string()))?;
    if std::fs::read(&path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    write_atomic(&path, &bytes)
}

/// Every coordinator record in the command center. An unreadable record is
/// skipped, so one bad file does not hide the others.
fn read_records(command: &Path) -> Result<Vec<CoordinatorRecord>, EngineError> {
    let dir = command.join(RECORDS_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut records = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }
        match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
        {
            Ok(r) => records.push(r),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "coordinator record skipped")
            }
        }
    }
    records.sort_by(|a: &CoordinatorRecord, b| a.project_id.cmp(&b.project_id));
    Ok(records)
}

async fn git<S: AsRef<OsStr>>(dir: Option<&Path>, args: &[S]) -> Result<String, EngineError> {
    let mut cmd = tokio::process::Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    let out = cmd
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let what: Vec<_> = args
        .iter()
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect();
    Err(EngineError::Command(format!(
        "git {}: {}",
        what.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

/// Clone `from` into `dest` through a temporary sibling, so a failed clone
/// leaves nothing behind for the retry. With `origin`, the clone's `origin`
/// is set to it.
async fn clone(
    from: impl AsRef<OsStr>,
    dest: &Path,
    origin: Option<&str>,
) -> Result<(), EngineError> {
    let parent = dest
        .parent()
        .ok_or_else(|| EngineError::Invalid(format!("{} has no parent", dest.display())))?;
    std::fs::create_dir_all(parent)?;
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let tmp = parent.join(format!(".{name}.cloning"));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    let args = [
        OsStr::new("clone"),
        OsStr::new("--quiet"),
        OsStr::new("--"),
        from.as_ref(),
        tmp.as_os_str(),
    ];
    if let Err(e) = git(None, &args).await {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Some(url) = origin {
        git(Some(&tmp), &["remote", "set-url", "origin", url]).await?;
    }
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

/// The `origin` of a source that is a local checkout: what merges land on,
/// where the checkout's own branches only move when someone pulls.
async fn upstream(url: &str) -> Option<String> {
    let dir = Path::new(url);
    if !dir.is_dir() {
        return None;
    }
    git(Some(dir), &["remote", "get-url", "origin"]).await.ok()
}

/// Whether two clone URLs are of one repo: the same text, or one GitHub repo
/// over SSH or HTTPS. Elsewhere ports and case may tell repos apart.
fn same_repo(a: &str, b: &str) -> bool {
    a == b
        || match (github_repo(a), github_repo(b)) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
            _ => false,
        }
}

/// A clone already at `dest` must be of `source`. On a Cluster git is told
/// to reach GitHub over HTTPS (`url.….insteadOf`), and then answers an SSH
/// origin as an HTTPS one.
async fn check_origin(dest: &Path, source: &SourceRepo) -> Result<(), EngineError> {
    let origin = git(Some(dest), &["remote", "get-url", "origin"]).await?;
    if same_repo(&origin, &source.url)
        || upstream(&source.url)
            .await
            .is_some_and(|u| same_repo(&origin, &u))
    {
        Ok(())
    } else {
        Err(EngineError::Invalid(format!(
            "repo {} is already cloned from {origin}, not {}",
            source.name, source.url
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::store::Store;

    fn run(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// A repo with one commit and an `AGENTS.md`, to clone from.
    fn upstream(dir: &Path, name: &str) -> String {
        let repo = dir.join("upstream").join(name);
        std::fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "--quiet", "-b", "main"]);
        std::fs::write(
            repo.join("AGENTS.md"),
            format!("Work on {name} carefully.\n"),
        )
        .unwrap();
        run(&repo, &["add", "."]);
        run(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "--quiet",
                "-m",
                "init",
            ],
        );
        repo.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_local_checkout_clones_with_its_own_origin() {
        let dir = tempfile::tempdir().unwrap();
        let quark = upstream(dir.path(), "quark");
        let checkout = dir.path().join("checkout");
        run(
            dir.path(),
            &["clone", "--quiet", &quark, checkout.to_str().unwrap()],
        );
        let url = "git@github.com:acme/quark.git";
        run(&checkout, &["remote", "set-url", "origin", url]);

        let setup = setup(dir.path(), Sessions::disabled("no tmux in this test"));
        let command = dir.path().join("command");
        let source = source("quark", checkout.to_str().unwrap());
        setup.add_source(&command, &source).await.unwrap();
        let cloned = command.join("repos/quark");
        let origin = git(Some(&cloned), &["remote", "get-url", "origin"]);
        assert_eq!(origin.await.unwrap(), url);
        // Adding it again finds the same clone.
        setup.add_source(&command, &source).await.unwrap();
    }

    /// Two Projects share a repo by its SSH URL, where git answers origins
    /// over HTTPS, as on a Cluster.
    #[tokio::test]
    async fn a_clone_is_known_by_its_repo_not_its_url() {
        let dir = tempfile::tempdir().unwrap();
        let quark = upstream(dir.path(), "quark");
        let setup = setup(dir.path(), Sessions::disabled("no tmux in this test"));
        let command = dir.path().join("command");
        let cloned = command.join("repos/quark");
        setup
            .add_source(&command, &source("quark", &quark))
            .await
            .unwrap();
        run(
            &cloned,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:acme/quark.git",
            ],
        );
        run(
            &cloned,
            &[
                "config",
                "url.https://github.com/.insteadOf",
                "git@github.com:",
            ],
        );
        let origin = git(Some(&cloned), &["remote", "get-url", "origin"]);
        assert_eq!(origin.await.unwrap(), "https://github.com/acme/quark.git");
        for url in [
            "git@github.com:acme/quark.git",
            "ssh://git@github.com/acme/quark",
            "https://github.com/Acme/quark.git",
        ] {
            setup
                .add_source(&command, &source("quark", url))
                .await
                .unwrap();
        }
        let other = source("quark", "git@github.com:else/quark.git");
        let err = setup.add_source(&command, &other).await.unwrap_err();
        assert!(matches!(err, EngineError::Invalid(_)), "{err}");

        // Another server's ports and case may tell repos apart.
        for (a, b) in [
            (
                "https://git.example:8443/a/b",
                "https://git.example:9443/a/b",
            ),
            ("ssh://git@git.example/a/App", "ssh://git@git.example/a/app"),
        ] {
            assert!(!same_repo(a, b), "{a} {b}");
        }
    }

    fn source(name: &str, url: &str) -> SourceRepo {
        SourceRepo {
            name: name.into(),
            url: url.into(),
        }
    }

    fn setup(dir: &Path, sessions: Sessions) -> ProjectSetup {
        ProjectSetup::new(
            sessions,
            Layout::new(dir.join("home")),
            "http://127.0.0.1:7777",
        )
        .with_roots(SessionRoots {
            claude: vec![dir.join("claude")],
            ..Default::default()
        })
        .with_agent_home(dir.join("agent-home"))
    }

    fn agent(harness: &str) -> AgentConfig {
        AgentConfig {
            harness: harness.into(),
            model: Some("opus".into()),
            effort: Some("high".into()),
            pool: None,
        }
    }

    fn tmux_installed() -> bool {
        std::process::Command::new("tmux")
            .arg("-V")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[tokio::test]
    async fn adds_and_seeds_repos_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let setup = setup(dir.path(), Sessions::disabled("no tmux in this test"));
        let command = dir.path().join("command");
        let quark = upstream(dir.path(), "quark");
        let tools = upstream(dir.path(), "tools");

        setup
            .add_source(&command, &source("quark", &quark))
            .await
            .unwrap();
        assert!(command.join("repos/quark/AGENTS.md").is_file());
        setup
            .add_source(&command, &source("quark", &quark))
            .await
            .unwrap();
        let err = setup
            .add_source(&command, &source("quark", &tools))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Invalid(_)), "{err}");
        assert!(setup
            .add_source(&command, &source("../x", &quark))
            .await
            .is_err());

        let root = dir.path().join("workspaces/p1");
        let plan = WorkspacePlan {
            project_id: "p1".into(),
            name: "P".into(),
            goal: None,
            // `tools` was never added: it is cloned from its URL.
            sources: vec![source("quark", &quark), source("tools", &tools)],
            root: root.clone(),
            user_memory: None,
        };
        assert_eq!(setup.seed_workspace(&command, &plan).await.unwrap(), root);
        for name in ["quark", "tools"] {
            assert!(root.join("repos").join(name).join("AGENTS.md").is_file());
        }
        // Seeded from the command center's copy, but its origin is the URL.
        let origin = git(
            Some(&root.join("repos/quark")),
            &["remote", "get-url", "origin"],
        )
        .await
        .unwrap();
        assert_eq!(origin, quark);
        assert!(!root.join("projects").exists() && !root.join("data").exists());

        // Again for the same Project; refused for another, or a foreign dir.
        assert_eq!(setup.seed_workspace(&command, &plan).await.unwrap(), root);
        let other = WorkspacePlan {
            project_id: "p2".into(),
            ..plan.clone()
        };
        assert!(setup.seed_workspace(&command, &other).await.is_err());
        let foreign = dir.path().join("foreign");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("x"), "x").unwrap();
        let foreign_plan = WorkspacePlan {
            root: foreign,
            ..plan
        };
        assert!(setup.seed_workspace(&command, &foreign_plan).await.is_err());
    }

    #[tokio::test]
    async fn refuses_coordinators_it_cannot_wire() {
        let dir = tempfile::tempdir().unwrap();
        let setup = setup(dir.path(), Sessions::disabled("no tmux in this test"));
        let command = dir.path().join("command");
        let ws = WorkspaceRef {
            project_id: "p1".into(),
            root: dir.path().join("ws"),
        };
        std::fs::create_dir_all(&ws.root).unwrap();
        for harness in ["gemini", "nope"] {
            let err = setup
                .start_coordinator(&command, &ws, &agent(harness), &[], false)
                .await
                .unwrap_err();
            assert!(matches!(err, EngineError::Invalid(_)), "{err}");
        }
        let missing = WorkspaceRef {
            root: dir.path().join("missing"),
            ..ws
        };
        let err = setup
            .start_coordinator(&command, &missing, &agent("claude"), &[], false)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::WorkspaceNotFound(_)), "{err}");
        assert!(setup.coordinator_terminals(&command).unwrap().is_empty());
    }

    fn urls() -> CoordinatorUrls {
        CoordinatorUrls::new("http://127.0.0.1:7777", "p1", "tok")
    }

    #[test]
    fn launches_through_sh_with_the_prompt_file() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get(COORDINATOR_HARNESS).unwrap();
        let argv = launch_argv(
            m,
            Wiring::Claude,
            &agent("claude-code"),
            Path::new("/w"),
            Path::new("/w/.quark/coordinator.md"),
            &urls(),
            true,
            &[],
        )
        .unwrap();
        assert!(argv[2].ends_with(r#""$@" --append-system-prompt "$(cat "$p")""#));
        assert_eq!(&argv[..2], ["/bin/sh", "-c"]);
        assert_eq!(argv[4], "/w/.quark/coordinator.md");
        assert_eq!(
            &argv[5..],
            [
                "claude",
                "--dangerously-skip-permissions",
                "--model",
                "opus",
                "--effort",
                "high",
                "--continue"
            ]
        );
        let mut bad = agent("claude-code");
        bad.effort = Some("ultra".into());
        assert!(launch_argv(
            m,
            Wiring::Claude,
            &bad,
            Path::new("/w"),
            Path::new("/p"),
            &urls(),
            false,
            &[]
        )
        .is_err());

        let account = [("CLAUDE_CONFIG_DIR".into(), "/a".into())];
        let env = launch_env(m, &account, &BTreeMap::new(), "p1");
        assert!(env.contains(&("CLAUDE_CONFIG_DIR".into(), "/a".into())));
        assert!(env.contains(&(PROJECT_ENV.into(), "p1".into())));
        // The deployment's variables reach the coordinator, under its
        // account's and its Project; none set changes nothing.
        let deployment = BTreeMap::from([
            (
                "SIDECAR_URL".to_string(),
                "http://127.0.0.1:4141".to_string(),
            ),
            ("CLAUDE_CONFIG_DIR".to_string(), "/deploy".to_string()),
            (PROJECT_ENV.to_string(), "other".to_string()),
        ]);
        let with = launch_env(m, &account, &deployment, "p1");
        assert!(with.contains(&("SIDECAR_URL".into(), "http://127.0.0.1:4141".into())));
        assert!(with.contains(&("CLAUDE_CONFIG_DIR".into(), "/a".into())));
        assert!(with.contains(&(PROJECT_ENV.into(), "p1".into())));
        assert_eq!(
            with.into_iter()
                .filter(|(k, _)| k != "SIDECAR_URL")
                .collect::<Vec<_>>(),
            env
        );

        let cut = fit("é".repeat(100), 60);
        assert!(cut.len() <= 60 && cut.ends_with("fit.)\n"));
    }

    #[test]
    fn launches_codex_with_its_wiring_on_the_command_line() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("codex").unwrap();
        let mut a = agent("codex");
        a.model = Some("gpt-5.5".into());
        let p = Path::new("/w/.quark/coordinator.codex");
        let argv = launch_argv(
            m,
            Wiring::Codex,
            &a,
            Path::new("/w"),
            p,
            &urls(),
            false,
            &[],
        )
        .unwrap();
        assert!(argv[2].ends_with(r#""$@" -c "$(cat "$p")""#));
        assert_eq!(argv[4], "/w/.quark/coordinator.codex");
        assert_eq!(
            &argv[5..11],
            [
                "codex",
                "--dangerously-bypass-approvals-and-sandbox",
                "-c",
                r#"projects={ "/w" = { trust_level = "trusted" } }"#,
                "--model",
                "gpt-5.5"
            ]
        );
        let rest = argv[11..].join(" ");
        assert!(rest.contains(r#"model_reasoning_effort="high""#), "{rest}");
        assert!(
            rest.contains(r#"mcp_servers.quark-coordinator.url="http://127.0.0.1:7777/v1/coordinator/p1/tok/mcp""#),
            "{rest}"
        );
        let notify = argv.iter().find(|a| a.starts_with("notify=")).unwrap();
        let program: Vec<String> = serde_json::from_str(&notify["notify=".len()..]).unwrap();
        assert_eq!(&program[..2], ["/bin/sh", "-c"]);
        assert!(program[2].contains("/v1/coordinator/p1/tok/hooks/turn_end"));
        assert!(
            rest.contains(r#"projects={ "/w" = { trust_level = "trusted" } }"#),
            "{rest}"
        );
        // The prompt never holds a placeholder Codex would read as one.
        assert!(!argv.iter().any(|a| a.contains("{prompt}")));

        let resumed =
            launch_argv(m, Wiring::Codex, &a, Path::new("/w"), p, &urls(), true, &[]).unwrap();
        assert_eq!(&resumed[5..8], ["codex", "resume", "--last"]);
    }

    #[test]
    fn launches_bob_in_its_coordinator_mode() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("bob").unwrap();
        let mut a = agent("bob");
        // Bob picks its own model and has no effort setting.
        a.effort = None;
        let p = Path::new("/w/.bob/rules-quark-coordinator/coordinator.md");
        let env = [("BOB_TEAM_ID".to_string(), "team-1".to_string())];
        let argv =
            launch_argv(m, Wiring::Bob, &a, Path::new("/w"), p, &urls(), false, &env).unwrap();
        assert_eq!(
            argv,
            [
                "bob",
                "chat",
                "--auto-approve",
                "--trust",
                "--team-id",
                "team-1",
                "--mode",
                BOB_MODE
            ]
        );
        let resumed =
            launch_argv(m, Wiring::Bob, &a, Path::new("/w"), p, &urls(), true, &[]).unwrap();
        assert_eq!(
            resumed,
            [
                "bob",
                "chat",
                "--auto-approve",
                "--trust",
                "--mode",
                BOB_MODE,
                "--resume",
                "latest"
            ]
        );
    }

    #[test]
    fn launches_kiro_as_its_coordinator_agent() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("kiro").unwrap();
        let mut a = agent("kiro");
        a.model = Some("claude-sonnet-5.5".into());
        let p = Path::new("/w/.quark/coordinator.md");
        let argv =
            launch_argv(m, Wiring::Kiro, &a, Path::new("/w"), p, &urls(), false, &[]).unwrap();
        assert_eq!(
            argv,
            [
                "kiro-cli",
                "chat",
                "--v3",
                "--trust-all-tools",
                "--model",
                "claude-sonnet-5.5",
                "--effort",
                "high",
                "--agent",
                KIRO_AGENT
            ]
        );
        let resumed =
            launch_argv(m, Wiring::Kiro, &a, Path::new("/w"), p, &urls(), true, &[]).unwrap();
        assert_eq!(&resumed[8..], ["--agent", KIRO_AGENT, "--resume"]);
    }

    #[test]
    fn launches_agy_without_a_prompt_flag() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("antigravity").unwrap();
        let mut a = agent("antigravity");
        a.model = Some("gemini-4-neon-high".into());
        a.effort = Some("high".into());
        let p = Path::new("/w/.quark/coordinator.md");
        let argv = launch_argv(
            m,
            Wiring::Antigravity,
            &a,
            Path::new("/w"),
            p,
            &urls(),
            false,
            &[],
        )
        .unwrap();
        assert_eq!(
            argv,
            [
                "agy",
                "--dangerously-skip-permissions",
                "--model",
                "gemini-4-neon-high",
                "--effort",
                "high"
            ]
        );
        let resumed = launch_argv(
            m,
            Wiring::Antigravity,
            &a,
            Path::new("/w"),
            p,
            &urls(),
            true,
            &[],
        )
        .unwrap();
        assert_eq!(resumed.last().unwrap(), "--continue");
        // A worker gets its brief in the flag's own argument.
        let vars = LaunchVars {
            prompt: Some("-do it".into()),
            ..Default::default()
        };
        assert_eq!(
            quark_harness::argv(m, &vars),
            [
                "agy",
                "--dangerously-skip-permissions",
                "--prompt-interactive=-do it"
            ]
        );
    }

    #[test]
    fn launches_pi_with_its_extension() {
        let reg = ManifestRegistry::builtin();
        let m = reg.get("pi").unwrap();
        let mut a = agent("pi");
        a.model = Some("anthropic/claude-opus-5-5".into());
        let p = Path::new("/w/.quark/coordinator.md");
        let argv = launch_argv(m, Wiring::Pi, &a, Path::new("/w"), p, &urls(), false, &[]).unwrap();
        assert!(argv[2].ends_with(r#""$@" --append-system-prompt "$(cat "$p")""#));
        assert_eq!(
            &argv[5..],
            [
                "pi",
                "--model",
                "anthropic/claude-opus-5-5",
                "--thinking",
                "high",
                "-e",
                "/w/.quark/pi/quark-coordinator.ts"
            ]
        );
        let resumed =
            launch_argv(m, Wiring::Pi, &a, Path::new("/w"), p, &urls(), true, &[]).unwrap();
        assert_eq!(resumed.last().unwrap(), "--continue");
    }

    #[test]
    fn writes_the_codex_prompt_as_a_toml_override() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(ws.join("project")).unwrap();
        std::fs::write(
            ws.join("project/instructions.md"),
            "Say \"hi\"\\ then\nstop.\n",
        )
        .unwrap();
        let setup = setup(dir.path(), Sessions::disabled("no tmux in this test"));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let wref = WorkspaceRef {
            project_id: "p1".into(),
            root: ws.clone(),
        };
        let path = rt
            .block_on(setup.write_prompt(&wref, Wiring::Codex))
            .unwrap();
        assert_eq!(path, ws.join(".quark/coordinator.codex"));
        let arg = std::fs::read_to_string(&path).unwrap();
        let value: toml::Value = toml::from_str(&arg).unwrap();
        let text = value["developer_instructions"].as_str().unwrap();
        let md = std::fs::read_to_string(ws.join(".quark/coordinator.md")).unwrap();
        assert_eq!(text, md);
        assert!(text.contains("Say \"hi\"\\ then\nstop."));
    }

    #[test]
    fn codex_and_pi_prompts_carry_the_beads_memories() {
        struct Fixed;
        #[async_trait::async_trait]
        impl quark_worker::ProjectMemory for Fixed {
            async fn memories(
                &self,
                p: &quark_core::ProjectId,
            ) -> quark_core::Result<std::collections::BTreeMap<String, String>> {
                assert_eq!(p.as_str(), "p1");
                Ok([("gates".to_string(), "Run the gates.".to_string())].into())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join("project")).unwrap();
        let setup = setup(dir.path(), Sessions::disabled("no tmux in this test"))
            .with_memory(Arc::new(Fixed));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let wref = WorkspaceRef {
            project_id: "p1".into(),
            root: ws.clone(),
        };
        let md = || std::fs::read_to_string(ws.join(".quark/coordinator.md")).unwrap();
        let want = "- `gates`: Run the gates.";
        for wiring in [Wiring::Codex, Wiring::Pi, Wiring::Kiro] {
            rt.block_on(setup.write_prompt(&wref, wiring)).unwrap();
            assert!(md().contains(want), "{wiring:?}: {}", md());
        }
        // Claude Code primes itself from its session-start hook.
        rt.block_on(setup.write_prompt(&wref, Wiring::Claude))
            .unwrap();
        assert!(!md().contains(want));
        // So does Bob, which reads the prompt as its coordinator mode's rules.
        let bob = rt.block_on(setup.write_prompt(&wref, Wiring::Bob)).unwrap();
        assert_eq!(bob, ws.join(BOB_PROMPT));
        assert_eq!(std::fs::read_to_string(&bob).unwrap(), md());
        assert!(!md().contains(want));
    }

    /// A Claude Code stand-in that records its arguments, then waits.
    fn fake_claude(dir: &Path) -> Arc<ManifestRegistry> {
        let script = dir.join("fake-claude");
        let out = dir.join("args");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n--\\n' \"$a\"; done >> '{0}'\necho QUARK-FAKE-END >> '{0}'\nexec sleep 600\n",
                out.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut m = (**ManifestRegistry::builtin()
            .get(COORDINATOR_HARNESS)
            .unwrap())
        .clone();
        m.launch.argv = vec![script.to_string_lossy().into_owned()];
        Arc::new(ManifestRegistry::with([m]))
    }

    async fn args(dir: &Path, count: usize) -> String {
        for _ in 0..100 {
            let text = std::fs::read_to_string(dir.join("args")).unwrap_or_default();
            if text.matches("QUARK-FAKE-END\n").count() >= count {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the coordinator never started");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn starts_records_and_resumes_the_coordinator() {
        if !tmux_installed() {
            eprintln!("tmux is not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let sessions = Sessions::new("tmux", dir.path().join("run"), store).unwrap();
        let server = sessions.server().unwrap().clone();
        let setup = setup(dir.path(), sessions).with_manifests(fake_claude(dir.path()));
        let command = dir.path().join("command");
        let ws = WorkspaceRef {
            project_id: "p1".into(),
            root: dir.path().join("ws"),
        };
        std::fs::create_dir_all(ws.root.join("project")).unwrap();
        std::fs::write(ws.root.join("project/instructions.md"), "Ship small PRs.\n").unwrap();
        std::fs::create_dir_all(ws.root.join("repos/quark/.git")).unwrap();
        std::fs::write(ws.root.join("repos/quark/AGENTS.md"), "Run cargo test.\n").unwrap();

        // Nothing to resume yet.
        assert!(setup
            .start_coordinator(&command, &ws, &agent("claude"), &[], true)
            .await
            .is_err());

        let env = [("BEADS_X".to_string(), "1".to_string())];
        setup
            .start_coordinator(&command, &ws, &agent("claude"), &env, false)
            .await
            .unwrap();
        let first = args(dir.path(), 1).await;
        for want in ["--model\n--\nopus", "Ship small PRs.", "Run cargo test."] {
            assert!(first.contains(want), "{want} missing from {first}");
        }
        assert!(!first.contains("--continue"));
        let prompt = std::fs::read_to_string(ws.root.join(".quark/coordinator.md")).unwrap();
        assert!(prompt.contains("Run cargo test."));
        let mcp = std::fs::read_to_string(ws.root.join(".mcp.json")).unwrap();
        assert!(mcp.contains("/v1/coordinator/p1/"), "{mcp}");
        let terminals = setup.coordinator_terminals(&command).unwrap();
        assert_eq!(
            terminals.get("p1").map(String::as_str),
            Some("quark:coordinator-p1")
        );

        // Running already: not started twice.
        setup
            .start_coordinator(&command, &ws, &agent("claude"), &env, false)
            .await
            .unwrap();
        let windows = |panes: Vec<crate::sessions::PaneInfo>| {
            panes
                .into_iter()
                .filter(|p| p.target == "quark:coordinator-p1")
                .count()
        };
        assert_eq!(windows(server.list_panes().await.unwrap()), 1);

        // Its window gone and a conversation logged, it resumes.
        server
            .run(&["kill-window", "-t", "quark:coordinator-p1"])
            .await
            .unwrap();
        let slug: String = ws
            .root
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let logs = dir.path().join("claude/projects").join(slug);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("s.jsonl"), "{}\n").unwrap();
        setup
            .start_coordinator(&command, &ws, &agent("claude"), &env, true)
            .await
            .unwrap();
        let second = args(dir.path(), 2).await;
        let resumed = &second[first.len()..];
        assert!(resumed.contains("\n--\n--continue\n--\n"), "{resumed}");
        assert_eq!(windows(server.list_panes().await.unwrap()), 1);
        server.kill().await;
    }
}
