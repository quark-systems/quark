//! Harness session logs, parsed into neutral transcript entries.
//!
//! Every supported harness writes an append-only JSONL session log. This crate
//! knows where each one lives ([`locate`]), how to read only what was
//! appended since a byte offset ([`read_from`]), and how to turn one log line
//! into zero or more [`TranscriptEntry`] values ([`SessionFormat::parse_line`]).
//! Chat output comes from these logs, never from the terminal screen.
//!
//! Supported formats:
//!
//! - [`SessionFormat::Claude`]: Claude Code,
//!   `<config dir>/projects/<cwd slug>/<session id>.jsonl`.
//! - [`SessionFormat::Codex`]: Codex CLI rollouts,
//!   `<codex home>/sessions/YYYY/MM/DD/rollout-<ts>-<id>.jsonl`.
//! - [`SessionFormat::Pi`]: Pi coding agent,
//!   `<agent dir>/sessions/--<cwd slug>--/<ts>_<id>.jsonl`.
//! - [`SessionFormat::Kiro`]: Kiro CLI's V3 engine,
//!   `<kiro home>/sessions/<workspace hash>/sess_<id>/messages.jsonl`, beside a
//!   `session.json` naming its working directories.
//! - [`SessionFormat::Antigravity`]: Antigravity CLI (`agy`),
//!   `<app data>/brain/<conversation id>/.system_generated/logs/transcript_full.jsonl`,
//!   the folder's newest conversation named in `cache/last_conversations.json`.
//!
//! IBM Bob keeps no log file: its conversation is rows of its database,
//! read through [`bob_db`] and parsed one row at a time ([`parse_bob_message`]).
//! OpenCode keeps a database too, read a session at a time ([`opencode`]).

pub mod antigravity;
mod bob;
pub mod bob_db;
mod claude;
mod codex;
mod kiro;
mod locate;
pub mod opencode;
mod pi;
mod rate_limit;
mod reader;
pub mod sqlite;
mod tool;
mod usage;

pub use bob::parse_bob_message;
pub use kiro::set_session_model;
pub use locate::{codex_one_offs, is_codex_one_off, locate, locate_since, SessionRoots};
pub use quark_systems::{
    CompactionInfo, CompactionTrigger, ToolDiffLine, ToolDiffLineKind, ToolInfo, ToolKind,
    TranscriptEntry, TranscriptRole,
};
pub use rate_limit::{ApiError, RateLimit};
pub use reader::{read_bytes, read_from, read_inputs, ReadBatch, MAX_BATCH_BYTES};
pub use tool::MAX_DIFF_LINES;
pub use usage::{read_turns, ModelUsage, TurnUsage, UsageCursor, BOBCOIN, KIRO_CREDIT};

use serde_json::Value;

/// Longest `text` an entry carries; longer text is cut on a character
/// boundary and marked `truncated`.
pub const MAX_TEXT_BYTES: usize = 16 * 1024;

/// Longest compaction summary an entry carries: a summary is the whole
/// conversation's memory, so it gets more room than a message.
pub const MAX_SUMMARY_BYTES: usize = 64 * 1024;

/// A harness session-log format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionFormat {
    Claude,
    Codex,
    Pi,
    Kiro,
    Antigravity,
}

impl SessionFormat {
    pub const ALL: [SessionFormat; 5] = [
        SessionFormat::Claude,
        SessionFormat::Codex,
        SessionFormat::Pi,
        SessionFormat::Kiro,
        SessionFormat::Antigravity,
    ];

    /// The formats of harnesses that can run a coordinator, searched for a
    /// Project's coordinator log. IBM Bob keeps no log.
    pub const COORDINATOR: [SessionFormat; 5] = [
        SessionFormat::Claude,
        SessionFormat::Codex,
        SessionFormat::Pi,
        SessionFormat::Kiro,
        SessionFormat::Antigravity,
    ];

    /// The format a harness writes, by the harness name the engine reports:
    /// firstmate's name or the native engine's manifest id.
    pub fn for_harness(harness: &str) -> Option<SessionFormat> {
        match harness {
            "claude" | "claude-code" => Some(SessionFormat::Claude),
            "codex" => Some(SessionFormat::Codex),
            "pi" | "pi-signed" => Some(SessionFormat::Pi),
            "kiro" => Some(SessionFormat::Kiro),
            "antigravity" | "agy" => Some(SessionFormat::Antigravity),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionFormat::Claude => "claude",
            SessionFormat::Codex => "codex",
            SessionFormat::Pi => "pi",
            SessionFormat::Kiro => "kiro",
            SessionFormat::Antigravity => "antigravity",
        }
    }

