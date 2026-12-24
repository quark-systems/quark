//! The live map of one runtime (the console's Fleet > runtime): its worker
//! hosts, what each uses, and the workers on them. Only instance admins may
//! see it: names, states and use, never content.
//!
//! The runtime's core sends a [`Report`] with each heartbeat (quarkd
//! fleet_report.rs). [`map`] joins the last one with what the Quark Cluster
//! says now, which stands when they differ: a runtime that sleeps, or that
//! stopped answering, still has a last report.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use time::OffsetDateTime;

use crate::api::{require_deployment_admin, ApiError, ApiResult, St};
use crate::clusters::{ClusterState, Machine};
use crate::instance::rfc;

const MAX_HOSTS: usize = 100;
const MAX_WORKERS: usize = 300;

/// What a runtime's core reports. Everything optional defaults, so an older
/// or newer core still makes a map.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    #[serde(default)]
    pub core: Option<CoreUse>,
    #[serde(default)]
    pub hosts: Vec<Host>,
    #[serde(default)]
    pub workers: Vec<Worker>,
    /// Every worker there is, when more than `workers` names.
    #[serde(default)]
    pub workers_total: u64,
    /// Every one at work, when more than `workers` names.
    #[serde(default)]
    pub workers_running: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoreUse {
    pub cpu: f64,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Host {
    pub id: String,
    /// The Quark Cluster's name for its machine.
    #[serde(default)]
    pub machine: String,
    /// `healthy`, `degraded`, `unreachable` or `asleep`.
    pub health: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub sample: Option<Sample>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub at: String,
    pub cpu: f64,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub disk_free_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Worker {
    pub id: String,
    pub project: String,
    pub title: String,
    #[serde(default)]
    pub harness: Option<String>,
    pub state: String,
    /// The worker host's id; none for the runtime itself, and for one that
    /// waits for a place.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub parked: bool,
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    #[serde(default)]
    pub since: Option<String>,
}

impl Report {
    /// The report a heartbeat carries, when it is one and of a sane size. A
    /// heartbeat matters more than its map, so a bad report is left out
    /// rather than refused.
    pub fn read(v: &Value) -> Option<Self> {
        let r: Report = serde_json::from_value(v.clone()).ok()?;
        let short = |s: &str, n: usize| s.len() <= n;
        let opt = |s: &Option<String>, n: usize| s.as_deref().is_none_or(|s| s.len() <= n);
        let ok = r.hosts.len() <= MAX_HOSTS
            && r.workers.len() <= MAX_WORKERS
            && r.hosts.iter().all(|h| {
                short(&h.id, 100)
                    && short(&h.machine, 200)
                    && short(&h.health, 20)
                    && opt(&h.reason, 1200)
                    && opt(&h.since, 64)
                    && h.sample.as_ref().is_none_or(|s| short(&s.at, 64))
            })
            && r.workers.iter().all(|w| {
                short(&w.id, 100)
                    && short(&w.project, 100)
                    && short(&w.title, 500)
                    && short(&w.state, 40)
                    && opt(&w.harness, 60)
                    && opt(&w.host, 100)
                    && opt(&w.since, 64)
            });
        ok.then_some(r)
    }
}

/// The runtime's worker hosts: what the Quark Cluster says of each now
/// (`state`, `node`) with what the core last said of it. `machines` `None`:
/// the Quark Cluster didn't say.
fn hosts(machines: Option<&[Machine]>, report: &Report) -> Vec<Value> {
    let mut by_name: BTreeMap<&str, (Option<&Machine>, Option<&Host>)> = BTreeMap::new();
    for m in machines.into_iter().flatten() {
        by_name.entry(&m.name).or_default().0 = Some(m);
    }
    for h in &report.hosts {
        let name = if h.machine.is_empty() {
            &h.id
        } else {
            &h.machine
        };
        by_name.entry(name).or_default().1 = Some(h);
    }
    by_name
        .into_iter()
        .map(|(name, (m, h))| {
            json!({
                "name": name,
                "id": h.map(|h| &h.id),
                "state": m.map(|m| &m.state),
                "node": m.and_then(|m| m.node.as_ref()),
                "health": h.map(|h| &h.health),
                "reason": h.and_then(|h| h.reason.as_ref()),
                "since": h.and_then(|h| h.since.as_ref()),
                "sample": h.and_then(|h| h.sample.as_ref()),
            })
        })
        .collect()
}

/// GET /v1/instance/runtimes/{id}: one runtime, its projects, worker hosts
/// and workers.
pub async fn map(
    State(app): St,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_deployment_admin(&app, &headers).await?;
    let r = app
        .db
        .instance_runtimes()
        .await?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| ApiError::not_found("runtime"))?;
    let org = app
        .db
        .instance_orgs()
        .await?
        .into_iter()
        .find(|o| o.id == r.org_id);
    let projects: Vec<_> = app
        .db
        .instance_projects()
        .await?
        .into_iter()
        .filter(|p| p.runtime == r.id)
        .collect();
    let reported = app.db.runtime_report(&r.id).await?;
    let (mut state, mut machines): (Option<ClusterState>, Option<Vec<Machine>>) = (None, None);
    if let (Some(c), "active") = (&app.clusters, r.status.as_str()) {
        let ask = async {
            tokio::join!(
                c.state(&r.id),
                crate::clusters::machines_of(c.as_ref(), &r.id)
            )
        };
        if let Ok((s, m)) = tokio::time::timeout(std::time::Duration::from_secs(6), ask).await {
            (state, machines) = (s.ok().flatten(), m);
        }
    }
    let empty = Report::default();
    let report = reported.as_ref().map_or(&empty, |(r, _)| r);
    let s = state.as_ref();
    Ok(Json(json!({
        "id": r.id, "status": r.status, "owner": r.owner, "version": r.version,
        "org": org.map(|o| json!({"id": o.id, "name": o.name})),
        "last_seen": r.last_seen.map(rfc),
        "state": s.map(|s| &s.state),
        "node": s.and_then(|s| s.node.as_ref()),
        "wake_error": s.and_then(|s| s.wake_error.as_ref()),
        "core": report.core,
        "memory": s.and_then(|s| s.memory.as_ref()),
        "projects": projects,
        "worker_hosts": hosts(machines.as_deref(), report),
        "workers": report.workers,
        "workers_running": report.workers_running,
        "workers_total": report.workers_total.max(report.workers.len() as u64),
        // None: a core too old to report its workers, or one that never has.
        "reported_at": reported.as_ref().map(|(_, at)| rfc(*at)),
        "at": rfc(OffsetDateTime::now_utc()),
    })))
}

#[derive(Deserialize)]
pub struct SetMemory {
    /// GiB; null for the default.
    gib: Option<u32>,
}

/// PUT /v1/instance/runtimes/{id}/memory: gives one runtime more memory, or
/// the default again. One that is up is saved and restarts; one that crashed
/// comes back from its last snapshot.
pub async fn set_memory(
    State(app): St,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SetMemory>,
) -> ApiResult<StatusCode> {
    let who = require_deployment_admin(&app, &headers).await?;
    let known = app.db.instance_runtimes().await?;
    if !known.iter().any(|r| r.id == id && r.status == "active") {
        return Err(ApiError::not_found("runtime"));
    }
    let failed = |why: String| ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", why);
    let Some(clusters) = &app.clusters else {
        return Err(failed("this Quark Cloud has no Quark Cluster".into()));
    };
    let gib = body.gib.unwrap_or(0);
    let (status, v) = clusters
        .set_memory(&id, gib)
        .await
        .map_err(|e| failed(format!("{e:#}")))?;
    let why = || {
        v["error"]["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("the Quark Cluster answered {status}"))
    };
    match (status, v["error"]["code"].as_str()) {
        (200..=299, _) => {
            tracing::info!(runtime = %id, gib, by = %who.sub, "runtime memory changed");
            Ok(StatusCode::ACCEPTED)
        }
        (400, _) => Err(ApiError::bad(why())),
        (409, _) => Err(ApiError::new(StatusCode::CONFLICT, "busy", why())),
        // An older Quark Cluster has no such path.
        (404, _) | (501, _) => Err(failed(
            "this Quark Cluster can't change a runtime's memory yet".into(),
        )),
        _ => Err(failed(why())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Value {
        json!({
            "core": {"cpu": 0.1, "memory_used_bytes": 1, "memory_total_bytes": 6},
            "hosts": [{"id": "worker-host-1", "machine": "w1", "health": "healthy", "since": "2026-12-24T00:00:00Z",
                       "sample": {"at": "2026-12-24T00:00:00Z", "cpu": 0.5, "memory_used_bytes": 4,
                                  "memory_total_bytes": 8, "disk_free_bytes": 9}},
                      {"id": "worker-host-2", "machine": "w2", "health": "asleep"}],
            "workers": [{"id": "t1", "project": "p1", "title": "Fix it", "state": "running", "host": "worker-host-1"}],
            "workers_total": 1,
            "something_newer": true,
        })
    }

    #[test]
    fn a_report_is_read_and_a_bad_one_left_out() {
        let r = Report::read(&report()).unwrap();
        assert_eq!(r.hosts[1].health, "asleep");
        assert_eq!(r.workers[0].host.as_deref(), Some("worker-host-1"));
        let mut long = report();
        long["workers"][0]["title"] = json!("x".repeat(501));
        assert_eq!(Report::read(&long), None);
        let mut many = report();
        many["workers"] = json!(vec![many["workers"][0].clone(); MAX_WORKERS + 1]);
        assert_eq!(Report::read(&many), None);
        assert_eq!(Report::read(&json!("no")), None);
    }

    #[test]
    fn hosts_join_the_cluster_and_the_core_by_machine() {
        let r = Report::read(&report()).unwrap();
        let m = |name: &str, state: &str, node: Option<&str>| Machine {
            name: name.into(),
            state: state.into(),
            node: node.map(Into::into),
        };
        // w1 crashed since the core's last word; w3 is new to it; w2 was never made.
        let got = hosts(
            Some(&[m("w1", "crashed", None), m("w3", "running", Some("n1"))]),
            &r,
        );
        let brief: Vec<_> = got
            .iter()
            .map(|h| (h["name"].as_str().unwrap(), &h["state"], &h["health"]))
            .collect();
        assert_eq!(
            brief,
            vec![
                ("w1", &json!("crashed"), &json!("healthy")),
                ("w2", &Value::Null, &json!("asleep")),
                ("w3", &json!("running"), &Value::Null),
            ]
        );
        assert_eq!(got[2]["node"], "n1");
        assert_eq!(hosts(None, &r).len(), 2);
    }
}
