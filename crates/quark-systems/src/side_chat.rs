//! Side chats: a second conversation with a Project's coordinator about
//! one thing (a decision, issue, worker, pull request or artifact) or
//! nothing in particular. A side chat never enters or interrupts the main
//! coordinator conversation: it runs as its own harness session, seeded
//! with what the coordinator knows, reads and suggests only, and hands
//! back to the coordinator through a [`SideChatBrief`], never its
//! transcript. See `docs/design-system/README.md` ("Side chats").

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::DecisionOption;

/// Whether a side chat is answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SideChatState {
    /// Waiting for the person.
    Idle,
    /// Its harness is answering.
    Busy,
    /// The last answer failed; `error` says why. Asking again retries.
    Failed,
}

impl SideChatState {
    pub fn as_str(self) -> &'static str {
        match self {
            SideChatState::Idle => "idle",
            SideChatState::Busy => "busy",
            SideChatState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "idle" => Some(SideChatState::Idle),
            "busy" => Some(SideChatState::Busy),
            "failed" => Some(SideChatState::Failed),
            _ => None,
        }
    }
}

/// What a side chat is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SideChatAnchor {
    /// `decision`, `issue`, `worker`, `pull-request` or `artifact`.
    pub kind: String,
    /// The object's id: a decision's id, an issue id, a task id, a pull
    /// request's id, an artifact's id or slug.
    pub id: String,
    /// Its title when the chat started, for lists.
    #[serde(default)]
    pub title: Option<String>,
}

/// The anchor kinds a side chat accepts.
pub const SIDE_CHAT_ANCHORS: &[&str] = &["decision", "issue", "worker", "pull-request", "artifact"];

/// One side chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SideChat {
    pub id: String,
    pub project_id: String,
    /// From the first question until renamed.
    pub title: String,
    pub anchor: Option<SideChatAnchor>,
    pub state: SideChatState,
    /// The harness and model that answer, once the first answer ran.
    pub harness: Option<String>,
    pub model: Option<String>,
    /// Why the last answer failed.
    pub error: Option<String>,
    /// The last thing said, one line, for lists.
    pub last_line: Option<String>,
    pub archived: bool,
    /// When the coordinator was last sent a brief from it, if ever.
    #[serde(default)]
    pub brief_sent_at: Option<String>,
    /// Answers since that brief was drafted: what an update would tell. Counts every
    /// answer when no brief was sent.
    #[serde(default)]
    pub answers_since_brief: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Who said a side chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SideChatRole {
    /// The person.
    User,
    /// The side chat's answer.
    Assistant,
    /// A question the main coordinator asked through `read_side_chat`.
    Coordinator,
    /// A step on a brief's trail: sent, delivered, or what the coordinator
    /// did about it.
    Status,
}

impl SideChatRole {
    pub fn as_str(self) -> &'static str {
        match self {
            SideChatRole::User => "user",
            SideChatRole::Assistant => "assistant",
            SideChatRole::Coordinator => "coordinator",
            SideChatRole::Status => "status",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(SideChatRole::User),
            "assistant" => Some(SideChatRole::Assistant),
            "coordinator" => Some(SideChatRole::Coordinator),
            "status" => Some(SideChatRole::Status),
            _ => None,
        }
    }
}

/// A source an answer cites: `[n]` in the text is the n-th source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SideChatSource {
    /// `decision`, `issue`, `worker`, `pull-request`, `artifact`, `memory`,
    /// `file` or `web`.
    pub kind: String,
    /// The object's id, a file path, or a URL.
    #[serde(default)]
    pub id: Option<String>,
    pub title: String,
    /// One fact about it ("41 decisions").
    #[serde(default)]
    pub meta: Option<String>,
}

/// An action a side chat proposes. Nothing happens until the person
/// presses it in the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SideChatSuggestion {
    /// `answer_decision`, `file_issue`, `remember` or `send_to_coordinator`.
    pub action: String,
    /// The action in one sentence.
    pub text: String,
    /// `answer_decision`: the decision's number and the option's label.
    #[serde(default)]
    pub decision: Option<i64>,
    #[serde(default)]
    pub option: Option<String>,
    /// `file_issue`: the issue's title.
    #[serde(default)]
    pub title: Option<String>,
}

/// The suggestion actions a side chat may propose.
pub const SIDE_CHAT_ACTIONS: &[&str] = &[
    "answer_decision",
    "file_issue",
    "remember",
    "send_to_coordinator",
];

/// One message of a side chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SideChatMessage {
    pub id: String,
    pub chat_id: String,
    pub role: SideChatRole,
    /// Markdown; `[n]` cites the n-th source.
    pub text: String,
    #[serde(default)]
    pub sources: Vec<SideChatSource>,
    /// Questions the person can tap to ask next.
    #[serde(default)]
    pub follow_ups: Vec<String>,
    #[serde(default)]
    pub suggestions: Vec<SideChatSuggestion>,
    /// The brief a status step belongs to.
    #[serde(default)]
    pub brief_id: Option<String>,
    pub created_at: String,
}

