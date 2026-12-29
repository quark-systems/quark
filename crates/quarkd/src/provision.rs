//! Project creation (journey J2).
//!
//! `POST /v1/projects` with repos records the Project as `provisioning` and
//! runs [`provision`] in the background. The steps, in order:
//!
//! 1. clone every repo into the command-center workspace;
//! 2. seed the Project workspace from those clones (a local secondmate of the
//!    command center, ADR-6);
//! 3. write the Project repo (`project.yaml`, `dispatch.yaml`,
//!    `instructions.md`, `memory/`) and check it out inside the workspace;
//! 4. start the Project coordinator with the Project's agent config, under
//!    an account from its pool when it names one.
//!
//! Each step emits a `project.updated` event with what is happening, and is
//! recorded as an adapter call. A failure stops provisioning with status
//! `failed` and the step and error in `status_detail`; every step is safe to
//! run again, so `POST /v1/projects/{id}:provision` retries from the start.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use quark_systems::{
    CreateProject, DeliveryPolicy, DispatchPreset, Project, ProjectStatus, RepoSource,
};

use crate::accounts::{Accounts, Holder};
use crate::engine::{EngineAdapter, SourceRepo, WorkspacePlan, WorkspaceRef};
use crate::project_repo;
use crate::store::Store;

/// Where Quark keeps workspaces and Project repos under its home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub home: PathBuf,
    /// User-level memory, when it is not `<home>/memory`.
    pub user_memory: Option<PathBuf>,
}

impl Layout {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            user_memory: None,
        }
    }

    /// Keeps user-level memory in `dir` instead of `<home>/memory`.
    pub fn with_user_memory(mut self, dir: Option<PathBuf>) -> Self {
        self.user_memory = dir;
        self
    }

    /// User-level memory: entries every Project's coordinator reads,
    /// `~/.quark/memory` by default.
    pub fn user_memory(&self) -> PathBuf {
        self.user_memory
            .clone()
            .unwrap_or_else(|| self.home.join("memory"))
    }

    /// User-level settings, `~/.quark/config.yaml`.
    pub fn user_config(&self) -> PathBuf {
        self.home.join(crate::classifier::USER_FILE)
    }

    /// The command-center workspace: the clones every Project seeds from and
    /// the coordinator records.
    pub fn command_workspace(&self) -> PathBuf {
        self.home.join("workspaces/command")
    }

    pub fn workspace(&self, project_id: &str) -> PathBuf {
        self.home.join("workspaces").join(project_id)
    }

    /// The bare Project repo.
    pub fn project_repo(&self, project_id: &str) -> PathBuf {
        self.home.join("projects").join(format!("{project_id}.git"))
    }
}

const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Validate a create request and fill in defaults: repo names derived from
/// URLs, preset `defaults`, delivery `gated`. A request without repos is only
/// recorded, as before.
pub fn normalize(mut input: CreateProject) -> Result<CreateProject, String> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() {
        return Err("name must not be empty".into());
    }
    if input.repos.is_empty() {
        return Ok(input);
    }
    if input.workspace_path.is_some() {
        return Err(
            "give either repos to provision a workspace or workspace_path to attach one, not both"
                .into(),
        );
    }
    let agent = input
        .agent_config
        .as_mut()
        .ok_or("agent_config is required to provision a Project")?;
    agent.harness = agent.harness.trim().to_string();
    if !token(&agent.harness, false) {
        return Err(format!(
            "agent_config.harness {:?} must match [a-z0-9-]+",
            agent.harness
        ));
    }
    if let Some(m) = &agent.model {
        if !token(m, true) {
            return Err(format!("agent_config.model {m:?} is not a model id"));
        }
    }
    if let Some(e) = &agent.effort {
        if !EFFORTS.contains(&e.as_str()) {
            return Err(format!(
                "agent_config.effort {e:?} must be one of {}",
                EFFORTS.join(", ")
            ));
        }
    }
    let mut seen = Vec::new();
    for repo in &mut input.repos {
        *repo = normalize_repo(repo.clone(), &seen)?;
        seen.push(repo.name.clone().unwrap_or_default());
    }
    input
        .dispatch_preset
        .get_or_insert(DispatchPreset::Defaults);
    input.delivery.get_or_insert(DeliveryPolicy::Gated);
    Ok(input)
}

