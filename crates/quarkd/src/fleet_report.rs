//! What a runtime tells Quark Cloud about its worker hosts and workers, for
//! the instance admin's live map: names, states and use, never content.
//!
//! It goes with each heartbeat, so it costs next to nothing: worker hosts
//! come from what [`Places`] remembers of the last sample each connection
//! took for admission control, and workers from the tasks the heartbeat has
//! read anyway. Nothing is sampled, and no log is read, for it.

use std::collections::HashMap;

use quark_core::host::Health;
use quark_systems::{Task, TaskState};
use serde::Serialize;

use crate::store::Store;
use crate::worker_hosts::{HostSeen, Places};

/// Most workers one report names; the ones at work come first.
pub const MAX_WORKERS: usize = 200;
/// Most characters of a worker's name.
const MAX_TITLE: usize = 120;

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct FleetReport {
    /// The core's own machine; absent where it can't be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core: Option<CoreUse>,
    pub hosts: Vec<HostReport>,
    pub workers: Vec<WorkerReport>,
    /// Every worker there is, `workers` holding at most [`MAX_WORKERS`].
    pub workers_total: usize,
    /// Every one at work, also when `workers` is cut short.
    pub workers_running: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CoreUse {
    /// 0 to 1 across all cores.
    pub cpu: f64,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HostReport {
    pub id: String,
    /// The Quark Cluster's name for its machine.
    pub machine: String,
    /// `healthy`, `degraded`, `unreachable` or `asleep`.
    pub health: &'static str,
    /// Why it is degraded or unreachable, in words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Since when it has been so (RFC 3339).
    pub since: String,
    /// Its last sample; absent before the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<SampleReport>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SampleReport {
    pub at: String,
    pub cpu: f64,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub disk_free_bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WorkerReport {
    pub id: String,
    pub project: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    pub state: &'static str,
    /// The worker host it is on; absent for the runtime itself, and for a
    /// queued one not placed yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Stopped to free its host while it waits for a person.
    pub parked: bool,
    /// Its share of the host's last sample.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// When its task last changed (RFC 3339).
    pub since: String,
}

/// The report now. `tasks` are every Project's.
pub fn report(s: &Store, places: &Places, tasks: &[Task]) -> FleetReport {
    let hosts = places.seen();
    let mut engine: HashMap<String, String> = HashMap::new();
    let mut read = std::collections::HashSet::new();
    for u in hosts.values().filter_map(|h| h.sample.as_ref()) {
        for u in &u.usage {
            if read.insert(u.project.as_str().to_string()) {
                engine.extend(s.task_ids_by_engine(u.project.as_str()).unwrap_or_default());
            }
        }
    }
    let mut out = fold(&hosts, &engine, tasks);
    out.core = core_use();
    out
}

/// `engine` maps engine task ids, which samples carry, to tasks' ids.
fn fold(
    hosts: &std::collections::BTreeMap<quark_core::HostId, HostSeen>,
    engine: &HashMap<String, String>,
    tasks: &[Task],
) -> FleetReport {
    let mut memory: HashMap<&str, u64> = HashMap::new();
    for h in hosts.values() {
        // What a host that isn't up used last says nothing about now.
        if !matches!(h.health, Health::Healthy | Health::Degraded { .. }) {
            continue;
        }
        for u in h.sample.iter().flat_map(|s| &s.usage) {
            if let Some(id) = u.task.as_ref().and_then(|t| engine.get(t.as_str())) {
                memory.insert(id, u.memory_bytes);
            }
        }
    }
    let mut live: Vec<&Task> = tasks
        .iter()
        .filter(|t| !t.state.is_finished() && t.cleared_at.is_none())
        .collect();
    live.sort_by_key(|t| {
        let rank = match t.state {
            TaskState::Running => 0,
            TaskState::NeedsDecision | TaskState::Blocked => 1,
            TaskState::Queued => 3,
            _ => 2,
        };
        (rank, t.created_at.clone(), t.id.clone())
    });
    FleetReport {
        core: None,
        hosts: hosts.iter().map(|(id, h)| host_of(id, h)).collect(),
        workers_total: live.len(),
        workers_running: live
            .iter()
            .filter(|t| t.state == TaskState::Running && t.parked_at.is_none())
            .count(),
        workers: live
            .into_iter()
            .take(MAX_WORKERS)
            .map(|t| WorkerReport {
                id: t.id.clone(),
                project: t.project_id.clone(),
                title: quark_redact::redact_prose(&t.title)
                    .chars()
                    .take(MAX_TITLE)
                    .collect(),
                harness: t.harness.clone(),
                state: t.state.as_str(),
                host: t.host.clone(),
                parked: t.parked_at.is_some(),
                memory_bytes: memory.get(t.id.as_str()).copied(),
                since: t.updated_at.clone(),
            })
            .collect(),
    }
}

fn host_of(id: &quark_core::HostId, h: &HostSeen) -> HostReport {
    let (health, reason) = match &h.health {
        Health::Healthy => ("healthy", None),
        Health::Degraded { reason } => ("degraded", Some(reason)),
        Health::Unreachable { reason } => ("unreachable", Some(reason)),
        Health::Asleep => ("asleep", None),
    };
    HostReport {
        id: id.as_str().into(),
        machine: h.machine.clone(),
        health,
        reason: reason.map(|r| quark_redact::redact(r).chars().take(300).collect()),
        since: crate::hosts::rfc3339(h.since),
        sample: h.sample.as_ref().map(|s| SampleReport {
            at: crate::hosts::rfc3339(s.ts),
            cpu: s.cpu,
            memory_used_bytes: s.memory_used_bytes,
            memory_total_bytes: s.memory_total_bytes,
            disk_free_bytes: s.disk_free_bytes,
        }),
    }
}

/// This machine's use, from `/proc`; `None` where there is none (macOS).
fn core_use() -> Option<CoreUse> {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    parse_core(
        &std::fs::read_to_string("/proc/meminfo").ok()?,
        &std::fs::read_to_string("/proc/loadavg").ok()?,
        cpus,
    )
}

fn parse_core(meminfo: &str, loadavg: &str, cpus: usize) -> Option<CoreUse> {
    let kb = |key: &str| -> Option<u64> {
        let l = meminfo.lines().find_map(|l| l.strip_prefix(key))?;
        l.split_whitespace().next()?.parse().ok()
    };
    let total = kb("MemTotal:")?;
    let free = kb("MemAvailable:")?;
    let load: f64 = loadavg.split_whitespace().next()?.parse().ok()?;
    Some(CoreUse {
        cpu: (load / cpus.max(1) as f64).clamp(0.0, 1.0),
        memory_used_bytes: total.saturating_sub(free) * 1024,
        memory_total_bytes: total * 1024,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_core::telemetry::{HostSample, Usage};
    use quark_core::{HostId, ProjectId, TaskId};
    use serde_json::json;
    use time::OffsetDateTime;

    fn task(id: &str, state: &str, host: Option<&str>) -> Task {
        serde_json::from_value(json!({
            "id": id, "project_id": "p1", "title": format!("Do {id}"), "kind": "ship", "state": state,
            "state_note": null, "harness": "codex", "pull_request_url": null, "host": host,
            "created_at": "2026-12-24T00:00:00Z", "updated_at": "2026-12-24T01:00:00Z",
        }))
        .unwrap()
    }

    fn seen(health: Health) -> HostSeen {
        HostSeen {
            machine: "w1".into(),
            health,
            since: OffsetDateTime::UNIX_EPOCH,
            sample: Some(HostSample {
                host: HostId::new("worker-host-1"),
                ts: OffsetDateTime::UNIX_EPOCH,
                cpu: 0.5,
                memory_used_bytes: 4,
                memory_total_bytes: 8,
                memory_pressure: 0.5,
                disk_free_bytes: 9,
                quark_disk: Default::default(),
                usage: vec![Usage {
                    project: ProjectId::new("p1"),
                    task: Some(TaskId::new("eng-a")),
                    cpu: 0.1,
                    memory_bytes: 3,
                    disk_bytes: 0,
                }],
            }),
        }
    }

    #[test]
    fn workers_are_reported_on_their_hosts_with_the_ones_at_work_first() {
        let hosts = [(HostId::new("worker-host-1"), seen(Health::Healthy))].into();
        let engine = HashMap::from([("eng-a".to_string(), "a".to_string())]);
        let mut cleared = task("gone", "in_review", None);
        cleared.cleared_at = Some("2026-12-24T01:00:00Z".into());
        let mut parked = task("r", "in_review", Some("worker-host-1"));
        parked.parked_at = Some("2026-12-24T01:00:00Z".into());
        let r = fold(
            &hosts,
            &engine,
            &[
                task("q", "queued", None),
                parked,
                task("a", "running", Some("worker-host-1")),
                task("d", "done", None),
                cleared,
            ],
        );
        let ids: Vec<&str> = r.workers.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["a", "r", "q"]);
        assert_eq!((r.workers_total, r.workers_running), (3, 1));
        assert_eq!(r.workers[0].memory_bytes, Some(3));
        assert_eq!(r.workers[1].memory_bytes, None);
        assert!(r.workers[1].parked);
        assert_eq!(r.hosts[0].health, "healthy");
        assert_eq!(r.hosts[0].sample.as_ref().unwrap().memory_total_bytes, 8);
    }

    #[test]
    fn a_host_that_is_down_says_why_and_its_workers_claim_no_memory() {
        let hosts = [(
            HostId::new("worker-host-1"),
            seen(Health::Unreachable {
                reason: "repairing it".into(),
            }),
        )]
        .into();
        let engine = HashMap::from([("eng-a".to_string(), "a".to_string())]);
        let r = fold(
            &hosts,
            &engine,
            &[task("a", "running", Some("worker-host-1"))],
        );
        assert_eq!(r.hosts[0].health, "unreachable");
        assert_eq!(r.hosts[0].reason.as_deref(), Some("repairing it"));
        assert_eq!(r.workers[0].memory_bytes, None);
    }

    #[test]
    fn a_report_is_bounded_and_carries_no_secret() {
        let many: Vec<Task> = (0..MAX_WORKERS + 5)
            .map(|i| {
                let mut t = task(&format!("t{i:03}"), "running", None);
                t.title = format!(
                    "{} {}",
                    "use ghp_0123456789abcdefghijABCDEFGHIJ012345",
                    "x".repeat(500)
                );
                t
            })
            .collect();
        let r = fold(&Default::default(), &HashMap::new(), &many);
        assert_eq!(r.workers.len(), MAX_WORKERS);
        assert_eq!(r.workers_total, MAX_WORKERS + 5);
        assert_eq!(r.workers_running, MAX_WORKERS + 5);
        assert!(r.workers[0].title.chars().count() <= MAX_TITLE);
        assert!(!r.workers[0].title.contains("ghp_0123"));
    }

    #[test]
    fn the_cores_own_use_comes_from_proc() {
        let m = "MemTotal:  6291456 kB\nMemFree: 1 kB\nMemAvailable: 2097152 kB\n";
        let u = parse_core(m, "1.00 0.5 0.2 1/100 7\n", 4).unwrap();
        assert_eq!(u.cpu, 0.25);
        assert_eq!(u.memory_used_bytes, 4 << 30);
        assert_eq!(u.memory_total_bytes, 6 << 30);
        assert_eq!(parse_core("", "", 4), None);
    }
}
