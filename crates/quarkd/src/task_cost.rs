//! What one task's workers cost, turn by turn, for the worker's Cost tab.
//!
//! Folded from the task's `usage.turn` events ([`crate::usage`]) on each
//! call and priced as they are read ([`crate::spend`]). A turn is named by
//! what started it: the brief, or the message typed into the worker just
//! before.

use std::collections::HashMap;

use quark_core::Event;
use quark_systems::{CostPart, CostStep, CostTrigger, ModelCost, TaskCost, TaskMessage};
use quark_transcript::ModelUsage;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

use crate::usage::UsageTurn;

/// How long after its turn started a message may be recorded as delivered
/// and still be what started it: the two clocks are the session log's and
/// the supervisor's, and a paste is recorded once it was typed.
const SLACK: Duration = Duration::seconds(10);

struct Step {
    id: String,
    at: OffsetDateTime,
    models: Vec<ModelUsage>,
}

/// The cost of the turns in `events` (a task's `usage.turn` events, oldest
/// first), each named after the one of `messages` that started it.
pub fn fold(events: &[Event], messages: &[TaskMessage]) -> TaskCost {
    let mut steps: Vec<Step> = Vec::new();
    for e in events {
        let Ok(UsageTurn { turn, .. }) = e.decode() else {
            continue;
        };
        // More of a turn already counted. Some agents number their turns
        // afresh in each session, so only a continued turn is looked up, and
        // the latest one with its id is meant.
        let known = steps.iter().rposition(|s| s.id == turn.id);
        let step = match known.filter(|_| turn.continued) {
            Some(i) => &mut steps[i],
            None => {
                steps.push(Step {
                    at: turn.at.as_deref().and_then(parse).unwrap_or(e.ts),
                    id: turn.id,
                    models: Vec::new(),
                });
                steps.last_mut().expect("just pushed")
            }
        };
        for u in turn.models {
            match step.models.iter_mut().find(|m| m.model == u.model) {
                Some(m) => m.add(&u),
                None => step.models.push(u),
            }
        }
    }
    steps.sort_by_key(|s| s.at);
    let mut seen: HashMap<String, usize> = HashMap::new();
    for s in &mut steps {
        let n = seen.entry(s.id.clone()).or_default();
        *n += 1;
        if *n > 1 {
            s.id = format!("{}#{n}", s.id);
        }
    }

    let mut delivered: Vec<(OffsetDateTime, &str)> = messages
        .iter()
        .filter_map(|m| Some((parse(m.delivered_at.as_deref()?)?, m.text.as_str())))
        .collect();
    delivered.sort_by_key(|(at, _)| *at);
    let mut delivered = delivered.into_iter().peekable();
    let steps = steps
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            let mut text = None;
            while let Some((_, t)) = delivered.next_if(|(at, _)| *at <= s.at + SLACK) {
                text = Some(t.to_string());
            }
            let trigger = match (i, &text) {
                (0, _) => CostTrigger::Brief,
                (_, Some(_)) => CostTrigger::Message,
                (_, None) => CostTrigger::Other,
            };
            let mut models: Vec<ModelCost> = s.models.iter().map(model_cost).collect();
            models.sort_by(|a, b| b.usd.unwrap_or(0.0).total_cmp(&a.usd.unwrap_or(0.0)));
            CostStep {
                id: s.id,
                at: s.at.format(&Rfc3339).unwrap_or_default(),
                text: text.filter(|_| trigger == CostTrigger::Message),
                trigger,
                models,
            }
        })
        .collect();
    TaskCost { steps }
}

fn parse(at: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(at, &Rfc3339).ok()
}