/// Validate one repo and fill in its name from the URL when it has none.
/// `taken` are the names already used in the Project.
pub fn normalize_repo(mut repo: RepoSource, taken: &[String]) -> Result<RepoSource, String> {
    repo.url = repo.url.trim().to_string();
    if repo.url.is_empty()
        || repo.url.starts_with('-')
        || repo
            .url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("repo url {:?} is not a clone URL", repo.url));
    }
    let name = match repo.name.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => name_from_url(&repo.url)
            .ok_or_else(|| format!("cannot derive a name from {:?}; give one", repo.url))?,
    };
    if !repo_name(&name) {
        return Err(format!(
            "repo name {name:?} must match [A-Za-z0-9._-]+ without a leading dot or dash"
        ));
    }
    if taken.contains(&name) {
        return Err(format!("repo name {name:?} is used twice"));
    }
    repo.name = Some(name);
    Ok(repo)
}

/// The last path segment of a clone URL, without `.git`.
pub fn name_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    repo_name(name).then(|| name.to_string())
}

/// The forge path (`owner/repo`, or `group/sub/repo` on GitLab) of a clone
/// URL: `https://host/owner/repo.git`, `ssh://git@host/owner/repo.git` or
/// `git@host:owner/repo.git`. `None` for a local path.
pub fn forge_path(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let rest = if let Some((_, after)) = url.split_once("://") {
        after.split_once('/')?.1
    } else if !url.starts_with('/') && !url.starts_with('.') {
        url.split_once(':')?.1
    } else {
        return None;
    };
    let path = rest.strip_suffix(".git").unwrap_or(rest).trim_matches('/');
    (path.split('/').count() >= 2 && path.split('/').all(|p| !p.is_empty()))
        .then(|| path.to_string())
}

fn repo_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with(['.', '-'])
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn token(s: &str, model: bool) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes().all(|b| {
            if model {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'+' | b'-')
            } else {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
            }
        })
}

/// Run every provisioning step for `project_id`. Never panics or returns an
/// error: the outcome is the Project's status.
pub async fn provision(
    store: Arc<Store>,
    engine: Arc<dyn EngineAdapter>,
    accounts: Arc<Accounts>,
    layout: Layout,
    defaults: Option<crate::dispatch_defaults::Source>,
    project_id: String,
) {
    let p = Provisioner {
        store,
        engine,
        accounts,
        layout,
        defaults,
        project_id,
    };
    match p.run().await {
        Ok(project) => {
            tracing::info!(project = %project.id, workspace = ?project.workspace_path, "Project ready")
        }
        Err(detail) => {
            tracing::warn!(project = %p.project_id, %detail, "Project provisioning failed");
            p.status(ProjectStatus::Failed, Some(&detail), None, None)
                .await;
        }
    }
}

struct Provisioner {
    store: Arc<Store>,
    engine: Arc<dyn EngineAdapter>,
    accounts: Arc<Accounts>,
    layout: Layout,
    /// Where a Project that starts from the default rules copies them from.
    defaults: Option<crate::dispatch_defaults::Source>,
    project_id: String,
}

