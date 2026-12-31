//! Spawn, steer and supervise workers: slice 4 of the native engine.
//!
//! [`Supervisor`] composes the subsystems behind their quark-core
//! contracts:
//!
//! | Step | Contract | Implemented by |
//! |---|---|---|
//! | isolated worktree per task | [`quark_core::WorktreeProvider`] | `quark-worktree` |
//! | launch command, keys, hooks | [`quark_core::HarnessManifest`] | `quark-harness` |
//! | native or sandboxed process | [`quark_core::Isolation`] | `quark-isolation` |
//! | terminal session | [`quark_core::SessionBackend`] | `quark-sessions` (PTY supervisor, tmux) |
//! | worker messages | [`quark_core::WorkerProtocol`] | `quark-worker` |
//! | task state | [`quark_eventlog::TaskLedger`] | `quark-eventlog` |
//!
//! Every change is an event before it is anything else: task transitions
//! go through the ledger, and what the supervisor must remember (the
//! assignment, worktree, current generation and session, steering messages
//! and their delivery) is a `supervisor.*` event ([`events`]) folded into
//! the [`Fleet`]. Recovery is replay: a new supervisor on the same log
//! adopts sessions that survived ([`Supervisor::recover`]) and relaunches
//! workers whose sessions are gone in the same worktree
//! ([`Supervisor::tick`]).
//!
//! `docs/engine/supervision.md` describes the lifecycle and guarantees.

pub mod events;
mod fleet;
pub mod hosts;
pub mod launch;
pub mod opencode_watch;
// The settle code lives in `quark-settle`, shared with the relay on a
// worker host; the path stays `quark_supervisor::opencode_settle`.
pub use quark_settle as opencode_settle;
pub mod process_only;
pub mod prompt;
pub mod pull_requests;
mod ready;
pub mod rules;
pub mod secrets;
pub mod skills;
mod stall;
mod supervisor;
#[cfg(test)]
mod test_helpers;

pub use events::{Assignment, Cause, SupervisorEvent};
pub use fleet::{
    Fleet, Generation, LastReport, Parked, Steer, SteerStatus, Unhealthy, WarningKind, Worker,
    FLEET_CHECK_NUDGE_PREFIX,
};
pub use hosts::{HostPlace, SettleCancel, Unpushed, WorkerHosts};
pub use launch::WorkerUrls;
pub use pull_requests::{Claimed, PullRequestLookup, TaskWork};
pub use ready::dialog_key;
pub use secrets::{Lookup, Secrets};
pub use stall::WAKE_GAP;
pub use supervisor::{
    assert_isolated, BackgroundState, BeforeDeliveredHook, Config, Conversations, DummyRestore,
    FleetWakeRecord, HostOpencodeSettle, HostWorktree, LastSignal, Launched, Nudge, OpencodeSettle,
    ProductionSettle, Quiet, Relaunch, SpawnRequest, Supervisor, Tick, UnansweredMsg, WorkerLimit,
    BACKGROUND_LIMIT, PARK_AFTER, RESUME_RETRY_BASE_MS,
};
