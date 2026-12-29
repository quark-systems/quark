//! One generation of an agent: a coordinator generation, or one
//! generation of a worker, reviewer or verifier on a task.
//! Generations are ephemeral, so this is the record that survives
//! them: what started it and who is accountable, as snapshots
//! taken at the launch.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{Accountable, StartedBy};

/// Who an agent generation belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Coordinator,
    Worker,
    Reviewer,
    Verifier,
    /// A kind this version does not know (written by a newer one).
    #[default]
    Unknown,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentKind::Coordinator => "coordinator",
            AgentKind::Worker => "worker",
            AgentKind::Reviewer => "reviewer",
            AgentKind::Verifier => "verifier",
            AgentKind::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "coordinator" => Some(AgentKind::Coordinator),
            "worker" => Some(AgentKind::Worker),
            "reviewer" => Some(AgentKind::Reviewer),
            "verifier" => Some(AgentKind::Verifier),
            "unknown" => Some(AgentKind::Unknown),
            _ => None,
        }
    }
}

/// Why an agent generation started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenerationCause {
    Spawn,
    Relaunch,
    Recover,
    Wake,
    #[default]
    Unknown,
}

impl GenerationCause {
    pub fn as_str(self) -> &'static str {
        match self {
            GenerationCause::Spawn => "spawn",
            GenerationCause::Relaunch => "relaunch",
            GenerationCause::Recover => "recover",
            GenerationCause::Wake => "wake",
            GenerationCause::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "spawn" => Some(GenerationCause::Spawn),
            "relaunch" => Some(GenerationCause::Relaunch),
            "recover" => Some(GenerationCause::Recover),
            "wake" => Some(GenerationCause::Wake),
            "unknown" => Some(GenerationCause::Unknown),
            _ => None,
        }
    }
}

/// One agent generation, with what started it and who is accountable
/// for it — snapshots, never rewritten after the generation starts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AgentGeneration {
    pub id: String,
    pub project_id: String,
    /// The task, for a worker, reviewer or verifier; absent for the
    /// coordinator.
    pub task_id: Option<String>,
    pub kind: AgentKind,
    pub generation: String,
    pub cause: GenerationCause,
    pub started_by: Option<StartedBy>,
    pub accountable: Option<Accountable>,
    /// The harness the generation ran on, when the launch named
    /// one; absent when not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// The model the generation ran on, when the launch named
    /// one; absent when not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub started_at: String,
}
