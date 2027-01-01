//! The native engine's verification workflow and merge guard (slice 2).
//!
//! - [`NativePipeline`]: the [`quark_core::VerifyPipeline`]. Runs a Project's
//!   gates (checks, journeys, holdout) on a head in a scratch worktree, after
//!   rebasing onto main when re-verifying.
//! - [`NativeGuard`]: the [`quark_core::MergeGuard`]. Refuses a stale head,
//!   keeps red-main episodes in the event log, and while main is red allows
//!   only a change that turns it green and one fix-main task.
//! - [`GuardedMerge`]: the native guarded merge. Rebases and re-verifies,
//!   asks the guard, then merges exactly the verified head; also keeps
//!   standing approval.
//! - [`rules`]: the guardrail as pure functions, shared by both of the above.
//!
//! `docs/engine/verify.md` describes the rules and the events.

pub mod forge;
mod guard;
pub mod health;
mod merge;
mod pipeline;
pub mod rules;

pub use forge::{CommitDetail, FakeForge, Forge, GhForge, MergeMethod, PullHead, PullState};
pub use guard::{EpisodeChange, GuardDecision, NativeGuard, Override, Target};
pub use merge::{
    default_recheck_exempt, BaseClosed, GuardedMerge, LandRequest, Landing, MergeHeld,
    MergeRecheck, Merged, Outcome, RefusalCause, StandingApproval, Stranded, COORDINATOR_CHANGE,
};
pub use pipeline::{
    check_log, forge_remote, journeys_log_prefix, logs_dir, CheckGate, GatesConfig, HoldoutGate,
    JourneysGate, NativePipeline, PipelineTarget, RebasedRecorder, ReplayConflict, RepoGates,
    GATES_SCHEMA, LEGACY_GATES_SCHEMA, REPLAY_CONFLICT,
};
pub use rules::CheckFailure;

/// Event kinds this crate owns (prefix `verify`).
pub mod kinds {
    /// A red-main episode opened, changed or closed. Payload:
    /// [`crate::EpisodeChange`].
    pub const RED_MAIN: &str = "verify.red_main";
    /// A person answered an episode's decision. Payload: [`crate::Override`].
    pub const OVERRIDE: &str = "verify.override";
    /// A native merge or dispatch decision. Payload: [`crate::GuardDecision`].
    pub const DECISION: &str = "verify.decision";
    /// A native guarded merge landed a pull request. Payload:
    /// [`crate::Merged`].
    pub const MERGED: &str = "verify.merged";
    /// A pull request merged into a branch other than the default, and
    /// nothing will carry its change on: it never landed. Payload:
    /// [`crate::Stranded`].
    pub const STRANDED: &str = "verify.stranded";
    /// A stacked pull request whose base branch's own pull request was
    /// closed without merging: its base is gone, and only a person or the
    /// coordinator knows whether to rebase, retarget or close it.
    pub const BASE_CLOSED: &str = "verify.base_closed";
    /// An automatic (standing approval) merge was held, or landed with
    /// unanswered messages or unpushed commits left. Payload:
    /// [`crate::MergeHeld`].
    pub const MERGE_HELD: &str = "verify.merge_held";
    /// A round of the review loop ended. Payload: [`crate::Round`].
    pub const ROUND: &str = "verify.round";
    /// Standing approval was set for a repo. Payload:
    /// [`crate::StandingApproval`].
    pub const STANDING_APPROVAL: &str = "verify.standing_approval";
}

/// Payload of a [`kinds::ROUND`] event: one round of the review loop.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Round {
    pub pull_request: String,
    pub head: String,
    /// Counts from 1 on each pull request.
    pub number: u32,
    pub passed: bool,
    /// The head has the change an earlier round passed; nothing ran.
    pub carried: bool,
    /// Each stage that ran as `name: state`, in order.
    pub stages: Vec<String>,
    pub report: Option<String>,
}
