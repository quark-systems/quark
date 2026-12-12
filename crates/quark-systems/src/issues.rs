//! Writes to a Project's issues, whichever tracker holds them.
//!
//! A Project's issues live in one place: its Beads database (built in) or,
//! later, one external tracker (GitHub Issues, Jira, Linear). Quark reads
//! and writes them through one provider interface in quarkd; these are the
//! requests that interface takes. See `plans/external-issue-tracking.md`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A new issue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct NewIssue {
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// bug, feature, task, epic or chore. Default `task`.
    #[serde(default)]
    pub issue_type: Option<String>,
    /// 0 (highest) to 4. Default 2.
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub labels: Vec<String>,
    /// Existing issues this one waits for.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// The epic or issue this one is part of.
    #[serde(default)]
    pub parent: Option<String>,
}

/// A change to an issue. Absent fields stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct IssuePatch {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub add_labels: Vec<String>,
    #[serde(default)]
    pub remove_labels: Vec<String>,
    /// `open`, `in_progress`, `blocked` or `deferred`. Closing takes
    /// [`IssuePatch::close`], so it always says why.
    #[serde(default)]
    pub status: Option<String>,
    /// Close the issue with this reason.
    #[serde(default)]
    pub close: Option<String>,
    /// Add a comment.
    #[serde(default)]
    pub comment: Option<String>,
}

impl IssuePatch {
    /// Whether the patch changes nothing.
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.priority.is_none()
            && self.add_labels.is_empty()
            && self.remove_labels.is_empty()
            && self.status.is_none()
            && self.close.is_none()
            && self.comment.is_none()
    }
}

/// How two issues are linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueLinkKind {
    /// The issue waits for the other one (it is blocked by it).
    BlockedBy,
    /// The other one is the issue's parent (its epic).
    Parent,
    /// Related, without blocking.
    Related,
}

/// A link to add or remove: `kind` from the issue in the path to `to`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct IssueLink {
    pub kind: IssueLinkKind,
    pub to: String,
}

/// A comment to add.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct NewIssueComment {
    pub text: String,
}

/// Where a Project's issues live.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueProviderKind {
    /// The Project's own Beads database.
    #[default]
    Builtin,
    /// One GitHub repository's issues.
    Github,
    /// One Jira Cloud project's issues.
    Jira,
    /// One Linear team's issues.
    Linear,
}

/// Where a Project keeps its issues: built in (its Beads database) or one
/// external tracker. At most one tracker per Project. Decisions and
/// memories stay in Beads either way.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueTracking {
    #[serde(default)]
    pub provider: IssueProviderKind,
    /// The GitHub repository, when `provider` is `github`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GithubTracker>,
    /// The Jira site and project, when `provider` is `jira`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jira: Option<JiraTracker>,
    /// The Linear team, when `provider` is `linear`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear: Option<LinearTracker>,
    /// Whether decisions also get a record in the tracker. Only for an
    /// external tracker; decisions are answered in Quark either way.
    #[serde(default, skip_serializing_if = "IssueDecisions::is_off")]
    pub decisions: IssueDecisions,
}

/// What an external tracker shows of the Project's decisions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueDecisions {
    /// Nothing: decisions live in Quark only.
    #[default]
    Off,
    /// One issue per open decision, labelled `decision`, with the brief
    /// and options, waited for by the issues the decision blocks and
    /// closed with the answer. One way: closing or commenting on it in the
    /// tracker does not answer the decision.
    Record,
}

impl IssueDecisions {
    pub fn is_off(&self) -> bool {
        *self == IssueDecisions::Off
    }
}

impl IssueTracking {
    pub fn is_builtin(&self) -> bool {
        self.provider == IssueProviderKind::Builtin
    }

