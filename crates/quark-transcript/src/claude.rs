//! Claude Code session logs: one JSON object per line with a top-level
//! `type`. `user` and `assistant` lines carry an Anthropic Messages API
//! `message`; everything else (attachments, summaries, snapshots, queue
//! operations) is bookkeeping. Sidechain lines belong to subagents and meta
//! lines are harness-injected context, so both are skipped, and so is the
//! summary a compaction leaves in place of the earlier conversation, and so
//! are queued notices Claude Code writes to the log without running a turn
//! on them (`queueTranscriptOnly`, such as a resumed session's note that a
//! background command from the previous session never finished). The
//! compaction itself (a `system` `compact_boundary` line) is one
//! [`TranscriptRole::Compaction`] entry, and the `/compact` command that
//! asked for it is left out. Text the person
//! pasted reaches the log wrapped in `<pasted_content id="..">` tags, which
//! are dropped so the entry reads as what they sent.
//!
//! Input typed while a turn runs is queued: Claude Code logs a
//! `queue-operation` `enqueue` line at once and, when the running turn can
//! take it, passes it on inside that turn as a `queued_command` attachment.
//! The log then never holds it as a `user` line, so [`input`] reads both
//! forms for whoever needs to know the harness took what was typed.

use serde_json::Value;

use crate::{
    entry, str_at, text_of, tool_call, tool_entry, CompactionInfo, CompactionTrigger,
    TranscriptEntry, TranscriptRole,
};

