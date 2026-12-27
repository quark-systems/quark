//! A Project's activity timeline, folded from the store's event stream.
//!
//! [`ActivityModel`] reads the `events` table forward from where it last
//! stopped and turns the events people care about into [`ActivityEntry`]s:
//! what a person wrote and what the coordinator replied, thought and did;
//! workers starting, reporting and finishing; pull requests opening, moving
//! and merging; decisions; memories; issues; artifacts. Noisy streams are
//! folded to their moments: a pull request makes an entry when it opens,
//! gets new commits, changes check result, merges or closes, not on every
//! forge read; a worker makes one entry per state change.
//!
//! Worker transcripts and terminal output are not read: a worker's own
//! steps live in its transcript, and its reports reach the timeline as
//! `task.event` lines.

use std::collections::{HashMap, VecDeque};

use quark_systems::{
    ActivityActor, ActivityEntry, ActivityKind, ActivityPage, ActivityRef, ActivityRefKind,
    ActivityStatus, ActorKind, Event, EventType,
};
use serde_json::Value;

/// Newest entries kept per Project; older ones page out of memory.
pub const KEPT: usize = 4000;
/// Most entries one page returns.
pub const PAGE_MAX: usize = 500;
const TEXT_MAX: usize = 240;
const DETAIL_MAX: usize = 4000;

/// The event types the timeline reads.
pub const TYPES: &[EventType] = &[
    EventType::TaskCreated,
    EventType::TaskStateChanged,
    EventType::TaskEvent,
    EventType::CoordinatorMessage,
    EventType::DecisionOpened,
    EventType::DecisionAnswered,
    EventType::PrUpdated,
    EventType::MemoryProposed,
    EventType::MemoryAccepted,
    EventType::MemoryRejected,
    EventType::MemoryFiled,
    EventType::BeadsChanged,
    EventType::ArtifactPublished,
    EventType::ArtifactUpdated,
];

/// Every Project's timeline, caught up to `after`.
#[derive(Default)]
pub struct ActivityModel {
    after: i64,
    projects: HashMap<String, Fold>,
    /// Task id to (Project, title), across Projects.
    tasks: HashMap<String, String>,
}

#[derive(Default)]
struct Fold {
    entries: VecDeque<ActivityEntry>,
    prs: HashMap<String, PrSeen>,
    task_state: HashMap<String, String>,
    task_note: HashMap<String, String>,
    /// Decision id to whether its last timeline entry was the asking (true)
    /// or the answer (false). The store re-emits `decision.opened` and
    /// `decision.answered` when a decision changes (a bead linked, the brief
    /// revised), so a repeat edits the entry already shown, not a new one.
    decisions: HashMap<String, bool>,
}

struct PrSeen {
    state: String,
    checks: String,
    head: Option<String>,
}

/// What a page asks for.
#[derive(Debug, Clone, Copy, Default)]
pub struct PageQuery {
    /// Only entries older than this `seq`.
    pub before: Option<i64>,
    /// Only entries newer than this `seq`.
    pub after: Option<i64>,
    pub limit: usize,
}

impl ActivityModel {
    /// Where the next read starts.
    pub fn after(&self) -> i64 {
        self.after
    }

    /// Fold events read from the store, oldest first.
    pub fn apply_all(&mut self, events: &[Event]) {
        for e in events {
            self.after = self.after.max(e.seq);
            self.apply(e);
        }
    }

    /// One page of `project`'s timeline, or of every Project's with `None`.
    pub fn page(&self, project: Option<&str>, q: PageQuery, head: i64) -> ActivityPage {
        let limit = q.limit.clamp(1, PAGE_MAX);
        let keep = |e: &&ActivityEntry| {
            q.before.is_none_or(|b| e.seq < b) && q.after.is_none_or(|a| e.seq > a)
        };
        let mut picked: Vec<&ActivityEntry> = match project {
            Some(p) => self
                .projects
                .get(p)
                .map(|f| {
                    f.entries
                        .iter()
                        .rev()
                        .filter(keep)
                        .take(limit + 1)
                        .collect()
                })
                .unwrap_or_default(),
            None => {
                let mut all: Vec<&ActivityEntry> = self
                    .projects
                    .values()
                    .flat_map(|f| f.entries.iter().rev().filter(keep).take(limit + 1))
                    .collect();
                all.sort_by_key(|e| std::cmp::Reverse(e.seq));
                all.truncate(limit + 1);
                all
            }
        };
        let more = picked.len() > limit;
        picked.truncate(limit);
        ActivityPage {
            entries: picked.into_iter().cloned().collect(),
            head,
            more,
        }
    }

