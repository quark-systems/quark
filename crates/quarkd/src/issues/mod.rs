//! A Project's issues, through one provider whichever tracker holds them.
//!
//! A Project keeps its issues in one place: its Beads database
//! ([`Builtin`]) or, later, one external tracker (GitHub Issues, then Jira,
//! then Linear). Everything in Quark that reads or writes issues (the
//! `/v1` issue routes, the coordinator's issue tools, task issues, New
//! issue drafts) goes through [`IssueProvider`], so a Project can move to
//! an external tracker without any of them changing. Decisions and
//! memories stay in Beads in every mode. Design:
//! `plans/external-issue-tracking.md`.
//!
//! Every write carries its [`Authorship`]: the accountable person and the
//! agent that made it, the way commits carry the Project's owner with the
//! agent as co-author.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use quark_systems::{
    DraftIssue, Issue, IssueDetail, IssueLinkKind, IssuePatch, IssueProviderKind, IssueTracking,
    NewIssue,
};

pub mod decided;
pub mod github;
pub mod jira;
pub mod labels;
pub mod linear;
pub mod migrate;
pub mod trust;

use crate::beads::{Beads, BeadsError};
use crate::credentials::Credentials;
use crate::store::Store;

/// Why an issue read or write failed.
#[derive(Debug, thiserror::Error)]
pub enum IssueError {
    /// The Project has nowhere to keep issues yet (no Beads database).
    #[error("{0}")]
    Missing(String),
    /// The tracker cannot be reached or used from here.
    #[error("{0}")]
    Unavailable(String),
    /// The tracker refused or failed the request.
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
}

impl From<crate::store::StoreError> for IssueError {
    fn from(e: crate::store::StoreError) -> Self {
        IssueError::Failed(e.to_string())
    }
}

impl From<BeadsError> for IssueError {
    fn from(e: BeadsError) -> Self {
        let message = e.to_string();
        match e {
            BeadsError::Missing => IssueError::Missing(message),
            BeadsError::Unavailable(_) => IssueError::Unavailable(message),
            BeadsError::Bd { .. } => IssueError::Failed(message),
            BeadsError::NotFound(_) => IssueError::NotFound(message),
            BeadsError::Invalid(_) => IssueError::Invalid(message),
        }
    }
}

/// Who a write is recorded as: the accountable person, and the agent that
/// made it when an agent did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Authorship {
    /// The person accountable for the write: the Project's owner, or the
    /// person who asked. `None` leaves it to the tracker's credential.
    pub human: Option<String>,
    /// The agent that made the write, e.g. `Quark coordinator (claude-code,
    /// claude-opus-5-5)`. `None` when a person wrote it in the app.
    pub agent: Option<String>,
}

impl Authorship {
    /// A person writing in the app.
    pub fn person(human: Option<String>) -> Self {
        Self { human, agent: None }
    }

    /// The trailer Quark ends an agent's text with, like a commit's
    /// co-author line. `None` when no agent wrote it.
    pub fn footer(&self) -> Option<String> {
        let agent = self.agent.as_deref()?;
        Some(match self.human.as_deref() {
            Some(h) => format!("Co-Authored-By: {agent} · On behalf of: {h}"),
            None => format!("Co-Authored-By: {agent}"),
        })
    }

    /// `text` with the footer, when an agent wrote it.
    pub fn sign(&self, text: &str) -> String {
        match self.footer() {
            Some(f) if text.trim().is_empty() => f,
            Some(f) => format!("{}\n\n---\n{f}", text.trim_end()),
            None => text.to_string(),
        }
    }
}

/// Reads and writes one Project's issues in the tracker that holds them.
#[async_trait]
pub trait IssueProvider: Send + Sync {
    fn kind(&self) -> IssueProviderKind;

    /// Every issue, open ones first, then by priority, newest first.
    async fn list(&self) -> Result<Vec<Issue>, IssueError>;

    /// One issue with its links and comments.
    async fn get(&self, id: &str) -> Result<IssueDetail, IssueError>;

