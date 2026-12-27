//! The Project dashboard's Metrics tab: how the Project's work has gone,
//! computed from the native event log.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{AccountQuota, FailoverOutcome};

/// How a Project's work went over a window of days.
///
/// Task outcomes, lead time, interventions and relaunches come from the
/// event log (`events.db`), which mirrors firstmate's status lines and
/// spawns. A status line's time is when the daemon read it, so lines written
/// before the log started all carry the log's first time: `log_started_at`
/// says how far back the numbers reach.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ProjectMetrics {
    pub project_id: String,
    /// Days covered, ending now.
    pub days: u32,
    /// Start of the window (RFC 3339 UTC).
    pub from: String,
    /// End of the window, when the metrics were computed (RFC 3339 UTC).
    pub to: String,
    /// The Project's first event in the log; absent when it has none.
    pub log_started_at: Option<String>,
    pub throughput: Throughput,
    pub lead_time: LeadTime,
    pub gates: GateMetrics,
    #[serde(default)]
    pub review_loop: ReviewLoopMetrics,
    pub interventions: Interventions,
    pub failovers: Failovers,
    /// Accounts this Project's tasks ran under, with their quota now.
    pub accounts: Vec<AccountUse>,
    /// The coordinator's turns and tokens: firstmate's, read from its
    /// transcript, beside the native coordinator's.
    #[serde(default)]
    pub coordinator: CoordinatorMetrics,
    /// Tokens and their cost, from every worker and coordinator turn in
    /// the window.
    #[serde(default)]
    pub spend: SpendMetrics,
    /// Metrics the daemon cannot compute yet, and why.
    pub unavailable: Vec<UnavailableMetric>,
}

/// Tasks that finished in the window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Throughput {
    /// Tasks whose last word was `done`.
    pub done: u32,
    /// Tasks whose last word was `failed`.
    pub failed: u32,
    /// One entry per UTC day of the window, oldest first.
    pub per_day: Vec<DayCount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DayCount {
    /// `YYYY-MM-DD` (UTC).
    pub date: String,
    pub done: u32,
    pub failed: u32,
}

/// From a task's first spawn to its `done`, over tasks done in the window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LeadTime {
    /// Tasks measured.
    pub tasks: u32,
    pub median_s: Option<u64>,
    pub p90_s: Option<u64>,
}

/// How often finished work got through on its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct GateMetrics {
    /// Share of finished tasks that ended `done` rather than `failed`, 0 to
    /// 1; absent when none finished.
    pub pass_rate: Option<f64>,
    /// Done tasks that never reported `failed` or `blocked` and were never
    /// relaunched.
    pub first_time_green: u32,
    /// `first_time_green` over done tasks, 0 to 1; absent when none were done.
    pub first_time_green_rate: Option<f64>,
}

/// How many rounds the review loop took, over the pull requests whose first
/// passed round was in the window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviewLoopMetrics {
    pub pull_requests: u32,
    /// Mean rounds up to and with the first that passed.
    pub rounds_per_pull_request: Option<f64>,
    /// Pull requests that passed their first round.
    pub first_time_green: u32,
    /// `first_time_green` over `pull_requests`, 0 to 1.
    pub first_time_green_rate: Option<f64>,
}

/// Times work stopped for someone: a worker asking for a decision or
/// reporting it is stuck.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Interventions {
    /// `needs-decision` lines in the window.
    pub decisions: u32,
    /// `blocked` lines in the window.
    pub blockers: u32,
    /// Interventions per finished task; absent when none finished.
    pub per_finished_task: Option<f64>,
    /// Workers started again after their first spawn, for any reason.
    pub relaunches: u32,
}

/// Rate-limit failovers (ADR-11) handled in the window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Failovers {
    pub relaunched: u32,
    pub no_healthy_account: u32,
    pub relaunch_failed: u32,
}

impl Failovers {
    pub fn add(&mut self, outcome: FailoverOutcome) {
        match outcome {
            FailoverOutcome::Relaunched => self.relaunched += 1,
            FailoverOutcome::NoHealthyAccount => self.no_healthy_account += 1,
            FailoverOutcome::RelaunchFailed => self.relaunch_failed += 1,
        }
    }

    pub fn total(&self) -> u32 {
        self.relaunched + self.no_healthy_account + self.relaunch_failed
    }
}

