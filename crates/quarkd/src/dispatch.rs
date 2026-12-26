//! Dispatch records: why each task got its agent (ADR-11).
//!
//! The engine decides; the daemon only records. Each time a task's worker is
//! spawned (a new engine spawn generation), the projector reads which agent
//! it was started with and, for a fresh first spawn, the engine's own
//! dispatch resolution of the task's brief. [`build`] turns those into a
//! [`DispatchRecord`]: the rule matched, every candidate with its pass or
//! fail reason, the chosen agent, the classifier, and who decided.

use quark_systems::{
    DispatchChoice, DispatchClassifier, DispatchDecider, DispatchRecord, DispatchResolution,
    DispatchRule, DispatchStatus, DispatchTrigger,
};

use crate::engine::{EngineResolution, EngineSpawn};

/// A first spawn older than this when the daemon sees it is recorded without
/// running the resolution, whose answer could no longer be the one the
/// coordinator acted on.
pub const FRESH_SPAWN_SECS: i64 = 10 * 60;

/// The classifier provider recorded when none was consulted.
pub const NO_CLASSIFIER: &str = "none";

/// The id the engine's resolution gives the default rule.
pub const DEFAULT_RULE: &str = "default";

/// The provider name for a classifier behind the System-1 API, which is
/// what the engine's resolution calls.
pub const SYSTEM1: &str = "system1";

/// What became of the engine's dispatch resolution for one spawn.
#[derive(Debug, Clone)]
pub enum Resolved {
    /// It ran and reported this.
    Ran(Box<EngineResolution>),
    /// It could not run or its output could not be read.
    Failed(String),
    /// It was not run, for this reason.
    NotRun(String),
}

/// Whether a first spawn is recent enough to resolve now.
pub fn fresh(spawn: &EngineSpawn, now_secs: i64) -> bool {
    spawn
        .spawned_at
        .is_none_or(|t| now_secs - t <= FRESH_SPAWN_SECS)
}

/// The record for one spawn. `id` and `recorded_at` are left for the store.
pub fn build(
    task_id: &str,
    project_id: &str,
    spawn: &EngineSpawn,
    trigger: DispatchTrigger,
    resolved: Resolved,
) -> DispatchRecord {
    let chosen = DispatchChoice {
        harness: quark_id(&spawn.harness),
        model: spawn.model.clone(),
        effort: spawn.effort.clone(),
        account: None,
    };
    let agent = label(&chosen);
    let not_consulted = |reason: String| DispatchResolution {
        status: DispatchStatus::NotConsulted,
        reason: Some(reason),
        notes: Vec::new(),
        selected: None,
        output: None,
    };
    let mut record = DispatchRecord {
        id: String::new(),
        task_id: task_id.into(),
        project_id: project_id.into(),
        trigger,
        decided_by: DispatchDecider::Coordinator,
        summary: String::new(),
        rule: None,
        resolution: not_consulted(String::new()),
        candidates: Vec::new(),
        chosen: chosen.clone(),
        classifier: no_classifier(),
        failover: None,
        recorded_at: String::new(),
    };

    match resolved {
        Resolved::NotRun(reason) => {
            if trigger == DispatchTrigger::Relaunch {
                record.decided_by = DispatchDecider::Relaunch;
                record.summary = format!(
                    "Relaunched in the same worktree with {agent}; dispatch rules were not consulted again."
                );
            } else {
                record.summary = format!("{reason}; the coordinator picked {agent}.");
            }
            record.resolution = not_consulted(reason);
        }
        Resolved::Failed(error) => {
            record.summary = format!(
                "The dispatch resolution failed ({error}); the coordinator picked {agent}."
            );
            record.resolution = DispatchResolution {
                status: DispatchStatus::Error,
                reason: Some(error),
                notes: Vec::new(),
                selected: None,
                output: None,
            };
        }
        Resolved::Ran(r) => {
            let mut r = *r;
            if let Some(p) = &mut r.profile {
                p.harness = quark_id(&p.harness);
            }
            for c in &mut r.candidates {
                c.harness = quark_id(&c.harness);
            }
            record.classifier = classifier(&r);
            let mut notes = r.notes.clone();
            let selected = r
                .profile
                .as_ref()
                .filter(|_| r.status == DispatchStatus::Clear);
            record.summary = match (r.status, selected) {
                (DispatchStatus::Off, _) => format!(
                    "No classifier is configured (provider: none), so the coordinator picked {agent}."
                ),
                (DispatchStatus::Clear, Some(p)) if same_agent(p, &chosen) => {
                    record.decided_by = decider(&r);
                    format!("{} The resolution selected {agent}.", matched(&r))
                }
                (DispatchStatus::Clear, Some(p)) => {
                    let note = format!(
                        "The coordinator overrode the selected profile {}.",
                        label(p)
                    );
                    notes.push(note.clone());
                    format!("{} {note} It picked {agent}.", matched(&r))
                }
                (status, _) => {
                    let why = r
                        .reason
                        .as_deref()
                        .map(|w| format!(": {w}"))
                        .unwrap_or_default();
                    format!(
                        "The dispatch resolution was {}{why}, so the coordinator picked {agent}.",
                        status_word(status)
                    )
                }
            };
            record.rule = rule(&r);
            record.candidates = r.candidates;
            record.resolution = DispatchResolution {
                status: r.status,
                reason: r.reason,
                notes,
                selected: r.selected,
                output: r.output,
            };
        }
    }
    record
}