pub(crate) fn parse(v: &Value) -> Vec<TranscriptEntry> {
    let kind = str_at(v, "type");
    if kind == Some("system") && str_at(v, "subtype") == Some("compact_boundary") {
        return vec![compaction(v)];
    }
    if !matches!(kind, Some("user" | "assistant")) {
        return Vec::new();
    }
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    // A compaction writes its summary of the earlier conversation as a user
    // line: the harness's note to itself, not something anyone sent.
    if flag("isCompactSummary") {
        let content = v.get("message").and_then(|m| m.get("content"));
        let text = text_of(content.unwrap_or(&Value::Null));
        return crate::compaction_summary(&summary_body(&text), str_at(v, "timestamp"))
            .into_iter()
            .collect();
    }
    // A queued notice written only to the log opened no turn: kept, it would
    // read as a prompt still waiting for its answer.
    if flag("isSidechain") || flag("isMeta") || flag("queueTranscriptOnly") {
        return Vec::new();
    }
    let ts = str_at(v, "timestamp");
    let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match content {
        Value::String(s) if kind == Some("user") && is_compact_command(s) => {}
        Value::String(s) => {
            if kind == Some("user") {
                out.extend(entry(TranscriptRole::User, &unwrap_pasted(s), ts));
            } else {
                out.extend(entry(TranscriptRole::Assistant, s, ts));
            }
        }
        Value::Array(blocks) => {
            for b in blocks {
                match str_at(b, "type") {
                    Some("text") => {
                        let text = str_at(b, "text").unwrap_or("");
                        if kind == Some("user") && is_compact_command(text) {
                            continue;
                        }
                        if kind == Some("user") {
                            out.extend(entry(TranscriptRole::User, &unwrap_pasted(text), ts));
                        } else {
                            out.extend(entry(TranscriptRole::Assistant, text, ts));
                        }
                    }
                    Some("thinking") => out.extend(entry(
                        TranscriptRole::Thinking,
                        str_at(b, "thinking").unwrap_or(""),
                        ts,
                    )),
                    Some("tool_use") => out.push(tool_call(
                        b.get("input"),
                        str_at(b, "name"),
                        str_at(b, "id"),
                        ts,
                        str_at(v, "cwd"),
                    )),
                    Some("tool_result") => out.push(tool_entry(
                        TranscriptRole::ToolResult,
                        &text_of(b.get("content").unwrap_or(&Value::Null)),
                        None,
                        str_at(b, "tool_use_id"),
                        b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                        ts,
                    )),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// What Claude Code took from its input, when `v` records that: a `user`
/// line's text, or text typed while a turn ran (queued, or handed to the
/// running turn).
pub(crate) fn input(v: &Value) -> Vec<String> {
    let queued = match str_at(v, "type") {
        Some("queue-operation") if str_at(v, "operation") == Some("enqueue") => v.get("content"),
        Some("attachment") => v
            .get("attachment")
            .filter(|a| str_at(a, "type") == Some("queued_command"))
            .and_then(|a| a.get("prompt")),
        _ => None,
    };
    if let Some(text) = queued {
        let text = unwrap_pasted(&text_of(text));
        return if text.trim().is_empty() {
            Vec::new()
        } else {
            vec![text]
        };
    }
    parse(v)
        .into_iter()
        .filter(|e| e.role == TranscriptRole::User)
        .map(|e| e.text)
        .collect()
}

/// The entry a `compact_boundary` line stands for: who compacted the
/// conversation (`compactMetadata.trigger`: `auto` is Claude Code on its
/// own, `manual` a `/compact`) and how big it was (`preTokens`, and
/// `postTokens` where recorded).
fn compaction(v: &Value) -> TranscriptEntry {
    let meta = v.get("compactMetadata");
    let num = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_u64);
    let trigger = match meta.and_then(|m| str_at(m, "trigger")) {
        Some("auto") => Some(CompactionTrigger::Auto),
        Some("manual") => Some(CompactionTrigger::Manual),
        _ => None,
    };
    crate::compaction(
        CompactionInfo {
            harness: "Claude Code".into(),
            trigger,
            tokens_before: num("preTokens"),
            tokens_after: num("postTokens"),
            messages_before: None,
        },
        str_at(v, "timestamp"),
    )
}

/// The summary in a compaction's user line, without the notes Claude Code
/// wraps it in for the model: the opening "This session is being continued
/// …" line, an `<analysis>` draft, and the closing request to carry on.
fn summary_body(text: &str) -> String {
    let mut body = text.trim().to_string();
    if let (Some(a), Some(b)) = (body.find("<analysis>"), body.find("</analysis>")) {
        if a < b {
            body.replace_range(a..b + "</analysis>".len(), "");
        }
    }
    if body
        .trim_start()
        .starts_with("This session is being continued")
    {
        body = body
            .trim_start()
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .to_string();
    }
    if let Some(i) = body.rfind("\n\n") {
        let last = body[i..].trim_start();
        if last.starts_with("Please continue the conversation") {
            body.truncate(i);
        }
    }
    let body = body.trim();
    let body = body.strip_prefix("<summary>").unwrap_or(body);
    let body = body.strip_suffix("</summary>").unwrap_or(body);
    body.trim().to_string()
}

/// Whether a user line is the `/compact` command Claude Code logs before
/// compacting: its `compact_boundary` line stands for it.
fn is_compact_command(text: &str) -> bool {
    text.trim_start()
        .starts_with("<command-name>/compact</command-name>")
}

/// `text` with each `<pasted_content id="X">..</pasted_content id="X">`
/// wrapper replaced by what it holds. A tag without its matching close stays.
fn unwrap_pasted(text: &str) -> String {
    const OPEN: &str = "<pasted_content id=\"";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        let after = &rest[at + OPEN.len()..];
        let Some(id_end) = after.find("\">") else {
            break;
        };
        let id = &after[..id_end];
        let body = &after[id_end + 2..];
        let close = format!("</pasted_content id=\"{id}\">");
        let Some(close_at) = body.find(&close) else {
            break;
        };
        out.push_str(&rest[..at]);
        let inner = body[..close_at]
            .strip_prefix('\n')
            .unwrap_or(&body[..close_at]);
        out.push_str(inner.strip_suffix('\n').unwrap_or(inner));
        rest = &body[close_at + close.len()..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compaction_summary_is_its_own_entry_not_a_message() {
        let line = |extra: &str, content: &str| {
            serde_json::json!({"type": "user", "isCompactSummary": extra == "summary",
                "timestamp": "2026-10-13T19:09:11Z",
                "message": {"role": "user", "content": content}})
        };
        let said = "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\n<analysis>drafting</analysis>\n\nSummary:\n1. Primary Request and Intent:\n   Ship it.\n\nPlease continue the conversation from where we left it off without asking the user any further questions.";
        let e = parse(&line("summary", said));
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].role, TranscriptRole::CompactionSummary);
        assert_eq!(
            e[0].text,
            "Summary:\n1. Primary Request and Intent:\n   Ship it."
        );
        assert_eq!(e[0].ts.as_deref(), Some("2026-10-13T19:09:11Z"));
        assert_eq!(parse(&line("", said))[0].role, TranscriptRole::User);
    }

    #[test]
    fn a_notice_written_only_to_the_log_is_not_a_prompt() {
        let line = |extra: &str| {
            serde_json::from_str::<Value>(&format!(
                r#"{{"type":"user"{extra},"origin":{{"kind":"task-notification"}},"promptSource":"system","timestamp":"2026-11-12T22:57:10Z","message":{{"role":"user","content":"<task-notification>\n<status>stopped</status>\n<summary>Background shell command didn't finish before the previous session ended</summary>\n</task-notification>"}}}}"#
            ))
            .unwrap()
        };
        assert!(parse(&line(r#","queueTranscriptOnly":true"#)).is_empty());
        assert_eq!(parse(&line("")).len(), 1);
    }

    #[test]
    fn a_compaction_is_one_entry_and_its_command_is_left_out() {
        let v = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        let auto = parse(&v(
            r#"{"type":"system","subtype":"compact_boundary","content":"Conversation compacted","timestamp":"2026-10-23T10:00:00Z","compactMetadata":{"trigger":"auto","preTokens":167450}}"#,
        ));
        assert_eq!(auto.len(), 1);
        assert_eq!(auto[0].role, TranscriptRole::Compaction);
        assert_eq!(
            auto[0].text,
            "Claude Code compacted the conversation on its own at 167k tokens"
        );
        assert_eq!(auto[0].ts.as_deref(), Some("2026-10-23T10:00:00Z"));
        let manual = parse(&v(
            r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual"}}"#,
        ));
        assert_eq!(manual[0].text, "Claude Code compacted the conversation");
        let info = auto[0].compaction.as_ref().unwrap();
        assert_eq!(info.harness, "Claude Code");
        assert_eq!(info.trigger, Some(CompactionTrigger::Auto));
        assert_eq!(info.tokens_before, Some(167450));
        assert_eq!(
            manual[0].compaction.as_ref().unwrap().trigger,
            Some(CompactionTrigger::Manual)
        );
        assert!(parse(&v(
            r#"{"type":"system","subtype":"informational","content":"x"}"#
        ))
        .is_empty());
        let command = r#"<command-name>/compact</command-name>\n<command-message>compact</command-message>\n<command-args>Keep open decisions</command-args>"#;
        assert!(parse(&v(&format!(
            r#"{{"type":"user","message":{{"role":"user","content":"{command}"}}}}"#
        )))
        .is_empty());
        assert!(parse(&v(&format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"{command}"}}]}}}}"#
        )))
        .is_empty());
    }

    #[test]
    fn input_typed_during_a_turn_is_read_from_the_queue_records() {
        let v = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        // Shapes from a Claude Code 2.1 log: the wake was typed while a turn
        // ran and passed on inside it, so no `user` line ever held it.
        let enqueue = v(
            r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-10-29T18:22:41.860Z","sessionId":"s1","content":"Wake p#34: 1 item needs your judgment.\n- [merged] t1: merged"}"#,
        );
        let remove = v(
            r#"{"type":"queue-operation","operation":"remove","timestamp":"2026-10-29T18:22:43.332Z","sessionId":"s1","content":"Wake p#34: 1 item needs your judgment.","reason":"absorbed_mid_turn"}"#,
        );
        let absorbed = v(
            r#"{"type":"attachment","isSidechain":false,"attachment":{"type":"queued_command","prompt":"Wake p#34: 1 item needs your judgment.","commandMode":"prompt","origin":{"kind":"human"}},"timestamp":"2026-10-29T18:22:41.854Z"}"#,
        );
        let other = v(r#"{"type":"attachment","attachment":{"type":"date","content":"x"}}"#);
        assert_eq!(
            input(&enqueue),
            ["Wake p#34: 1 item needs your judgment.\n- [merged] t1: merged"]
        );
        assert_eq!(input(&absorbed), ["Wake p#34: 1 item needs your judgment."]);
        // Taking it off the queue is not taking new input.
        assert!(input(&remove).is_empty());
        assert!(input(&other).is_empty());
        // None of them is conversation.
        for line in [&enqueue, &remove, &absorbed, &other] {
            assert!(parse(line).is_empty());
        }
        let user = v(r#"{"type":"user","message":{"role":"user","content":"hello"}}"#);
        assert_eq!(input(&user), ["hello"]);
        let reply = v(
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#,
        );
        assert!(input(&reply).is_empty());
    }

    #[test]
    fn pasted_text_reads_as_sent() {
        assert_eq!(
            unwrap_pasted("<pasted_content id=\"967c\">\nBuild it.\nThen ship.\n</pasted_content id=\"967c\">"),
            "Build it.\nThen ship."
        );
        assert_eq!(
            unwrap_pasted("see <pasted_content id=\"a\">x</pasted_content id=\"a\"> and <pasted_content id=\"b\">y</pasted_content id=\"b\">"),
            "see x and y"
        );
        let open = "<pasted_content id=\"a\">no close";
        assert_eq!(unwrap_pasted(open), open);
        assert_eq!(unwrap_pasted("plain"), "plain");
    }

    #[test]
    fn a_pasted_user_line_has_no_tags() {
        let v: Value = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":"<pasted_content id=\"1\">\nhi\n</pasted_content id=\"1\">"}}"#,
        )
        .unwrap();
        let e = parse(&v);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].text, "hi");
    }
}