    /// Entries in one log line. Lines that are not JSON, or that record
    /// bookkeeping rather than conversation, yield nothing.
    pub fn parse_line(self, line: &str) -> Vec<TranscriptEntry> {
        match serde_json::from_str::<Value>(line) {
            Ok(v) => self.parse_value(&v),
            Err(_) => Vec::new(),
        }
    }

    /// Entries in one already-parsed log line.
    pub fn parse_value(self, v: &Value) -> Vec<TranscriptEntry> {
        match self {
            SessionFormat::Claude => claude::parse(v),
            SessionFormat::Codex => codex::parse(v),
            SessionFormat::Pi => pi::parse(v),
            SessionFormat::Kiro => kiro::parse(v),
            SessionFormat::Antigravity => antigravity::parse(v),
        }
    }

    /// What the harness recorded taking from its input in one already-parsed
    /// log line: the text of each user message and, for Claude Code, of
    /// input it queued while a turn ran, which its log never holds as a user
    /// message. For confirming that something typed in arrived; conversation
    /// comes from [`Self::parse_value`].
    pub fn input(self, v: &Value) -> Vec<String> {
        match self {
            SessionFormat::Claude => claude::input(v),
            _ => self
                .parse_value(v)
                .into_iter()
                .filter(|e| e.role == TranscriptRole::User)
                .map(|e| e.text)
                .collect(),
        }
    }

    /// The rate limit one already-parsed log line reports, if it reports
    /// one. Claude Code and Codex only; see [`RateLimit`] for the lines
    /// matched.
    pub fn rate_limit(self, v: &Value) -> Option<RateLimit> {
        match self {
            SessionFormat::Claude => rate_limit::claude(v),
            SessionFormat::Codex => rate_limit::codex(v),
            SessionFormat::Pi | SessionFormat::Kiro | SessionFormat::Antigravity => None,
        }
    }

    /// The refused sign-in one already-parsed log line reports, if it
    /// reports one. Claude Code and Codex only.
    pub fn auth_error(self, v: &Value) -> Option<ApiError> {
        match self {
            SessionFormat::Claude => rate_limit::claude_auth_error(v),
            SessionFormat::Codex => rate_limit::codex_auth_error(v),
            SessionFormat::Pi | SessionFormat::Kiro | SessionFormat::Antigravity => None,
        }
    }

    /// The passing API error one already-parsed log line reports, if it
    /// reports one. Claude Code only; see [`ApiError`].
    pub fn api_error(self, v: &Value) -> Option<ApiError> {
        match self {
            SessionFormat::Claude => rate_limit::claude_api_error(v),
            _ => None,
        }
    }
}

/// Builds an entry, dropping empty text and enforcing [`MAX_TEXT_BYTES`].
pub(crate) fn entry(role: TranscriptRole, text: &str, ts: Option<&str>) -> Option<TranscriptEntry> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (text, truncated) = cap(trimmed);
    Some(TranscriptEntry {
        role,
        text,
        tool_name: None,
        tool_call_id: None,
        is_error: false,
        truncated,
        ts: ts.map(str::to_string),
        tool: None,
        turn_end: false,
        compaction: None,
    })
}

/// The harness ended its turn here: an `assistant` entry with empty text and
/// [`TranscriptEntry::turn_end`] set. Readers that know the field end the
/// turn without showing anything; older ones see an empty answer, which also
/// ends it.
pub(crate) fn turn_end(ts: Option<&str>) -> TranscriptEntry {
    TranscriptEntry {
        role: TranscriptRole::Assistant,
        text: String::new(),
        tool_name: None,
        tool_call_id: None,
        is_error: false,
        truncated: false,
        ts: ts.map(str::to_string),
        tool: None,
        turn_end: true,
        compaction: None,
    }
}

/// A tool call or result. Unlike [`entry`], empty text is kept: a tool that
/// printed nothing still ran.
pub(crate) fn tool_entry(
    role: TranscriptRole,
    text: &str,
    name: Option<&str>,
    call_id: Option<&str>,
    is_error: bool,
    ts: Option<&str>,
) -> TranscriptEntry {
    let (text, truncated) = cap(text.trim_end());
    TranscriptEntry {
        role,
        text,
        tool_name: name.map(str::to_string),
        tool_call_id: call_id.map(str::to_string),
        is_error,
        truncated,
        ts: ts.map(str::to_string),
        tool: None,
        turn_end: false,
        compaction: None,
    }
}