/// The classifier entry when none was consulted.
pub fn no_classifier() -> DispatchClassifier {
    DispatchClassifier {
        provider: NO_CLASSIFIER.into(),
        model: None,
        confidence: None,
    }
}

/// Who decides when the resolution's selected profile is used: the
/// classifier, the default rule its answer fell back to, or, with no
/// classifier, the coordinator that matched the rule (or the default rule
/// when there were no rules to match).
pub fn decider(r: &EngineResolution) -> DispatchDecider {
    match (&r.fallback, by_coordinator(r)) {
        (Some(_), _) => DispatchDecider::DefaultRule,
        (None, Some(true)) => DispatchDecider::Coordinator,
        (None, Some(false)) => DispatchDecider::DefaultRule,
        (None, None) => DispatchDecider::Classifier,
    }
}

/// For a resolution made with no classifier: whether the coordinator
/// matched its rule (`true`) or the default rule applied with no rules to
/// match (`false`). `None` when a classifier was consulted.
fn by_coordinator(r: &EngineResolution) -> Option<bool> {
    let first = r.notes.first().map(String::as_str);
    // The coordinator's match can follow a classifier that did not decide.
    if first.is_some_and(|n| n.starts_with(quark_dispatch::COORDINATOR_MATCHED)) {
        return Some(true);
    }
    if r.classifier_consulted || r.fallback.is_some() {
        return None;
    }
    match first {
        Some(n) if n == quark_dispatch::ONLY_DEFAULT => Some(false),
        _ => None,
    }
}

/// Why the classifier's resolution escalated, when the coordinator then
/// matched the rule.
fn escalated(r: &EngineResolution) -> Option<&str> {
    r.notes
        .iter()
        .find_map(|n| n.strip_prefix(quark_dispatch::CLASSIFIER_ESCALATED))
        .map(str::trim)
}

/// The rule the resolution applied: the default rule after a fallback,
/// whatever the classifier answered.
pub fn rule(r: &EngineResolution) -> Option<DispatchRule> {
    match r.fallback {
        Some(_) => Some(DispatchRule {
            id: DEFAULT_RULE.into(),
            when: None,
        }),
        None => r.rule.clone(),
    }
}

/// The classifier a resolution consulted, if it consulted one. A fallback
/// means one is configured, even when it never answered.
pub fn classifier(r: &EngineResolution) -> DispatchClassifier {
    if !r.classifier_consulted && r.fallback.is_none() {
        return no_classifier();
    }
    DispatchClassifier {
        provider: SYSTEM1.into(),
        model: r.classifier_model.clone(),
        confidence: r.confidence,
    }
}

/// `harness`, `harness:model` or `harness:model (effort)`.
pub fn label(c: &DispatchChoice) -> String {
    let mut s = c.harness.clone();
    if let Some(m) = &c.model {
        s = format!("{s}:{m}");
    }
    if let Some(e) = &c.effort {
        s = format!("{s} ({e} effort)");
    }
    s
}

/// Quark's id for a harness the engine names by its adapter name
/// (`claude` is `claude-code`), so the resolution's profile and the spawned
/// agent compare and read alike. Names with no built-in harness pass through.
pub fn quark_id(name: &str) -> String {
    quark_harness::builtin()
        .iter()
        .find(|m| m.id == name || m.aliases.iter().any(|a| a == name))
        .map_or(name, |m| m.id.as_str())
        .to_string()
}

