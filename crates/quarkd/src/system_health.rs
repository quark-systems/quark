//! System health: whether Quark can do work right now, in plain words.
//!
//! `GET /v1/system-health` (the app's health light, banner and notices) and
//! the coordinator's `system_health` tool read one [`SystemHealth`]. It
//! folds what quarkd already knows into a short list of [`HealthCheck`]s:
//!
//! - **Worker hosts** (`host.change` in the event log): a host that went
//!   offline and is being repaired, one Quark could not repair, and whether
//!   any host is left to start workers on.
//! - **Workers**: workers waiting long for room to start, and workers
//!   blocked until a person acts (a refused sign-in, for one).
//! - **Starting workers**: `dispatch.spawn_failed` in the last
//!   [`RECENT`].
//! - **Accounts**: an enabled account that is signed out or out of quota.
//! - **Memory** of a hosted Quark: a warning from 80%, and no new work from
//!   90% ([`crate::memory_guard`]).
//! - **Secrets**: saved ones that can't be read now, because the system
//!   keyring is locked or the sealed file's key is gone.
//! - **This machine**: a required setup check that is missing (the same
//!   checks as Setup and `quarkd doctor`) and low disk, read at most every
//!   [`SETUP_EVERY`].
//!
//! Hosts are plumbing, so a check says what it means for the person's
//! workers first; host names are only in `detail`. Nothing here acts: the
//! host doctor in [`crate::worker_hosts`] repairs hosts on its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use quark_systems::{
    Account, AuthState, HostHealthStatus, HostRuntime, HostView, QuotaState, Task, TaskState,
};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};
use utoipa::ToSchema;

use crate::harness::HarnessRegistry;
use crate::memory_guard::{self, Memory, MemoryGuard};
use crate::setup::{self, CheckOptions, CheckStatus, SetupReport};

/// Start failures this recent count.
pub const RECENT: Duration = Duration::minutes(15);
/// A worker queued this long is waiting for room.
pub const QUEUED_LONG: Duration = Duration::minutes(5);
/// How often the setup checks (which run programs) are read again.
pub const SETUP_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// How soon a warning ("couldn't check GitHub just now") is read again, so
/// a short GitHub rate limit clears without waiting for [`SETUP_EVERY`].
pub const SETUP_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);
/// A worker's work not checkpointed for this long is worth telling.
pub const UNSAVED_LONG: Duration = Duration::minutes(10);
/// Remaining quota at or under which an account counts as out.
const QUOTA_OUT: f64 = 5.0;
/// Most failure reasons one check quotes.
const REASONS: usize = 3;

/// How a check stands, worst last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Ok,
    /// Something is off but works, or may sort itself out: worth a look.
    Watching,
    /// Quark is repairing it on its own; nothing to do.
    Repairing,
    /// It stays broken until a person acts.
    NeedsYou,
}

/// The whole system, in one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    Ok,
    /// Some work is slow or waits; most of it goes on.
    Degraded,
    /// New workers can't start.
    Down,
}

/// What a person can do about a check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct HealthAction {
    /// The button's words: "Open Accounts".
    pub label: String,
    /// Where it goes in the app: `accounts`, `hosts`, `setup`, or
    /// `project:<id>`.
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct HealthCheck {
    /// Stable while the trouble is the same, e.g. `hosts.repairing`,
    /// `account.acc_1`: the app tells a person once per id.
    pub id: String,
    /// `workers`, `worker_hosts`, `accounts` or `machine`.
    pub area: String,
    pub state: HealthState,
    /// New workers can't start while this lasts.
    pub blocks_work: bool,
    /// What it means for the person's work, one sentence.
    pub title: String,
    /// What Quark is doing about it and what, if anything, to do.
    pub summary: String,
    /// The technical detail: host names, reasons, the failing check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Since when (RFC 3339 UTC), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// The Projects it touches; empty for all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<HealthAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SystemHealth {
    pub level: HealthLevel,
    /// One sentence for the status bar and the banner.
    pub headline: String,
    /// Only what is not ok, worst first.
    pub checks: Vec<HealthCheck>,
    /// When this was read (RFC 3339 UTC).
    pub checked_at: String,
}

impl SystemHealth {
    /// The report without the process-only fallback entry, whose
    /// workers do run. For callers that would otherwise warn that
    /// new work may not run: that entry says nothing about starting
    /// work, so it must not count or show in the headline.
    pub fn without_process_only(mut self) -> Self {
        self.checks.retain(|c| c.id != PROCESS_ONLY_CHECK_ID);
        let checked_at = self.checked_at.clone();
        let mut h = fold_checks(self.checks, &checked_at);
        h.checked_at = checked_at;
        h
    }

    /// Only the checks that touch `project` (or every Project).
    pub fn for_project(mut self, project: &str) -> Self {
        self.checks
            .retain(|c| c.projects.is_empty() || c.projects.iter().any(|p| p == project));
        let checked_at = self.checked_at.clone();
        let mut h = fold_checks(self.checks, &checked_at);
        h.checked_at = checked_at;
        h
    }

    /// The report as the coordinator reads it.
    pub fn render(&self) -> String {
        let mut out = match self.level {
            HealthLevel::Ok => return "System health: ok. Quark can start and run workers.".into(),
            HealthLevel::Degraded => format!("System health: degraded. {}", self.headline),
            HealthLevel::Down => format!("System health: down. {}", self.headline),
        };
        for c in &self.checks {
            out.push_str(&format!(
                "\n- [{}] {} {}",
                state_word(c.state),
                c.title,
                c.summary
            ));
            if let Some(d) = &c.detail {
                out.push_str(&format!(" ({d})"));
            }
            if let Some(s) = &c.since {
                out.push_str(&format!(" Since {s}."));
            }
        }
        out.push_str(
            "\nTell the user in plain words what this means for their work and whether they need \
             to do anything; Quark repairs what is marked repairing on its own. Name what is \
             wrong, not host names.",
        );
        if self.level == HealthLevel::Down {
            out.push_str(
                " New workers can't start now: don't keep retrying start_task; tell the user the \
                 work will start once this clears.",
            );
        }
        out
    }
}

fn state_word(s: HealthState) -> &'static str {
    match s {
        HealthState::Ok => "ok",
        HealthState::Watching => "watching",
        HealthState::Repairing => "repairing",
        HealthState::NeedsYou => "needs you",
    }
}

