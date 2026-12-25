//! The review loop: Quark checks each push to a task's pull request, says
//! what it found on the pull request, and sends failures back to the worker.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{AgentConfig, GateState};

/// How the review loop runs. Kept in the Project repo's `project.yaml` under
/// `verification.loop`; a source's own `verification.loop` overrides it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReviewLoopSettings {
    /// Off until someone turns it on: each round costs machine time.
    pub enabled: bool,
    /// Post each round's report and commit status on the pull request.
    pub post_to_pr: bool,
    /// Keep a pull request a draft until a round passes.
    pub draft: bool,
    /// Failed rounds in a row before a person decides, instead of the worker
    /// getting the findings again; at least 1. With 1, every failed round is
    /// theirs to decide.
    #[serde(default = "default_max_rounds")]
    #[schema(minimum = 1)]
    pub max_rounds: u32,
    /// The step where another agent reads the change.
    #[serde(default)]
    pub review: ReviewSettings,
    /// The step where an agent uses the running app.
    #[serde(default)]
    pub verify: VerifySettings,
}

/// How a round's Verify step runs: `verification.loop.verify` in
/// `project.yaml`. It needs a [`VerificationDriver`]; a repo without one
/// skips it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct VerifySettings {
    pub enabled: bool,
    /// The agent that verifies; one of the Project's own when absent.
    pub verifier: Option<AgentConfig>,
}

impl Default for VerifySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            verifier: None,
        }
    }
}

/// How to launch and use a repo's app the way a person does: a skill in the
/// repo. Declared under a source's `verification.drivers`, or found as
/// `.agents/skills/verify-*` in the repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VerificationDriver {
    /// What it drives, such as `web`, `cli` or `k8s-service`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    /// The skill's directory in the repo.
    pub skill: String,
    #[serde(default)]
    pub scope: DriverScope,
    /// Most seconds one verification takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

/// Which features a verification tries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DriverScope {
    /// Those the change touches.
    #[default]
    Touched,
    /// Every one in the driver's feature map.
    All,
}

pub fn default_max_rounds() -> u32 {
    3
}

/// How a round's review runs: `verification.loop.review` in `project.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ReviewSettings {
    pub enabled: bool,
    /// The agent that reviews; one of the Project's own when absent.
    pub reviewer: Option<AgentConfig>,
    /// Without a `reviewer`, prefer another agent than the one that wrote
    /// the change, then another model.
    pub cross_model: bool,
    /// The findings that fail a round. The others are only posted.
    pub block_on: Vec<FindingSeverity>,
    /// A file in the Project repo with what reviewers must look for here.
    pub rules: Option<String>,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            reviewer: None,
            cross_model: true,
            block_on: vec![FindingSeverity::Blocking],
            rules: None,
        }
    }
}

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    /// Must be fixed before the change merges.
    Blocking,
    Suggestion,
}

/// One thing a reviewer found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReviewFinding {
    pub severity: FindingSeverity,
    /// `null` for the change as a whole.
    pub path: Option<String>,
    pub line: Option<u32>,
    pub message: String,
}

/// A round's review by another agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RoundReview {
    /// The reviewer's task, whose worker can be opened.
    pub task_id: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub summary: Option<String>,
    pub findings: Vec<ReviewFinding>,
    /// The review on the pull request.
    pub url: Option<String>,
}

impl Default for ReviewLoopSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            post_to_pr: true,
            draft: true,
            max_rounds: default_max_rounds(),
            review: ReviewSettings::default(),
            verify: VerifySettings::default(),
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
    /// Another agent read the change.
    Review,
    /// An agent used the running app.
    Verify,
}

/// One driver's part of a round's Verify step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RoundVerification {
    /// The driver's skill directory in the repo.
    pub skill: String,
    pub surface: Option<String>,
    /// The verifier's task; read it with `GET /v1/tasks/{id}`.
    pub task_id: Option<String>,
    /// Absent while it waits for a host.
    pub harness: Option<String>,
    pub model: Option<String>,
    /// The verifier's summary; absent while it runs.
    pub summary: Option<String>,
    pub features: Vec<VerifiedFeature>,
}

/// A feature a verifier tried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VerifiedFeature {
    pub name: String,
    /// `passed`, `failed`, or `skipped` when it could not be tried.
    pub state: GateState,
    pub note: Option<String>,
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
    /// Its review, from the moment the reviewer starts.
    pub review: Option<RoundReview>,
    /// What agents found using the running app, one entry for each driver,
    /// from the moment it starts.
    #[serde(default)]
    pub verifications: Vec<RoundVerification>,
    /// The report on the pull request.
    pub report_url: Option<String>,
    /// Why it could not run.
    pub error: Option<String>,
    pub started_at: String,
    pub completed_at: Option<String>,
    /// Who accepted the change although this round failed; the loop then
    /// holds it back no more.
    #[serde(default)]
    pub accepted_by: Option<String>,
}

impl ReviewRound {
    /// Whether the change may go on: the round passed, or a person accepted
    /// it as it is.
    pub fn cleared(&self) -> bool {
        self.state == RoundState::Passed || self.accepted_by.is_some()
    }
}