    /// The issue's status (`open`, `in_progress`, `closed`...).
    async fn status(&self, id: &str) -> Result<String, IssueError>;

    /// The issue's children still open, when the tracker refuses to close
    /// an issue that has some. None for a tracker that closes it anyway.
    async fn open_children(&self, _id: &str) -> Result<Vec<String>, IssueError> {
        Ok(Vec::new())
    }

    /// Creates the issues, linked as their `blocked_by` says (another
    /// draft's key or an existing issue). Returns the new ids by key.
    async fn create(
        &self,
        drafts: &[DraftIssue],
        by: &Authorship,
    ) -> Result<BTreeMap<String, String>, IssueError>;

    /// Applies the change: fields, then the comment, then closing.
    async fn update(&self, id: &str, patch: &IssuePatch, by: &Authorship)
        -> Result<(), IssueError>;

    async fn link(&self, id: &str, kind: IssueLinkKind, to: &str) -> Result<(), IssueError>;

    async fn unlink(&self, id: &str, to: &str) -> Result<(), IssueError>;

    /// Drops what the provider keeps in memory (its last listing), when
    /// the tracker says something changed.
    fn forget(&self) {}
}

/// Finds each Project's provider.
#[derive(Clone)]
pub struct Issues {
    beads: Arc<Beads>,
    store: Arc<Store>,
    home: PathBuf,
    credentials: Option<Arc<Credentials>>,
}