    /// Whether both name the same issues: the same tracker and repository
    /// or project, whatever other settings (a status mapping) differ.
    pub fn same_place(&self, other: &Self) -> bool {
        let (a, b) = (self.clone().normalized(), other.clone().normalized());
        a.provider == b.provider
            && match a.provider {
                IssueProviderKind::Builtin => true,
                IssueProviderKind::Github => {
                    let r = |t: &Self| t.github.as_ref().map(|g| g.repository.to_ascii_lowercase());
                    r(&a) == r(&b)
                }
                IssueProviderKind::Jira => {
                    let r = |t: &Self| {
                        t.jira
                            .as_ref()
                            .map(|j| (j.site.to_ascii_lowercase(), j.project.clone()))
                    };
                    r(&a) == r(&b)
                }
                IssueProviderKind::Linear => {
                    let r = |t: &Self| t.linear.as_ref().map(|l| l.team.clone());
                    r(&a) == r(&b)
                }
            }
    }

    /// The settings as stored: only the chosen provider's, trimmed.
    pub fn normalized(self) -> Self {
        Self {
            github: if self.provider == IssueProviderKind::Github {
                self.github.map(|g| GithubTracker {
                    repository: g.repository.trim().trim_end_matches(".git").to_string(),
                })
            } else {
                None
            },
            jira: if self.provider == IssueProviderKind::Jira {
                self.jira.map(|j| JiraTracker {
                    site: j.site.trim().trim_end_matches('/').to_string(),
                    project: j.project.trim().to_ascii_uppercase(),
                    email: j.email.trim().to_string(),
                    statuses: j.statuses,
                })
            } else {
                None
            },
            linear: if self.provider == IssueProviderKind::Linear {
                self.linear.map(|l| LinearTracker {
                    team: l.team.trim().to_ascii_uppercase(),
                    statuses: l.statuses,
                })
            } else {
                None
            },
            decisions: if self.provider == IssueProviderKind::Builtin {
                IssueDecisions::Off
            } else {
                self.decisions
            },
            ..self
        }
    }

    /// Checks that the settings name what the provider needs.
    pub fn validate(&self) -> Result<(), String> {
        match self.provider {
            IssueProviderKind::Builtin => Ok(()),
            IssueProviderKind::Github => {
                let g = self
                    .github
                    .as_ref()
                    .ok_or("GitHub issue tracking needs `github.repository`")?;
                match g.repository.split_once('/') {
                    Some((o, r)) if part(o) && part(r) => Ok(()),
                    _ => Err(format!(
                        "{:?} is not a GitHub repository as owner/repo",
                        g.repository
                    )),
                }
            }
            IssueProviderKind::Jira => {
                let j = self.jira.as_ref().ok_or(
                    "Jira issue tracking needs `jira.site`, `jira.project` and `jira.email`",
                )?;
                j.validate()
            }
            IssueProviderKind::Linear => {
                let l = self
                    .linear
                    .as_ref()
                    .ok_or("Linear issue tracking needs `linear.team`")?;
                l.validate()
            }
        }
    }
}

fn part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A Jira Cloud project whose issues are the Project's issues. Quark signs
/// in as `email` with that person's API token (kept per Project).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JiraTracker {
    /// The site, as `https://acme.atlassian.net`.
    pub site: String,
    /// The project key, as `QRK`.
    pub project: String,
    /// The Atlassian account the API token belongs to; Quark's writes go as
    /// this person.
    pub email: String,
    /// Jira status names for Quark's statuses (`open`, `in_progress`,
    /// `closed`), where the project's workflow names them differently.
    /// Without one, a status is found by its category (To Do, In Progress,
    /// Done).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub statuses: std::collections::BTreeMap<String, String>,
}

