//! The typed event stream.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Every event type the stream can carry. The daemon emits the project, task
/// and decision events; the rest are reserved so clients can be generated now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum EventType {
    #[serde(rename = "project.updated")]
    ProjectUpdated,
    /// A Project was deleted; payload is a [`ProjectDeleted`](crate::ProjectDeleted).
    #[serde(rename = "project.deleted")]
    ProjectDeleted,
    #[serde(rename = "task.created")]
    TaskCreated,
    #[serde(rename = "task.state_changed")]
    TaskStateChanged,
    /// A new entry in a task's activity log; payload is a [`TaskEvent`](crate::TaskEvent).
    #[serde(rename = "task.event")]
    TaskEvent,
    #[serde(rename = "coordinator.message")]
    CoordinatorMessage,
    #[serde(rename = "worker.transcript")]
    WorkerTranscript,
    #[serde(rename = "worker.output")]
    WorkerOutput,
    #[serde(rename = "decision.opened")]
    DecisionOpened,
    #[serde(rename = "decision.answered")]
    DecisionAnswered,
    /// The asker recorded what it did with an answer; payload is the [`Decision`](crate::Decision).
    #[serde(rename = "decision.acted")]
    DecisionActed,
    /// A standing rule was made or revoked; payload is the [`StandingRule`](crate::StandingRule).
    #[serde(rename = "rule.updated")]
    RuleUpdated,
    /// A pull request appeared or changed; payload is a [`PullRequest`](crate::PullRequest)(crate::PullRequest).
    #[serde(rename = "pr.updated")]
    PrUpdated,
    /// A pull request was taken out of the PR center; payload is a
    /// [`PullRequestRemoved`](crate::PullRequestRemoved).
    #[serde(rename = "pr.removed")]
    PrRemoved,
    /// A check appeared or changed; payload is a [`CheckUpdated`](crate::CheckUpdated).
    #[serde(rename = "check.updated")]
    CheckUpdated,
    /// A review appeared or changed; payload is a [`ReviewUpdated`](crate::ReviewUpdated).
    #[serde(rename = "review.updated")]
    ReviewUpdated,
    /// A pull request comment appeared, changed or was deleted; payload is a
    /// [`CommentUpdated`](crate::CommentUpdated).
    #[serde(rename = "comment.updated")]
    CommentUpdated,
    /// A worker was dispatched; payload is a [`DispatchRecord`](crate::DispatchRecord)(crate::DispatchRecord).
    #[serde(rename = "dispatch.recorded")]
    DispatchRecorded,
    /// An account's quota reading changed; payload is an
    /// [`AccountQuotaChanged`](crate::AccountQuotaChanged).
    #[serde(rename = "account.quota_changed")]
    AccountQuotaChanged,
    /// An account was added, changed, enabled, disabled or removed; payload
    /// is an [`AccountChanged`](crate::AccountChanged). Read the accounts
    /// again for the new list.
    #[serde(rename = "account.changed")]
    AccountChanged,
    /// A finished task's learning awaits review; payload is a [`MemoryProposal`](crate::MemoryProposal)(crate::MemoryProposal).
    #[serde(rename = "memory.proposed")]
    MemoryProposed,
    /// A proposal was accepted and committed to the Project repo; payload is
    /// the accepted [`MemoryProposal`](crate::MemoryProposal)(crate::MemoryProposal) with its `entry`.
    #[serde(rename = "memory.accepted")]
    MemoryAccepted,
    /// A proposal was rejected; payload is the [`MemoryProposal`](crate::MemoryProposal)(crate::MemoryProposal).
    #[serde(rename = "memory.rejected")]
    MemoryRejected,
    /// A proposal was filed as an issue instead; payload is the
    /// [`MemoryProposal`](crate::MemoryProposal) with its `issue_id`.
    #[serde(rename = "memory.filed")]
    MemoryFiled,
    /// The coordinator withdrew its own proposal; payload is the
    /// [`MemoryProposal`](crate::MemoryProposal).
    #[serde(rename = "memory.withdrawn")]
    MemoryWithdrawn,
    /// A Project's Beads database changed state; payload is a [`BeadsStatus`](crate::BeadsStatus).
    #[serde(rename = "beads.status")]
    BeadsStatus,
    /// Beads data changed; payload is a [`BeadsChanged`](crate::BeadsChanged).
    #[serde(rename = "beads.changed")]
    BeadsChanged,
    /// A New issue draft changed; payload is the [`IssueDraft`](crate::IssueDraft).
    #[serde(rename = "issue_draft.updated")]
    IssueDraftUpdated,
    /// The automation engine told the user something; payload is a
    /// [`Notice`](crate::Notice).
    #[serde(rename = "notice.posted")]
    NoticePosted,
    /// A message sent to a coordinator was queued, edited, cancelled or
    /// delivered; payload is an [`OutboxMessage`](crate::OutboxMessage).
    #[serde(rename = "coordinator.outbox")]
    CoordinatorOutbox,
    /// A new artifact joined a Project's library; payload is an
    /// [`ArtifactChanged`](crate::ArtifactChanged) with its first version.
    #[serde(rename = "artifact.published")]
    ArtifactPublished,
    /// An artifact got a new version, or was renamed, pinned or archived;
    /// payload is an [`ArtifactChanged`](crate::ArtifactChanged).
    #[serde(rename = "artifact.updated")]
    ArtifactUpdated,
    /// Someone commented on an artifact; payload is an
    /// [`ArtifactComment`](crate::ArtifactComment).
    #[serde(rename = "artifact.commented")]
    ArtifactCommented,
    /// A comment was sent to an agent or resolved; payload is the
    /// [`ArtifactComment`](crate::ArtifactComment).
    #[serde(rename = "artifact.comment_updated")]
    ArtifactCommentUpdated,
    /// A side chat started, answered, changed or handed back a brief;
    /// payload is the [`SideChat`](crate::SideChat). Clients showing it
    /// read it again.
    #[serde(rename = "side_chat.updated")]
    SideChatUpdated,
}

