//! Tool calls from the normalized transcripts as PostHog `$ai_span` events,
//! when telemetry is on (docs/configuration/telemetry.md). A span goes out
//! when its result arrives; a call whose result comes in a later read is
//! held until then. Metadata only: kind, tool name, error, timing, lines.

use std::collections::HashMap;
use std::sync::Mutex;

use quark_systems::{TranscriptEntry, TranscriptRole};
use quark_telemetry::events::{ai_span, tool_name, ToolSpan};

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
}

static WAITING: Mutex<Option<HashMap<String, Call>>> = Mutex::new(None);

/// Reports the tool calls `entries` finish, for the agent `source`.
pub fn report(project_id: &str, source: &TranscriptSource, entries: &[TranscriptEntry]) {
    if quark_telemetry::global().is_none() {
        return;
    }
    let trace = match source {
        TranscriptSource::Task { task_id } => task_id.clone(),
        TranscriptSource::Coordinator { project_id } => format!("coordinator:{project_id}"),
    };
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = waiting.get_or_insert_with(HashMap::new);
    for e in entries {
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
                quark_telemetry::capture(ai_span(&ToolSpan {
                    trace_id: &trace,
                    project_id,
                    call_id: id,
                    kind,
                    tool: tool.as_deref(),
                    is_error: e.is_error,
                    latency,
                    additions: call.as_ref().and_then(|c| c.additions),
                    deletions: call.as_ref().and_then(|c| c.deletions),
                }));
            }
            _ => {}
        }
    }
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