impl JiraTracker {
    pub fn validate(&self) -> Result<(), String> {
        let site = self.site.trim().trim_end_matches('/');
        let host = site
            .strip_prefix("https://")
            .or_else(|| {
                // Plain http only for a local test server.
                site.strip_prefix("http://")
                    .filter(|h| h.starts_with("127.0.0.1") || h.starts_with("localhost"))
            })
            .ok_or_else(|| {
                format!(
                    "{:?} is not a Jira site as https://name.atlassian.net",
                    self.site
                )
            })?;
        if host.is_empty() || host.contains('/') || host.contains('@') || host.contains(' ') {
            return Err(format!(
                "{:?} is not a Jira site as https://name.atlassian.net",
                self.site
            ));
        }
        let key = self.project.trim();
        let mut chars = key.chars();
        let ok = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            && key.len() <= 20;
        if !ok {
            return Err(format!(
                "{:?} is not a Jira project key, as QRK",
                self.project
            ));
        }
        let email = self.email.trim();
        if !email.contains('@') || email.contains(' ') || email.len() > 254 {
            return Err(format!(
                "{:?} is not the email of an Atlassian account",
                self.email
            ));
        }
        for (k, v) in &self.statuses {
            if !matches!(k.as_str(), "open" | "in_progress" | "closed") {
                return Err(format!(
                    "{k:?} is not a status Quark maps: open, in_progress or closed"
                ));
            }
            if v.trim().is_empty() {
                return Err(format!("the Jira status for {k} is empty"));
            }
        }
        Ok(())
    }
}

/// A Linear team whose issues are the Project's issues. Quark signs in with
/// the Project's Linear API key; writes go as its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LinearTracker {
    /// The team key, as `ENG`.
    pub team: String,
    /// Linear workflow state names for Quark's statuses (`open`,
    /// `in_progress`, `closed`), where the team has several of a kind.
    /// Without one, a state is found by its type (unstarted, started,
    /// completed).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub statuses: std::collections::BTreeMap<String, String>,
}

impl LinearTracker {
    pub fn validate(&self) -> Result<(), String> {
        let key = self.team.trim();
        let mut chars = key.chars();
        let ok = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric())
            && key.len() <= 7;
        if !ok {
            return Err(format!("{:?} is not a Linear team key, as ENG", self.team));
        }
        for (k, v) in &self.statuses {
            if !matches!(k.as_str(), "open" | "in_progress" | "closed") {
                return Err(format!(
                    "{k:?} is not a status Quark maps: open, in_progress or closed"
                ));
            }
            if v.trim().is_empty() {
                return Err(format!("the Linear state for {k} is empty"));
            }
        }
        Ok(())
    }
}

/// A GitHub repository whose issues are the Project's issues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GithubTracker {
    /// `owner/repo`.
    pub repository: String,
}

/// Whether Quark can use the Project's tracker now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackerHealth {
    pub ok: bool,
    /// What works, or what is wrong and how to fix it.
    pub message: String,
    /// When it was checked (RFC 3339 UTC).
    pub checked_at: String,
}

/// Where the Project's tracker sends its webhooks, and the secret that
/// signs them. The secret shows only here, once; making a new one replaces
/// the old.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueHook {
    /// The path on this quarkd's public address, as
    /// `/v1/hooks/issues/{project}`.
    pub path: String,
    pub secret: String,
    /// What to set up in the tracker.
    pub how: String,
}

/// A Project's issue tracking with whether its tracker works.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueTrackingStatus {
    #[serde(flatten)]
    pub tracking: IssueTracking,
    /// Set by `:check`; absent until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<TrackerHealth>,
}

/// Move a Project's open issues to another tracker, once, and switch to
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueMigration {
    /// Where the issues go.
    pub to: IssueTracking,
    /// Only say what would happen.
    #[serde(default)]
    pub dry_run: bool,
    /// Also close the issues in an external tracker they leave. Issues
    /// leaving the built-in Beads database are always closed there.
    #[serde(default)]
    pub close_source: bool,
}

/// One issue a migration moves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MovedIssue {
    /// Its id where it was.
    pub from: String,
    /// Its id where it went; absent in a dry run for one still to create.
    pub to: Option<String>,
    pub title: String,
    /// It was already in the target (linked earlier), so nothing was
    /// created.
    pub linked: bool,
}

