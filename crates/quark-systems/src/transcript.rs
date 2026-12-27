//! Coordinator and worker transcripts.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Who or what produced a transcript entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptRole {
    /// Input from a person, or from the engine on a person's behalf.
    User,
    /// Text the agent wrote for the reader.
    Assistant,
    /// The agent's visible reasoning, when the harness records it.
    Thinking,
    /// A tool the agent invoked; `text` holds its input.
    ToolCall,
    /// What a tool returned; `text` holds its output.
    ToolResult,
    /// The harness compacted the conversation here: what came before is now
    /// a summary. `text` says who compacted it and at what size;
    /// [`TranscriptEntry::compaction`] says the same as data.
    Compaction,
    /// The summary a compaction left in place of the conversation before it,
    /// as Markdown. It follows its `compaction` entry; a reader that sees one
    /// without a `compaction` before it shows it as a compaction of its own.
    CompactionSummary,
    /// Something Quark says about the conversation, not part of it: that
    /// what comes before may be lost, say.
    Notice,
}

/// What started a compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// The harness compacted on its own, as the context filled.
    Auto,
    /// Someone asked: a `/compact` typed by a person or by Quark.
    Manual,
}

/// A compaction as data, on a `compaction` entry: what the harness's log
/// recorded about it. Fields the harness does not record are absent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CompactionInfo {
    /// The harness that compacted, by its display name (`Claude Code`,
    /// `Kiro`).
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CompactionTrigger>,
    /// Tokens in context just before the compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_before: Option<u64>,
    /// Tokens in context just after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_after: Option<u64>,
    /// How many log entries the summary replaced, for a harness that counts
    /// them rather than tokens (Kiro).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages_before: Option<u64>,
}

/// One entry of a coordinator or worker transcript, parsed from the harness's
/// own session log. Payload of `coordinator.message` and `worker.transcript`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TranscriptEntry {
    pub role: TranscriptRole,
    /// Markdown for `user`, `assistant` and `thinking`; tool input or output
    /// otherwise.
    pub text: String,
    /// Tool name, for `tool_call` and `tool_result` when the harness records it.
    pub tool_name: Option<String>,
    /// Pairs a `tool_result` with its `tool_call`.
    pub tool_call_id: Option<String>,
    /// `true` when a tool reported failure.
    pub is_error: bool,
    /// `true` when `text` was cut to the daemon's size limit.
    pub truncated: bool,
    /// RFC 3339 timestamp recorded by the harness, when present.
    pub ts: Option<String>,
    /// What a `tool_call` does, in a form the UI can show without parsing the
    /// harness's tool input. Absent on other roles, and on entries recorded
    /// before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolInfo>,
    /// `true` on the entry that records the harness ending its turn, for a
    /// harness that says so in its log (Codex's `task_complete`). Such an
    /// entry is an `assistant` entry with empty text, so a reader that
    /// predates this field still sees the turn answered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_end: bool,
    /// The compaction as data, on a `compaction` entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionInfo>,
}

/// What kind of work a tool call does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Reads a file.
    Read,
    /// Changes an existing file.
    Edit,
    /// Creates or overwrites a file.
    Write,
    /// Runs a shell command.
    Shell,
    /// Searches file contents or names, or lists a directory.
    Search,
    /// Fetches a URL or searches the web.
    Web,
    /// Starts a subagent.
    Agent,
    /// Updates the agent's plan or todo list.
    Plan,
    /// Anything else, including MCP tools.
    Other,
}

/// A readable summary of one tool call, derived from its input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ToolInfo {
    pub kind: ToolKind,
    /// One line for the reader, such as `Read src/parser.rs` or
    /// `Run cargo test`.
    pub title: String,
    /// The file the call reads or changes; the first one when it changes
    /// several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The full shell command, for `shell`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The search pattern or web query, for `search` and `web`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Lines added, for `edit` and `write`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u32>,
    /// Lines removed, for `edit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u32>,
    /// The first lines of the change, for `edit` and `write`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diff: Vec<ToolDiffLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolDiffLineKind {
    Add,
    Del,
    Context,
}

/// One line of a [`ToolInfo`] diff preview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ToolDiffLine {
    pub kind: ToolDiffLineKind,
    pub text: String,
}

/// A transcript entry as listed by the history endpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TranscriptItem {
    /// The `seq` of the event that carried this entry; pass it as `after` to
    /// page, and use it to merge history with live events.
    pub id: i64,
    #[serde(flatten)]
    pub entry: TranscriptEntry,
    /// The sent message this entry records, for a user message sent through
    /// `POST /v1/coordinators/{id}/messages`: the [`OutboxMessage`] id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// Whether a worker's transcript can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptAvailability {
    /// What the worker says is read as it comes.
    Available,
    /// Quark cannot read what this harness's agents say.
    Unsupported,
    /// Quark reads this harness, but could not read this worker's
    /// conversation when it last tried. What it read before is kept.
    Unreadable,
}

/// Why a worker's transcript may be empty or stand still.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TranscriptStatus {
    pub availability: TranscriptAvailability,
}