impl Provisioner {
    async fn run(&self) -> Result<Project, String> {
        let project = self
            .db(|s, id| s.get_project(id))
            .await
            .map_err(|e| format!("loading the Project: {e}"))?;
        let agent = project
            .agent_config
            .clone()
            .ok_or("the Project has no agent config")?;
        let delivery = project.delivery.unwrap_or(DeliveryPolicy::Gated);
        let sources = sources(&project.repos)?;
        let command = self.layout.command_workspace();
        let root = self.layout.workspace(&project.id);
        let bare = self.layout.project_repo(&project.id);

        std::fs::create_dir_all(&command)
            .map_err(|e| format!("creating {}: {e}", command.display()))?;

        for source in &sources {
            self.step(
                &format!("Cloning {}", source.name),
                "add_source",
                self.engine.add_source(&command, source, delivery),
            )
            .await?;
        }

        let plan = WorkspacePlan {
            project_id: project.id.clone(),
            name: project.name.clone(),
            goal: project.goal.clone(),
            sources: sources.clone(),
            root: root.clone(),
            user_memory: Some(self.layout.user_memory()),
        };
        let root = self
            .step(
                "Seeding the Project workspace",
                "seed_workspace",
                self.engine.seed_workspace(&command, &plan),
            )
            .await?;

        // A Project that starts from the default rules gets its own copy,
        // with candidates from the agents set up now.
        let dispatch = match (&self.defaults, project.dispatch_preset) {
            (Some(source), None | Some(DispatchPreset::Defaults)) => Some(
                source
                    .project_copy(Some(&agent.harness))
                    .await
                    .map_err(|e| format!("copying the default dispatch rules: {e}"))?,
            ),
            _ => None,
        };
        let checkout = root.join("project");
        let (b, c, snapshot) = (bare.clone(), checkout.clone(), project.clone());
        self.step(
            "Writing the Project repo",
            "project_repo_init",
            async move {
                tokio::task::spawn_blocking(move || {
                    project_repo::init_with(&b, &c, &snapshot, dispatch.as_deref())
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())
            },
        )
        .await?;

        let ws = WorkspaceRef {
            project_id: project.id.clone(),
            root: root.clone(),
        };
        // A retry keeps the account an earlier attempt chose.
        let lease = self
            .accounts
            .lease(&Holder::Coordinator(project.id.clone()), &agent)
            .await
            .map_err(|e| format!("Choosing the coordinator's account: {e}"))?;
        let mut account_env = self
            .accounts
            .coordinator_env(lease.map(|l| l.env).unwrap_or_default())
            .await
            .map_err(|e| format!("Choosing the coordinator's account: {e}"))?;
        account_env.push(crate::beads::agent_env(&self.layout.home, &project.id));
        account_env.extend(crate::credentials::git_env(&self.store, &project.id));
        account_env.extend(crate::cloud_credentials::env_for(&project.id));
        self.step(
            "Starting the coordinator",
            "start_coordinator",
            self.engine
                .start_coordinator(&command, &ws, &agent, &account_env, false),
        )
        .await?;
        crate::generation_recorder::record_coordinator(
            self.store.clone(),
            project.id.clone(),
            quark_systems::GenerationCause::Spawn,
            None,
            true,
            false,
            Some(agent.harness.clone()),
            agent.model.clone(),
        )
        .await;

        Ok(self
            .status(ProjectStatus::Ready, None, Some(&root), Some(&bare))
            .await
            .ok_or("could not record the ready Project")?)
    }

    /// Announce `label`, run `fut`, record it as adapter call `operation`, and
    /// turn a failure into `"<label>: <error>"`.
    async fn step<T, E: std::fmt::Display>(
        &self,
        label: &str,
        operation: &'static str,
        fut: impl std::future::Future<Output = Result<T, E>>,
    ) -> Result<T, String> {
        self.status(ProjectStatus::Provisioning, Some(label), None, None)
            .await;
        let started = Instant::now();
        let res = fut.await;
        let elapsed = started.elapsed().as_millis() as u64;
        let detail = res.as_ref().err().map(|e| e.to_string());
        let (store, id) = (self.store.clone(), self.project_id.clone());
        let d = detail.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store.record_adapter_call(Some(&id), operation, d.is_none(), elapsed, d.as_deref())
        })
        .await;
        res.map_err(|e| with_hint(format!("{label}: {e}")))
    }

    async fn status(
        &self,
        status: ProjectStatus,
        detail: Option<&str>,
        workspace: Option<&Path>,
        repo: Option<&Path>,
    ) -> Option<Project> {
        let detail = detail.map(str::to_string);
        let workspace = workspace.map(|p| p.to_string_lossy().into_owned());
        let repo = repo.map(|p| p.to_string_lossy().into_owned());
        let res = self
            .db(move |s, id| {
                s.set_project_status(
                    id,
                    status,
                    detail.as_deref(),
                    workspace.as_deref(),
                    repo.as_deref(),
                )
            })
            .await;
        match res {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::error!(project = %self.project_id, error = %e, "could not record Project status");
                None
            }
        }
    }

    async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Store, &str) -> crate::store::Result<T> + Send + 'static,
    ) -> crate::store::Result<T> {
        let (store, id) = (self.store.clone(), self.project_id.clone());
        tokio::task::spawn_blocking(move || f(&store, &id))
            .await
            .expect("store task panicked")
    }
}

