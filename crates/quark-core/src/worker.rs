//! The worker protocol: how a worker talks to the engine.
//!
//! Three transports carry the same four messages: quarkd's MCP tools
//! (`report`, `ask`, `learned`, `done`), harness hooks POSTing to quarkd,
//! and a file fallback for harnesses with neither. Every message lands in
//! the event log as a [`crate::event::kinds::WORKER`] event whose payload is
//! a [`WorkerEnvelope`].

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{EventId, Result, TaskId};

/// How much a review finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Must be fixed before the change merges.
    Blocking,
    /// Worth doing; the change can merge without it.
    Suggestion,
}

/// One thing a reviewer found in a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    /// Relative to the repo's root; `None` for the change as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// In the file as the change leaves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// What is wrong and when it goes wrong.
    pub message: String,
}

/// How one feature behaved when a verifier used it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureOutcome {
    /// It did what a person expects.
    Passed,
    /// It did not.
    Failed,
    /// It could not be tried here.
    Skipped,
}

/// One feature a verifier tried in the running app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeatureResult {
    pub feature: String,
    pub result: FeatureOutcome,
    /// What it did and what came of it, or why it could not be tried.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Files in the verifier's worktree that show it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
}

/// What a worker can say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum WorkerMessage {
    /// Progress or state the coordinator may need, such as `working`,
    /// `blocked` or `paused` with a note.
    Report {
        state: String,
        note: String,
        /// The decision key a report states explicitly, as firstmate's
        /// `blocked: [key=<slug>] ...` does: answering it resumes the task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        /// Pull requests the worker named while still working, such as one
        /// it just opened: recorded on the task at once, not only at `done`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pull_requests: Vec<String>,
    },
    /// A pull request named while still working (`pr: <link>`, or the
    /// `pull_request` tool): recorded on the task at once, but not a
    /// progress report, so it never starts a round. It also only
    /// marks a steer as read, not answered: the steer still holds a
    /// merge until a turn ends or the worker reports. Only a real
    /// progress report (`working`, `blocked`, …) starts a round.
    PullRequest {
        pull_requests: Vec<String>,
        note: String,
    },
    /// A question. `key` stays the same if the worker asks again.
    Ask { key: String, question: String },
    /// Something worth keeping in Project memory.
    Learned { fact: String },
    /// Publish a file from the worker's worktree to the Project's library:
    /// the status-file form of the MCP `artifact` tool
    /// (`artifact [path=docs/plan.md]: Migration plan`).
    Artifact {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slug: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
    },
    /// The deliverable is ready: a pull request, a branch or a report.
    Done {
        summary: String,
        /// The pull request, or the first of several: a stack lists its
        /// bottom one here.
        pull_request: Option<String>,
        /// Every further pull request of the same deliverable, in order: a
        /// stack's next one up comes next.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        more_pull_requests: Vec<String>,
    },
    /// A review task's whole result: what it found in the change.
    Review {
        summary: String,
        #[serde(default)]
        findings: Vec<Finding>,
        /// What it tried in the running app, when it was asked to.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<FeatureResult>,
    },
    /// A harness signal from hooks (`busy`, `turn_end`).
    Signal { signal: String },
    /// A permission request a harness asked before acting (OpenCode's
    /// `permission.asked`), raised by the supervisor as the worker's
    /// question. `resources` and `save` are the harness's own words,
    /// untrusted: shown truncated, never acted on. `save` holds the
    /// patterns an `always` answer would approve.
    PermissionAsked {
        request_id: String,
        session_id: String,
        action: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        resources: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        save: Vec<String>,
    },
    /// The answer to a [`PermissionAsked`](Self::PermissionAsked), given
    /// in the harness's terminal or through its plugin (`once`, `always`
    /// or `reject`).
    PermissionReplied {
        request_id: String,
        session_id: String,
        reply: String,
    },
    /// A form a harness opened for a question (OpenCode's
    /// `form.created`, from its `question` tool or another form),
    /// raised by the supervisor as the worker's question. Field titles,
    /// descriptions and option labels are the harness's words,
    /// untrusted: shown truncated, never acted on. `nested` is whether
    /// the session is a subagent's.
    FormAsked {
        form_id: String,
        session_id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<FormField>,
        /// Keys (or, when a field had no key, a placeholder) of fields
        /// the plugin left out because they did not parse, so the
        /// question can say what is missing instead of hiding it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dropped: Vec<String>,
        #[serde(default)]
        nested: bool,
    },
    /// The answer to a [`FormAsked`](Self::FormAsked), given through
    /// the harness's API by the plugin or at its terminal.
    FormReplied {
        form_id: String,
        session_id: String,
        answer: serde_json::Value,
    },
    /// A [`FormAsked`](Self::FormAsked) closed without an answer
    /// (OpenCode's `form.cancelled`): cancelled is not answered.
    FormCancelled { form_id: String, session_id: String },
    /// The plugin's reply to a form through the API was refused:
    /// the answer is dropped (the coordinator can answer again) and
    /// the form stays open.
    FormReplyFailed {
        form_id: String,
        session_id: String,
        error: String,
        /// Id of the answer or cancel OpenCode refused, when known:
        /// only that one is dropped, a newer one is kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer_id: Option<String>,
    },
}