/// What a brief asks the coordinator side for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BriefIntent {
    /// Queued for the coordinator's next turn.
    Do,
    /// The coordinator's inbox: starts no turn.
    Context,
    /// Proposed for Project memory.
    Remember,
    /// A decision with options, in Needs you.
    Decide,
}

impl BriefIntent {
    pub fn as_str(self) -> &'static str {
        match self {
            BriefIntent::Do => "do",
            BriefIntent::Context => "context",
            BriefIntent::Remember => "remember",
            BriefIntent::Decide => "decide",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "do" => Some(BriefIntent::Do),
            "context" => Some(BriefIntent::Context),
            "remember" => Some(BriefIntent::Remember),
            "decide" => Some(BriefIntent::Decide),
            _ => None,
        }
    }

    /// The word the app shows for it.
    pub fn word(self) -> &'static str {
        match self {
            BriefIntent::Do => "Do this",
            BriefIntent::Context => "For context",
            BriefIntent::Remember => "Remember",
            BriefIntent::Decide => "Needs a decision",
        }
    }
}

/// Where a brief is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BriefState {
    /// Drafted by the side chat; the person edits it before it goes.
    Draft,
    /// Waiting for the coordinator's turn to end.
    Queued,
    /// The coordinator, its inbox, memory review or Needs you has it.
    Delivered,
    /// Delivery failed; `error` says why.
    Failed,
    /// Withdrawn before delivery.
    Withdrawn,
}

impl BriefState {
    pub fn as_str(self) -> &'static str {
        match self {
            BriefState::Draft => "draft",
            BriefState::Queued => "queued",
            BriefState::Delivered => "delivered",
            BriefState::Failed => "failed",
            BriefState::Withdrawn => "withdrawn",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "draft" => Some(BriefState::Draft),
            "queued" => Some(BriefState::Queued),
            "delivered" => Some(BriefState::Delivered),
            "failed" => Some(BriefState::Failed),
            "withdrawn" => Some(BriefState::Withdrawn),
            _ => None,
        }
    }
}

/// A side chat's hand-off: a short brief and a reference, never the
/// transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SideChatBrief {
    pub id: String,
    pub chat_id: String,
    pub project_id: String,
    pub intent: BriefIntent,
    /// One line.
    pub ask: String,
    /// The facts behind it.
    #[serde(default)]
    pub because: Vec<String>,
    #[serde(default)]
    pub still_open: Vec<String>,
    /// `decide`: the options to put to the person.
    #[serde(default)]
    pub options: Vec<DecisionOption>,
    #[serde(default)]
    pub sources: Vec<SideChatSource>,
    pub state: BriefState,
    /// Whether it carries only what changed since the last brief sent.
    pub update: bool,
    /// `do`: the coordinator message it went as.
    pub outbox_id: Option<String>,
    /// `decide`: the decision it opened.
    pub decision_id: Option<String>,
    pub error: Option<String>,
    pub sent_at: Option<String>,
    pub created_at: String,
}

/// `GET /v1/side-chats/{id}`: a side chat with its messages and briefs,
/// oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SideChatDetail {
    pub chat: SideChat,
    pub messages: Vec<SideChatMessage>,
    pub briefs: Vec<SideChatBrief>,
}

/// `POST /v1/projects/{id}/side-chats`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewSideChat {
    /// The first question; the chat starts answering it at once.
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub anchor: Option<SideChatAnchor>,
    #[serde(default)]
    pub title: Option<String>,
    /// The model to answer with, in place of the harness's smaller default.
    #[serde(default)]
    pub model: Option<String>,
}

/// `POST /v1/side-chats/{id}/messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SideChatAsk {
    pub text: String,
}

/// `PATCH /v1/side-chats/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UpdateSideChat {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub archived: Option<bool>,
}

/// `POST /v1/side-chats/{id}/briefs/{brief}:send`: the brief as the person
/// edited it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SendBrief {
    pub intent: BriefIntent,
    pub ask: String,
    #[serde(default)]
    pub because: Vec<String>,
    #[serde(default)]
    pub still_open: Vec<String>,
    #[serde(default)]
    pub options: Vec<DecisionOption>,
}

/// A side chat's brief carried by a message to the coordinator. A draft
/// goes as the person edited it here; one sent before goes as it was sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AttachedBrief {
    pub chat_id: String,
    pub brief_id: String,
    /// A draft's text as edited; left empty, the draft's own.
    #[serde(default)]
    pub ask: String,
    #[serde(default)]
    pub because: Vec<String>,
    #[serde(default)]
    pub still_open: Vec<String>,
}

/// `POST /v1/side-chats/{id}/briefs`: with `ask`, a draft written as given
/// (from a suggestion) instead of one the side chat drafts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewBrief {
    #[serde(default)]
    pub intent: Option<BriefIntent>,
    #[serde(default)]
    pub ask: Option<String>,
}