/// What a migration did, or would do in a dry run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueMigrationReport {
    pub dry_run: bool,
    pub from: IssueProviderKind,
    pub to: IssueProviderKind,
    pub moved: Vec<MovedIssue>,
    /// "Waits for" links recreated in the target.
    pub links: usize,
    /// Tasks now pointing at the moved issues.
    pub tasks: usize,
    /// Whether the Project now keeps its issues in the target.
    pub switched: bool,
}

/// A request to put the tracker's issue labels in Quark's current scheme.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueRelabel {
    /// Say what would change without changing it.
    #[serde(default)]
    pub dry_run: bool,
}

/// One issue whose labels change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RelabeledIssue {
    pub id: String,
    pub title: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
}

/// What relabeling did, or would do in a dry run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IssueRelabelReport {
    pub dry_run: bool,
    pub issues: Vec<RelabeledIssue>,
    /// Old-form repository labels no issue uses any more, deleted (or to
    /// delete).
    pub labels_removed: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_tracking_needs_owner_and_repo() {
        let gh = |r: &str| IssueTracking {
            provider: IssueProviderKind::Github,
            github: Some(GithubTracker {
                repository: r.into(),
            }),
            jira: None,
            linear: None,
            ..Default::default()
        };
        assert!(gh("quark-systems/quark").validate().is_ok());
        for bad in ["quark", "a/", "/b", "a/b/c", "a b/c"] {
            assert!(gh(bad).validate().is_err(), "{bad}");
        }
        assert!(IssueTracking {
            provider: IssueProviderKind::Github,
            github: None,
            jira: None,
            linear: None,
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(IssueTracking::default().validate().is_ok());
        assert_eq!(
            serde_json::to_value(IssueTracking::default()).unwrap(),
            serde_json::json!({"provider": "builtin"})
        );
    }

    #[test]
    fn jira_tracking_needs_a_site_a_key_and_an_email() {
        let jira = |site: &str, key: &str, email: &str| IssueTracking {
            provider: IssueProviderKind::Jira,
            github: None,
            linear: None,
            jira: Some(JiraTracker {
                site: site.into(),
                project: key.into(),
                email: email.into(),
                statuses: Default::default(),
            }),
            decisions: Default::default(),
        };
        assert!(jira("https://acme.atlassian.net", "QRK", "m@acme.io")
            .validate()
            .is_ok());
        assert!(jira("http://127.0.0.1:4000", "QRK", "m@acme.io")
            .validate()
            .is_ok());
        for (s, k, e) in [
            ("acme.atlassian.net", "QRK", "m@acme.io"),
            ("http://acme.atlassian.net", "QRK", "m@acme.io"),
            ("https://acme.atlassian.net/jira", "QRK", "m@acme.io"),
            ("https://acme.atlassian.net", "1QRK", "m@acme.io"),
            ("https://acme.atlassian.net", "Q-RK", "m@acme.io"),
            ("https://acme.atlassian.net", "QRK", "matt"),
        ] {
            assert!(jira(s, k, e).validate().is_err(), "{s} {k} {e}");
        }
        let n = jira(" https://acme.atlassian.net/ ", " qrk ", " m@acme.io ").normalized();
        let j = n.jira.unwrap();
        assert_eq!(
            (j.site.as_str(), j.project.as_str()),
            ("https://acme.atlassian.net", "QRK")
        );
    }

    #[test]
    fn linear_tracking_needs_a_team_key() {
        let linear = |team: &str| IssueTracking {
            provider: IssueProviderKind::Linear,
            github: None,
            jira: None,
            linear: Some(LinearTracker {
                team: team.into(),
                statuses: Default::default(),
            }),
            decisions: Default::default(),
        };
        assert!(linear("ENG").validate().is_ok());
        assert!(linear(" eng ").normalized().validate().is_ok());
        for bad in ["", "1ENG", "EN-G", "TOOLONGKEY"] {
            assert!(linear(bad).validate().is_err(), "{bad}");
        }
        assert!(linear("eng").same_place(&linear("ENG")));
        assert!(!linear("ENG").same_place(&linear("OPS")));
    }
}
