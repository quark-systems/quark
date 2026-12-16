//! Tool calls from the normalized transcripts as PostHog `$ai_span` events,
//! when telemetry is on (docs/configuration/telemetry.md). A span goes out
//! when its result arrives; a call whose result comes in a later read is
//! held until then. At the usage level, metadata only: kind, tool name,
//! error, timing, lines. At the content level each span also carries the
//! tool's input and output, and prompts and replies go out as spans of
//! their own, all scrubbed of secrets (`quark_telemetry::scrub`).

use std::collections::HashMap;
use std::sync::Mutex;

use quark_systems::{TelemetryLevel, TranscriptEntry, TranscriptRole};
use quark_telemetry::events::{ai_message, ai_span, tool_name, Message, ToolSpan};
use quark_telemetry::Telemetry;

use crate::store::TranscriptSource;

/// Calls waiting for their results, at most this many.
const PENDING: usize = 4096;

#[derive(Clone)]
struct Call {
    kind: String,
    tool: Option<String>,
    ts: Option<String>,
    additions: Option<u32>,
    deletions: Option<u32>,
    /// The call's input, kept only at the content level.
    input: Option<String>,
}

static WAITING: Mutex<Option<HashMap<String, Call>>> = Mutex::new(None);

/// Reports the tool calls `entries` finish, for the agent `source`.
pub fn report(project_id: &str, source: &TranscriptSource, entries: &[TranscriptEntry]) {
    if let Some(t) = quark_telemetry::global() {
        report_to(t, project_id, source, entries);
    }
}

fn report_to(
    t: &Telemetry,
    project_id: &str,
    source: &TranscriptSource,
    entries: &[TranscriptEntry],
) {
    let content = t.allowed() >= TelemetryLevel::Content;
    let trace = match source {
        TranscriptSource::Task { task_id } => task_id.clone(),
        TranscriptSource::Coordinator { project_id } => format!("coordinator:{project_id}"),
    };
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = waiting.get_or_insert_with(HashMap::new);
    for e in entries {
        if content && matches!(e.role, TranscriptRole::User | TranscriptRole::Assistant) {
            if !e.text.trim().is_empty() {
                let id = message_id(e);
                t.capture(ai_message(&Message {
                    trace_id: &trace,
                    project_id,
                    id: &id,
                    kind: if e.role == TranscriptRole::User {
                        "prompt"
                    } else {
                        "reply"
                    },
                    text: &e.text,
                }));
            }
            continue;
        }
        let Some(id) = e.tool_call_id.as_deref() else {
            continue;
        };
        let key = format!("{trace}:{id}");
        match e.role {
            TranscriptRole::ToolCall => {
                if waiting.len() >= PENDING {
                    waiting.clear();
                }
                let kind = e
                    .tool
                    .as_ref()
                    .and_then(|t| serde_json::to_value(t.kind).ok())
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "other".into());
                waiting.insert(
                    key,
                    Call {
                        kind,
                        tool: e.tool_name.as_deref().map(|n| tool_name(n).to_owned()),
                        ts: e.ts.clone(),
                        additions: e.tool.as_ref().and_then(|t| t.additions),
                        deletions: e.tool.as_ref().and_then(|t| t.deletions),
                        input: content.then(|| e.text.clone()),
                    },
                );
            }
            TranscriptRole::ToolResult => {
                let call = waiting.remove(&key);
                let kind = call.as_ref().map_or("other", |c| c.kind.as_str());
                let tool = call
                    .as_ref()
                    .and_then(|c| c.tool.clone())
                    .or_else(|| e.tool_name.as_deref().map(|n| tool_name(n).to_owned()));
                let latency = call
                    .as_ref()
                    .and_then(|c| c.ts.as_deref())
                    .zip(e.ts.as_deref())
                    .and_then(|(a, b)| seconds_between(a, b));
                let mut span = ai_span(&ToolSpan {
                    trace_id: &trace,
                    project_id,
                    call_id: id,
                    kind,
                    tool: tool.as_deref(),
                    is_error: e.is_error,
                    latency,
                    additions: call.as_ref().and_then(|c| c.additions),
                    deletions: call.as_ref().and_then(|c| c.deletions),
                });
                if content {
                    if let Some(input) = call.as_ref().and_then(|c| c.input.as_deref()) {
                        span = span.with_content("$ai_input_state", input);
                    }
                    span = span.with_content("$ai_output_state", &e.text);
                }
                t.capture(span);
            }
            _ => {}
        }
    }
}