/// What [`fold`] reads.
#[derive(Debug, Default)]
pub struct Inputs {
    pub now: Option<OffsetDateTime>,
    pub hosts: Vec<HostView>,
    /// Every task in live Projects, with its Project's name.
    pub tasks: Vec<(Task, String)>,
    pub accounts: Vec<Account>,
    /// Start failures in the last [`RECENT`]: when, and why.
    pub spawn_failures: Vec<(String, String)>,
    pub setup: Option<SetupReport>,
    /// A Quark Cluster: host trouble is for the person who runs it.
    pub hosted: bool,
    /// How full a hosted Quark's memory is.
    pub memory: Option<Memory>,
    /// Where secrets are kept, and what is wrong with it.
    pub secrets: quark_systems::SecretStorage,
    /// Tasks whose work could not be checkpointed: since when, and why.
    pub unsaved: Vec<(String, OffsetDateTime, String)>,
    /// Why new workers wait on machine overload, if they do.
    pub pressure_hold: Option<String>,
    /// Fallback reasons of running workers that started without their
    /// own process list although the setting is on, with each start's
    /// time when known (newest first is the caller's to order).
    pub process_only_fallbacks: Vec<(String, Option<std::time::SystemTime>)>,
    /// Whether the process-only setting is on now. When it is off,
    /// fallbacks from before are not reported.
    pub process_only_enabled: bool,
    /// What the previous run ended as, if it was killed.
    pub startup_notice: Option<crate::startup_notice::StartupNotice>,
}

fn parse(ts: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(ts, &Rfc3339).ok()
}