impl Issues {
    /// What working out a Project's split reads.
    pub fn sources(&self) -> crate::project_export::Sources<'_> {
        crate::project_export::Sources {
            store: &self.store,
            beads: &self.beads,
            home: &self.home,
        }
    }

    pub fn new(beads: Arc<Beads>, store: Arc<Store>, home: PathBuf) -> Self {
        Self {
            beads,
            store,
            home,
            credentials: None,
        }
    }

    /// Read each Project's tracker token from its kept credentials.
    pub fn with_credentials(mut self, credentials: Arc<Credentials>) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// The store the Projects are in.
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// Where `project_id` keeps its issues.
    pub fn tracking(&self, project_id: &str) -> IssueTracking {
        self.store.issue_tracking(project_id).unwrap_or_default()
    }

    /// The provider that holds `project_id`'s issues: its Beads database,
    /// or the one external tracker it switched to.
    pub fn provider(&self, project_id: &str) -> Box<dyn IssueProvider> {
        self.provider_for(project_id, &self.tracking(project_id))
    }

    /// The provider `tracking` names for `project_id`. An external one
    /// also shows the Project's open decisions (see [`decided`]).
    pub fn provider_for(
        &self,
        project_id: &str,
        tracking: &IssueTracking,
    ) -> Box<dyn IssueProvider> {
        let inner = self.tracker_for(project_id, tracking);
        if inner.kind() == IssueProviderKind::Builtin {
            return inner;
        }
        Box::new(decided::Decided {
            inner,
            store: self.store.clone(),
            project_id: project_id.to_string(),
        })
    }

    fn tracker_for(&self, project_id: &str, tracking: &IssueTracking) -> Box<dyn IssueProvider> {
        if let (IssueProviderKind::Linear, Some(l)) = (tracking.provider, &tracking.linear) {
            return Box::new(self.linear(project_id, l));
        }
        match (tracking.provider, &tracking.github, &tracking.jira) {
            (IssueProviderKind::Github, Some(g), _) => Box::new(github::GithubIssues::new(
                github::api_base(),
                g.repository.clone(),
                Arc::new(ProjectGithubToken {
                    credentials: self.credentials.clone(),
                    project_id: project_id.to_string(),
                }),
            )),
            (IssueProviderKind::Jira, _, Some(j)) => Box::new(self.jira(project_id, j)),
            _ => Box::new(Builtin {
                beads: self.beads.clone(),
                store: self.store.clone(),
                home: self.home.clone(),
                project_id: project_id.to_string(),
            }),
        }
    }

    /// Puts the Project's GitHub issue labels in Quark's current scheme
    /// (see [`github::GithubIssues::relabel`]). Only GitHub Issues has
    /// labels from earlier schemes to fix.
    pub async fn relabel(
        &self,
        project_id: &str,
        dry_run: bool,
    ) -> Result<quark_systems::IssueRelabelReport, IssueError> {
        let t = self.tracking(project_id);
        let (IssueProviderKind::Github, Some(g)) = (t.provider, &t.github) else {
            return Err(IssueError::Invalid(
                "only a Project that keeps its issues in GitHub Issues has labels to fix".into(),
            ));
        };
        github::GithubIssues::new(
            github::api_base(),
            g.repository.clone(),
            Arc::new(ProjectGithubToken {
                credentials: self.credentials.clone(),
                project_id: project_id.to_string(),
            }),
        )
        .relabel(dry_run)
        .await
    }

    /// Holds `blocks` in `project_id` out of the ready list with a Beads
    /// gate, when the Project keeps its issues in Beads; `None` for an
    /// external tracker, which has no gates.
    pub async fn gate(
        &self,
        project_id: &str,
        blocks: &str,
        title: &str,
        reason: &str,
    ) -> Result<Option<String>, IssueError> {
        if self.tracking(project_id).provider != IssueProviderKind::Builtin {
            return Ok(None);
        }
        Ok(Some(
            self.beads
                .gate(&self.store, &self.home, project_id, blocks, title, reason)
                .await?,
        ))
    }

    /// Resolves gate `id` in `project_id`'s Beads.
    pub async fn resolve_gate(&self, project_id: &str, id: &str) -> Result<(), IssueError> {
        Ok(self
            .beads
            .resolve_gate(&self.store, &self.home, project_id, id)
            .await?)
    }

    /// The built-in provider, whatever the Project's tracking: its Beads
    /// database, which keeps decisions in every mode.
    pub fn builtin(&self, project_id: &str) -> Box<dyn IssueProvider> {
        self.provider_for(project_id, &IssueTracking::default())
    }

    /// Whether Quark can use `tracking`'s tracker for the Project now.
    pub async fn check(
        &self,
        project_id: &str,
        tracking: &IssueTracking,
    ) -> Result<String, IssueError> {
        if let (IssueProviderKind::Linear, Some(l)) = (tracking.provider, &tracking.linear) {
            return self.linear(project_id, l).check().await;
        }
        match (tracking.provider, &tracking.github, &tracking.jira) {
            (IssueProviderKind::Jira, _, Some(j)) => self.jira(project_id, j).check().await,
            (IssueProviderKind::Github, Some(g), _) => {
                github::GithubIssues::new(
                    github::api_base(),
                    g.repository.clone(),
                    Arc::new(ProjectGithubToken {
                        credentials: self.credentials.clone(),
                        project_id: project_id.to_string(),
                    }),
                )
                .check()
                .await
            }
            _ => {
                let s = self.beads.status(&self.home, project_id).await;
                match s.state {
                    quark_systems::BeadsState::Ready => {
                        Ok("Issues are kept in the Project's Beads database.".into())
                    }
                    _ => Err(IssueError::Unavailable(s.detail.unwrap_or_else(|| {
                        "the Project's Beads database is not ready".into()
                    }))),
                }
            }
        }
    }

    fn jira(&self, project_id: &str, j: &quark_systems::JiraTracker) -> jira::JiraIssues {
        jira::JiraIssues::new(
            j,
            Arc::new(ProjectToken {
                credentials: self.credentials.clone(),
                project_id: project_id.to_string(),
                kind: crate::credentials::JIRA_TOKEN,
                env: "JIRA_API_TOKEN",
                edge: Some(("jira", jira::host_of(&j.site))),
            }),
        )
    }

    fn linear(&self, project_id: &str, l: &quark_systems::LinearTracker) -> linear::LinearIssues {
        linear::LinearIssues::new(
            linear::api_base(),
            l,
            Arc::new(ProjectToken {
                credentials: self.credentials.clone(),
                project_id: project_id.to_string(),
                kind: crate::credentials::LINEAR_TOKEN,
                env: "LINEAR_API_KEY",
                edge: Some(("linear", None)),
            }),
        )
    }

    /// Authorship for a write the Project's coordinator makes: the
    /// Project's owner, and the coordinator with its harness and model.
    /// Project `project_id`'s Beads memories, key and text.
    pub async fn memories(
        &self,
        project_id: &str,
    ) -> Result<Vec<(String, String)>, crate::beads::BeadsError> {
        Ok(self
            .beads
            .memories(&self.store, &self.home, project_id)
            .await?
            .into_iter()
            .map(|m| (m.key, m.value))
            .collect())
    }

    pub fn coordinator(&self, project_id: &str) -> Authorship {
        let project = self.store.get_project(project_id).ok();
        let agent = match project.as_ref().and_then(|p| p.agent_config.as_ref()) {
            Some(a) => match a.model.as_deref() {
                Some(m) => format!("Quark coordinator ({}, {m})", a.harness),
                None => format!("Quark coordinator ({})", a.harness),
            },
            None => "Quark coordinator".to_string(),
        };
        Authorship {
            human: self.owner(project_id),
            agent: Some(agent),
        }
    }

    /// Authorship for a write Quark itself makes for a task (claiming and
    /// closing its issue).
    pub fn engine(&self, project_id: &str) -> Authorship {
        Authorship {
            human: self.owner(project_id),
            agent: None,
        }
    }

    /// The Project's accountable owner by name, when it has one.
    pub fn owner(&self, project_id: &str) -> Option<String> {
        self.store
            .project_owner(project_id)
            .ok()
            .flatten()
            .and_then(|o| owner_name(&o))
    }
}