/// One field of a harness form (OpenCode's `form.created` fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormField {
    pub key: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// OpenCode's field type: `string`, `number`, `integer`,
    /// `boolean`, `multiselect` or `external` (a URL a person opens).
    #[serde(rename = "type")]
    pub field_type: String,
    /// Bounds for `number`/`integer` fields, when OpenCode gives them
    /// (OpenCode names them `minimum`/`maximum`).
    #[serde(rename = "minimum", default, skip_serializing_if = "Option::is_none")]
    pub min: Option<serde_json::Number>,
    #[serde(rename = "maximum", default, skip_serializing_if = "Option::is_none")]
    pub max: Option<serde_json::Number>,
    /// Length bounds for `string` fields, in characters.
    #[serde(rename = "minLength", default, skip_serializing_if = "Option::is_none")]
    pub min_length: Option<usize>,
    #[serde(rename = "maxLength", default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    /// Pattern a `string` answer must match, when OpenCode gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Item bounds for `multiselect` fields.
    #[serde(rename = "minItems", default, skip_serializing_if = "Option::is_none")]
    pub min_items: Option<usize>,
    #[serde(rename = "maxItems", default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    /// The link an `external` field asks a person to open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<FormOption>,
    #[serde(default)]
    pub required: bool,
    /// Free text is allowed beside the options.
    #[serde(default)]
    pub custom: bool,
}

/// One choice of a [`FormField`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormOption {
    pub value: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
}

impl FormOption {
    pub fn display(&self) -> &str {
        if self.label.is_empty() {
            &self.value
        } else {
            &self.label
        }
    }
}

impl WorkerMessage {
    /// Every pull request a `done` names, in order, each once.
    pub fn pull_requests(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let WorkerMessage::Done {
            pull_request,
            more_pull_requests,
            ..
        } = self
        {
            for pr in pull_request.iter().chain(more_pull_requests) {
                if !out.contains(pr) {
                    out.push(pr.clone());
                }
            }
        }
        out
    }

    /// Every pull request the message names, whatever its kind: a `done`'s,
    /// then a report's, in order, each once.
    pub fn mentioned_pull_requests(&self) -> Vec<String> {
        match self {
            WorkerMessage::Report { pull_requests, .. }
            | WorkerMessage::PullRequest { pull_requests, .. } => {
                let mut out: Vec<String> = Vec::new();
                for pr in pull_requests {
                    if !out.contains(pr) {
                        out.push(pr.clone());
                    }
                }
                out
            }
            _ => self.pull_requests(),
        }
    }
}

/// Which transport a message came in on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Mcp,
    Hook,
    File,
    /// Read off the worker's screen by the supervisor: a prompt waiting
    /// for a keypress, asked on the worker's behalf.
    Screen,
}

/// Where a status-file line ends in its file: the file's identity (device
/// and inode) and the byte just past the line. A delivery records the
/// same pair for the file as it stood when the message was typed, so a
/// line at or below that length in the same file was already there before
/// the message was typed and never answers it, however late it is polled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusMark {
    pub identity: String,
    /// Byte just past the line (or, at delivery, the file's length).
    pub len: u64,
    /// How many times the file was cut in place (its length fell below the
    /// reader's cursor) before this line or mark. A line from a later epoch
    /// was written after the cut, so it is not at or below an older mark
    /// merely because it is short.
    #[serde(default)]
    pub epoch: u64,
}

/// Payload of a worker event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerEnvelope {
    pub task: TaskId,
    /// The worker generation (changes on relaunch), so a late message from a
    /// replaced worker can be told apart.
    pub generation: String,
    pub via: Transport,
    pub message: WorkerMessage,
    /// Where a `File` message's line ends in the status file; `None` for
    /// other transports and for status files whose identity could not be
    /// read. Older events leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<StatusMark>,
}

/// Receives worker messages from any transport and records them.
///
/// `receive` must append the message to the event log before returning, so
/// a crash after `Ok` never loses it. A message from a replaced worker (a
/// generation other than the task's current one) is still recorded, then
/// answered with [`crate::CoreError::Refused`] so the old worker stops.
#[async_trait]
pub trait WorkerProtocol: Send + Sync {
    async fn receive(&self, envelope: WorkerEnvelope) -> Result<EventId>;
}