    fn apply(&mut self, e: &Event) {
        let Some(pid) = e.project_id.clone() else {
            return;
        };
        let p = &e.payload;
        // The review loop's reviewers are its rounds' to tell about.
        let task = p.get("task").unwrap_or(p);
        if matches!(
            e.event_type,
            EventType::TaskCreated | EventType::TaskStateChanged
        ) && s(task, "kind") == Some("review")
        {
            return;
        }
        if e.event_type == EventType::TaskCreated {
            if let Some(id) = s(p, "id") {
                self.tasks.insert(
                    id.to_string(),
                    s(p, "title").unwrap_or("a worker").to_string(),
                );
            }
        }
        let titles = &self.tasks;
        let fold = self.projects.entry(pid.clone()).or_default();
        let made = fold.entry(e, titles);
        for (kind, actor, text, detail, status, refs) in made {
            fold.entries.push_back(ActivityEntry {
                seq: e.seq,
                at: e.ts.clone(),
                project_id: pid.clone(),
                kind,
                actor,
                text: clip(&text, TEXT_MAX),
                detail: detail
                    .map(|d| clip(&d, DETAIL_MAX))
                    .filter(|d| !d.trim().is_empty()),
                status,
                refs,
            });
            if fold.entries.len() > KEPT {
                fold.entries.pop_front();
            }
        }
    }
}

type Made = (
    ActivityKind,
    ActivityActor,
    String,
    Option<String>,
    ActivityStatus,
    Vec<ActivityRef>,
);