fn model_cost(u: &ModelUsage) -> ModelCost {
    let split = crate::spend::parts(u);
    let part = |tokens: u64, usd: Option<f64>| CostPart { tokens, usd };
    ModelCost {
        model: u.model.clone(),
        calls: u.calls,
        fresh: part(crate::spend::fresh(u), split.map(|p| p.fresh)),
        cache_write: part(u.cache_write, split.map(|p| p.cache_write)),
        cache_read: part(u.cache_read, split.map(|p| p.cache_read)),
        output: part(u.output, split.map(|p| p.output)),
        usd: crate::spend::cost(u),
    }
}

#[cfg(test)]
mod tests {
    use quark_core::{HostId, NewEvent, ProjectId, Seq, TaskId};
    use quark_systems::TaskMessageStatus;
    use serde_json::json;

    use super::*;

    fn turn(seq: u64, id: &str, at: &str, continued: bool, model: &str, output: u64) -> Event {
        let payload = json!({"agent": "worker", "harness": "claude", "id": id, "at": at,
            "continued": continued, "models": [{"model": model, "input": 1_000_000,
            "output": output, "cache_read": 600_000, "cache_write": 100_000, "calls": 2}]});
        NewEvent::new(
            HostId::from("h"),
            ProjectId::from("p"),
            Some(TaskId::from("t")),
            crate::usage::KIND,
            payload,
        )
        .with_seq(Seq(seq))
    }

    fn message(text: &str, delivered_at: Option<&str>) -> TaskMessage {
        TaskMessage {
            id: text.into(),
            text: text.into(),
            status: TaskMessageStatus::Delivered,
            sent_at: None,
            delivered_at: delivered_at.map(Into::into),
            read_at: None,
            answered_at: None,
        }
    }

    #[test]
    fn turns_are_priced_by_kind_of_token_and_named_by_what_started_them() {
        let sonnet = "claude-sonnet-5-5";
        let events = [
            turn(1, "a", "2026-10-07T09:00:00Z", false, sonnet, 100_000),
            turn(2, "b", "2026-10-07T10:00:00Z", false, sonnet, 100_000),
            // More of the first turn, read later.
            turn(3, "a", "2026-10-07T09:00:00Z", true, sonnet, 100_000),
            turn(4, "c", "2026-10-07T11:00:00Z", false, "mystery", 5),
        ];
        let messages = [
            message("Use the new parser", Some("2026-10-07T10:00:02Z")),
            message("Still waiting", None),
        ];
        let c = fold(&events, &messages);
        let named: Vec<_> = c
            .steps
            .iter()
            .map(|s| (s.id.as_str(), s.trigger, s.text.as_deref()))
            .collect();
        assert_eq!(
            named,
            [
                ("a", CostTrigger::Brief, None),
                ("b", CostTrigger::Message, Some("Use the new parser")),
                ("c", CostTrigger::Other, None),
            ]
        );
        let first = &c.steps[0].models[0];
        assert_eq!((first.calls, first.fresh.tokens), (4, 600_000));
        // 600k fresh at 2, 200k written at 2.5, 1.2M read at 0.2, 200k out at 10.
        assert!((first.usd.unwrap() - 3.94).abs() < 1e-9);
        assert!((first.output.usd.unwrap() - 2.0).abs() < 1e-9);
        let unknown = &c.steps[2].models[0];
        assert_eq!((unknown.usd, unknown.output.usd), (None, None));
    }

    #[test]
    fn a_new_session_that_numbers_its_turns_afresh_adds_steps() {
        let sonnet = "claude-sonnet-5-5";
        let events = [
            turn(1, "step-0", "2026-10-07T09:00:00Z", false, sonnet, 1),
            turn(2, "step-0", "2026-10-07T10:00:00Z", false, sonnet, 1),
            turn(3, "step-0", "2026-10-07T10:00:00Z", true, sonnet, 1),
        ];
        let c = fold(&events, &[]);
        let steps: Vec<_> = c
            .steps
            .iter()
            .map(|s| (s.id.as_str(), s.models[0].output.tokens))
            .collect();
        assert_eq!(steps, [("step-0", 1), ("step-0#2", 2)]);
    }
}
