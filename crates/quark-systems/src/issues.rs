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
}

impl IssueTracking {
    pub fn is_builtin(&self) -> bool {
        self.provider == IssueProviderKind::Builtin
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
        }
    }
}

fn part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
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
        };
        assert!(gh("quark-systems/quark").validate().is_ok());
        for bad in ["quark", "a/", "/b", "a/b/c", "a b/c"] {
            assert!(gh(bad).validate().is_err(), "{bad}");
        }
        assert!(IssueTracking {
            provider: IssueProviderKind::Github,
            github: None
        }
        .validate()
        .is_err());
        assert!(IssueTracking::default().validate().is_ok());
        assert_eq!(
            serde_json::to_value(IssueTracking::default()).unwrap(),
            serde_json::json!({"provider": "builtin"})
        );
    }
}