impl Fold {
    fn entry(&mut self, e: &Event, titles: &HashMap<String, String>) -> Vec<Made> {
        let p = &e.payload;
        let title = |id: &str| {
            titles
                .get(id)
                .cloned()
                .unwrap_or_else(|| "a worker".to_string())
        };
        let worker = |id: &str| ActivityActor {
            kind: ActorKind::Worker,
            name: Some(title(id)),
            task_id: Some(id.to_string()),
        };
        let task_ref = |id: &str| ActivityRef {
            kind: ActivityRefKind::Task,
            id: id.to_string(),
            label: title(id),
            url: None,
        };
        let one = |m: Made| vec![m];
        match e.event_type {
            EventType::TaskCreated => {
                let Some(id) = s(p, "id") else { return vec![] };
                self.task_state.insert(id.to_string(), "queued".into());
                one((
                    ActivityKind::TaskStarted,
                    coordinator(),
                    format!("Started {}", title(id)),
                    s(p, "harness").map(|h| format!("on {h}")),
                    ActivityStatus::Running,
                    vec![task_ref(id)],
                ))
            }
            EventType::TaskStateChanged => {
                let (Some(id), Some(state)) = (s(p, "id"), s(p, "state")) else {
                    return vec![];
                };
                if self.task_state.get(id).map(String::as_str) == Some(state) {
                    return vec![];
                }
                self.task_state.insert(id.to_string(), state.to_string());
                let note = s(p, "state_note").map(str::to_string);
                let name = title(id);
                let (kind, text, status) = match state {
                    "in_review" => (
                        ActivityKind::TaskDone,
                        format!("{name} is ready for review"),
                        ActivityStatus::Ok,
                    ),
                    "done" => (
                        ActivityKind::TaskDone,
                        format!("{name} finished"),
                        ActivityStatus::Ok,
                    ),
                    "failed" => (
                        ActivityKind::TaskFailed,
                        format!("{name} failed"),
                        ActivityStatus::Failed,
                    ),
                    "blocked" => (
                        ActivityKind::TaskBlocked,
                        format!("{name} is blocked"),
                        ActivityStatus::NeedsYou,
                    ),
                    "cancelled" => (
                        ActivityKind::TaskCancelled,
                        format!("{name} was stopped"),
                        ActivityStatus::Info,
                    ),
                    _ => return vec![],
                };
                let mut refs = vec![task_ref(id)];
                if let Some(url) = s(p, "pull_request_url") {
                    refs.push(pr_ref_from_url(url));
                }
                one((kind, worker(id), text, note, status, refs))
            }
            EventType::TaskEvent => {
                let (Some(id), Some(kind)) = (s(p, "task_id"), s(p, "kind")) else {
                    return vec![];
                };
                let note = s(p, "note").unwrap_or("").trim();
                if note.is_empty()
                    || !matches!(kind, "working" | "report" | "progress" | "status")
                    || self.task_note.get(id).map(String::as_str) == Some(note)
                {
                    return vec![];
                }
                self.task_note.insert(id.to_string(), note.to_string());
                one((
                    ActivityKind::TaskReport,
                    worker(id),
                    first_line(note),
                    (note.lines().count() > 1 || note.chars().count() > TEXT_MAX)
                        .then(|| note.to_string()),
                    ActivityStatus::Running,
                    vec![],
                ))
            }
            EventType::CoordinatorMessage => self.coordinator_entry(p, &title),
            EventType::DecisionOpened => {
                if s(p, "state") == Some("with_coordinator") {
                    return vec![];
                }
                let Some(id) = s(p, "id") else { return vec![] };
                let question = s(p, "question").unwrap_or("A decision");
                let context = p.pointer("/brief/context").and_then(Value::as_str);
                if self.decisions.get(id) == Some(&true) {
                    let shown = self.entries.iter_mut().rev().find(|x| {
                        x.kind == ActivityKind::DecisionOpened
                            && x.refs
                                .iter()
                                .any(|r| r.kind == ActivityRefKind::Decision && r.id == id)
                    });
                    if let Some(x) = shown {
                        x.text = clip(question, TEXT_MAX);
                        x.detail = context
                            .map(|d| clip(d, DETAIL_MAX))
                            .filter(|d| !d.trim().is_empty());
                        x.refs = vec![decision_ref(p, id)];
                    }
                    return vec![];
                }
                self.decisions.insert(id.to_string(), true);
                let actor = s(p, "task_id").map(worker).unwrap_or_else(coordinator);
                one((
                    ActivityKind::DecisionOpened,
                    actor,
                    question.to_string(),
                    context.map(str::to_string),
                    ActivityStatus::NeedsYou,
                    vec![decision_ref(p, id)],
                ))
            }
            EventType::DecisionAnswered => {
                let Some(id) = s(p, "id") else { return vec![] };
                if self.decisions.insert(id.to_string(), false) == Some(false) {
                    return vec![];
                }
                let via = s(p, "answered_via").unwrap_or("");
                let actor = if matches!(via, "coordinator" | "rule") {
                    coordinator()
                } else {
                    person(s(p, "answered_by"))
                };
                let answer = s(p, "answer").unwrap_or("").trim();
                one((
                    ActivityKind::DecisionAnswered,
                    actor,
                    if answer.is_empty() {
                        "Answered".to_string()
                    } else {
                        format!("Answered: {}", first_line(answer))
                    },
                    s(p, "answer_why").map(str::to_string),
                    ActivityStatus::Ok,
                    vec![decision_ref(p, id)],
                ))
            }
            EventType::PrUpdated => self.pr_entry(p, &task_ref),
            EventType::MemoryProposed => {
                let Some(id) = s(p, "id") else { return vec![] };
                let verb = match s(p, "change") {
                    Some("revise") => "Proposed revising a memory",
                    Some("forget") => "Proposed forgetting a memory",
                    _ => "Found something to remember",
                };
                let actor = p
                    .pointer("/source/task_id")
                    .and_then(Value::as_str)
                    .map(worker)
                    .unwrap_or_else(coordinator);
                one((
                    ActivityKind::MemoryProposed,
                    actor,
                    verb.to_string(),
                    s(p, "text").map(str::to_string),
                    ActivityStatus::NeedsYou,
                    vec![memory_ref(p, id)],
                ))
            }
            EventType::MemoryAccepted | EventType::MemoryRejected | EventType::MemoryFiled => {
                let Some(id) = s(p, "id") else { return vec![] };
                let text = match e.event_type {
                    EventType::MemoryAccepted => "Kept a memory",
                    EventType::MemoryRejected => "Discarded a memory",
                    _ => "Filed a memory as an issue",
                };
                let mut refs = vec![memory_ref(p, id)];
                if let Some(issue) = s(p, "issue_id") {
                    refs.push(issue_ref(issue));
                }
                one((
                    ActivityKind::MemoryDecided,
                    person(s(p, "decided_by")),
                    text.to_string(),
                    None,
                    ActivityStatus::Ok,
                    refs,
                ))
            }
            EventType::BeadsChanged => {
                let Some(issue) = s(p, "issue_id") else {
                    return vec![];
                };
                let (kind, text) = match s(p, "op") {
                    Some("create") => (ActivityKind::IssueCreated, "Filed an issue"),
                    Some("close") => (ActivityKind::IssueClosed, "Closed an issue"),
                    _ => return vec![],
                };
                one((
                    kind,
                    quark(),
                    text.to_string(),
                    None,
                    ActivityStatus::Info,
                    vec![issue_ref(issue)],
                ))
            }
            EventType::ArtifactPublished | EventType::ArtifactUpdated => {
                let a = p.get("artifact").unwrap_or(&Value::Null);
                let (Some(id), Some(name)) = (s(a, "id"), s(a, "title")) else {
                    return vec![];
                };
                let version = p.pointer("/version/n").and_then(Value::as_i64);
                let published = e.event_type == EventType::ArtifactPublished;
                if !published && version.is_none() {
                    return vec![];
                }
                let actor = s(a, "task_id").map(worker).unwrap_or_else(coordinator);
                let text = if published {
                    format!("Published {name}")
                } else {
                    format!("Published version {} of {name}", version.unwrap_or(0))
                };
                one((
                    if published {
                        ActivityKind::ArtifactPublished
                    } else {
                        ActivityKind::ArtifactUpdated
                    },
                    actor,
                    text,
                    p.pointer("/version/note")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    ActivityStatus::Info,
                    vec![ActivityRef {
                        kind: ActivityRefKind::Artifact,
                        id: id.to_string(),
                        label: name.to_string(),
                        url: None,
                    }],
                ))
            }
            _ => vec![],
        }
    }