/// A tool call: its input as text, plus a readable [`ToolInfo`]. `cwd` is
/// the agent's working directory when the log line records it.
pub(crate) fn tool_call(
    input: Option<&Value>,
    name: Option<&str>,
    call_id: Option<&str>,
    ts: Option<&str>,
    cwd: Option<&str>,
) -> TranscriptEntry {
    let mut e = tool_entry(
        TranscriptRole::ToolCall,
        &input_text(input),
        name,
        call_id,
        false,
        ts,
    );
    e.tool = Some(tool::describe(
        name.unwrap_or(""),
        input.unwrap_or(&Value::Null),
        cwd,
    ));
    e
}

/// A `compaction` entry: `text` is the one-line account readers without
/// [`TranscriptEntry::compaction`] show, built from `info`.
pub(crate) fn compaction(info: CompactionInfo, ts: Option<&str>) -> TranscriptEntry {
    let by = match info.trigger {
        Some(CompactionTrigger::Auto) => {
            format!("{} compacted the conversation on its own", info.harness)
        }
        _ => format!("{} compacted the conversation", info.harness),
    };
    let size = info
        .tokens_before
        .map(|t| format!(" at {}k tokens", (t + 500) / 1000))
        .unwrap_or_default();
    TranscriptEntry {
        role: TranscriptRole::Compaction,
        text: format!("{by}{size}"),
        tool_name: None,
        tool_call_id: None,
        is_error: false,
        truncated: false,
        ts: ts.map(str::to_string),
        tool: None,
        turn_end: false,
        compaction: Some(info),
    }
}

/// A `compaction_summary` entry, capped at [`MAX_SUMMARY_BYTES`]; none for
/// a blank summary.
pub(crate) fn compaction_summary(text: &str, ts: Option<&str>) -> Option<TranscriptEntry> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (text, truncated) = cap_at(trimmed, MAX_SUMMARY_BYTES);
    Some(TranscriptEntry {
        role: TranscriptRole::CompactionSummary,
        text,
        tool_name: None,
        tool_call_id: None,
        is_error: false,
        truncated,
        ts: ts.map(str::to_string),
        tool: None,
        turn_end: false,
        compaction: None,
    })
}

fn cap(s: &str) -> (String, bool) {
    cap_at(s, MAX_TEXT_BYTES)
}

fn cap_at(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_string(), false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

/// Text of a JSON value that is either a string or an array of
/// `{"type": "text" | "input_text" | "output_text", "text": ...}` blocks.
pub(crate) fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|b| match b {
                Value::String(s) => Some(s.as_str()),
                _ => match b.get("type").and_then(Value::as_str) {
                    Some("text" | "input_text" | "output_text") => {
                        b.get("text").and_then(Value::as_str)
                    }
                    _ => None,
                },
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A tool's input as display text: strings as-is, anything else as compact
/// JSON.
pub(crate) fn input_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

pub(crate) fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_long_text_on_a_char_boundary() {
        let long = "é".repeat(MAX_TEXT_BYTES);
        let e = entry(TranscriptRole::Assistant, &long, None).unwrap();
        assert!(e.truncated);
        assert!(e.text.len() <= MAX_TEXT_BYTES);
        assert!(e.text.chars().all(|c| c == 'é'));
    }

    #[test]
    fn drops_blank_text() {
        assert!(entry(TranscriptRole::User, "  \n", None).is_none());
    }

    #[test]
    fn non_json_lines_yield_nothing() {
        for f in SessionFormat::ALL {
            assert!(f.parse_line("not json").is_empty());
            assert!(f.parse_line("").is_empty());
        }
    }

    #[test]
    fn harness_names_map_to_formats() {
        assert_eq!(
            SessionFormat::for_harness("claude"),
            Some(SessionFormat::Claude)
        );
        assert_eq!(
            SessionFormat::for_harness("codex"),
            Some(SessionFormat::Codex)
        );
        // The native engine reports Claude Code by its manifest id.
        assert_eq!(
            SessionFormat::for_harness("claude-code"),
            Some(SessionFormat::Claude)
        );
        assert_eq!(SessionFormat::for_harness("pi"), Some(SessionFormat::Pi));
        assert_eq!(
            SessionFormat::for_harness("kiro"),
            Some(SessionFormat::Kiro)
        );
        assert_eq!(
            SessionFormat::for_harness("antigravity"),
            Some(SessionFormat::Antigravity)
        );
        assert_eq!(SessionFormat::for_harness("bob"), None);
    }
}
