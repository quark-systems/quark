//! Kiro CLI V3 session logs: `messages.jsonl`, one event per line, each
//! `{"id", "timestamp", "payload": {"type", ...}}`. `user` and `assistant`
//! carry `content` (a string or text blocks); an assistant event whose
//! `operationType` is `Reasoning` is the model's thinking. `tool_call` and
//! `tool_result` are tool use. `turn_start`, `turn_end` and `usage_summary`
//! are bookkeeping (the last carries the turn's credits, read by
//! [`crate::read_turns`]).
//!
//! A compaction is a `tombstone` of kind `summarization` (its metadata
//! counts the log entries it replaced), then an assistant event whose
//! `operationType` is `Summary` holding the summary: a
//! [`TranscriptRole::Compaction`] entry and a
//! [`TranscriptRole::CompactionSummary`] entry. The reply Kiro writes
//! after it is an ordinary assistant event.
//!
//! A message typed while Kiro works steers the running turn: Kiro records
//! it wrapped in a `[LIVE STEERING …]` note that asks the model to report
//! how it handled it as `[STEERING <id>: …]`. The wrapper is read as the
//! message inside it and those reports are left out of replies, so a wake
//! or a person's message reads as it was typed, whenever it arrived.

use serde_json::Value;

use crate::{
    entry, str_at, tool_call, tool_entry, CompactionInfo, TranscriptEntry, TranscriptRole,
};

pub(crate) fn parse(v: &Value) -> Vec<TranscriptEntry> {
    let Some(p) = v.get("payload") else {
        return Vec::new();
    };
    let ts = str_at(v, "timestamp");
    let content = text(p.get("content").unwrap_or(&Value::Null));
    let id = || {
        str_at(p, "toolUseId")
            .or_else(|| str_at(p, "toolCallId"))
            .or_else(|| str_at(p, "callId"))
    };
    match str_at(p, "type") {
        Some("user") => unsteer(&content)
            .into_iter()
            .filter_map(|text| entry(TranscriptRole::User, text, ts))
            .collect(),
        Some("tombstone") if str_at(p, "kind") == Some("summarization") => {
            let info = CompactionInfo {
                harness: "Kiro".into(),
                messages_before: p
                    .pointer("/metadata/truncatedMessageCount")
                    .and_then(Value::as_u64),
                ..CompactionInfo::default()
            };
            vec![crate::compaction(info, ts)]
        }
        Some("assistant") if str_at(p, "operationType") == Some("Summary") => {
            crate::compaction_summary(&content, ts)
                .into_iter()
                .collect()
        }
        Some("assistant") => {
            let role = if str_at(p, "operationType") == Some("Reasoning") {
                TranscriptRole::Thinking
            } else {
                TranscriptRole::Assistant
            };
            entry(role, &drop_steering_reports(&content), ts)
                .into_iter()
                .collect()
        }
        Some("tool_call") => {
            let input = p
                .get("input")
                .or_else(|| p.get("arguments"))
                .or_else(|| p.get("args"));
            let name = str_at(p, "toolName").or_else(|| str_at(p, "name"));
            match input.and_then(mcp_call) {
                Some((name, args)) => vec![tool_call(Some(args), Some(&name), id(), ts, None)],
                None => vec![tool_call(input, name, id(), ts, None)],
            }
        }
        Some("tool_result") => vec![tool_entry(
            TranscriptRole::ToolResult,
            &content,
            str_at(p, "toolName").or_else(|| str_at(p, "name")),
            id(),
            p.get("isError").and_then(Value::as_bool).unwrap_or(false)
                || matches!(str_at(p, "status"), Some("error" | "failed")),
            ts,
        )],
        _ => Vec::new(),
    }
}

/// An MCP tool call, which Kiro records as the generic `tool_call` tool with
/// `{"tool_id": "tool::<server>::<tool>", "arguments": {...}}` (older builds
/// leave out the `tool::`). Returns it under Claude Code's
/// `mcp__<server>__<tool>` name with its own arguments, so the app knows the
/// coordinator's `ask_user` and `publish_artifact` calls whatever the harness.
fn mcp_call(args: &Value) -> Option<(String, &Value)> {
    let id = str_at(args, "tool_id")?;
    let (server, tool) = id.strip_prefix("tool::").unwrap_or(id).split_once("::")?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((format!("mcp__{server}__{tool}"), args.get("arguments")?))
}

/// Text of `content`: a string, or blocks of `{"kind": "text", "data"}` or
/// `{"type": "text", "text"}`.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|b| match b {
                Value::String(s) => Some(s.as_str()),
                _ if str_at(b, "kind") == Some("text") => str_at(b, "data"),
                _ if str_at(b, "type") == Some("text") => str_at(b, "text"),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Opens the note Kiro wraps a steering message in.