fn fmt(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// Fold what quarkd knows into the report.
pub fn fold(i: Inputs) -> SystemHealth {
    let now = i.now.unwrap_or_else(OffsetDateTime::now_utc);
    let mut checks = Vec::new();
    hosts(&i, &mut checks);
    workers(&i, now, &mut checks);
    unsaved(&i, now, &mut checks);
    starts(&i, &mut checks);
    accounts(&i, &mut checks);
    secrets(&i, &mut checks);
    machine(&i, &mut checks);
    memory(&i, &mut checks);
    overload(&i, &mut checks);
    killed(&i, &mut checks);
    process_only(&i, &mut checks);
    fold_checks(checks, &fmt(now))
}

fn fold_checks(mut checks: Vec<HealthCheck>, checked_at: &str) -> SystemHealth {
    checks.sort_by(|a, b| {
        (b.blocks_work, b.state)
            .cmp(&(a.blocks_work, a.state))
            .then_with(|| a.id.cmp(&b.id))
    });
    let level = if checks.iter().any(|c| c.blocks_work) {
        HealthLevel::Down
    } else if checks.is_empty() {
        HealthLevel::Ok
    } else {
        HealthLevel::Degraded
    };
    let headline = match checks.first() {
        None => "Everything is working.".to_string(),
        Some(c) if checks.len() == 1 => c.title.clone(),
        Some(c) => format!(
            "{} ({})",
            c.title.trim_end_matches('.'),
            plural(checks.len() - 1, "other problem", "other problems")
        ),
    };
    SystemHealth {
        level,
        headline,
        checks,
        checked_at: checked_at.into(),
    }
}

/// Free disk under which a worker host is said to fill up: twice where it
/// gets no new workers (`quark_dispatch::Limits::min_disk_free_bytes`), so
/// there is time to make room.
const HOST_DISK_LOW: u64 = 10 << 30;

/// How the host doctor's reason reads (`worker_hosts::repair`).
fn gave_up(reason: &str) -> bool {
    reason.starts_with("Quark could not repair")
}

fn hosts(i: &Inputs, out: &mut Vec<HealthCheck>) {
    // A host with no worker cap of its own and no runtime name is still a
    // host; only health matters here.
    let usable = |h: &&HostView| {
        matches!(
            h.health.status,
            HostHealthStatus::Healthy | HostHealthStatus::Asleep
        )
    };
    let down: Vec<&HostView> = i
        .hosts
        .iter()
        .filter(|h| h.health.status == HostHealthStatus::Unreachable)
        .collect();
    let degraded: Vec<&HostView> = i
        .hosts
        .iter()
        .filter(|h| h.health.status == HostHealthStatus::Degraded)
        .collect();
    let none_left = !i.hosts.is_empty() && !i.hosts.iter().any(|h| usable(&h));
    let pinned = |hs: &[&HostView]| -> Vec<String> {
        // Hosts any Project may use touch every Project.
        if hs.iter().any(|h| h.pinned.is_empty()) {
            return Vec::new();
        }
        let mut p: Vec<String> = hs
            .iter()
            .flat_map(|h| h.pinned.iter().map(|p| p.project_id.clone()))
            .collect();
        p.sort();
        p.dedup();
        p
    };
    let earliest = |hs: &[&HostView]| hs.iter().filter_map(|h| h.health.since.clone()).min();
    let detail = |hs: &[&HostView]| {
        hs.iter()
            .map(|h| match &h.health.reason {
                Some(r) if !r.is_empty() => format!("{}: {r}", h.name),
                _ => h.name.clone(),
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let who = if i.hosted {
        "the person who runs your Quark Cluster"
    } else {
        "whoever runs that worker host"
    };
    let (lost, repairing): (Vec<&HostView>, Vec<&HostView>) = down
        .iter()
        .partition(|h| h.health.reason.as_deref().is_some_and(gave_up));
    if !lost.is_empty() {
        out.push(HealthCheck {
            id: "worker_hosts.lost".into(),
            area: "worker_hosts".into(),
            state: HealthState::NeedsYou,
            blocks_work: none_left,
            title: format!(
                "{} could not be repaired.",
                if lost.len() == 1 {
                    "A worker host".to_string()
                } else {
                    format!("{} worker hosts", lost.len())
                }
            ),
            summary: format!(
                "Workers that ran there wait for it, and their work is kept. Ask {who} to look at it."
            ),
            detail: Some(detail(&lost)),
            since: earliest(&lost),
            projects: pinned(&lost),
            action: Some(HealthAction {
                label: "Open Hosts".into(),
                target: "hosts".into(),
            }),
        });
    }
    if !repairing.is_empty() {
        let title = if none_left && lost.is_empty() {
            "New workers can't start: Quark is repairing the worker hosts.".to_string()
        } else {
            "Starting workers is slower than usual: Quark is repairing a worker host.".to_string()
        };
        out.push(HealthCheck {
            id: "worker_hosts.repairing".into(),
            area: "worker_hosts".into(),
            state: HealthState::Repairing,
            blocks_work: none_left && lost.is_empty(),
            title,
            summary: "Workers there pause and carry on from where they were when it is back. \
                      Nothing to do."
                .into(),
            detail: Some(detail(&repairing)),
            since: earliest(&repairing),
            projects: pinned(&repairing),
            action: None,
        });
    }
    if !degraded.is_empty() {
        out.push(HealthCheck {
            id: "worker_hosts.degraded".into(),
            area: "worker_hosts".into(),
            state: HealthState::Watching,
            blocks_work: false,
            title: "A worker host is short of room, so fewer workers start there.".into(),
            summary: "Quark places new workers elsewhere or waits for room.".into(),
            detail: Some(detail(&degraded)),
            since: earliest(&degraded),
            projects: pinned(&degraded),
            action: Some(HealthAction {
                label: "Open Hosts".into(),
                target: "hosts".into(),
            }),
        });
    }
    // This machine's own disk is Setup's to check.
    let free = |h: &HostView| h.latest.as_ref().map(|r| r.disk_free_bytes);
    let filling: Vec<&HostView> = i
        .hosts
        .iter()
        .filter(|h| h.runtime != HostRuntime::Local && usable(h))
        .filter(|h| free(h).is_some_and(|f| f < HOST_DISK_LOW))
        .collect();
    if !filling.is_empty() {
        out.push(HealthCheck {
            id: "worker_hosts.disk".into(),
            area: "worker_hosts".into(),
            state: HealthState::Watching,
            blocks_work: false,
            title: format!(
                "{} running out of disk space.",
                if filling.len() == 1 {
                    "A worker host is".to_string()
                } else {
                    format!("{} worker hosts are", filling.len())
                }
            ),
            summary: "Builds and saves fail there once it is full, and no new workers start \
                      there shortly before. Clear finished tasks, or have their workers delete \
                      build output they no longer need."
                .into(),
            detail: Some(
                filling
                    .iter()
                    .map(|h| {
                        let gib = free(h).unwrap_or(0) as f64 / (1u64 << 30) as f64;
                        format!("{}: {gib:.1} GiB free", h.name)
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            since: None,
            projects: pinned(&filling),
            action: Some(HealthAction {
                label: "Open Hosts".into(),
                target: "hosts".into(),
            }),
        });
    }
}

fn workers(i: &Inputs, now: OffsetDateTime, out: &mut Vec<HealthCheck>) {
    let live = |t: &Task| t.cleared_at.is_none();
    let waiting: Vec<&(Task, String)> = i
        .tasks
        .iter()
        .filter(|(t, _)| live(t) && t.state == TaskState::Queued)
        .filter(|(t, _)| parse(&t.updated_at).is_some_and(|u| now - u >= QUEUED_LONG))
        .collect();
    if !waiting.is_empty() {
        let mut projects: Vec<String> = waiting.iter().map(|(t, _)| t.project_id.clone()).collect();
        projects.sort();
        projects.dedup();
        out.push(HealthCheck {
            id: "workers.waiting".into(),
            area: "workers".into(),
            state: HealthState::Watching,
            blocks_work: false,
            title: format!(
                "Waiting for room to start {}.",
                plural(waiting.len(), "worker", "workers")
            ),
            summary: "They start on their own as soon as a worker host has room.".into(),
            detail: Some(
                waiting
                    .iter()
                    .take(REASONS)
                    .map(|(t, p)| match &t.state_note {
                        Some(n) if !n.is_empty() => format!("{p} › {}: {n}", t.title),
                        _ => format!("{p} › {}", t.title),
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            since: waiting.iter().map(|(t, _)| t.updated_at.clone()).min(),
            projects,
            action: None,
        });
    }
    let blocked: Vec<&(Task, String)> = i
        .tasks
        .iter()
        .filter(|(t, _)| live(t) && t.state == TaskState::Blocked)
        .collect();
    // One check per Project, so its action opens the right one.
    let mut by_project: Vec<(String, String, Vec<&Task>)> = Vec::new();
    for (t, name) in blocked {
        match by_project.iter_mut().find(|(id, _, _)| *id == t.project_id) {
            Some((_, _, ts)) => ts.push(t),
            None => by_project.push((t.project_id.clone(), name.clone(), vec![t])),
        }
    }
    for (pid, name, ts) in by_project {
        out.push(HealthCheck {
            id: format!("workers.blocked.{pid}"),
            area: "workers".into(),
            state: HealthState::NeedsYou,
            blocks_work: false,
            title: format!(
                "{} in {name} can't go on until someone acts.",
                plural(ts.len(), "worker", "workers")
            ),
            summary: "The coordinator was told; open the project to see what each one needs."
                .into(),
            detail: Some(
                ts.iter()
                    .take(REASONS)
                    .map(|t| match &t.state_note {
                        Some(n) if !n.is_empty() => format!("{}: {n}", t.title),
                        _ => t.title.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            since: ts.iter().map(|t| t.updated_at.clone()).min(),
            projects: vec![pid.clone()],
            action: Some(HealthAction {
                label: "Open project".into(),
                target: format!("project:{pid}"),
            }),
        });
    }
}

/// Work that is only on its worker host: lost if the host is.
fn unsaved(i: &Inputs, now: OffsetDateTime, out: &mut Vec<HealthCheck>) {
    let long: Vec<(&Task, &String, OffsetDateTime, &str)> = i
        .unsaved
        .iter()
        .filter(|(_, since, _)| now - *since >= UNSAVED_LONG)
        .filter_map(|(id, since, error)| {
            let (t, p) = i
                .tasks
                .iter()
                .find(|(t, _)| t.id == *id && t.cleared_at.is_none())?;
            Some((t, p, *since, error.as_str()))
        })
        .collect();
    if long.is_empty() {
        return;
    }
    let mut projects: Vec<String> = long.iter().map(|(t, ..)| t.project_id.clone()).collect();
    projects.sort();
    projects.dedup();
    out.push(HealthCheck {
        id: "workers.unsaved".into(),
        area: "workers".into(),
        state: HealthState::Watching,
        blocks_work: false,
        title: format!(
            "Work of {} isn't being backed up.",
            plural(long.len(), "worker", "workers")
        ),
        summary: "Quark saves each worker's changes to GitHub every few minutes, and that is \
                  failing. It keeps trying; until it works, a crash would lose the changes since."
            .into(),
        detail: Some(
            long.iter()
                .take(REASONS)
                .map(|(t, p, _, e)| format!("{p} › {}: {e}", t.title))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        since: long.iter().map(|(_, _, s, _)| *s).min().map(fmt),
        projects,
        action: None,
    });
}

fn starts(i: &Inputs, out: &mut Vec<HealthCheck>) {
    if i.spawn_failures.is_empty() {
        return;
    }
    let mut reasons: Vec<String> = Vec::new();
    for (_, r) in i.spawn_failures.iter().rev() {
        let r = r.trim();
        if !r.is_empty() && !reasons.iter().any(|x| x == r) {
            reasons.push(r.chars().take(300).collect());
        }
        if reasons.len() == REASONS {
            break;
        }
    }
    let n = i.spawn_failures.len();
    out.push(HealthCheck {
        id: "workers.start_failed".into(),
        area: "workers".into(),
        state: HealthState::Watching,
        blocks_work: false,
        title: format!(
            "Workers failed to start {} in the last {} minutes.",
            if n == 1 {
                "once".to_string()
            } else {
                format!("{n} times")
            },
            RECENT.whole_minutes()
        ),
        summary: "Quark tries again; if it keeps failing, the reason below says what is missing."
            .into(),
        detail: (!reasons.is_empty()).then(|| reasons.join("; ")),
        since: i.spawn_failures.first().map(|(ts, _)| ts.clone()),
        projects: Vec::new(),
        action: None,
    });
}

fn accounts(i: &Inputs, out: &mut Vec<HealthCheck>) {
    for a in &i.accounts {
        if !a.enabled || a.removing {
            continue;
        }
        let name = crate::accounts::display_name(a);
        // A harness's own login that was never set up is not trouble: it
        // may simply not be used.
        if !a.default && a.health.state == AuthState::NotConfigured {
            out.push(HealthCheck {
                id: format!("account.{}.signed_out", a.id),
                area: "accounts".into(),
                state: HealthState::NeedsYou,
                blocks_work: false,
                title: format!("{name} is signed out."),
                summary: "Workers that use this account can't start until it is signed in again."
                    .into(),
                detail: Some(a.health.detail.clone()).filter(|d| !d.is_empty()),
                since: None,
                projects: Vec::new(),
                action: Some(HealthAction {
                    label: "Open Accounts".into(),
                    target: "accounts".into(),
                }),
            });
            continue;
        }
        if a.quota.state == QuotaState::Known
            && a.quota.remaining_percent.is_some_and(|p| p <= QUOTA_OUT)
        {
            out.push(HealthCheck {
                id: format!("account.{}.quota", a.id),
                area: "accounts".into(),
                state: HealthState::Watching,
                blocks_work: false,
                title: format!("{name} has run out of quota."),
                summary: "Workers move to another account where the rules allow, or wait until \
                          the quota comes back."
                    .into(),
                detail: a.quota.detail.clone(),
                since: a.quota.checked_at.clone(),
                projects: Vec::new(),
                action: Some(HealthAction {
                    label: "Open Accounts".into(),
                    target: "accounts".into(),
                }),
            });
        }
    }
}

fn machine(i: &Inputs, out: &mut Vec<HealthCheck>) {
    let Some(setup) = &i.setup else { return };
    for c in &setup.checks {
        let missing_required = c.required && c.status == CheckStatus::Missing;
        let low_disk = c.id == "disk" && c.status != CheckStatus::Ok;
        // Not signed in is `Missing`; this is gh or GitHub not answering.
        let github_unsure = c.id == "gh_auth" && c.status == CheckStatus::Warn;
        if !missing_required && !low_disk && !github_unsure {
            continue;
        }
        out.push(HealthCheck {
            id: format!("machine.{}", c.id),
            area: "machine".into(),
            state: if missing_required {
                HealthState::NeedsYou
            } else {
                HealthState::Watching
            },
            blocks_work: missing_required,
            title: if missing_required {
                format!(
                    "Quark is missing {}: {}.",
                    c.title,
                    c.why.trim_end_matches('.')
                )
            } else if github_unsure {
                "Quark couldn't check GitHub just now, so PRs may be out of date.".into()
            } else {
                "Quark is low on disk space.".into()
            },
            summary: match &c.fix {
                Some(f) if !f.command.is_empty() => format!("Fix: {}.", f.label),
                _ => "Open Setup to see what to do.".into(),
            },
            detail: Some(c.detail.clone()).filter(|d| !d.is_empty()),
            since: None,
            projects: Vec::new(),
            action: Some(HealthAction {
                label: "Open Setup".into(),
                target: "setup".into(),
            }),
        });
    }
}

fn secrets(i: &Inputs, out: &mut Vec<HealthCheck>) {
    let Some(problem) = &i.secrets.problem else {
        return;
    };
    out.push(HealthCheck {
        id: "secrets.unreadable".into(),
        area: "machine".into(),
        state: HealthState::NeedsYou,
        // Only what uses one of them: other workers start as always.
        blocks_work: false,
        title: "Quark can't read some of its saved secrets, so workers that need them don't start."
            .into(),
        summary: format!("{}.", capitalized(problem.trim_end_matches('.'))),
        detail: None,
        since: None,
        projects: Vec::new(),
        action: None,
    });
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn memory(i: &Inputs, out: &mut Vec<HealthCheck>) {
    let Some(m) = i.memory.filter(|m| m.share() >= memory_guard::WARN) else {
        return;
    };
    let full = m.share() >= memory_guard::HOLD;
    out.push(HealthCheck {
        id: if full { "memory.full" } else { "memory.high" }.into(),
        area: "machine".into(),
        state: HealthState::NeedsYou,
        blocks_work: full,
        title: if full {
            "New workers wait: Quark is almost out of memory.".into()
        } else {
            "Quark is running low on memory.".into()
        },
        summary: if full {
            "Workers already running go on. If memory runs out, Quark restarts from its last \
             snapshot and loses what came after it. Archive projects you don't use, or ask an \
             admin to give it more memory."
        } else {
            "At 90% new workers and projects wait for room. Archive projects you don't use, or \
             ask an admin to give it more memory."
        }
        .into(),
        detail: Some(format!("{} in use", m.describe())),
        since: None,
        projects: Vec::new(),
        action: None,
    });
}

fn overload(i: &Inputs, out: &mut Vec<HealthCheck>) {
    let Some(reason) = &i.pressure_hold else {
        return;
    };
    out.push(HealthCheck {
        id: "machine.overloaded".into(),
        area: "machine".into(),
        state: HealthState::Watching,
        // A hold that ends by itself is degraded, not down: local
        // placements wait, other hosts still take work.
        blocks_work: false,
        title: "New workers wait: this machine is overloaded.".into(),
        summary:
            "Running workers carry on. New workers start by themselves when the pressure eases; \
                  use Start anyway in Dispatch to start one now."
                .into(),
        detail: Some(reason.clone()),
        since: None,
        projects: Vec::new(),
        action: Some(HealthAction {
            label: "Open Dispatch".into(),
            target: "defaults".into(),
        }),
    });
}

fn killed(i: &Inputs, out: &mut Vec<HealthCheck>) {
    let Some(notice) = &i.startup_notice else {
        return;
    };
    out.push(HealthCheck {
        id: "machine.killed".into(),
        area: "machine".into(),
        state: HealthState::Watching,
        blocks_work: false,
        title: notice.title(),
        summary: notice.summary(),
        detail: notice.detail(),
        since: Some(notice.since.clone()),
        projects: Vec::new(),
        action: Some(HealthAction {
            label: "Dismiss".into(),
            target: "dismiss-kill".into(),
        }),
    });
}

/// The check id for running workers that fell back although the
/// setting is on. `health_note` leaves it out: those workers run,
/// so it says nothing about whether new work will run.
pub const PROCESS_ONLY_CHECK_ID: &str = "workers.process_only";

fn process_only(i: &Inputs, out: &mut Vec<HealthCheck>) {
    if !i.process_only_enabled {
        return;
    }
    // Running workers that fell back, from the engine's snapshots:
    // a worker whose session has ended does not count, whatever
    // its task's state says. Newest start first.
    let mut fallen_back = i.process_only_fallbacks.clone();
    if fallen_back.is_empty() {
        return;
    }
    fallen_back.sort_by_key(|a| std::cmp::Reverse(a.1));
    let n = fallen_back.len();
    out.push(HealthCheck {
        id: PROCESS_ONLY_CHECK_ID.into(),
        area: "workers".into(),
        // The workers do run; only their own process list is missing.
        state: HealthState::Watching,
        blocks_work: false,
        title: if n == 1 {
            "A worker is running without its own process list.".into()
        } else {
            format!("{n} workers are running without their own process list.")
        },
        summary: if n == 1 {
            "The setting for a worker's own process list is on, but this worker \
             started without it, for the reason below. It is running normally. \
             Starting it again checks the setting anew; if the reason keeps \
             coming back, fix what it names, or turn the setting off with \
             PUT /v1/process-only ({\"enabled\": false}) — the app has no switch for it yet."
                .into()
        } else {
            "The setting for a worker's own process list is on, but these workers \
             started without it, for the reason below. They are running normally. \
             Starting them again checks the setting anew; if the reason keeps \
             coming back, fix what it names, or turn the setting off with \
             PUT /v1/process-only ({\"enabled\": false}) — the app has no switch for it yet."
                .into()
        },
        detail: fallen_back.first().map(|(r, _)| r.clone()),
        since: None,
        projects: Vec::new(),
        action: None,
    });
}

/// Start failures in the event log since `since`, oldest first.
pub fn spawn_failures(events_db: &Path, since: OffsetDateTime) -> Vec<(String, String)> {
    let read = || -> rusqlite::Result<Vec<(String, String)>> {
        let c = Connection::open_with_flags(events_db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let _ = c.busy_timeout(std::time::Duration::from_secs(2));
        let mut stmt = c.prepare(
            "SELECT ts, payload FROM events WHERE kind = 'dispatch.spawn_failed' AND ts >= ?1
             ORDER BY seq LIMIT 200",
        )?;
        let rows = stmt.query_map([fmt(since)], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        Ok(rows
            .filter_map(|r| r.ok())
            .map(|(ts, p)| {
                let v: serde_json::Value = serde_json::from_str(&p).unwrap_or_default();
                (ts, v["reason"].as_str().unwrap_or_default().to_string())
            })
            .collect())
    };
    if !events_db.exists() {
        return Vec::new();
    }
    read().unwrap_or_else(|e| {
        tracing::debug!(error = %e, "system health: could not read start failures");
        Vec::new()
    })
}

/// Reads [`SystemHealth`] for one daemon. Cheap to clone.
#[derive(Clone)]
pub struct Probe {
    pub store: Arc<crate::store::Store>,
    pub accounts: Arc<crate::accounts::Accounts>,
    /// The engine, for the current generations of every Project.
    /// Without it (or when a snapshot cannot be read) the
    /// process-only entry is left out rather than guessed.
    pub engine: Option<Arc<dyn crate::engine::EngineAdapter>>,
    pub events: quark_eventlog::SqliteEventLog,
    pub harnesses: Arc<HarnessRegistry>,
    pub home: PathBuf,
    pub hosted: bool,
    pub memory: Option<MemoryGuard>,
    pub github_connect_url: Option<String>,
    pub places: Option<crate::worker_hosts::Places>,
    /// Why new workers wait on this machine's overload, from the
    /// dispatcher's gate.
    pub pressure_hold: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
}

type SetupCache = Mutex<HashMap<PathBuf, (Instant, SetupReport)>>;

/// A cached setup reading is stale at the short interval while its
/// GitHub check is a warning, so a stale bad result does not stay.
fn setup_stale(at: Instant, r: &SetupReport) -> bool {
    let warn = r
        .checks
        .iter()
        .any(|c| c.id == "gh_auth" && c.status == CheckStatus::Warn);
    at.elapsed() >= if warn { SETUP_RECHECK } else { SETUP_EVERY }
}

fn setup_cache() -> &'static SetupCache {
    static CACHE: OnceLock<SetupCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

impl Probe {
    /// The setup checks, read again when older than [`SETUP_EVERY`] — or
    /// [`SETUP_RECHECK`] while the GitHub check is only a warning — or
    /// `fresh`.
    async fn setup(&self, fresh: bool) -> SetupReport {
        if !fresh {
            let cached = setup_cache().lock().unwrap().get(&self.home).cloned();
            if let Some((at, r)) = cached {
                // A stale reading is served while a fresh one is read, so a
                // caller never waits on the probes once there is one.
                if setup_stale(at, &r) {
                    setup_cache()
                        .lock()
                        .unwrap()
                        .insert(self.home.clone(), (Instant::now(), r.clone()));
                    let me = self.clone();
                    tokio::spawn(async move {
                        me.read_setup().await;
                    });
                }
                return r;
            }
        }
        self.read_setup().await
    }

    /// Run the setup checks and keep the reading.
    async fn read_setup(&self) -> SetupReport {
        let opts = CheckOptions {
            hosted: self.hosted,
            github_connect_url: self.github_connect_url.clone(),
        };
        let r = setup::check_with(&self.home, &self.harnesses, &opts).await;
        setup_cache()
            .lock()
            .unwrap()
            .insert(self.home.clone(), (Instant::now(), r.clone()));
        r
    }

    /// The report now; `fresh` reads the setup checks again.
    pub async fn read(&self, fresh: bool) -> SystemHealth {
        let now = OffsetDateTime::now_utc();
        let hosts = {
            let model = crate::hosts::shared(&self.events);
            let mut model = model.lock().await;
            match model.catch_up().await {
                Ok(()) => model.view(1, now, &crate::hosts::Names::default()).hosts,
                Err(e) => {
                    tracing::debug!(error = %e, "system health: hosts not read");
                    Vec::new()
                }
            }
        };
        let store = self.store.clone();
        let tasks = tokio::task::spawn_blocking(move || -> Vec<(Task, String)> {
            let mut out = Vec::new();
            for p in store.list_projects().unwrap_or_default() {
                if p.archived_at.is_some() {
                    continue;
                }
                for t in store.list_tasks(&p.id).unwrap_or_default() {
                    out.push((t, p.name.clone()));
                }
            }
            out
        })
        .await
        .unwrap_or_default();
        // Running workers that fell back, from the engine's current
        // generations: only a session that has not ended counts.
        // Without an engine, or a snapshot that cannot be read, no
        // entry is made rather than a guess from task state.
        let mut process_only_fallbacks: Vec<(String, Option<std::time::SystemTime>)> = Vec::new();
        if let Some(engine) = &self.engine {
            let store = self.store.clone();
            let workspaces = tokio::task::spawn_blocking(move || {
                store
                    .list_projects()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|p| p.archived_at.is_none() && p.workspace_path.is_some())
                    .map(|p| crate::engine::WorkspaceRef {
                        project_id: p.id,
                        root: p.workspace_path.unwrap().into(),
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for ws in workspaces {
                let Ok(snapshot) = engine.snapshot(&ws).await else {
                    continue;
                };
                for t in snapshot.tasks {
                    if t.session_ended
                        || t.process_only.state != quark_systems::ProcessOnlyState::Fallback
                    {
                        continue;
                    }
                    if let Some(reason) = t.process_only.reason.filter(|r| !r.is_empty()) {
                        process_only_fallbacks.push((reason, t.started_at));
                    }
                }
            }
        }
        let accounts = self.accounts.list().await.unwrap_or_default();
        let db = self.events.path().to_path_buf();
        let spawn_failures = tokio::task::spawn_blocking(move || spawn_failures(&db, now - RECENT))
            .await
            .unwrap_or_default();
        // A broken setting file counts as off at launch, but it is
        // not the setting being off: only a readable "off" hides the
        // fallbacks workers already started with.
        let process_only_enabled =
            quark_supervisor::process_only::read(&quark_supervisor::process_only::path(&self.home))
                .unwrap_or(true);
        let setup = self.setup(fresh).await;
        let secrets = self.accounts.credentials().secrets().storage().await;
        let pressure_hold = self.pressure_hold.as_ref().and_then(|f| f());
        let startup_notice = crate::startup_notice::read_notice(&self.home);
        fold(Inputs {
            now: Some(now),
            hosts,
            tasks,
            accounts,
            spawn_failures,
            setup: Some(setup),
            hosted: self.hosted,
            memory: self.memory.as_ref().and_then(|m| m.read()),
            pressure_hold,
            startup_notice,
            secrets,
            process_only_fallbacks,
            process_only_enabled,
            unsaved: self.places.as_ref().map_or_else(Vec::new, |p| {
                p.unsaved()
                    .into_iter()
                    .map(|(t, u)| (t.to_string(), u.since, u.error))
                    .collect()
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::{HostCapacity, HostHealth, HostRuntime, PinnedProject};

    fn host(name: &str, status: HostHealthStatus, reason: Option<&str>) -> HostView {
        HostView {
            id: name.into(),
            name: name.into(),
            runtime: HostRuntime::Ssh,
            os: "linux".into(),
            arch: "arm64".into(),
            capacity: HostCapacity::default(),
            health: HostHealth {
                status,
                reason: reason.map(Into::into),
                since: Some("2026-12-18T15:02:00Z".into()),
            },
            latest: None,
            series: Vec::new(),
            projects: Vec::new(),
            pinned: Vec::new(),
            worktrees: None,
        }
    }

    fn task(id: &str, project: &str, state: TaskState, updated: &str) -> (Task, String) {
        let mut t: Task = serde_json::from_value(serde_json::json!({
            "id": id, "project_id": project, "title": format!("Task {id}"),
            "kind": null, "state": state.as_str(), "state_note": null, "harness": null,
            "pull_request_url": null, "account_id": null, "failovers": [], "model": null,
            "branch": null, "cleared_at": null, "host": null, "parked_at": null,
            "created_at": updated, "updated_at": updated
        }))
        .unwrap();
        t.state_note = Some("the agent's sign-in was refused".into());
        (t, "Selah".into())
    }

    fn now() -> OffsetDateTime {
        parse("2026-12-18T16:00:00Z").unwrap()
    }

    #[test]
    fn nothing_wrong_is_ok() {
        let h = fold(Inputs {
            now: Some(now()),
            hosts: vec![host("local", HostHealthStatus::Healthy, None)],
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Ok);
        assert_eq!(h.headline, "Everything is working.");
        assert!(h.render().contains("ok"));
    }

    #[test]
    fn a_host_being_repaired_with_another_left_is_degraded() {
        let h = fold(Inputs {
            now: Some(now()),
            hosts: vec![
                host("local", HostHealthStatus::Healthy, None),
                host(
                    "worker-host-1",
                    HostHealthStatus::Unreachable,
                    Some("repairing it: restarting from its last saved state"),
                ),
            ],
            hosted: true,
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Degraded);
        let c = &h.checks[0];
        assert_eq!(c.state, HealthState::Repairing);
        assert!(!c.blocks_work);
        assert!(c.title.starts_with("Starting workers is slower"));
        assert!(
            !c.title.contains("worker-host-1"),
            "host names stay in detail"
        );
        assert!(c.detail.as_deref().unwrap().contains("worker-host-1"));
    }

    #[test]
    fn no_host_left_is_down_and_says_not_to_retry() {
        let h = fold(Inputs {
            now: Some(now()),
            hosts: vec![host(
                "worker-host-1",
                HostHealthStatus::Unreachable,
                Some("the relay link ended"),
            )],
            hosted: true,
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Down);
        assert!(h.headline.starts_with("New workers can't start"));
        assert!(h.render().contains("don't keep retrying start_task"));
    }

    #[test]
    fn a_host_quark_gave_up_on_needs_a_person() {
        let h = fold(Inputs {
            now: Some(now()),
            hosts: vec![host(
                "worker-host-1",
                HostHealthStatus::Unreachable,
                Some("Quark could not repair this worker host; its workers wait for it"),
            )],
            hosted: true,
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Down);
        let c = &h.checks[0];
        assert_eq!(c.id, "worker_hosts.lost");
        assert_eq!(c.state, HealthState::NeedsYou);
        assert!(c.summary.contains("Quark Cluster"));
    }

    #[test]
    fn a_host_whose_disk_fills_up_is_said_before_it_is_full() {
        let on = |free_gib: u64, status, runtime| {
            let mut h = host("w1", status, None);
            h.runtime = runtime;
            h.latest = Some(quark_systems::HostReading {
                at: "2026-12-18T15:02:00Z".into(),
                cpu: 0.0,
                memory_used_bytes: 0,
                memory_total_bytes: 0,
                memory_pressure: 0.0,
                disk_free_bytes: free_gib << 30,
                quark_disk: Default::default(),
            });
            fold(Inputs {
                now: Some(now()),
                hosts: vec![h],
                ..Default::default()
            })
        };
        let h = on(9, HostHealthStatus::Healthy, HostRuntime::Ssh);
        assert_eq!(h.level, HealthLevel::Degraded);
        let c = &h.checks[0];
        assert_eq!(c.id, "worker_hosts.disk");
        assert!(!c.blocks_work);
        assert_eq!(c.detail.as_deref(), Some("w1: 9.0 GiB free"));
        // Its disk is as full when it wakes.
        let asleep = on(9, HostHealthStatus::Asleep, HostRuntime::Ssh);
        assert_eq!(asleep.checks.len(), 1);
        for fine in [
            on(10, HostHealthStatus::Healthy, HostRuntime::Ssh),
            on(9, HostHealthStatus::Healthy, HostRuntime::Local),
        ] {
            assert_eq!(fine.level, HealthLevel::Ok);
        }
    }

    #[test]
    fn asleep_hosts_are_fine() {
        let h = fold(Inputs {
            now: Some(now()),
            hosts: vec![host("w1", HostHealthStatus::Asleep, None)],
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Ok);
    }

    #[test]
    fn pinned_hosts_touch_only_their_projects() {
        let mut down = host("w2", HostHealthStatus::Unreachable, Some("connecting"));
        down.pinned = vec![PinnedProject {
            project_id: "prj_a".into(),
            project_name: None,
        }];
        let h = fold(Inputs {
            now: Some(now()),
            hosts: vec![host("local", HostHealthStatus::Healthy, None), down],
            ..Default::default()
        });
        assert_eq!(h.checks[0].projects, vec!["prj_a".to_string()]);
        assert_eq!(h.clone().for_project("prj_b").level, HealthLevel::Ok);
        assert_eq!(h.for_project("prj_a").level, HealthLevel::Degraded);
    }

    #[test]
    fn long_queued_and_blocked_workers_are_reported() {
        let h = fold(Inputs {
            now: Some(now()),
            tasks: vec![
                task("t1", "prj_a", TaskState::Queued, "2026-12-18T15:40:00Z"),
                task("t2", "prj_a", TaskState::Queued, "2026-12-18T15:59:00Z"),
                task("t3", "prj_a", TaskState::Blocked, "2026-12-18T15:00:00Z"),
            ],
            ..Default::default()
        });
        let ids: Vec<&str> = h.checks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["workers.blocked.prj_a", "workers.waiting"]);
        assert_eq!(h.checks[1].title, "Waiting for room to start 1 worker.");
        assert_eq!(h.checks[0].action.as_ref().unwrap().target, "project:prj_a");
        assert!(h.headline.contains("(1 other problem)"));
    }

    #[test]
    fn work_not_backed_up_for_long_is_reported() {
        let (t, p) = task("t1", "p1", TaskState::Running, "2026-10-01T10:00:00Z");
        let fold_at = |ago| {
            fold(Inputs {
                now: Some(now()),
                tasks: vec![(t.clone(), p.clone())],
                unsaved: vec![("t1".into(), now() - ago, "GitHub is out of reach".into())],
                ..Default::default()
            })
        };
        let find = |h: SystemHealth| h.checks.into_iter().find(|c| c.id == "workers.unsaved");
        assert!(find(fold_at(Duration::minutes(2))).is_none());
        let c = find(fold_at(Duration::minutes(12))).unwrap();
        assert_eq!(c.state, HealthState::Watching);
        assert_eq!(c.projects, ["p1"]);
        assert!(c.detail.unwrap().contains("GitHub is out of reach"));
    }

    #[test]
    fn start_failures_quote_distinct_reasons_newest_first() {
        let h = fold(Inputs {
            now: Some(now()),
            spawn_failures: vec![
                ("2026-12-18T15:50:00Z".into(), "no host has room".into()),
                (
                    "2026-12-18T15:51:00Z".into(),
                    "worker host not connected".into(),
                ),
                (
                    "2026-12-18T15:52:00Z".into(),
                    "worker host not connected".into(),
                ),
            ],
            ..Default::default()
        });
        let c = &h.checks[0];
        assert_eq!(
            c.title,
            "Workers failed to start 3 times in the last 15 minutes."
        );
        assert_eq!(
            c.detail.as_deref(),
            Some("worker host not connected; no host has room")
        );
    }

    #[test]
    fn unreadable_secrets_need_a_person_and_stop_no_one_else() {
        let h = fold(Inputs {
            now: Some(now()),
            secrets: quark_systems::SecretStorage {
                problem: Some("the system keyring is locked. Unlock it".into()),
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Degraded);
        let c = &h.checks[0];
        assert_eq!(c.id, "secrets.unreadable");
        assert_eq!(c.state, HealthState::NeedsYou);
        assert!(!c.blocks_work);
        assert_eq!(c.summary, "The system keyring is locked. Unlock it.");
    }

    #[test]
    fn a_full_hosted_quark_warns_then_stops_new_work() {
        let at = |used: u64| {
            fold(Inputs {
                now: Some(now()),
                memory: Some(Memory { used, total: 100 }),
                hosted: true,
                ..Default::default()
            })
        };
        assert_eq!(at(79).level, HealthLevel::Ok);
        let warned = at(80);
        assert_eq!(warned.level, HealthLevel::Degraded);
        assert_eq!(warned.checks[0].id, "memory.high");
        assert_eq!(at(89).level, HealthLevel::Degraded);
        let full = at(90);
        assert_eq!(full.level, HealthLevel::Down);
        assert_eq!(full.checks[0].id, "memory.full");
    }

    #[test]
    fn a_github_sign_in_that_could_not_be_checked_is_shown_and_blocks_nothing() {
        let setup = SetupReport {
            ready: true,
            checks: vec![setup::Check {
                id: "gh_auth".into(),
                title: "Signed in to GitHub".into(),
                status: CheckStatus::Warn,
                required: true,
                detail: "couldn't check: gh gave no answer in 10 s".into(),
                why: "Quark reads and merges pull requests as you.".into(),
                fix: None,
            }],
        };
        let h = fold(Inputs {
            now: Some(now()),
            setup: Some(setup),
            ..Default::default()
        });
        let c = h.checks.iter().find(|c| c.id == "machine.gh_auth").unwrap();
        assert_eq!(c.state, HealthState::Watching);
        assert!(!c.blocks_work);
        assert!(c.title.contains("couldn't check"), "{}", c.title);
        assert!(!c.title.contains("missing"), "{}", c.title);
        assert_eq!(
            c.detail.as_deref(),
            Some("couldn't check: gh gave no answer in 10 s")
        );
    }

    #[test]
    fn a_github_rate_limit_warning_keeps_health_up_and_rechecks_soon() {
        let setup = SetupReport {
            ready: true,
            checks: vec![setup::Check {
                id: "gh_auth".into(),
                title: "Signed in to GitHub".into(),
                status: CheckStatus::Warn,
                required: true,
                detail:
                    "couldn't check GitHub just now: GitHub is rate limiting requests right now"
                        .into(),
                why: "Quark reads and merges pull requests as you.".into(),
                fix: None,
            }],
        };
        let h = fold(Inputs {
            now: Some(now()),
            setup: Some(setup.clone()),
            ..Default::default()
        });
        // Health stays up (degraded, not down) and new workers can start.
        assert_eq!(h.level, HealthLevel::Degraded);
        let c = h.checks.iter().find(|c| c.id == "machine.gh_auth").unwrap();
        assert!(!c.blocks_work);
        assert!(
            c.title.contains("couldn't check GitHub just now"),
            "{}",
            c.title
        );
        assert!(!c.title.contains("missing"), "{}", c.title);
        // The warning is rechecked at the short interval, not SETUP_EVERY.
        assert!(setup_stale(Instant::now() - SETUP_RECHECK, &setup));
        assert!(!setup_stale(Instant::now(), &setup));
        let ok = SetupReport {
            ready: true,
            checks: vec![setup::Check {
                status: CheckStatus::Ok,
                ..setup.checks[0].clone()
            }],
        };
        assert!(!setup_stale(Instant::now() - SETUP_RECHECK, &ok));
    }

    #[test]
    fn overload_holds_new_work_and_a_kill_is_shown() {
        let h = fold(Inputs {
            now: Some(now()),
            pressure_hold: Some("this machine is overloaded".into()),
            startup_notice: Some(crate::startup_notice::StartupNotice {
                kind: crate::startup_notice::NoticeKind::OomKill,
                since: "2026-12-26T10:00:00Z".into(),
                restarted: vec!["t1".into()],
                written_at: "2026-12-18T15:00:00Z".into(),
            }),
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Degraded);
        let over = h
            .checks
            .iter()
            .find(|c| c.id == "machine.overloaded")
            .unwrap();
        assert!(!over.blocks_work);
        assert!(over.summary.contains("Start anyway"));
        let killed = h.checks.iter().find(|c| c.id == "machine.killed").unwrap();
        assert!(killed.title.contains("killed for using too much memory"));
        assert!(killed.summary.contains("1 worker was restarted: t1"));
    }

    fn fallback(
        reason: &str,
        started: Option<std::time::SystemTime>,
    ) -> (String, Option<std::time::SystemTime>) {
        (reason.into(), started)
    }

    fn at(secs: u64) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    }

    #[test]
    fn process_only_fallbacks_are_one_entry_and_go_away() {
        let fold_fb = |fallbacks: Vec<(String, Option<std::time::SystemTime>)>, enabled: bool| {
            fold(Inputs {
                now: Some(now()),
                process_only_fallbacks: fallbacks,
                process_only_enabled: enabled,
                ..Default::default()
            })
        };
        // Two fallen-back workers: one entry, newest start's reason
        // first, and Quark still counts as able to start work.
        let h = fold_fb(
            vec![
                fallback("older: wrapping failed", Some(at(100))),
                fallback("newest: no bubblewrap", Some(at(200))),
            ],
            true,
        );
        assert_eq!(h.level, HealthLevel::Degraded);
        assert_eq!(h.checks.len(), 1);
        let c = &h.checks[0];
        assert_eq!(c.id, PROCESS_ONLY_CHECK_ID);
        assert!(!c.blocks_work);
        assert_eq!(
            c.title,
            "2 workers are running without their own process list."
        );
        assert_eq!(c.detail.as_deref(), Some("newest: no bubblewrap"));
        assert!(c.summary.contains("these workers"));
        assert!(c.summary.contains("PUT /v1/process-only"));
        assert_eq!(c.action, None);
        // One worker, singular.
        let h = fold_fb(vec![fallback("no bubblewrap", Some(at(200)))], true);
        assert_eq!(
            h.checks[0].title,
            "A worker is running without its own process list."
        );
        assert!(h.checks[0].summary.contains("this worker"));
        // The setting off: nothing, even for a fallen-back worker.
        assert_eq!(
            fold_fb(vec![fallback("no bubblewrap", Some(at(200)))], false).level,
            HealthLevel::Ok
        );
        assert_eq!(fold_fb(vec![], true).level, HealthLevel::Ok);
    }

    #[test]
    fn without_process_only_leaves_out_the_fallback_entry() {
        let only = fold(Inputs {
            now: Some(now()),
            process_only_fallbacks: vec![fallback("no bubblewrap", Some(at(200)))],
            process_only_enabled: true,
            ..Default::default()
        });
        assert_eq!(only.level, HealthLevel::Degraded);
        let stripped = only.without_process_only();
        assert_eq!(stripped.level, HealthLevel::Ok);
        assert!(stripped.checks.is_empty());
        assert_eq!(stripped.headline, "Everything is working.");
        // With another problem, the headline counts and names only it.
        let both = fold(Inputs {
            now: Some(now()),
            process_only_fallbacks: vec![fallback("no bubblewrap", Some(at(200)))],
            pressure_hold: Some("this machine is overloaded".into()),
            process_only_enabled: true,
            ..Default::default()
        });
        assert_eq!(both.checks.len(), 2);
        let stripped = both.without_process_only();
        assert_eq!(stripped.checks.len(), 1);
        assert_eq!(stripped.checks[0].id, "machine.overloaded");
        assert_eq!(
            stripped.headline,
            "New workers wait: this machine is overloaded."
        );
    }

    /// A fallen-back worker in review whose session ends by itself
    /// (not parked, task not finished) stops counting; it counts
    /// again when started again and falls back again.
    #[tokio::test]
    async fn probe_counts_a_fallen_back_worker_only_while_its_session_runs() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let project = store
            .create_project(quark_systems::CreateProject {
                name: "Quark".into(),
                workspace_path: Some(workspace.path().to_string_lossy().into_owned()),
                ..Default::default()
            })
            .unwrap();
        let harnesses = Arc::new(crate::harness::HarnessRegistry::new(
            crate::harness::builtin(),
            crate::harness::HostEnv::default(),
        ));
        let engine = Arc::new(crate::engine::StubEngine::new());
        let probe = Probe {
            store: store.clone(),
            accounts: Arc::new(crate::accounts::Accounts::new(
                store,
                harnesses.clone(),
                Arc::new(crate::accounts::StubQuota::new()),
                &["CLAUDE_CONFIG_DIR"],
            )),
            engine: Some(engine.clone()),
            events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
            harnesses,
            home: home.path().to_path_buf(),
            hosted: false,
            memory: None,
            github_connect_url: None,
            places: None,
            pressure_hold: None,
        };
        quark_supervisor::process_only::write(
            &quark_supervisor::process_only::path(home.path()),
            true,
        )
        .unwrap();
        let task =
            |session_ended: bool, started: std::time::SystemTime| crate::engine::EngineTask {
                id: "t1".into(),
                title: "Task t1".into(),
                kind: None,
                state: TaskState::InReview,
                state_note: None,
                state_source: None,
                harness: Some("claude".into()),
                pull_request_url: None,
                pull_request_urls: Vec::new(),
                terminal: None,
                worktree: None,
                worktree_at: None,
                agent_session: None,
                host: None,
                unhealthy: None,
                warnings: Vec::new(),
                session_ended,
                parked_at: None,
                process_only: quark_systems::ProcessOnly::fallback("no bubblewrap".into()),
                started_at: Some(started),
                no_sign_of_life_since: None,
                unanswered_since: None,
                steer_working_since: None,
            };
        let has_entry = |h: SystemHealth| h.checks.iter().any(|c| c.id == PROCESS_ONLY_CHECK_ID);
        engine.set_snapshot(crate::engine::FleetSnapshot {
            tasks: vec![task(false, at(100))],
        });
        assert!(
            has_entry(probe.read(false).await),
            "a running fallen-back worker counts"
        );
        // The session ends by itself: task still in review, not parked.
        engine.set_snapshot(crate::engine::FleetSnapshot {
            tasks: vec![task(true, at(100))],
        });
        assert!(
            !has_entry(probe.read(false).await),
            "an ended session does not count"
        );
        // Started again and fell back again.
        engine.set_snapshot(crate::engine::FleetSnapshot {
            tasks: vec![task(false, at(200))],
        });
        assert!(
            has_entry(probe.read(false).await),
            "a restarted fallen-back worker counts again"
        );
        let _ = project;
    }

    #[test]
    fn missing_required_setup_blocks_work() {
        let setup = SetupReport {
            ready: false,
            checks: vec![setup::Check {
                id: "tmux".into(),
                title: "tmux".into(),
                status: CheckStatus::Missing,
                required: true,
                detail: "not found".into(),
                why: "Quark runs agents in tmux.".into(),
                fix: None,
            }],
        };
        let h = fold(Inputs {
            now: Some(now()),
            setup: Some(setup),
            ..Default::default()
        });
        assert_eq!(h.level, HealthLevel::Down);
        assert_eq!(
            h.checks[0].title,
            "Quark is missing tmux: Quark runs agents in tmux."
        );
    }
}