    fn coordinator_entry(&mut self, p: &Value, title: &dyn Fn(&str) -> String) -> Vec<Made> {
        let entry = p.get("entry").unwrap_or(&Value::Null);
        let text = s(entry, "text").unwrap_or("").trim();
        match s(entry, "role") {
            // Only messages sent through Quark carry a message id; other
            // user entries are the engine waking the coordinator.
            Some("user") if s(p, "message_id").is_some() && !text.is_empty() => vec![(
                ActivityKind::Message,
                person(None),
                first_line(text),
                long(text),
                ActivityStatus::Info,
                vec![],
            )],
            Some("assistant") if !text.is_empty() => vec![(
                ActivityKind::Reply,
                coordinator(),
                first_line(text),
                long(text),
                ActivityStatus::Info,
                vec![],
            )],
            Some("thinking") if !text.is_empty() => vec![(
                ActivityKind::Thinking,
                coordinator(),
                first_line(text),
                long(text),
                ActivityStatus::Info,
                vec![],
            )],
            Some("tool_call")
                if !entry
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false) =>
            {
                let name = s(entry, "tool_name").unwrap_or("");
                let name = name.rsplit("__").next().unwrap_or(name);
                let input: Value = serde_json::from_str(text).unwrap_or(Value::Null);
                let task = s(&input, "task").or_else(|| s(&input, "task_id"));
                let who = task.map(title).unwrap_or_else(|| "a worker".to_string());
                let refs = task
                    .map(|t| {
                        vec![ActivityRef {
                            kind: ActivityRefKind::Task,
                            id: t.to_string(),
                            label: title(t),
                            url: None,
                        }]
                    })
                    .unwrap_or_default();
                let said = s(&input, "message")
                    .or_else(|| s(&input, "text"))
                    .map(str::to_string);
                let line = match name {
                    "steer" => format!("Steered {who}"),
                    "answer" => format!("Answered {who}'s question"),
                    "relaunch" => format!("Relaunched {who}"),
                    "cancel" => format!("Stopped {who}"),
                    "clear" => "Cleared finished workers".to_string(),
                    "remove_pull_request" => "Removed a stray pull request".to_string(),
                    "withdraw_decision" => "Withdrew a question".to_string(),
                    "resolve_comment" => "Resolved a comment".to_string(),
                    "side_chat_status" => "Reported back to a side chat".to_string(),
                    "group" => "Looked at its group".to_string(),
                    "report_status" => "Reported to the program office".to_string(),
                    "group_memory" => "Read the group's memory".to_string(),
                    "recall" => "Looked something up in Project memory".to_string(),
                    "send_to_team" => "Messaged a team".to_string(),
                    "handoff" => "Handed work to a team".to_string(),
                    "split_plan" => "Read the split plan".to_string(),
                    "propose_split" => "Changed the split plan".to_string(),
                    "transfer_plan" => "Read the transfer plan".to_string(),
                    "propose_transfer" => "Changed the transfer plan".to_string(),
                    _ => return vec![],
                };
                vec![(
                    ActivityKind::Orchestration,
                    coordinator(),
                    line,
                    said,
                    ActivityStatus::Info,
                    refs,
                )]
            }
            _ => vec![],
        }
    }

    fn pr_entry(&mut self, p: &Value, task_ref: &dyn Fn(&str) -> ActivityRef) -> Vec<Made> {
        let (Some(id), Some(state)) = (s(p, "id"), s(p, "state")) else {
            return vec![];
        };
        let checks = s(p, "checks_state").unwrap_or("none").to_string();
        let head = s(p, "head_sha").map(str::to_string);
        let number = p.get("number").and_then(Value::as_u64).unwrap_or(0);
        let name = s(p, "title").map(str::to_string);
        let label = match &name {
            Some(t) => format!("#{number} {t}"),
            None => format!("#{number}"),
        };
        let mut refs = vec![ActivityRef {
            kind: ActivityRefKind::PullRequest,
            id: id.to_string(),
            label: label.clone(),
            url: s(p, "url").map(str::to_string),
        }];
        if let Some(t) = s(p, "task_id") {
            refs.push(task_ref(t));
        }
        let actor = s(p, "task_id")
            .map(|t| {
                let r = task_ref(t);
                ActivityActor {
                    kind: ActorKind::Worker,
                    name: Some(r.label),
                    task_id: Some(t.to_string()),
                }
            })
            .unwrap_or_else(quark);
        let prev = self.prs.insert(
            id.to_string(),
            PrSeen {
                state: state.to_string(),
                checks: checks.clone(),
                head: head.clone(),
            },
        );
        let mut out: Vec<Made> = Vec::new();
        let mut push = |kind, actor: ActivityActor, text: String, status| {
            out.push((kind, actor, text, None, status, refs.clone()))
        };
        let open = matches!(state, "open" | "draft");
        match prev {
            None if open => push(
                ActivityKind::PrOpened,
                actor.clone(),
                format!("Opened {label}"),
                ActivityStatus::Ok,
            ),
            None => {}
            Some(prev) => {
                if prev.state != state {
                    match state {
                        "merged" => push(
                            ActivityKind::PrMerged,
                            quark(),
                            format!("Merged #{number}"),
                            ActivityStatus::Ok,
                        ),
                        "closed" => push(
                            ActivityKind::PrClosed,
                            quark(),
                            format!("Closed #{number} without merging"),
                            ActivityStatus::Info,
                        ),
                        _ if open && !matches!(prev.state.as_str(), "open" | "draft") => push(
                            ActivityKind::PrOpened,
                            actor.clone(),
                            format!("Reopened {label}"),
                            ActivityStatus::Ok,
                        ),
                        _ => {}
                    }
                } else if open && head.is_some() && prev.head.is_some() && prev.head != head {
                    push(
                        ActivityKind::PrUpdated,
                        actor.clone(),
                        format!("Pushed new commits to #{number}"),
                        ActivityStatus::Info,
                    );
                }
                if open && prev.checks != checks {
                    match checks.as_str() {
                        "failing" => push(
                            ActivityKind::ChecksFailed,
                            quark(),
                            format!("Checks failed on #{number}"),
                            ActivityStatus::Failed,
                        ),
                        "passing" => push(
                            ActivityKind::ChecksPassed,
                            quark(),
                            format!("Checks passed on #{number}"),
                            ActivityStatus::Ok,
                        ),
                        "cancelled" => push(
                            ActivityKind::ChecksCancelled,
                            quark(),
                            format!(
                                "A check was cancelled on #{number} before it finished: \
                                 it says nothing about the change, and it can be run again"
                            ),
                            ActivityStatus::Info,
                        ),
                        _ => {}
                    }
                }
            }
        }
        out
    }
}

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|x| !x.is_empty())
}