const STEERING: &str = "[LIVE STEERING";

/// The messages steering notes wrap (`<user_message id="steer-…">…
/// </user_message>`), or `text` itself when it is not one. Kiro writes the
/// steers that queued up during one tool call as a single user event, one
/// note after another, so each note's message is read on its own.
fn unsteer(text: &str) -> Vec<&str> {
    const OPEN: &str = "<user_message";
    const CLOSE: &str = "</user_message>";
    if !text.trim_start().starts_with(STEERING) {
        return vec![text];
    }
    let mut messages = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        let Some(start) = rest[i..].find('>').map(|j| i + j + 1) else {
            break;
        };
        let Some(end) = rest[start..].find(CLOSE).map(|j| start + j) else {
            break;
        };
        messages.push(rest[start..end].trim());
        rest = &rest[end + CLOSE.len()..];
    }
    if messages.is_empty() {
        vec![text]
    } else {
        messages
    }
}

/// `text` without the `[STEERING steer-…: …]` reports a steering note asks
/// for. A report runs to the first `]` that ends a line.
fn drop_steering_reports(text: &str) -> String {
    const REPORT: &str = "[STEERING steer-";
    if !text.contains(REPORT) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(REPORT) {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let end = after.match_indices(']').map(|(j, _)| j + 1).find(|&j| {
            let line = after[j..].split(['\n', '\r']).next().unwrap_or("");
            line.trim().is_empty()
        });
        match end {
            Some(j) => rest = &after[j..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    // Blank lines a report left behind.
    let mut joined = out.trim().to_string();
    while joined.contains("\n\n\n") {
        joined = joined.replace("\n\n\n", "\n\n");
    }
    joined
}

/// The model a session ran, from the `session.json` beside its log; Kiro's
/// automatic choice reads as `kiro-auto`.
pub(crate) fn session_model(log: &std::path::Path) -> Option<String> {
    let meta = std::fs::read(log.with_file_name("session.json")).ok()?;
    let meta: Value = serde_json::from_slice(&meta).ok()?;
    let model = str_at(&meta, "modelId")?.trim();
    Some(match model {
        "" | "auto" => "kiro-auto".to_string(),
        m => m.to_string(),
    })
}

/// Put a Kiro session back on `model`, returning whether anything changed.
/// After a refusal Kiro moves a conversation to a fallback model for good:
/// it records `{"payload":{"type":"session_metadata","key":"modelFallback",…}}`
/// in the session's log and writes the fallback as `modelId` in the
/// `session.json` beside it. An interactive `kiro-cli chat --resume --model X`
/// keeps running on that model, not X (Kiro 3.10.2), so both go: the
/// records are dropped, and `session.json` names `model` the way a
/// `--model` launch leaves it (`modelId`, `modelNamedBy` by the client, and
/// the context snapshot's display). Call it only while no Kiro process has
/// the session open.
pub fn set_session_model(log: &std::path::Path, model: &str) -> std::io::Result<bool> {
    let text = std::fs::read_to_string(log)?;
    let mut kept = String::with_capacity(text.len());
    let mut dropped = false;
    for line in text.split_inclusive('\n') {
        if is_model_fallback(line) {
            dropped = true;
        } else {
            kept.push_str(line);
        }
    }
    if dropped {
        write_replacing(log, kept.as_bytes())?;
    }
    let meta_path = log.with_file_name("session.json");
    let raw = match std::fs::read(&meta_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(dropped),
        Err(e) => return Err(e),
    };
    let mut meta: Value = serde_json::from_slice(&raw)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let Some(obj) = meta.as_object_mut() else {
        return Ok(dropped);
    };
    if obj.get("modelId").and_then(Value::as_str) == Some(model)
        && obj
            .get("modelNamedBy")
            .and_then(|n| n.get("modelId"))
            .and_then(Value::as_str)
            .is_none_or(|m| m == model)
    {
        return Ok(dropped);
    }
    obj.insert("modelId".into(), model.into());
    obj.insert(
        "modelNamedBy".into(),
        serde_json::json!({"modelId": model, "by": "client"}),
    );
    if obj.contains_key("contextSnapshotModelDisplay") {
        obj.insert(
            "contextSnapshotModelDisplay".into(),
            serde_json::json!({"modelId": model, "display": model}),
        );
    }
    let mut out = serde_json::to_vec_pretty(&meta)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    out.push(b'\n');
    write_replacing(&meta_path, &out)?;
    Ok(true)
}

/// Replace `path` with `bytes` in one step.
fn write_replacing(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".quark-tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn is_model_fallback(line: &str) -> bool {
    // Cheap test first: the log runs to megabytes of other records.
    if !line.contains("modelFallback") {
        return false;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    let p = &v["payload"];
    p["type"] == "session_metadata" && p["key"] == "modelFallback"
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn puts_a_session_back_on_its_model() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("messages.jsonl");
        let meta = dir.path().join("session.json");
        let fallback = r#"{"id":"f","payload":{"type":"session_metadata","key":"modelFallback","value":{"from":"claude-opus-5.5","to":"claude-opus-4.8","scope":"session","trigger":"refusal"}}}"#;
        let said = r#"{"id":"a","payload":{"type":"assistant","content":"the modelFallback key"}}"#;
        let usage = r#"{"id":"u","payload":{"type":"session_metadata","key":"contextUsage","value":{"usagePercentage":4}}}"#;
        std::fs::write(&log, format!("{said}\n{fallback}\n{usage}\n")).unwrap();
        std::fs::write(
            &meta,
            r#"{"id":"sess_1","modelId":"claude-opus-4.8","effortLevel":"medium","contextSnapshotModelDisplay":{"modelId":"claude-opus-4.8","display":"claude-opus-4.8"}}"#,
        )
        .unwrap();

        assert!(set_session_model(&log, "claude-opus-5.5").unwrap());
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("{said}\n{usage}\n")
        );
        let m: Value = serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
        assert_eq!(m["modelId"], "claude-opus-5.5");
        assert_eq!(
            m["modelNamedBy"],
            json!({"modelId": "claude-opus-5.5", "by": "client"})
        );
        assert_eq!(
            m["contextSnapshotModelDisplay"]["display"],
            "claude-opus-5.5"
        );
        assert_eq!(m["effortLevel"], "medium");
        assert_eq!(session_model(&log).as_deref(), Some("claude-opus-5.5"));
        // Already on it: nothing to do.
        assert!(!set_session_model(&log, "claude-opus-5.5").unwrap());
    }

    #[test]
    fn reads_a_steering_message_as_the_message_and_drops_its_report() {
        let steered = "[LIVE STEERING - New message from user]\n\nThe user sent a new message while you are working. As the currently active agent, adjust your approach if necessary based on this guidance.\n\n<user_message id=\"steer-249c\">\nWake prj_1#41: 1 item needs your judgment.\n- [merged] t1: merged.\n</user_message>\n\nIMPORTANT: After completing your work, include a brief note about how you handled this steering message. Use this exact format:\n\n[STEERING steer-249c: <describe what you did or why it wasn't applicable>]";
        let e = parse(&json!({"payload": {"type": "user", "content": steered}}));
        assert_eq!(e[0].role, TranscriptRole::User);
        assert_eq!(
            e[0].text,
            "Wake prj_1#41: 1 item needs your judgment.\n- [merged] t1: merged."
        );

        let reply = "Started t2 now that t1 merged.\n\n[STEERING steer-249c: started the waiting task [t2] after the merge]";
        let e = parse(&json!({"payload": {"type": "assistant", "content": reply}}));
        assert_eq!(e[0].text, "Started t2 now that t1 merged.");
        let middle = "One.\n[STEERING steer-1: noted]\nTwo.";
        let e = parse(&json!({"payload": {"type": "assistant", "content": middle}}));
        assert_eq!(e[0].text, "One.\n\nTwo.");
        // A reply that is only a report leaves nothing to show.
        let only = "[STEERING steer-1: not applicable]";
        assert!(parse(&json!({"payload": {"type": "assistant", "content": only}})).is_empty());
        // Ordinary text is untouched.
        let plain = "Use [brackets] freely.";
        let e = parse(&json!({"payload": {"type": "assistant", "content": plain}}));
        assert_eq!(e[0].text, plain);
    }

    #[test]
    fn reads_each_message_of_steering_notes_written_together() {
        let note = |id: &str, msg: &str| {
            format!("[LIVE STEERING - New message from user]\n\nThe user sent a new message while you are working. As the currently active agent, adjust your approach if necessary based on this guidance.\n\n<user_message id=\"{id}\">\n{msg}\n</user_message>\n\nIMPORTANT: After completing your work, include a brief note about how you handled this steering message. Use this exact format:\n\n[STEERING {id}: <describe what you did or why it wasn't applicable>]")
        };
        let first = "About \"t1: ship it\" (#/t/tsk_1):\nwhy did this stop?";
        let second = "About \"t1: ship it\" (#/t/tsk_1):\nwhat are you doing?";
        let both = format!(
            "{}\n\n{}",
            note("steer-d276", first),
            note("steer-b531", second)
        );
        let e = parse(&json!({"payload": {"type": "user", "content": both}}));
        let texts: Vec<_> = e.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, [first, second]);
        assert!(e.iter().all(|e| e.role == TranscriptRole::User));
        // The same notes as separate content blocks.
        let blocks = json!([{"kind": "text", "data": note("steer-1", first)},
                            {"kind": "text", "data": note("steer-2", second)}]);
        let e = parse(&json!({"payload": {"type": "user", "content": blocks}}));
        assert_eq!(e.len(), 2);
        assert_eq!(e[1].text, second);
    }

    #[test]
    fn reads_a_compaction_and_its_summary() {
        // Shapes from a Kiro CLI V3 log (2026-12-01).
        let lines = [
            json!({"id": "t", "timestamp": "2026-12-01T16:44:13.620Z", "payload": {
                "type": "tombstone", "kind": "summarization",
                "effectiveFromMessageId": "context_snapshot_fc77",
                "metadata": {"truncatedMessageCount": 7335, "truncatedAt": "2026-12-01T16:44:13.620Z"}}}),
            json!({"id": "s", "timestamp": "2026-12-01T16:44:13.620Z", "payload": {
                "type": "assistant", "operationType": "Summary", "executionId": "e1",
                "content": "## Overview\nI'm the coordinator.\n\n## Goal\nShip it."}}),
            json!({"id": "r", "payload": {"type": "assistant", "operationType": "Say",
                "content": "Ahoy captain."}}),
        ];
        let e: Vec<_> = lines.iter().flat_map(parse).collect();
        let roles: Vec<_> = e.iter().map(|e| e.role).collect();
        assert_eq!(
            roles,
            [
                TranscriptRole::Compaction,
                TranscriptRole::CompactionSummary,
                TranscriptRole::Assistant
            ]
        );
        let info = e[0].compaction.as_ref().unwrap();
        assert_eq!(info.harness, "Kiro");
        assert_eq!(info.messages_before, Some(7335));
        assert_eq!(e[0].text, "Kiro compacted the conversation");
        assert!(e[1].text.starts_with("## Overview"));
        assert_eq!(e[2].text, "Ahoy captain.");
    }

    #[test]
    fn reads_mcp_tool_calls_under_their_own_names() {
        let call = |id: &str| {
            json!({"id": "c", "payload": {"type": "tool_call", "toolCallId": "toolu_1",
                "toolName": "tool_call", "status": "pending", "title": "Tool Call",
                "args": {"tool_id": id, "arguments": {"question": "Ship it?", "options": ["Yes", "No"]}}}})
        };
        for id in [
            "tool::quark-coordinator::ask_user",
            "quark-coordinator::ask_user",
        ] {
            let e = parse(&call(id));
            assert_eq!(e.len(), 1);
            assert_eq!(
                e[0].tool_name.as_deref(),
                Some("mcp__quark-coordinator__ask_user")
            );
            assert_eq!(e[0].tool_call_id.as_deref(), Some("toolu_1"));
            let input: Value = serde_json::from_str(&e[0].text).unwrap();
            assert_eq!(input["question"], "Ship it?");
            assert_eq!(
                e[0].tool.as_ref().unwrap().title,
                "quark-coordinator: ask_user"
            );
        }
        // A tool_call without a tool id stays as Kiro named it.
        let e = parse(&json!({"id": "c", "payload": {"type": "tool_call",
            "toolName": "tool_call", "args": {"x": 1}}}));
        assert_eq!(e[0].tool_name.as_deref(), Some("tool_call"));
    }

    #[test]
    fn reads_prompts_replies_thinking_and_tools() {
        let lines = [
            json!({"id": "u1", "timestamp": "2026-10-21T10:00:00Z",
                "payload": {"type": "user", "content": "fix the test"}}),
            json!({"id": "a1", "payload": {"type": "assistant", "operationType": "Reasoning",
                "content": [{"kind": "text", "data": "thinking"}]}}),
            json!({"id": "a2", "payload": {"type": "assistant", "content": "On it."}}),
            json!({"id": "t1", "payload": {"type": "tool_call", "toolName": "shell",
                "toolUseId": "x", "input": {"command": "cargo test"}}}),
            json!({"id": "t2", "payload": {"type": "tool_result", "toolUseId": "x",
                "content": "ok", "status": "success"}}),
            json!({"id": "s", "payload": {"type": "turn_start", "executionId": "e1"}}),
        ];
        let e: Vec<_> = lines.iter().flat_map(parse).collect();
        let roles: Vec<_> = e.iter().map(|e| e.role).collect();
        assert_eq!(
            roles,
            [
                TranscriptRole::User,
                TranscriptRole::Thinking,
                TranscriptRole::Assistant,
                TranscriptRole::ToolCall,
                TranscriptRole::ToolResult,
            ]
        );
        assert_eq!(e[0].text, "fix the test");
        assert_eq!(e[0].ts.as_deref(), Some("2026-10-21T10:00:00Z"));
        assert_eq!(e[3].tool_name.as_deref(), Some("shell"));
        assert_eq!(e[4].tool_call_id.as_deref(), Some("x"));
        assert!(!e[4].is_error);
    }
}