/// A Project's GitHub token: its own kept one (Keychain), else
/// `GITHUB_TOKEN`, else `gh auth token`.
struct ProjectGithubToken {
    credentials: Option<Arc<Credentials>>,
    project_id: String,
}

#[async_trait]
impl github::TokenSource for ProjectGithubToken {
    async fn token(&self) -> Option<String> {
        if let Some(c) = &self.credentials {
            if let Some(t) = c.github_token(&self.project_id).await {
                return Some(t);
            }
        }
        crate::beads::github_token()
            .await
            .inspect_err(|e| tracing::debug!(error = %e, "no GitHub token from gh"))
            .ok()
    }

    async fn installation(&self) -> bool {
        // The core's installation token is used only when the Project has no
        // token of its own (Credentials::github_service).
        self.credentials.as_ref().is_some_and(|c| {
            c.github_service(&self.project_id).as_deref()
                == Some(crate::credentials::CORE_GITHUB_TOKEN)
        })
    }
}

/// A Project's Jira or Linear token: its own kept one (Keychain), else, on
/// a Quark Cluster runtime whose owner signed in to the tracker on Quark
/// Cloud, a placeholder the edge replaces with theirs, else the environment
/// variable (`JIRA_API_TOKEN`, `LINEAR_API_KEY`).
struct ProjectToken {
    credentials: Option<Arc<Credentials>>,
    project_id: String,
    kind: &'static str,
    env: &'static str,
    /// The tracker's kind on Quark Cloud, and for Jira the Project's site's
    /// host: the edge's sign-in is used only for the org's own site.
    edge: Option<(&'static str, Option<String>)>,
}

#[async_trait]
impl github::TokenSource for ProjectToken {
    async fn token(&self) -> Option<String> {
        if let Some(c) = &self.credentials {
            if let Some(t) = c.project_token(&self.project_id, self.kind).await {
                return Some(t);
            }
        }
        if let Some((kind, host)) = &self.edge {
            if let Some(t) = crate::person_agents::edge_tracker(kind) {
                if host.is_none() || t.site.as_deref() == host.as_deref() {
                    return Some(crate::person_agents::TRACKER_PLACEHOLDER.to_string());
                }
            }
        }
        std::env::var(self.env)
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    }
}

/// A new issue as the one-issue draft providers create.
pub fn draft_of(new: &NewIssue) -> DraftIssue {
    DraftIssue {
        key: "1".into(),
        title: new.title.trim().to_string(),
        issue_type: new
            .issue_type
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("task")
            .to_string(),
        priority: new.priority.unwrap_or(2),
        labels: new.labels.iter().map(|l| l.trim().to_string()).collect(),
        description: new.description.clone(),
        blocked_by: new
            .blocked_by
            .iter()
            .map(|b| b.trim().to_string())
            .collect(),
    }
}

/// Creates one issue and links it to its parent. Returns its id.
pub async fn create_one(
    provider: &dyn IssueProvider,
    new: &NewIssue,
    by: &Authorship,
) -> Result<String, IssueError> {
    for l in &new.labels {
        crate::beads::valid_label(l).map_err(IssueError::Invalid)?;
    }
    let ids = provider.create(&[draft_of(new)], by).await?;
    let id = ids
        .get("1")
        .cloned()
        .ok_or_else(|| IssueError::Failed("the tracker gave no id for the new issue".into()))?;
    if let Some(parent) = new
        .parent
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        provider.link(&id, IssueLinkKind::Parent, parent).await?;
    }
    Ok(id)
}