impl EventType {
    pub const ALL: [EventType; 35] = [
        EventType::ProjectUpdated,
        EventType::ProjectDeleted,
        EventType::TaskCreated,
        EventType::TaskStateChanged,
        EventType::TaskEvent,
        EventType::CoordinatorMessage,
        EventType::WorkerTranscript,
        EventType::WorkerOutput,
        EventType::DecisionOpened,
        EventType::DecisionAnswered,
        EventType::DecisionActed,
        EventType::RuleUpdated,
        EventType::PrUpdated,
        EventType::PrRemoved,
        EventType::CheckUpdated,
        EventType::ReviewUpdated,
        EventType::CommentUpdated,
        EventType::DispatchRecorded,
        EventType::AccountQuotaChanged,
        EventType::AccountChanged,
        EventType::MemoryProposed,
        EventType::MemoryAccepted,
        EventType::MemoryRejected,
        EventType::MemoryFiled,
        EventType::MemoryWithdrawn,
        EventType::BeadsStatus,
        EventType::BeadsChanged,
        EventType::IssueDraftUpdated,
        EventType::NoticePosted,
        EventType::CoordinatorOutbox,
        EventType::ArtifactPublished,
        EventType::ArtifactUpdated,
        EventType::ArtifactCommented,
        EventType::ArtifactCommentUpdated,
        EventType::SideChatUpdated,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EventType::ProjectUpdated => "project.updated",
            EventType::ProjectDeleted => "project.deleted",
            EventType::TaskCreated => "task.created",
            EventType::TaskStateChanged => "task.state_changed",
            EventType::TaskEvent => "task.event",
            EventType::CoordinatorMessage => "coordinator.message",
            EventType::WorkerTranscript => "worker.transcript",
            EventType::WorkerOutput => "worker.output",
            EventType::DecisionOpened => "decision.opened",
            EventType::DecisionAnswered => "decision.answered",
            EventType::DecisionActed => "decision.acted",
            EventType::RuleUpdated => "rule.updated",
            EventType::PrUpdated => "pr.updated",
            EventType::PrRemoved => "pr.removed",
            EventType::CheckUpdated => "check.updated",
            EventType::ReviewUpdated => "review.updated",
            EventType::CommentUpdated => "comment.updated",
            EventType::DispatchRecorded => "dispatch.recorded",
            EventType::AccountQuotaChanged => "account.quota_changed",
            EventType::AccountChanged => "account.changed",
            EventType::MemoryProposed => "memory.proposed",
            EventType::MemoryAccepted => "memory.accepted",
            EventType::MemoryRejected => "memory.rejected",
            EventType::MemoryFiled => "memory.filed",
            EventType::MemoryWithdrawn => "memory.withdrawn",
            EventType::BeadsStatus => "beads.status",
            EventType::BeadsChanged => "beads.changed",
            EventType::IssueDraftUpdated => "issue_draft.updated",
            EventType::NoticePosted => "notice.posted",
            EventType::CoordinatorOutbox => "coordinator.outbox",
            EventType::ArtifactPublished => "artifact.published",
            EventType::ArtifactUpdated => "artifact.updated",
            EventType::ArtifactCommented => "artifact.commented",
            EventType::ArtifactCommentUpdated => "artifact.comment_updated",
            EventType::SideChatUpdated => "side_chat.updated",
        }
    }

    pub fn parse(s: &str) -> Option<EventType> {
        EventType::ALL.into_iter().find(|t| t.as_str() == s)
    }
}

