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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueProviderKind {
    /// The Project's own Beads database.
    Builtin,
}