fn coordinator() -> ActivityActor {
    ActivityActor {
        kind: ActorKind::Coordinator,
        name: None,
        task_id: None,
    }
}

fn quark() -> ActivityActor {
    ActivityActor {
        kind: ActorKind::Quark,
        name: None,
        task_id: None,
    }
}

fn person(name: Option<&str>) -> ActivityActor {
    ActivityActor {
        kind: ActorKind::Person,
        name: name.map(str::to_string),
        task_id: None,
    }
}

fn decision_ref(p: &Value, id: &str) -> ActivityRef {
    let label = match p.get("number").and_then(Value::as_u64) {
        Some(n) if n > 0 => format!("D-{n}"),
        _ => "Decision".to_string(),
    };
    ActivityRef {
        kind: ActivityRefKind::Decision,
        id: id.to_string(),
        label,
        url: None,
    }
}

fn memory_ref(p: &Value, id: &str) -> ActivityRef {
    ActivityRef {
        kind: ActivityRefKind::Memory,
        id: id.to_string(),
        label: s(p, "text")
            .map(|t| clip(&first_line(t), 80))
            .unwrap_or_else(|| "Memory".into()),
        url: None,
    }
}

fn issue_ref(id: &str) -> ActivityRef {
    ActivityRef {
        kind: ActivityRefKind::Issue,
        id: id.to_string(),
        label: id.to_string(),
        url: None,
    }
}