/// One entry of the event stream. `seq` is monotonic across the whole daemon;
/// a client that reconnects with `/v1/events?cursor=<last seq>` receives every
/// event with a greater `seq`, replayed from the store, then live events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Event {
    pub seq: i64,
    /// Absent for daemon-wide events.
    pub project_id: Option<String>,
    #[serde(rename = "type")]
    pub event_type: EventType,
    /// RFC 3339 UTC timestamp.
    pub ts: String,
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every event type known to v0.5.0-beta.5 (`git show
    /// v0.5.0-beta.5:crates/quark-systems/src/event.rs`), the last
    /// release without skipping unknown stored event types;
    /// 0.5.0-beta.6 is the first released version that skips them.
    /// A type in `ALL` that is not here must have an entry in
    /// [`SKIPPED_FROM`].
    const KNOWN_IN_BETA_5: &[&str] = &[
        "project.updated",
        "project.deleted",
        "task.created",
        "task.state_changed",
        "task.event",
        "coordinator.message",
        "worker.transcript",
        "worker.output",
        "decision.opened",
        "decision.answered",
        "decision.acted",
        "rule.updated",
        "pr.updated",
        "pr.removed",
        "check.updated",
        "review.updated",
        "comment.updated",
        "dispatch.recorded",
        "account.quota_changed",
        "account.changed",
        "memory.proposed",
        "memory.accepted",
        "memory.rejected",
        "memory.filed",
        "memory.withdrawn",
        "beads.status",
        "beads.changed",
        "issue_draft.updated",
        "notice.posted",
        "coordinator.outbox",
        "artifact.published",
        "artifact.updated",
        "artifact.commented",
        "artifact.comment_updated",
        "side_chat.updated",
    ];

    /// Event types newer than beta.5, each with the first released
    /// version that skips unknown stored event types instead of failing
    /// the read: 0.5.0-beta.6 or later. No new type may be stored
    /// before beta.6 is out. Empty now: no type newer than beta.5
    /// exists yet.
    const SKIPPED_FROM: &[(&str, &str)] = &[];

    #[test]
    fn a_new_event_type_needs_a_version_that_skips_unknown_types() {
        // A user who goes back to a version without skipping unknown
        // stored event types loses the whole event stream the first
        // time a replay passes one of this build's newer types, so a
        // new type may be stored only when every version a user can go
        // back to skips unknown types: 0.5.0-beta.6 is the first
        // released version that does, so record 0.5.0-beta.6 or later
        // here for each type added after beta.5, and no new type may
        // be stored before beta.6 is out.
        for t in EventType::ALL {
            let name = t.as_str();
            if KNOWN_IN_BETA_5.contains(&name) {
                continue;
            }
            assert!(
                SKIPPED_FROM.iter().any(|(n, _)| *n == name),
                "event type {name:?} is not known to v0.5.0-beta.5 and has no \
                 entry in SKIPPED_FROM naming the first released version that \
                 skips unknown stored event types: a user who goes back to a \
                 version without that change loses the event stream when a \
                 replay passes this event, so add the entry (with the release \
                 version) before storing this type"
            );
        }
    }

    #[test]
    fn event_type_names_round_trip() {
        for t in EventType::ALL {
            let json = serde_json::to_string(&t).unwrap();
            assert_eq!(json, format!("\"{}\"", t.as_str()));
            assert_eq!(EventType::parse(t.as_str()), Some(t));
        }
    }
}