/// A message for a coordinator, typed into its session as if at the keyboard.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CoordinatorMessage {
    pub text: String,
    /// Hold the message while the coordinator is busy: it waits as
    /// `queued`, editable and cancellable, and is typed in when the current
    /// turn ends. Without it the message is typed in at once.
    #[serde(default)]
    pub queue: bool,
    /// Side chat briefs the message carries (`@` in the app's message box).
    /// Each is added after the text, never the side chat's transcript, and a
    /// draft among them counts as sent once the message goes.
    #[serde(default)]
    pub briefs: Vec<crate::AttachedBrief>,
}

/// Where a message sent to a coordinator is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    /// Waiting for the coordinator's turn to end; can be edited or cancelled.
    Queued,
    /// Being typed into the coordinator's session.
    Sending,
    /// Typed in, and the session confirmed it.
    Sent,
    /// Typed in, but the session did not confirm it; check before resending.
    Unconfirmed,
    /// Not delivered; `error` says why. Can be sent again.
    Failed,
    /// Cancelled while queued; never delivered.
    Cancelled,
}

impl OutboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboxState::Queued => "queued",
            OutboxState::Sending => "sending",
            OutboxState::Sent => "sent",
            OutboxState::Unconfirmed => "unconfirmed",
            OutboxState::Failed => "failed",
            OutboxState::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<OutboxState> {
        [
            OutboxState::Queued,
            OutboxState::Sending,
            OutboxState::Sent,
            OutboxState::Unconfirmed,
            OutboxState::Failed,
            OutboxState::Cancelled,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }
}

/// A message sent to a coordinator, recorded by the daemon when it is sent.
/// Payload of `coordinator.outbox`. Once typed in, the message is also a
/// `user` entry of the coordinator's transcript carrying this `id` as its
/// `message_id`, placed where it was sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct OutboxMessage {
    pub id: String,
    pub coordinator_id: String,
    pub text: String,
    pub state: OutboxState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The transcript entry recording it, once typed in: its `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

/// New text for a queued message.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EditOutboxMessage {
    pub text: String,
}

/// The coordinator's session took the message. Its reply arrives as
/// `coordinator.message` events, read from the session log.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CoordinatorMessageAccepted {
    pub coordinator_id: String,
    /// `false` when the text was typed and submitted but the session did not
    /// confirm the submit; check the transcript before sending again.
    pub confirmed: bool,
    pub accepted_at: String,
    /// The command that ran, when the message was one (or a command was
    /// asked for): a catch up with nothing to recap from runs as a status
    /// report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CoordinatorCommand>,
    /// The sent message's id; absent for a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// `queued` when it waits for the coordinator's turn to end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<OutboxState>,
}

/// A request the user makes of a coordinator with one control: a button in
/// the app, or a slash command typed as the whole message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoordinatorCommand {
    /// Recap what happened since the user's last message, then go through
    /// the open decisions one at a time.
    CatchUp,
    /// The Project's state in four sections: needs you, recently landed,
    /// underway, next.
    StatusReport,
    /// Save what the coordinator knows only from its conversation (memory,
    /// unfiled work) before its context is compacted.
    WrapUp,
}

impl CoordinatorCommand {
    pub const ALL: [CoordinatorCommand; 3] = [Self::CatchUp, Self::StatusReport, Self::WrapUp];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CatchUp => "catch_up",
            Self::StatusReport => "status_report",
            Self::WrapUp => "wrap_up",
        }
    }

    /// The slash commands that run it: its own names, then the names
    /// firstmate's users already type (`/ahoy`, `/bearings`, `/stow`).
    pub fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::CatchUp => &["catchup", "catch-up", "ahoy"],
            Self::StatusReport => &["status", "status-report", "bearings"],
            Self::WrapUp => &["wrapup", "wrap-up", "stow"],
        }
    }

    /// The command a message is, when the whole message is one of the
    /// slash commands (case and surrounding space ignored).
    pub fn from_slash(text: &str) -> Option<Self> {
        let word = text.trim().strip_prefix('/')?.to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|c| c.aliases().contains(&word.as_str()))
    }
}

/// Run a [`CoordinatorCommand`].
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CoordinatorCommandRequest {
    pub command: CoordinatorCommand,
}

#[cfg(test)]
mod command_tests {
    use super::CoordinatorCommand;

    #[test]
    fn a_whole_message_slash_command_is_a_command() {
        assert_eq!(
            CoordinatorCommand::from_slash(" /Ahoy "),
            Some(CoordinatorCommand::CatchUp)
        );
        assert_eq!(
            CoordinatorCommand::from_slash("/bearings"),
            Some(CoordinatorCommand::StatusReport)
        );
        assert_eq!(
            CoordinatorCommand::from_slash("/wrap-up"),
            Some(CoordinatorCommand::WrapUp)
        );
        assert_eq!(CoordinatorCommand::from_slash("/stow now"), None);
        assert_eq!(CoordinatorCommand::from_slash("stow"), None);
        assert_eq!(CoordinatorCommand::from_slash("/compact"), None);
    }
}