pub(crate) fn sources(repos: &[RepoSource]) -> Result<Vec<SourceRepo>, String> {
    repos
        .iter()
        .map(|r| {
            Ok(SourceRepo {
                name: r
                    .name
                    .clone()
                    .ok_or_else(|| format!("repo {} has no name", r.url))?,
                url: r.url.clone(),
            })
        })
        .collect()
}

/// A failure people can fix themselves gets a pointer to where: ssh failing
/// on a host key or a missing key is the Setup screen's SSH to GitHub check.
fn with_hint(detail: String) -> String {
    let ssh = [
        "Host key verification failed",
        "Permission denied (publickey)",
    ];
    if ssh.iter().any(|s| detail.contains(s)) {
        format!("{detail} (Setup's \"SSH to GitHub\" check can fix this)")
    } else {
        detail
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn forge_paths_of_clone_urls() {
        use super::forge_path;
        assert_eq!(
            forge_path("https://github.com/o/r.git").as_deref(),
            Some("o/r")
        );
        assert_eq!(forge_path("https://github.com/o/r").as_deref(), Some("o/r"));
        assert_eq!(forge_path("git@github.com:o/r.git").as_deref(), Some("o/r"));
        assert_eq!(
            forge_path("ssh://git@github.com/o/r.git").as_deref(),
            Some("o/r")
        );
        assert_eq!(
            forge_path("https://gitlab.com/g/s/r.git").as_deref(),
            Some("g/s/r")
        );
        assert_eq!(forge_path("/srv/local.git"), None);
        assert_eq!(forge_path("https://github.com/r"), None);
    }

    #[test]
    fn ssh_failures_point_at_setup() {
        let hk = with_hint(
            "Cloning q: engine command failed: git clone: Host key verification failed.".into(),
        );
        assert!(hk.ends_with("(Setup's \"SSH to GitHub\" check can fix this)"));
        let other = "Cloning r: engine command failed: could not resolve host";
        assert_eq!(with_hint(other.into()), other);
    }
    use super::*;
    use quark_systems::AgentConfig;

    fn example_agent() -> AgentConfig {
        AgentConfig {
            harness: "claude-code".into(),
            model: None,
            effort: None,
            pool: None,
        }
    }

    fn create(repos: &[(&str, Option<&str>)]) -> CreateProject {
        CreateProject {
            name: " Quark ".into(),
            goal: None,
            workspace_path: None,
            repos: repos
                .iter()
                .map(|(u, n)| RepoSource {
                    url: u.to_string(),
                    name: n.map(str::to_string),
                })
                .collect(),
            agent_config: Some(example_agent()),
            dispatch_preset: None,
            delivery: None,
        }
    }

    #[test]
    fn derives_names_and_defaults() {
        let n = normalize(create(&[
            ("https://github.com/quark-systems/quark.git", None),
            ("git@github.com:quark-systems/firstmate.git", None),
            ("/srv/repos/tool/", Some("tooling")),
        ]))
        .unwrap();
        let names: Vec<_> = n.repos.iter().map(|r| r.name.clone().unwrap()).collect();
        assert_eq!(names, ["quark", "firstmate", "tooling"]);
        assert_eq!(n.name, "Quark");
        assert_eq!(n.dispatch_preset, Some(DispatchPreset::Defaults));
        assert_eq!(n.delivery, Some(DeliveryPolicy::Gated));
    }

    #[test]
    fn refuses_bad_requests() {
        assert!(normalize(create(&[("https://h/a.git", None), ("https://g/a", None)])).is_err());
        assert!(normalize(create(&[("-oProxy", None)])).is_err());
        assert!(normalize(create(&[("https://h/r", Some(".x"))])).is_err());
        let mut c = create(&[("https://h/r", None)]);
        c.agent_config = None;
        assert!(normalize(c).is_err());
        let mut c = create(&[("https://h/r", None)]);
        c.workspace_path = Some("/w".into());
        assert!(normalize(c).is_err());
        let mut c = create(&[("https://h/r", None)]);
        c.agent_config.as_mut().unwrap().effort = Some("ultra".into());
        assert!(normalize(c).is_err());
        let mut c = create(&[("https://h/r", None)]);
        c.agent_config.as_mut().unwrap().harness = "Claude Code".into();
        assert!(normalize(c).is_err());
        // Without repos the request is only recorded.
        assert!(normalize(create(&[])).is_ok());
    }
}
