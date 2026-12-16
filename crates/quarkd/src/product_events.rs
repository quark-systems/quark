//! Product telemetry from the store's own event stream: when a committed
//! event says a worker started or finished, or a decision was answered,
//! the matching telemetry event goes out (docs/configuration/telemetry.md).
//! Only ids, enums, counts and durations are read from the payload; never
//! titles, notes, questions or answers.

use quark_systems::{Event, EventType, Task, TaskState};
use quark_telemetry::events::{
    account_changed, artifact_published, decision_answered, task_dispatched, worker_finished,
    Worker,
};

/// Looks at one committed event.
pub fn observe(event: &Event) {
    if quark_telemetry::global().is_none() {
        return;
    }
    match event.event_type {
        EventType::TaskCreated => {
            if let Some(task) = task_of(&event.payload) {
                quark_telemetry::capture(task_dispatched(&worker(&task)));
            }
        }
        EventType::TaskStateChanged => {
            let Some(task) = task_of(&event.payload) else {
                return;
            };
            let previous: Option<TaskState> = event
                .payload
                .get("previous_state")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            if ended(task.state) && !previous.is_some_and(ended) {
                let secs = seconds_between(&task.created_at, &task.updated_at);
                for e in worker_finished(&worker(&task), task.state.as_str(), secs) {
                    quark_telemetry::capture(e);
                }
            }
        }
        EventType::DecisionAnswered => {
            let p = &event.payload;
            let at = |k: &str| p.get(k).and_then(|v| v.as_str()).map(str::to_owned);
            let waited = at("opened_at")
                .zip(at("answered_at"))
                .and_then(|(a, b)| seconds_between(&a, &b));
            quark_telemetry::capture(decision_answered(waited));
        }
        EventType::AccountChanged => {
            if let Some(change) = event.payload.get("change").and_then(|v| v.as_str()) {
                quark_telemetry::capture(account_changed(change));
            }
        }
        EventType::ArtifactPublished => {
            if let Some(project) = &event.project_id {
                quark_telemetry::capture(artifact_published(project));
            }
        }
        _ => {}
    }
}

fn ended(s: TaskState) -> bool {
    matches!(
        s,
        TaskState::Done | TaskState::Failed | TaskState::Cancelled
    )
}

fn task_of(payload: &serde_json::Value) -> Option<Task> {
    let v = payload.get("task").unwrap_or(payload);
    serde_json::from_value(v.clone()).ok()
}

fn worker(t: &Task) -> Worker<'_> {
    Worker {
        task_id: &t.id,
        project_id: &t.project_id,
        harness: t.harness.as_deref(),
        model: t.model.as_deref(),
        kind: t.kind.map(|k| k.as_str()),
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
    use serde_json::json;

    fn task(state: &str) -> serde_json::Value {
        json!({
            "id": "tsk_pe", "project_id": "prj_pe", "title": "Secret title", "kind": "ship",
            "state": state, "state_note": "secret note", "harness": "claude-code",
            "pull_request_url": null, "model": "claude-opus-5-5",
            "created_at": "2026-12-16T00:00:00Z", "updated_at": "2026-12-16T00:10:00Z",
        })
    }

    #[tokio::test]
    async fn a_finished_worker_closes_its_trace_once_with_no_text() {
        let t = crate::test_telemetry();
        let ev = |payload| Event {
            seq: 1,
            project_id: Some("prj_pe".into()),
            event_type: EventType::TaskStateChanged,
            ts: "2026-12-16T00:10:00Z".into(),
            payload,
        };
        observe(&ev(
            json!({ "task": task("done"), "previous_state": "in_review" }),
        ));
        // Already ended: not again.
        observe(&ev(
            json!({ "task": task("done"), "previous_state": "done" }),
        ));
        let mine: Vec<_> = t
            .recent(200)
            .into_iter()
            .filter(|e| {
                e.properties
                    .get("$ai_trace_id")
                    .is_some_and(|v| v == "tsk_pe")
                    || (e.event == "worker_finished" && e.properties["model"] == "claude-opus-5-5")
            })
            .collect();
        assert_eq!(mine.iter().filter(|e| e.event == "$ai_trace").count(), 1);
        let finished = mine.iter().find(|e| e.event == "worker_finished").unwrap();
        assert_eq!(finished.properties["end_state"], "done");
        assert_eq!(finished.properties["duration_s"], 600.0);
        let all = serde_json::to_string(&mine).unwrap();
        assert!(!all.contains("Secret") && !all.contains("secret"));
    }

    #[tokio::test]
    async fn artifacts_and_account_changes_carry_no_names() {
        let t = crate::test_telemetry();
        let ev = |event_type, project_id: Option<&str>, payload| Event {
            seq: 1,
            project_id: project_id.map(str::to_owned),
            event_type,
            ts: "2026-12-16T00:10:00Z".into(),
            payload,
        };
        observe(&ev(
            EventType::ArtifactPublished,
            Some("prj_art"),
            json!({ "path": "library/secret-plan.md", "title": "Secret plan" }),
        ));
        observe(&ev(
            EventType::AccountChanged,
            None,
            json!({ "account_id": "acc_secret", "change": "created" }),
        ));
        let r = t.recent(500);
        let art = r
            .iter()
            .find(|e| e.event == "artifact_published" && e.properties["project_id"] == "prj_art")
            .unwrap();
        assert!(!serde_json::to_string(art).unwrap().contains("ecret"));
        assert!(r
            .iter()
            .any(|e| e.event == "account_changed" && e.properties["change"] == "created"));
        assert!(!serde_json::to_string(&r).unwrap().contains("acc_secret"));
    }
}
