//! The review loop: Quark checks each push to a task's pull request, says
//! what it found on the pull request, and sends failures back to the worker.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::GateState;

/// How the review loop runs. Kept in the Project repo's `project.yaml` under
/// `verification.loop`; a source's own `verification.loop` overrides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReviewLoopSettings {
    /// Off until someone turns it on: each round costs machine time.
    pub enabled: bool,
    /// Post each round's report and commit status on the pull request.
    pub post_to_pr: bool,
    /// Keep a pull request a draft until a round passes.
    pub draft: bool,
}

impl Default for ReviewLoopSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            post_to_pr: true,
            draft: true,
        }
    }
}

/// Where a round stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoundState {
    Running,
    Passed,
    Failed,
    /// It could not run; `error` says why. It says nothing about the change.
    Error,
}

impl RoundState {
    pub fn as_str(self) -> &'static str {
        match self {
            RoundState::Running => "running",
            RoundState::Passed => "passed",
            RoundState::Failed => "failed",
            RoundState::Error => "error",
        }
    }
}

/// A step of a round, in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoundStageKind {
    /// The repo's own commands.
    Checks,
    Journeys,
    Holdout,
}

/// One step's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RoundStage {
    pub kind: RoundStageKind,
    pub state: GateState,
    /// What it found, in a line. For holdout tests, only each category and
    /// whether it passed.
    pub summary: Option<String>,
}

/// One round of the review loop: a verdict on one head of a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReviewRound {
    pub id: String,
    /// Counts from 1 on each pull request.
    pub number: u32,
    /// The commit it judged.
    pub head_sha: String,
    /// Nothing ran: this head has the change an earlier round judged (it was
    /// only rebased), so that verdict holds.
    pub carried: bool,
    pub state: RoundState,
    pub stages: Vec<RoundStage>,
    /// The report on the pull request.
    pub report_url: Option<String>,
    /// Why it could not run.
    pub error: Option<String>,
    pub started_at: String,
    pub completed_at: Option<String>,
}