/// One account the Project's tasks ran under.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AccountUse {
    pub account_id: String,
    pub harness: String,
    pub label: String,
    /// The Project's tasks started under it.
    pub tasks: u32,
    pub quota: AccountQuota,
}

/// Coordinator token efficiency over the window.
///
/// A turn that changed nothing (no task started, steered, answered or
/// cancelled, nothing told or asked of the user) only acknowledged status;
/// the coordinator's target share of those is near zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CoordinatorMetrics {
    /// Tasks seen in the window, the divisor of the per-task figures.
    pub tasks: u32,
    /// The native coordinator's turns.
    pub native: CoordinatorTurns,
}

/// One coordinator's turns and tokens.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CoordinatorTurns {
    pub turns: u32,
    /// Turns that only acknowledged status.
    pub ack_turns: u32,
    /// Input tokens, including prompt cache reads and writes.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Of the input tokens, how many were cache reads.
    pub cache_read_tokens: u64,
    pub turns_per_task: Option<f64>,
    pub tokens_per_task: Option<f64>,
    /// 0 to 1.
    pub ack_share: Option<f64>,
}

/// Token use and spend over the window, read from the agents' session
/// logs. Cost is at each provider's API list price, or the harness's own
/// figure where it records one; under a subscription it is what the same
/// work would cost through the API.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SpendMetrics {
    pub workers: TokenSpend,
    pub coordinator: TokenSpend,
    /// Every model used, most expensive first.
    pub by_model: Vec<ModelSpend>,
    /// The workers that spent the most in the window, most expensive first,
    /// at most 20.
    #[serde(default)]
    pub by_task: Vec<TaskSpend>,
    /// Tasks done in the window whose workers' turns were read.
    pub done_tasks: u32,
    /// Their workers' spend over their whole life, per task; absent when
    /// none was priced.
    pub usd_per_done_task: Option<f64>,
}

/// One task's workers' tokens and cost.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TaskSpend {
    pub task_id: String,
    pub title: String,
    pub spend: TokenSpend,
}

/// What a task's workers cost, turn by turn.
///
/// A turn runs from one prompt (the brief, a message, a wake) to the next.
/// Agents record what each model call used but not what each tool cost, so a
/// turn is the smallest step there is; work a harness hands to its own
/// sub-agents is counted only where it logs it in the same session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TaskCost {
    /// Oldest first.
    pub steps: Vec<CostStep>,
}

/// One turn's cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CostStep {
    pub id: String,
    /// When it started (RFC 3339), or was read when the log does not say.
    pub at: String,
    pub trigger: CostTrigger,
    /// The message that started it, for `message`.
    pub text: Option<String>,
    /// Each model it used, most expensive first.
    pub models: Vec<ModelCost>,
}

/// What started a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostTrigger {
    /// The task's brief, given to its first worker.
    Brief,
    /// A message sent to the worker.
    Message,
    /// Anything else: a new worker, or something typed in its terminal.
    Other,
}

/// What one model used and cost in a turn.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ModelCost {
    /// As the harness reported it; empty when it did not say.
    pub model: String,
    pub calls: u32,
    /// Input tokens neither read from the prompt cache nor written to it.
    pub fresh: CostPart,
    pub cache_write: CostPart,
    pub cache_read: CostPart,
    pub output: CostPart,
    /// US dollars; absent when the model has no known price.
    pub usd: Option<f64>,
}

/// One kind of token.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CostPart {
    pub tokens: u64,
    /// Absent when the price is unknown, or the harness gives one figure
    /// for the whole call.
    pub usd: Option<f64>,
}

/// One kind of agent's tokens and cost.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TokenSpend {
    pub turns: u32,
    /// Including prompt cache reads and writes.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// Cost of the priced tokens, US dollars; absent when none were priced.
    pub usd: Option<f64>,
    /// Tokens of models with no known price, left out of `usd`.
    pub unpriced_tokens: u64,
}

/// One model's tokens and cost.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ModelSpend {
    /// As the harness reported it; empty when it did not say.
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub usd: Option<f64>,
}

/// A metric the dashboard shows as not measured yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnavailableMetric {
    /// e.g. `spend` or `coordinator_tokens`.
    pub metric: String,
    pub reason: String,
}