/// A span id for a prompt or reply, stable across re-reads of the same
/// log: its role, time and a hash of its text.
fn message_id(e: &TranscriptEntry) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    e.text.hash(&mut h);
    let role = if e.role == TranscriptRole::User {
        "u"
    } else {
        "a"
    };
    format!("{role}:{}:{:x}", e.ts.as_deref().unwrap_or(""), h.finish())
}

fn seconds_between(a: &str, b: &str) -> Option<f64> {
    use time::format_description::well_known::Rfc3339;
    let a = time::OffsetDateTime::parse(a, &Rfc3339).ok()?;
    let b = time::OffsetDateTime::parse(b, &Rfc3339).ok()?;
    let s = (b - a).as_seconds_f64();
    (s >= 0.0).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(role: TranscriptRole, id: &str, ts: &str, tool: Option<&str>) -> TranscriptEntry {
        serde_json::from_value(serde_json::json!({
            "role": role, "text": "secret input", "tool_name": tool, "tool_call_id": id,
            "is_error": false, "truncated": false, "ts": ts,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_result_finishes_its_call_as_a_span_even_across_reads() {
        let t = crate::test_telemetry();
        let source = TranscriptSource::Task {
            task_id: "tsk_span".into(),
        };
        report(
            "prj_s",
            &source,
            &[entry(
                TranscriptRole::ToolCall,
                "c1",
                "2026-12-16T00:00:00Z",
                Some("mcp__crm__find"),
            )],
        );
        report(
            "prj_s",
            &source,
            &[entry(
                TranscriptRole::ToolResult,
                "c1",
                "2026-12-16T00:00:04Z",
                None,
            )],
        );
        let spans: Vec<_> = t
            .recent(100)
            .into_iter()
            .filter(|e| e.event == "$ai_span" && e.properties["$ai_trace_id"] == "tsk_span")
            .collect();
        assert_eq!(spans.len(), 1);
        let p = &spans[0].properties;
        assert_eq!(p["tool"], "mcp");
        assert_eq!(p["$ai_latency"], 4.0);
        assert!(!serde_json::to_string(p).unwrap().contains("secret input"));
    }

    #[tokio::test]
    async fn the_content_level_adds_scrubbed_text_and_message_spans() {
        let home = tempfile::tempdir().unwrap();
        let config = quark_telemetry::Config {
            key: None,
            host: quark_telemetry::DEFAULT_HOST.into(),
            ceiling: None,
            lib: "quarkd".into(),
            version: "test".into(),
        };
        let t = Telemetry::start(home.path(), config, TelemetryLevel::Content).unwrap();
        let source = TranscriptSource::Task {
            task_id: "tsk_text".into(),
        };
        let mut prompt = entry(TranscriptRole::User, "", "2026-12-16T00:00:00Z", None);
        prompt.tool_call_id = None;
        prompt.text = "deploy it, the token is ghp_abcdefghijklmnopqrstuvwxyz0123456789".into();
        let mut call = entry(
            TranscriptRole::ToolCall,
            "c1",
            "2026-12-16T00:00:01Z",
            Some("Bash"),
        );
        call.text = "ls -la".into();
        let mut result = entry(
            TranscriptRole::ToolResult,
            "c1",
            "2026-12-16T00:00:02Z",
            None,
        );
        result.text = "README.md".into();
        report_to(&t, "prj_t", &source, &[prompt, call, result]);
        let r = t.recent(10);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].properties["$ai_span_name"], "prompt");
        let text = r[0].properties["$ai_input_state"].as_str().unwrap();
        assert!(!text.contains("ghp_abc"), "{text}");
        assert!(text.starts_with("deploy it"));
        assert_eq!(r[1].properties["$ai_input_state"], "ls -la");
        assert_eq!(r[1].properties["$ai_output_state"], "README.md");
    }

    #[test]
    fn latency_is_the_gap_between_call_and_result() {
        assert_eq!(
            seconds_between("2026-12-16T00:00:00Z", "2026-12-16T00:00:02.5Z"),
            Some(2.5)
        );
        assert_eq!(
            seconds_between("2026-12-16T00:00:03Z", "2026-12-16T00:00:02Z"),
            None
        );
        assert_eq!(seconds_between("x", "2026-12-16T00:00:02Z"), None);
    }
}