fn pr_ref_from_url(url: &str) -> ActivityRef {
    let number = url.rsplit('/').next().unwrap_or(url);
    ActivityRef {
        kind: ActivityRefKind::PullRequest,
        id: url.to_string(),
        label: format!("#{number}"),
        url: Some(url.to_string()),
    }
}

/// The first non-empty line, without Markdown heading or list marks.
fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    line.trim_start_matches(['#', '-', '*', '>', ' '])
        .to_string()
}

/// The whole text, when the first line does not already say it all.
fn long(text: &str) -> Option<String> {
    (text.trim().lines().filter(|l| !l.trim().is_empty()).count() > 1
        || text.chars().count() > TEXT_MAX)
        .then(|| text.to_string())
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", text[..i].trim_end()),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(seq: i64, t: EventType, payload: Value) -> Event {
        Event {
            seq,
            project_id: Some("p1".into()),
            event_type: t,
            ts: format!("2026-12-08T10:{:02}:00Z", seq % 60),
            payload,
        }
    }

    fn kinds(m: &ActivityModel) -> Vec<ActivityKind> {
        let page = m.page(
            Some("p1"),
            PageQuery {
                limit: 100,
                ..Default::default()
            },
            0,
        );
        page.entries.iter().rev().map(|e| e.kind).collect()
    }

    #[test]
    fn folds_a_run_into_moments() {
        let mut m = ActivityModel::default();
        m.apply_all(&[
            ev(1, EventType::CoordinatorMessage, json!({"coordinator_id":"p1","message_id":"m1","entry":{"role":"user","text":"Fix the Safari export button"}})),
            ev(2, EventType::CoordinatorMessage, json!({"coordinator_id":"p1","entry":{"role":"user","text":"[engine] worker done"}})),
            ev(3, EventType::CoordinatorMessage, json!({"coordinator_id":"p1","entry":{"role":"thinking","text":"Two workers: fix and test."}})),
            ev(4, EventType::TaskCreated, json!({"id":"t1","project_id":"p1","title":"export-fix","state":"queued","harness":"codex"})),
            ev(5, EventType::TaskStateChanged, json!({"id":"t1","state":"running"})),
            ev(6, EventType::TaskEvent, json!({"task_id":"t1","kind":"working","note":"Reading ExportButton.tsx"})),
            ev(7, EventType::TaskEvent, json!({"task_id":"t1","kind":"working","note":"Reading ExportButton.tsx"})),
            ev(8, EventType::DecisionOpened, json!({"id":"d1","number":21,"task_id":"t1","question":"Move invoices too?","state":"open"})),
            ev(9, EventType::DecisionOpened, json!({"id":"d2","question":"hidden","state":"with_coordinator"})),
            ev(10, EventType::DecisionAnswered, json!({"id":"d1","number":21,"answer":"Yes","answered_by":"Matt","answered_via":"app"})),
            ev(11, EventType::PrUpdated, json!({"id":"pr1","number":412,"title":"Fix export","state":"open","checks_state":"pending","head_sha":"a","task_id":"t1"})),
            ev(12, EventType::PrUpdated, json!({"id":"pr1","number":412,"state":"open","checks_state":"pending","head_sha":"a"})),
            ev(13, EventType::PrUpdated, json!({"id":"pr1","number":412,"state":"open","checks_state":"failing","head_sha":"a"})),
            ev(14, EventType::PrUpdated, json!({"id":"pr1","number":412,"state":"open","checks_state":"pending","head_sha":"b"})),
            ev(15, EventType::PrUpdated, json!({"id":"pr1","number":412,"state":"open","checks_state":"passing","head_sha":"b"})),
            ev(16, EventType::PrUpdated, json!({"id":"pr1","number":412,"state":"merged","checks_state":"passing","head_sha":"b"})),
            ev(17, EventType::MemoryProposed, json!({"id":"m1","text":"WebKit revokes Blob URLs early","state":"proposed","change":"add","source":{"task_id":"t1"}})),
            ev(18, EventType::BeadsChanged, json!({"project_id":"p1","issue_id":"quark-abc","op":"create"})),
            ev(19, EventType::BeadsChanged, json!({"project_id":"p1","issue_id":"quark-abc","op":"update"})),
            ev(20, EventType::CoordinatorMessage, json!({"coordinator_id":"p1","entry":{"role":"tool_call","tool_name":"mcp__quark-coordinator__steer","text":"{\"task\":\"t1\",\"message\":\"Revoke later\"}"}})),
            ev(21, EventType::CoordinatorMessage, json!({"coordinator_id":"p1","entry":{"role":"tool_call","tool_name":"fleet","text":"{}"}})),
            ev(22, EventType::TaskStateChanged, json!({"id":"t1","state":"done"})),
            ev(23, EventType::TaskStateChanged, json!({"id":"t1","state":"done"})),
        ]);
        use ActivityKind::*;
        assert_eq!(
            kinds(&m),
            vec![
                Message,
                Thinking,
                TaskStarted,
                TaskReport,
                DecisionOpened,
                DecisionAnswered,
                PrOpened,
                ChecksFailed,
                PrUpdated,
                ChecksPassed,
                PrMerged,
                MemoryProposed,
                IssueCreated,
                Orchestration,
                TaskDone
            ]
        );
        let page = m.page(
            Some("p1"),
            PageQuery {
                limit: 100,
                ..Default::default()
            },
            0,
        );
        let steer = page
            .entries
            .iter()
            .find(|e| e.kind == Orchestration)
            .unwrap();
        assert_eq!(steer.text, "Steered export-fix");
        assert_eq!(steer.detail.as_deref(), Some("Revoke later"));
        let opened = page
            .entries
            .iter()
            .find(|e| e.kind == DecisionOpened)
            .unwrap();
        assert_eq!(opened.status, ActivityStatus::NeedsYou);
        assert_eq!(opened.actor.task_id.as_deref(), Some("t1"));
        assert_eq!(opened.refs[0].label, "D-21");
        let answered = page
            .entries
            .iter()
            .find(|e| e.kind == DecisionAnswered)
            .unwrap();
        assert_eq!(answered.actor.name.as_deref(), Some("Matt"));
    }

    #[test]
    fn pages_newest_first_across_projects() {
        let mut m = ActivityModel::default();
        let mut events: Vec<Event> = (1..=7)
            .map(|i| {
                ev(
                    i,
                    EventType::BeadsChanged,
                    json!({"issue_id":format!("q-{i}"),"op":"create"}),
                )
            })
            .collect();
        events[3].project_id = Some("p2".into());
        m.apply_all(&events);
        let q = |before, after, limit| PageQuery {
            before,
            after,
            limit,
        };
        let first = m.page(Some("p1"), q(None, None, 2), 7);
        assert_eq!(
            first.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![7, 6]
        );
        assert!(first.more);
        let next = m.page(Some("p1"), q(Some(6), None, 10), 7);
        assert_eq!(
            next.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![5, 3, 2, 1]
        );
        assert!(!next.more);
        let newer = m.page(Some("p1"), q(None, Some(5), 10), 7);
        assert_eq!(
            newer.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![7, 6]
        );
        let all = m.page(None, q(None, None, 3), 7);
        assert_eq!(
            all.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![7, 6, 5]
        );
        assert_eq!(
            m.page(None, q(Some(5), None, 1), 7).entries[0].project_id,
            "p2"
        );
    }

    #[test]
    fn a_decision_re_emitted_shows_once() {
        // The store re-emits decision.opened when a bead is linked or the
        // brief changes, and decision.answered when an answered one gets a bead.
        let mut m = ActivityModel::default();
        m.apply_all(&[
            ev(1, EventType::DecisionOpened, json!({"id":"d1","number":152,"question":"Cut a release?","state":"open"})),
            ev(2, EventType::DecisionOpened, json!({"id":"d1","number":152,"question":"Cut a release?","state":"open","bead_id":"tempo-x1"})),
            ev(3, EventType::DecisionOpened, json!({"id":"d1","number":152,"question":"Cut a release from main?","state":"open","brief":{"context":"Why"}})),
            ev(4, EventType::DecisionAnswered, json!({"id":"d1","number":152,"answer":"Yes","answered_by":"Matt","answered_via":"app"})),
            ev(5, EventType::DecisionAnswered, json!({"id":"d1","number":152,"answer":"Yes","answered_by":"Matt","answered_via":"app","bead_id":"tempo-x1"})),
            // Asked again later: a new moment.
            ev(6, EventType::DecisionOpened, json!({"id":"d1","number":152,"question":"Cut it now?","state":"open"})),
        ]);
        use ActivityKind::*;
        assert_eq!(
            kinds(&m),
            vec![DecisionOpened, DecisionAnswered, DecisionOpened]
        );
        let page = m.page(
            Some("p1"),
            PageQuery {
                limit: 10,
                ..Default::default()
            },
            0,
        );
        let first = page.entries.iter().find(|e| e.seq == 1).unwrap();
        assert_eq!(first.text, "Cut a release from main?");
        assert_eq!(first.detail.as_deref(), Some("Why"));
    }
}