fn same_agent(a: &DispatchChoice, b: &DispatchChoice) -> bool {
    a.harness == b.harness && a.model == b.model && a.effort == b.effort
}

/// `The classifier matched rule <id> (<when>) at <c> confidence.`, or why
/// its answer was not used and the default rule applied.
pub fn matched(r: &EngineResolution) -> String {
    if let Some(why) = &r.fallback {
        return format!(
            "The classifier's answer was not used ({why}), so the default rule applied \
             (on_failure: default)."
        );
    }
    let rule = match &r.rule {
        Some(rule) => match &rule.when {
            Some(when) => format!("rule {} ({when})", rule.id),
            None => format!("rule {}", rule.id),
        },
        None => "a rule".into(),
    };
    match (by_coordinator(r), r.confidence) {
        (Some(true), _) => match escalated(r) {
            Some(why) => {
                let who = match &r.classifier_model {
                    Some(m) => format!("The classifier ({m})"),
                    None => "The classifier".into(),
                };
                format!("{who} did not decide ({why}), so the coordinator matched {rule}.")
            }
            None => format!("No classifier is configured, so the coordinator matched {rule}."),
        },
        (Some(false), _) => {
            "No classifier or rules are configured, so the default rule applied.".into()
        }
        (None, Some(c)) => format!("The classifier matched {rule} at {c:.2} confidence."),
        (None, None) => format!("The classifier matched {rule}."),
    }
}

