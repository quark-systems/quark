//! Handing work from one Project to another that exists, and merging a
//! Project into another, where both live (quark#614).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{ProjectLink, SplitPreview, SplitState};

/// What a transfer hands to another Project. Nothing named goes to more
/// than one place: what is not chosen stays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TransferSpec {
    /// The id of the Project that takes it.
    pub to: String,
    /// Merge: hand over everything, with the repos the other Project does
    /// not have, and archive this Project. The lists below stay empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge: bool,
    /// Issues by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<String>,
    /// Issues carrying any of these labels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Memories by key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memories: Vec<String>,
    /// Answered decisions by id. The other Project gets a copy; the log
    /// here stays as it is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<String>,
    /// Library artifacts by id or slug.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
}

/// `GET /v1/projects/{id}/transfer`: the plan to hand work from this
/// Project to another, or the last one applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ProjectTransfer {
    pub project_id: String,
    /// Goes up on every change.
    pub revision: i64,
    pub state: SplitState,
    pub spec: TransferSpec,
    /// Who changed it last: `coordinator`, or a person.
    pub updated_by: String,
    pub updated_at: String,
    /// It is being applied or undone right now. `applying` without it means
    /// the transfer stopped part way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub running: bool,
}

/// `PUT /v1/projects/{id}/transfer`: write the plan, or change it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SaveProjectTransfer {
    pub spec: TransferSpec,
    /// The revision this changes; 0, the default, for a first plan.
    #[serde(default)]
    pub revision: i64,
}

/// `GET /v1/projects/{id}/transfer/preview`: what the plan would do now.
/// `targets` has one entry, the Project that takes the work.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TransferPreview {
    #[serde(flatten)]
    pub plan: SplitPreview,
    /// Links between the two Projects that become ordinary dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<ProjectLink>,
}

/// `POST /v1/projects/{id}:transfer`: apply the plan.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApplyTransfer {
    /// The plan's revision, as reviewed.
    pub revision: i64,
}

/// `GET /v1/projects/{id}/transfer/undo`: what undoing the transfer finds.
/// Work done on it since comes back with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UndoTransferPreview {
    /// Why it cannot be undone yet, such as an issue with a worker on it.
    pub blocked: Vec<String>,
    /// Issues changed since, which come back as they are now.
    pub changed: Vec<String>,
    /// Repos a merge gave the other Project, which keeps them.
    pub repos_stay: Vec<String>,
}