/// The Project's own Beads database.
pub struct Builtin {
    beads: Arc<Beads>,
    store: Arc<Store>,
    home: PathBuf,
    project_id: String,
}

#[async_trait]
impl IssueProvider for Builtin {
    fn kind(&self) -> IssueProviderKind {
        IssueProviderKind::Builtin
    }

    async fn list(&self) -> Result<Vec<Issue>, IssueError> {
        Ok(self.beads.issues(&self.home, &self.project_id).await?)
    }

    async fn get(&self, id: &str) -> Result<IssueDetail, IssueError> {
        Ok(self.beads.issue(&self.home, &self.project_id, id).await?)
    }

    async fn status(&self, id: &str) -> Result<String, IssueError> {
        Ok(self
            .beads
            .issue_status(&self.home, &self.project_id, id)
            .await?)
    }

    async fn open_children(&self, id: &str) -> Result<Vec<String>, IssueError> {
        Ok(self
            .beads
            .open_children(&self.home, &self.project_id, id)
            .await?)
    }

    async fn create(
        &self,
        drafts: &[DraftIssue],
        by: &Authorship,
    ) -> Result<BTreeMap<String, String>, IssueError> {
        let signed: Vec<DraftIssue> = drafts
            .iter()
            .map(|d| DraftIssue {
                description: by.sign(&d.description),
                ..d.clone()
            })
            .collect();
        Ok(self
            .beads
            .create(&self.home, &self.project_id, &signed, by.human.as_deref())
            .await?)
    }

    async fn update(
        &self,
        id: &str,
        patch: &IssuePatch,
        by: &Authorship,
    ) -> Result<(), IssueError> {
        let mut patch = patch.clone();
        if let Some(c) = &patch.comment {
            patch.comment = Some(by.sign(c));
        }
        Ok(self
            .beads
            .update_issue(
                &self.store,
                &self.home,
                &self.project_id,
                id,
                &patch,
                by.human.as_deref(),
            )
            .await?)
    }

    async fn link(&self, id: &str, kind: IssueLinkKind, to: &str) -> Result<(), IssueError> {
        Ok(self
            .beads
            .link(&self.store, &self.home, &self.project_id, id, kind, to)
            .await?)
    }

    async fn unlink(&self, id: &str, to: &str) -> Result<(), IssueError> {
        Ok(self
            .beads
            .unlink(&self.store, &self.home, &self.project_id, id, to)
            .await?)
    }
}