/// The status as it reads after "the dispatch resolution was".
pub fn status_word(s: DispatchStatus) -> &'static str {
    match s {
        DispatchStatus::Clear => "clear",
        DispatchStatus::Ambiguous => "ambiguous",
        DispatchStatus::Escalate => "escalated",
        DispatchStatus::Error => "an error",
        DispatchStatus::Off => "off",
        DispatchStatus::NotConsulted => "not consulted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::DispatchCandidate;

    fn spawn(harness: &str, model: Option<&str>) -> EngineSpawn {
        EngineSpawn {
            generation: "s1.1.1".into(),
            harness: harness.into(),
            model: model.map(str::to_string),
            effort: None,
            spawned_at: Some(1_000),
            project: Some("quark".into()),
        }
    }

    fn clear(profile: (&str, Option<&str>)) -> EngineResolution {
        EngineResolution {
            status: DispatchStatus::Clear,
            rule: Some(DispatchRule {
                id: "rule_2".into(),
                when: Some("A trivial mechanical edit.".into()),
            }),
            reason: None,
            notes: vec!["rule matched".into()],
            candidates: vec![
                DispatchCandidate {
                    harness: "claude".into(),
                    model: Some("sonnet".into()),
                    passed: true,
                    reason: "eligible".into(),
                    evidence: Some("provider=claude remaining=79%".into()),
                },
                DispatchCandidate {
                    harness: "codex".into(),
                    model: Some("gpt-5.6-luna".into()),
                    passed: false,
                    reason: "0% remaining at all_models".into(),
                    evidence: None,
                },
            ],
            profile: Some(DispatchChoice {
                harness: profile.0.into(),
                model: profile.1.map(str::to_string),
                effort: None,
                account: None,
            }),
            fallback: None,
            selected: None,
            classifier_consulted: true,
            classifier_model: Some("jev-1.13.0".into()),
            confidence: Some(0.91),
            output: Some("dispatch-resolve:\n  status: clear".into()),
        }
    }

    #[test]
    fn classifier_decides_when_the_selected_profile_was_used() {
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("claude", Some("sonnet")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(clear(("claude", Some("sonnet"))))),
        );
        assert_eq!(r.decided_by, DispatchDecider::Classifier);
        assert_eq!(r.rule.as_ref().unwrap().id, "rule_2");
        assert_eq!(r.candidates.len(), 2);
        assert!(!r.candidates[1].passed);
        assert_eq!(r.classifier.provider, SYSTEM1);
        assert_eq!(r.classifier.confidence, Some(0.91));
        assert_eq!(r.resolution.status, DispatchStatus::Clear);
        assert_eq!(
            r.summary,
            "The classifier matched rule rule_2 (A trivial mechanical edit.) at 0.91 confidence. \
             The resolution selected claude-code:sonnet."
        );
        assert_eq!(r.candidates[0].harness, "claude-code");
    }

    #[test]
    fn the_engine_adapter_name_is_the_same_agent() {
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("claude-code", Some("opus")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(clear(("claude", Some("opus"))))),
        );
        assert_ne!(r.decided_by, DispatchDecider::Coordinator);
        assert!(!r.summary.contains("overrode"), "{}", r.summary);
        assert!(r
            .summary
            .ends_with("The resolution selected claude-code:opus."));
        assert_eq!(r.chosen.harness, "claude-code");
    }

    #[test]
    fn a_different_agent_means_the_coordinator_overrode() {
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("codex", None),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(clear(("claude", Some("sonnet"))))),
        );
        assert_eq!(r.decided_by, DispatchDecider::Coordinator);
        assert!(r
            .summary
            .contains("overrode the selected profile claude-code:sonnet"));
        assert!(r.resolution.notes.iter().any(|n| n.contains("overrode")));
        assert_eq!(r.chosen.harness, "codex");
    }

    #[test]
    fn no_classifier_means_the_coordinator_picked() {
        let off = EngineResolution {
            status: DispatchStatus::Off,
            rule: None,
            reason: None,
            notes: vec![],
            candidates: vec![],
            profile: None,
            fallback: None,
            selected: None,
            classifier_consulted: false,
            classifier_model: None,
            confidence: None,
            output: None,
        };
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("claude", None),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(off)),
        );
        assert_eq!(r.decided_by, DispatchDecider::Coordinator);
        assert_eq!(r.classifier.provider, "none");
        assert_eq!(r.classifier.model, None);
        assert_eq!(r.chosen.account, None);
        assert_eq!(
            r.summary,
            "No classifier is configured (provider: none), so the coordinator picked claude-code."
        );
    }

    #[test]
    fn with_no_classifier_the_coordinator_matches_the_rule() {
        let mut matched = clear(("claude", Some("sonnet")));
        matched.classifier_consulted = false;
        matched.confidence = None;
        matched.notes = vec![
            format!("{} rule_2", quark_dispatch::COORDINATOR_MATCHED),
            "rule matched".into(),
        ];
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("claude", Some("sonnet")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(matched.clone())),
        );
        assert_eq!(r.decided_by, DispatchDecider::Coordinator);
        assert_eq!(r.rule.as_ref().unwrap().id, "rule_2");
        assert_eq!(r.classifier.provider, "none");
        assert_eq!(
            r.summary,
            "No classifier is configured, so the coordinator matched rule rule_2 \
             (A trivial mechanical edit.). The resolution selected claude-code:sonnet."
        );

        // With no rules at all, the default rule applies on its own.
        matched.notes = vec![quark_dispatch::ONLY_DEFAULT.into()];
        matched.rule = Some(DispatchRule {
            id: DEFAULT_RULE.into(),
            when: None,
        });
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("claude", Some("sonnet")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(matched)),
        );
        assert_eq!(r.decided_by, DispatchDecider::DefaultRule);
        assert_eq!(r.classifier.provider, "none");
        assert!(r
            .summary
            .starts_with("No classifier or rules are configured"));
    }

    #[test]
    fn the_coordinators_match_after_the_classifier_did_not_decide() {
        let mut matched = clear(("claude", Some("sonnet")));
        matched.classifier_model = Some("d1".into());
        matched.confidence = Some(0.33);
        matched.notes = vec![
            format!("{} rule_2", quark_dispatch::COORDINATOR_MATCHED),
            format!(
                "{} confidence 0.33 below floor 0.6",
                quark_dispatch::CLASSIFIER_ESCALATED
            ),
            "rule matched".into(),
        ];
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("claude", Some("sonnet")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(matched.clone())),
        );
        assert_eq!(r.decided_by, DispatchDecider::Coordinator);
        assert_eq!(r.classifier.provider, SYSTEM1);
        assert_eq!(r.classifier.model.as_deref(), Some("d1"));
        assert_eq!(r.classifier.confidence, Some(0.33));
        assert_eq!(
            r.summary,
            "The classifier (d1) did not decide (confidence 0.33 below floor 0.6), so the \
             coordinator matched rule rule_2 (A trivial mechanical edit.). The resolution \
             selected claude-code:sonnet."
        );

        // A classifier that failed gave no answer, so no model either.
        matched.classifier_consulted = false;
        matched.classifier_model = None;
        matched.confidence = None;
        matched.notes[1] = format!(
            "{} http 000 after 5021 ms",
            quark_dispatch::CLASSIFIER_ESCALATED
        );
        let r = build(
            "tsk_1",
            "prj_1",
            &spawn("claude", Some("sonnet")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(matched)),
        );
        assert_eq!(r.decided_by, DispatchDecider::Coordinator);
        assert!(
            r.summary
                .starts_with("The classifier did not decide (http 000 after 5021 ms), so"),
            "{}",
            r.summary
        );
    }

    #[test]
    fn unclear_failed_and_relaunched() {
        let mut esc = clear(("claude", Some("sonnet")));
        esc.status = DispatchStatus::Escalate;
        esc.profile = None;
        esc.reason = Some("genuine spendPriority tie".into());
        let r = build(
            "t",
            "p",
            &spawn("claude", None),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(esc)),
        );
        assert_eq!(r.decided_by, DispatchDecider::Coordinator);
        assert_eq!(
            r.classifier.provider, SYSTEM1,
            "the classifier was still asked"
        );
        assert!(r.summary.contains("escalated: genuine spendPriority tie"));

        let r = build(
            "t",
            "p",
            &spawn("claude", None),
            DispatchTrigger::Spawn,
            Resolved::Failed("timed out".into()),
        );
        assert_eq!(r.resolution.status, DispatchStatus::Error);
        assert_eq!(r.resolution.reason.as_deref(), Some("timed out"));

        let r = build(
            "t",
            "p",
            &spawn("codex", Some("gpt-5.6-luna")),
            DispatchTrigger::Relaunch,
            Resolved::NotRun("relaunched".into()),
        );
        assert_eq!(r.decided_by, DispatchDecider::Relaunch);
        assert_eq!(r.resolution.status, DispatchStatus::NotConsulted);
        assert!(r
            .summary
            .starts_with("Relaunched in the same worktree with codex:gpt-5.6-luna"));
    }

    #[test]
    fn a_fallback_to_the_default_rule_is_recorded_as_one() {
        // The classifier never answered: on_failure default selected the
        // default rule's profile, and the worker was started with it.
        let mut failed = clear(("claude", Some("sonnet")));
        failed.rule = None;
        failed.classifier_consulted = false;
        failed.classifier_model = None;
        failed.confidence = None;
        failed.fallback = Some("classifier request timed out after 2000ms".into());
        let r = build(
            "t",
            "p",
            &spawn("claude", Some("sonnet")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(failed.clone())),
        );
        assert_eq!(r.decided_by, DispatchDecider::DefaultRule);
        assert_eq!(r.rule.as_ref().unwrap().id, "default");
        assert_eq!(r.classifier.provider, SYSTEM1, "one is configured");
        assert_eq!(r.classifier.model, None);
        assert_eq!(r.classifier.confidence, None);
        assert_eq!(
            r.summary,
            "The classifier's answer was not used (classifier request timed out after 2000ms), \
             so the default rule applied (on_failure: default). The resolution selected \
             claude-code:sonnet."
        );

        // It answered below the floor: its model and confidence are kept.
        let mut low = clear(("claude", Some("sonnet")));
        low.confidence = Some(0.4);
        low.fallback = Some("confidence 0.4 below floor 0.6".into());
        let r = build(
            "t",
            "p",
            &spawn("claude", Some("sonnet")),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(low)),
        );
        assert_eq!(r.decided_by, DispatchDecider::DefaultRule);
        assert_eq!(r.rule.as_ref().unwrap().id, "default");
        assert_eq!(r.classifier.model.as_deref(), Some("jev-1.13.0"));
        assert_eq!(r.classifier.confidence, Some(0.4));
        assert!(r.summary.contains("confidence 0.4 below floor 0.6"));

        // The coordinator can still override the default rule's profile.
        let r = build(
            "t",
            "p",
            &spawn("codex", None),
            DispatchTrigger::Spawn,
            Resolved::Ran(Box::new(failed)),
        );
        assert_eq!(r.decided_by, DispatchDecider::Coordinator);
        assert!(r.summary.contains("overrode the selected profile"));
    }

    #[test]
    fn freshness() {
        let s = spawn("claude", None);
        assert!(fresh(&s, 1_000 + FRESH_SPAWN_SECS));
        assert!(!fresh(&s, 1_001 + FRESH_SPAWN_SECS));
        let undated = EngineSpawn {
            spawned_at: None,
            ..s
        };
        assert!(fresh(&undated, i64::MAX));
    }
}