/// The owner's name for a tracker, which may be public: only a Quark
/// Cloud owner who also runs the work is named. A declared or OIDC
/// owner's name never appears here.
fn owner_name(o: &crate::store::ProjectOwner) -> Option<String> {
    (o.runs_work && (o.proof == "quark_cloud" || o.proof.is_empty())).then(|| o.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_declared_or_oidc_owner_name_never_reaches_a_tracker() {
        let mut cloud = crate::store::ProjectOwner::from_github(
            "https://cp.example",
            "usr_1",
            Some("Ada"),
            "42",
            "ada",
        );
        assert_eq!(owner_name(&cloud).as_deref(), Some("Ada"));
        cloud.runs_work = false;
        assert_eq!(owner_name(&cloud), None);
        for proof in ["oidc", "declared"] {
            let o = crate::store::ProjectOwner {
                user_id: "usr_1".into(),
                name: "Hidden".into(),
                email: String::new(),
                github: String::new(),
                issuer: "https://id.example".into(),
                proof: proof.into(),
                contact_email: String::new(),
                runs_work: true,
            };
            assert_eq!(owner_name(&o), None, "{proof} owner's name stays out");
        }
    }

    #[test]
    fn an_agent_write_carries_both_authors() {
        let by = Authorship {
            human: Some("Matt".into()),
            agent: Some("Quark coordinator (claude-code)".into()),
        };
        assert_eq!(
            by.sign("Fix it."),
            "Fix it.\n\n---\nCo-Authored-By: Quark coordinator (claude-code) · On behalf of: Matt"
        );
        assert_eq!(
            by.sign(""),
            "Co-Authored-By: Quark coordinator (claude-code) · On behalf of: Matt"
        );
        let local = Authorship {
            human: None,
            agent: Some("Quark coordinator".into()),
        };
        assert_eq!(
            local.sign("x"),
            "x\n\n---\nCo-Authored-By: Quark coordinator"
        );
    }

    #[test]
    fn a_person_writing_in_the_app_signs_nothing() {
        let by = Authorship::person(Some("Matt".into()));
        assert_eq!(by.footer(), None);
        assert_eq!(by.sign("Fix it."), "Fix it.");
    }

    #[test]
    fn a_new_issue_becomes_a_one_issue_draft() {
        let d = draft_of(&NewIssue {
            title: "  Fix login ".into(),
            description: "Steps".into(),
            issue_type: None,
            priority: None,
            labels: vec![" ui ".into()],
            blocked_by: vec!["qk-1".into()],
            parent: Some("qk-9".into()),
        });
        assert_eq!(d.key, "1");
        assert_eq!(d.title, "Fix login");
        assert_eq!(d.issue_type, "task");
        assert_eq!(d.priority, 2);
        assert_eq!(d.labels, ["ui"]);
        assert_eq!(d.blocked_by, ["qk-1"]);
    }

    #[tokio::test]
    async fn the_edge_signs_in_only_to_the_orgs_own_tracker() {
        use github::TokenSource;
        let token = |kind: &'static str, host: Option<&str>| ProjectToken {
            credentials: None,
            project_id: "p".into(),
            kind: "none",
            env: "QUARK_TEST_NO_SUCH_TOKEN",
            edge: Some((kind, host.map(Into::into))),
        };
        crate::person_agents::set_edge_trackers(vec![crate::person_agents::OwnerTracker {
            kind: "jira".into(),
            site: Some("edge-test-only.atlassian.net".into()),
            workspace: None,
            email: Some("bob@acme.test".into()),
        }]);
        let placeholder = Some(crate::person_agents::TRACKER_PLACEHOLDER.to_string());
        assert_eq!(
            token("jira", Some("edge-test-only.atlassian.net"))
                .token()
                .await,
            placeholder
        );
        assert_eq!(
            token("jira", Some("edge-test-other.atlassian.net"))
                .token()
                .await,
            None
        );
        assert_eq!(token("linear", None).token().await, None);
        assert_eq!(
            jira::host_of("https://Edge-Test-Only.atlassian.net/").as_deref(),
            Some("edge-test-only.atlassian.net")
        );
        crate::person_agents::set_edge_trackers(Vec::new());
    }
}
