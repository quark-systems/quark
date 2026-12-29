//! The instance admin's view of the whole Quark Cloud (the console's
//! "Quark Cloud Platform" scope): every org, runtime, Quark project and
//! worker host, the Quark Cluster's nodes and what each uses, and the alarms
//! that come from them. Only deployment admins may call it.
//!
//! Orgs, runtimes and projects come from the database (names and states,
//! never content); runtime and worker host states from the Quark Cluster's
//! cluster API, as `/v1/orgs/{org}/fleet` reads them; nodes and use from its
//! metrics (workspace-gateway fleet.go). Alarms are worked out from all of
//! that on every call ([`alarms`], pure) and recorded, so one that lasts can
//! escalate after its deadline and one that cleared shows as Repaired.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use time::OffsetDateTime;

use crate::api::{require_deployment_admin, ApiError, ApiResult, St};
use crate::clusters::{machines_of, Machine};
use crate::db::{InstanceOrg, InstanceProject, InstanceRuntime};
use crate::App;

/// Memory or disk at or over this is worth watching.
pub const WARN_AT: f64 = 80.0;
/// Memory or disk at or over this is an alarm.
pub const CRIT_AT: f64 = 90.0;

/// A `deleting` runtime alarms once it has been deleting this long and
/// at least [`DELETING_ALARM_MIN_ATTEMPTS`] tries have failed. Busy
/// answers do not count as failed tries, so the longer rule below
/// catches a gateway that only ever answers "busy".
pub const DELETING_ALARM_AFTER: Duration = Duration::from_secs(60 * 60);
pub const DELETING_ALARM_MIN_ATTEMPTS: i32 = 5;
/// A `deleting` runtime alarms after this long however few tries have
/// failed, including none: a gateway that keeps answering "busy" is
/// not counted as a failed try.
pub const DELETING_ALARM_AFTER_BUSY: Duration = Duration::from_secs(6 * 60 * 60);

/// One alarm, as the console's AlarmRow shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alarm {
    /// Stable while the same thing is wrong: `node-memory:<node>`, ….
    pub id: String,
    /// `needs` (only an instance admin can fix it, or the repair missed its
    /// deadline), `busy` (repairing by itself), `warn` (watching), `done`
    /// (repaired).
    pub state: String,
    pub title: String,
    /// The org, runtime or node, in words.
    #[serde(default)]
    pub place: String,
    /// Who was told and what happens next, in words.
    #[serde(default)]
    pub note: String,
    /// Who was told first: `owner` for a runtime's own trouble, none for the
    /// platform's.
    #[serde(default)]
    pub told: Option<String>,
    #[serde(default)]
    pub org: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub node: Option<String>,
    /// When it began (RFC 3339).
    #[serde(default)]
    pub since: Option<String>,
    /// When a repairing alarm becomes the admin's (RFC 3339).
    #[serde(default)]
    pub escalates_at: Option<String>,
    /// When it cleared (RFC 3339), for `done`.
    #[serde(default)]
    pub cleared_at: Option<String>,
    /// Snoozed by an admin until then (RFC 3339): listed, not counted.
    #[serde(default)]
    pub snoozed_until: Option<String>,
    /// A link to where it is fixed, when that is outside Quark.
    #[serde(default)]
    pub link: Option<String>,
}

/// What the Quark Cluster said about one runtime.
#[derive(Debug, Clone, Default)]
pub struct RuntimeSeen {
    /// The core's actor state; `None` when the Quark Cluster didn't say.
    pub state: Option<String>,
    pub wake_error: Option<String>,
    pub wake_error_since: Option<String>,
    /// Its worker hosts; `None` when not known.
    pub hosts: Option<Vec<Machine>>,
}

/// A node with the numbers the alarms need.
#[derive(Debug, Clone, Default)]
pub struct NodeSeen {
    pub name: String,
    pub ready: Option<bool>,
    pub memory: Option<f64>,
    pub disk: Option<f64>,
}

/// Everything the alarms are worked out from.
#[derive(Debug, Default)]
pub struct Seen {
    pub now: Option<OffsetDateTime>,
    pub orgs: Vec<InstanceOrg>,
    pub runtimes: Vec<InstanceRuntime>,
    pub cluster: HashMap<String, RuntimeSeen>,
    /// Whether the Quark Cluster answered for any runtime (true without
    /// active runtimes).
    pub cluster_reachable: bool,
    /// Why the metrics are missing; `None` when they came.
    pub metrics_problem: Option<String>,
    /// The Quark Cluster has no metrics to give (no Prometheus set up): a
    /// fact about the deployment, shown as a note, never an alarm.
    pub metrics_not_set_up: bool,
    pub nodes: Vec<NodeSeen>,
    pub unschedulable: f64,
    /// When each alarm was first seen, from earlier calls.
    pub first_seen: HashMap<String, OffsetDateTime>,
}

pub(crate) fn rfc(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn parse(t: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
}

/// How long each repair may take before it is the instance admin's.
fn deadline(kind: &str) -> Duration {
    let m = match kind {
        "unschedulable" => 10,
        "node-not-ready" => 15,
        "runtime-wake" => 15,
        "runtime-silent" => 30,
        "worker-host" => 35, // the core's doctor: revert at 10, replace at 20, gives up at 30
        "node-memory" => 30,
        "runtime-pending" => 15,
        _ => 30,
    };
    Duration::from_secs(m * 60)
}

/// The fleet's alarms, from what was seen. Pure: no I/O, no clock but
/// `seen.now`.
pub fn alarms(seen: &Seen) -> Vec<Alarm> {
    let now = seen.now.unwrap_or_else(OffsetDateTime::now_utc);
    let org_name: HashMap<&str, &str> = seen
        .orgs
        .iter()
        .map(|o| (o.id.as_str(), o.name.as_str()))
        .collect();
    let mut out = Vec::new();
    // A repair that runs by itself until its deadline, then needs the admin.
    let repairing = |kind: &str, key: &str, began: Option<OffsetDateTime>, a: Alarm| -> Alarm {
        let id = format!("{kind}:{key}");
        let since = began
            .or_else(|| seen.first_seen.get(&id).copied())
            .unwrap_or(now);
        let due = since + deadline(kind);
        let late = now >= due;
        Alarm {
            id,
            state: if late { "needs" } else { "busy" }.into(),
            since: Some(rfc(since)),
            escalates_at: (!late).then(|| rfc(due)),
            note: if late {
                format!("{} It did not clear in time, so it is yours.", a.note)
            } else {
                a.note.clone()
            },
            ..a
        }
    };
    let plain = |kind: &str, key: &str, state: &str, a: Alarm| -> Alarm {
        let id = format!("{kind}:{key}");
        let since = seen.first_seen.get(&id).copied().unwrap_or(now);
        Alarm {
            id,
            state: state.into(),
            since: Some(rfc(since)),
            ..a
        }
    };

    // The platform's own trouble: only the instance admin can fix it. Metrics
    // that were never set up aren't trouble, and missing numbers stop no work.
    if let (Some(p), false) = (&seen.metrics_problem, seen.metrics_not_set_up) {
        out.push(plain(
            "metrics",
            "prometheus",
            "warn",
            Alarm {
                title: "Fleet numbers are missing: the Quark Cluster's metrics didn't answer"
                    .into(),
                place: "Quark Cluster".into(),
                note: p.clone(),
                ..blank()
            },
        ));
    }
    let active: Vec<&InstanceRuntime> = seen
        .runtimes
        .iter()
        .filter(|r| r.status == "active")
        .collect();
    if !seen.cluster_reachable && !active.is_empty() {
        out.push(plain(
            "cluster",
            "unreachable",
            "needs",
            Alarm {
                title: "The Quark Cluster didn't answer for any runtime".into(),
                place: "Quark Cluster".into(),
                note: "Runtimes can't wake or sleep until it answers. Check the gateway in the cluster.".into(),
                ..blank()
            },
        ));
    }
    if seen.unschedulable >= 1.0 {
        let n = seen.unschedulable as i64;
        out.push(repairing(
            "unschedulable",
            "pods",
            None,
            Alarm {
                title: format!(
                    "{n} {} for a node with room",
                    if n == 1 { "pod waits" } else { "pods wait" }
                ),
                place: "Quark Cluster".into(),
                note: "The cluster's autoscaler is adding a node. If none starts, the cloud account may have hit a quota.".into(),
                ..blank()
            },
        ));
    }
    for n in &seen.nodes {
        let node = Some(n.name.clone());
        if n.ready == Some(false) {
            out.push(repairing(
                "node-not-ready",
                &n.name,
                None,
                Alarm {
                    title: format!("Node {} is not ready", n.name),
                    place: "Node".into(),
                    note: "Nothing new is placed on it; the autoscaler replaces nodes that stay not ready.".into(),
                    node: node.clone(),
                    ..blank()
                },
            ));
        }
        if let Some(m) = n.memory {
            if m >= CRIT_AT {
                out.push(repairing(
                    "node-memory",
                    &n.name,
                    None,
                    Alarm {
                        title: format!("Node {} memory at {}%", n.name, m.round()),
                        place: "Node".into(),
                        note: "New wakes go to other nodes until it falls below 80%.".into(),
                        node: node.clone(),
                        ..blank()
                    },
                ));
            } else if m >= WARN_AT {
                out.push(plain(
                    "node-memory",
                    &n.name,
                    "warn",
                    Alarm {
                        title: format!("Node {} memory at {}%", n.name, m.round()),
                        place: "Node".into(),
                        note: "Watching. It becomes an alarm at 90%.".into(),
                        node: node.clone(),
                        ..blank()
                    },
                ));
            }
        }
        if let Some(d) = n.disk {
            if d >= WARN_AT {
                out.push(plain(
                    "node-disk",
                    &n.name,
                    if d >= CRIT_AT { "needs" } else { "warn" },
                    Alarm {
                        title: format!("Node {} disk at {}%", n.name, d.round()),
                        place: "Node".into(),
                        note: if d >= CRIT_AT {
                            "Nothing frees disk by itself. Grow the node's volume or replace the node.".into()
                        } else {
                            "Watching. It needs you at 90%.".into()
                        },
                        node: node.clone(),
                        ..blank()
                    },
                ));
            }
        }
    }

    // A runtime's own trouble: its owner sees it first, in their Project.
    for r in &seen.runtimes {
        let org = org_name.get(r.org_id.as_str()).copied().unwrap_or("?");
        let who = r.owner.as_ref().map(|u| u.name.clone()).unwrap_or_default();
        let place = if who.is_empty() {
            org.to_string()
        } else {
            format!("{org} · {who}'s runtime")
        };
        let base = || Alarm {
            org: Some(r.org_id.clone()),
            runtime: Some(r.id.clone()),
            place: place.clone(),
            told: Some("owner".into()),
            ..blank()
        };
        if r.status == "deleting" {
            // No other alarm applies to a `deleting` runtime.
            if let Some(since) = r.deleting_since {
                let elapsed = now - since;
                if (elapsed >= DELETING_ALARM_AFTER
                    && r.delete_attempts >= DELETING_ALARM_MIN_ATTEMPTS)
                    || elapsed >= DELETING_ALARM_AFTER_BUSY
                {
                    out.push(Alarm {
                        id: format!("runtime-deleting:{}", r.id),
                        state: "needs".into(),
                        title: "A runtime can't be deleted".into(),
                        note: deleting_alarm_note(r.delete_attempts, elapsed.whole_hours()),
                        since: Some(rfc(since)),
                        told: None,
                        ..base()
                    });
                }
            }
            continue;
        }
        if r.status == "pending" && now - r.created_at > deadline("runtime-pending") {
            out.push(plain(
                "runtime-pending",
                &r.id,
                "needs",
                Alarm {
                    title: "A new runtime never started".into(),
                    note: "Its owner sees it starting. The Quark Cluster may be out of room or failing to make it."
                        .into(),
                    told: None,
                    ..base()
                },
            ));
            continue;
        }
        if r.status != "active" {
            continue;
        }
        let Some(c) = seen.cluster.get(&r.id) else {
            continue;
        };
        if let Some(e) = &c.wake_error {
            out.push(repairing(
                "runtime-wake",
                &r.id,
                c.wake_error_since.as_deref().and_then(parse),
                Alarm {
                    title: "A runtime can't wake".into(),
                    note: format!("{e}. Its owner sees it waking; Quark keeps trying."),
                    ..base()
                },
            ));
        } else if c.state.as_deref() == Some("running")
            && r.last_seen
                .is_none_or(|t| now - t > Duration::from_secs(5 * 60))
        {
            out.push(repairing(
                "runtime-silent",
                &r.id,
                None,
                Alarm {
                    title: "A runtime is awake but stopped reporting".into(),
                    note: "Its owner sees it as not answering. Quark puts it to sleep and wakes it again when idle.".into(),
                    ..base()
                },
            ));
        }
        for Machine {
            name: host, state, ..
        } in c.hosts.iter().flatten()
        {
            if matches!(
                state.as_str(),
                "crashed" | "failed" | "unknown" | "unspecified"
            ) {
                out.push(repairing(
                    "worker-host",
                    &format!("{}/{host}", r.id),
                    None,
                    Alarm {
                        title: format!("Worker host {host} is down"),
                        note: "The runtime repairs it: back to its last saved state, then a fresh host. Its owner sees this on the Project's health line.".into(),
                        ..base()
                    },
                ));
            }
        }
    }
    out
}

/// The deleting alarm's note, in one place: with failed tries the
/// count is named, without any how long the gateway has been busy.
/// Never carries a gateway reason, address or error text.
fn deleting_alarm_note(attempts: i32, busy_hours: i64) -> String {
    if attempts >= 1 {
        format!(
            "Quark has tried {attempts} {} and keeps trying. Check the gateway in the cluster. If that Quark Cluster is gone for good, choose \"Remove from Quark Cloud anyway\" on the Fleet page.",
            if attempts == 1 { "time" } else { "times" }
        )
    } else {
        format!("The Quark Cluster has been busy deleting it for {busy_hours} hours. Quark keeps asking. Check the gateway in the cluster.")
    }
}

fn blank() -> Alarm {
    Alarm {
        id: String::new(),
        state: String::new(),
        title: String::new(),
        place: String::new(),
        note: String::new(),
        told: None,
        org: None,
        runtime: None,
        node: None,
        since: None,
        escalates_at: None,
        cleared_at: None,
        snoozed_until: None,
        link: None,
    }
}

fn pct(used: Option<f64>, total: Option<f64>) -> Option<f64> {
    match (used, total) {
        (Some(u), Some(t)) if t > 0.0 => Some((100.0 * u / t).clamp(0.0, 100.0)),
        _ => None,
    }
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// The runtime a Substrate atespace belongs to: `dp-<hex>` is `dp_<hex>`.
fn runtime_of(atespace: &str) -> Option<String> {
    atespace.strip_prefix("dp-").map(|h| format!("dp_{h}"))
}

/// Everything, joined: the fleet view's one answer.
async fn gather(app: &App) -> ApiResult<Value> {
    let orgs = app.db.instance_orgs().await?;
    let runtimes = app.db.instance_runtimes().await?;
    let projects = app.db.instance_projects().await?;
    let workers = app.db.workers_running().await?;

    // The Quark Cluster: each active runtime's state and worker hosts, and the
    // nodes, at once.
    let mut cluster: HashMap<String, RuntimeSeen> = HashMap::new();
    let mut reachable = true;
    let mut metrics: Value = Value::Null;
    let mut metrics_problem = None;
    let mut metrics_not_set_up = false;
    // The nodes runtimes wake on, by name (workspace-gateway nodes.go).
    let mut wake_nodes: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(clusters) = app.clusters.clone() {
        let mut asks = tokio::task::JoinSet::new();
        let active: Vec<String> = runtimes
            .iter()
            .filter(|r| r.status == "active")
            .map(|r| r.id.clone())
            .collect();
        reachable = active.is_empty();
        for id in active {
            let clusters = clusters.clone();
            asks.spawn(async move {
                let ask = async {
                    let state = clusters.state(&id).await.ok();
                    let hosts = machines_of(clusters.as_ref(), &id).await;
                    (state, hosts)
                };
                let got = tokio::time::timeout(Duration::from_secs(6), ask).await.ok();
                (id, got)
            });
        }
        let (fleet, got_nodes, _) =
            tokio::join!(clusters.fleet(""), clusters.nodes("GET", "", None), async {
                while let Some(Ok((id, got))) = asks.join_next().await {
                    let mut seen = RuntimeSeen::default();
                    if let Some((state, hosts)) = got {
                        if let Some(Some(s)) = state {
                            reachable = true;
                            seen.state = Some(s.state);
                            seen.wake_error = s.wake_error;
                            seen.wake_error_since = s.wake_error_since;
                        } else if state.is_some() {
                            reachable = true;
                        }
                        seen.hosts = hosts;
                    }
                    cluster.insert(id, seen);
                }
            });
        // An older Quark Cluster can't hold nodes: they are shown without it.
        if let Ok((200, v)) = got_nodes {
            for n in v["nodes"].as_array().into_iter().flatten() {
                if let Some(name) = n["name"].as_str() {
                    wake_nodes.insert(name.to_string(), n.clone());
                }
            }
        }
        match fleet {
            Ok((200, v)) => metrics = v,
            Ok((503, v)) => {
                metrics_not_set_up = v["error"]["code"] == "no_metrics";
                metrics_problem = Some(
                    v["error"]["message"]
                        .as_str()
                        .unwrap_or("Prometheus is not set up")
                        .to_string(),
                )
            }
            Ok((s, _)) => metrics_problem = Some(format!("the Quark Cluster answered {s}")),
            Err(e) => metrics_problem = Some(format!("{e:#}")),
        }
    } else {
        metrics_problem = Some("this Quark Cloud has no Quark Cluster".into());
        metrics_not_set_up = true;
    }

    // Nodes, with each org's share of their memory.
    let rt_org: HashMap<&str, &str> = runtimes
        .iter()
        .map(|r| (r.id.as_str(), r.org_id.as_str()))
        .collect();
    let mut by_node: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    let mut rt_mem: HashMap<String, f64> = HashMap::new();
    let mut rt_nodes: HashMap<String, Vec<String>> = HashMap::new();
    for s in metrics["spaces"].as_array().into_iter().flatten() {
        let (Some(space), Some(node), Some(mem)) = (
            s["atespace"].as_str(),
            s["node"].as_str(),
            num(&s["memory_bytes"]),
        ) else {
            continue;
        };
        let key = match runtime_of(space) {
            Some(rt) => {
                *rt_mem.entry(rt.clone()).or_default() += mem;
                rt_nodes
                    .entry(rt.clone())
                    .or_default()
                    .push(node.to_string());
                rt_org
                    .get(rt.as_str())
                    .map(|o| o.to_string())
                    .unwrap_or_else(|| "other".into())
            }
            None => "other".into(),
        };
        *by_node
            .entry(node.to_string())
            .or_default()
            .entry(key)
            .or_default() += mem;
    }
    let mut nodes_seen = Vec::new();
    let mut nodes = Vec::new();
    let (mut mem_used, mut mem_total, mut cpu_used, mut cpu_total, mut disk_used, mut disk_total) =
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut ready, mut counted_nodes) = (0, 0);
    // Nodes the metrics know, then those only the Quark Cluster names (no
    // metrics, or gone but still held): with no numbers.
    let mut all: Vec<Value> = metrics["nodes"].as_array().cloned().unwrap_or_default();
    for name in wake_nodes.keys() {
        if !all.iter().any(|n| n["name"] == name.as_str()) {
            all.push(json!({"name": name}));
        }
    }
    for n in &all {
        let name = n["name"].as_str().unwrap_or_default().to_string();
        let wakes = wake_nodes.get(&name);
        let (mt, mu) = (num(&n["memory_bytes"]), num(&n["memory_used_bytes"]));
        let (ct, cu) = (num(&n["cpu_cores"]), num(&n["cpu_used_cores"]));
        let (dt, du) = (num(&n["disk_bytes"]), num(&n["disk_used_bytes"]));
        mem_total += mt.unwrap_or(0.0);
        mem_used += mu.unwrap_or(0.0);
        cpu_total += ct.unwrap_or(0.0);
        cpu_used += cu.unwrap_or(0.0);
        disk_total += dt.unwrap_or(0.0);
        disk_used += du.unwrap_or(0.0);
        let pods = wakes.map_or(0, |w| w["workers"].as_u64().unwrap_or(0));
        let held = wakes.is_some_and(|w| w["held"].is_object());
        let taking = wakes.is_some_and(|w| w["taking"].as_u64() > Some(0));
        // Kubernetes' word, else the Quark Cluster's: a node that takes wakes,
        // or would but for a hold, is up.
        let is_ready = n["ready"]
            .as_bool()
            .or((pods > 0 && (taking || held)).then_some(true));
        if !(pods == 0 && held && n["memory_bytes"].is_null()) {
            counted_nodes += 1; // one that is gone, and only still held, isn't there
        }
        if is_ready == Some(true) {
            ready += 1;
        }
        let shares = by_node.remove(&name).unwrap_or_default();
        let quark: f64 = shares.values().sum();
        let by_org: Vec<Value> = shares
            .iter()
            .map(|(org, bytes)| json!({"org": org, "memory_bytes": bytes, "percent": pct(Some(*bytes), mt)}))
            .collect();
        let system = mu.map(|u| (u - quark).max(0.0));
        let runtimes_here: Vec<&String> = rt_nodes
            .iter()
            .filter(|(_, ns)| ns.contains(&name))
            .map(|(rt, _)| rt)
            .collect();
        nodes_seen.push(NodeSeen {
            name: name.clone(),
            ready: is_ready,
            memory: pct(mu, mt),
            disk: pct(du, dt),
        });
        nodes.push(json!({
            "name": name,
            "instance_type": n["instance_type"],
            "zone": n["zone"],
            "pool": n["pool"],
            "ready": is_ready,
            "created": n["created"],
            "memory": {"total": mt, "used": mu, "percent": pct(mu, mt)},
            "cpu": {"total": ct, "used": cu, "percent": pct(cu, ct)},
            "disk": {"total": dt, "used": du, "percent": pct(du, dt)},
            "by_org": by_org,
            "system_bytes": system,
            "system_percent": pct(system, mt),
            "runtimes": runtimes_here,
            // Whether runtimes can wake here at all, whether they do now, and
            // who stopped it since when.
            "takes_runtimes": pods > 0,
            "taking_wakes": taking,
            "held": wakes.map(|w| &w["held"]),
        }));
    }

    // Alarms, recorded so they keep their start and show when cleared.
    let mut seen = Seen {
        now: Some(OffsetDateTime::now_utc()),
        orgs: orgs.clone(),
        runtimes: runtimes.clone(),
        cluster: cluster.clone(),
        cluster_reachable: reachable,
        metrics_problem: metrics_problem.clone(),
        metrics_not_set_up,
        nodes: nodes_seen,
        unschedulable: num(&metrics["unschedulable"]).unwrap_or(0.0),
        first_seen: HashMap::new(),
    };
    let first = alarms(&seen);
    let record: Vec<(String, Value)> = first
        .iter()
        .map(|a| (a.id.clone(), serde_json::to_value(a).unwrap_or(Value::Null)))
        .collect();
    let (first_seen, cleared) = app.db.record_alarms(&record).await?;
    seen.first_seen = first_seen;
    let mut current = alarms(&seen);
    let snoozed: HashMap<String, OffsetDateTime> =
        app.db.alarm_snoozes().await?.into_iter().collect();
    for a in &mut current {
        a.snoozed_until = snoozed.get(&a.id).map(|t| rfc(*t));
    }
    let done: Vec<Alarm> = cleared
        .into_iter()
        .filter_map(|(v, at)| {
            let mut a: Alarm = serde_json::from_value(v).ok()?;
            a.state = "done".into();
            a.escalates_at = None;
            a.snoozed_until = None;
            a.cleared_at = Some(rfc(at));
            Some(a)
        })
        .collect();
    let counted = |s: &str| {
        current
            .iter()
            .filter(|a| a.state == s && a.snoozed_until.is_none())
            .count()
    };
    let counts = json!({"needs": counted("needs"), "busy": counted("busy"), "warn": counted("warn"), "done": done.len()});

    // Orgs > runtimes > projects and worker hosts.
    let mut proj_of: HashMap<&str, Vec<&InstanceProject>> = HashMap::new();
    for p in &projects {
        proj_of.entry(p.runtime.as_str()).or_default().push(p);
    }
    let mut people = 0;
    let (mut awake, mut hosts_all, mut hosts_awake) = (0, 0, 0);
    let org_rows: Vec<Value> = orgs
        .iter()
        .map(|o| {
            people += o.people;
            let rts: Vec<Value> = runtimes
                .iter()
                .filter(|r| r.org_id == o.id)
                .map(|r| {
                    let c = cluster.get(&r.id).cloned().unwrap_or_default();
                    if c.state.as_deref() == Some("running") {
                        awake += 1;
                    }
                    let hosts: Vec<Value> = c
                        .hosts
                        .iter()
                        .flatten()
                        .map(|Machine { name, state, node }| {
                            hosts_all += 1;
                            if state == "running" {
                                hosts_awake += 1;
                            }
                            json!({"name": name, "state": state, "node": node})
                        })
                        .collect();
                    let projects: Vec<&&InstanceProject> =
                        proj_of.get(r.id.as_str()).into_iter().flatten().collect();
                    json!({
                        "id": r.id, "status": r.status,
                        "delete_attempts": r.delete_attempts,
                        "last_delete_attempt_at": r.last_delete_attempt_at.map(rfc),
                        "deleting_since": r.deleting_since.map(rfc),
                        "state": c.state, "owner": r.owner,
                        "version": r.version, "last_seen": r.last_seen.map(rfc),
                        "wake_error": c.wake_error, "wake_error_since": c.wake_error_since,
                        "memory_bytes": rt_mem.get(&r.id),
                        "nodes": rt_nodes.get(&r.id).cloned().unwrap_or_default(),
                        "worker_hosts": if c.hosts.is_some() { Value::Array(hosts) } else { Value::Null },
                        // Its last word, so only while it is up.
                        "workers_running": if c.state.as_deref() == Some("running") { workers.get(&r.id) } else { None },
                        "projects": projects,
                    })
                })
                .collect();
            let mem: f64 = runtimes
                .iter()
                .filter(|r| r.org_id == o.id)
                .filter_map(|r| rt_mem.get(&r.id))
                .sum();
            json!({
                "id": o.id, "name": o.name, "slug": o.slug, "people": o.people,
                "created_at": rfc(o.created_at), "memory_bytes": mem, "runtimes": rts,
            })
        })
        .collect();
    let host = url::Url::parse(app.url())
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let have = metrics_problem.is_none();
    Ok(json!({
        "host": host,
        "at": rfc(OffsetDateTime::now_utc()),
        "metrics": {"ok": have, "problem": metrics_problem, "set_up": !metrics_not_set_up,
                    "problems": metrics["problems"].as_array().cloned().unwrap_or_default()},
        "cluster_reachable": reachable,
        "totals": {
            "orgs": orgs.len(), "people": people,
            "runtimes": runtimes.len(), "runtimes_awake": awake,
            "projects": projects.len(),
            "worker_hosts": hosts_all, "worker_hosts_awake": hosts_awake,
            "nodes": counted_nodes, "nodes_ready": ready,
            "memory": if have { json!({"used": mem_used, "total": mem_total, "percent": pct(Some(mem_used), Some(mem_total))}) } else { Value::Null },
            "cpu": if have { json!({"used": cpu_used, "total": cpu_total, "percent": pct(Some(cpu_used), Some(cpu_total))}) } else { Value::Null },
            "disk": if have { json!({"used": disk_used, "total": disk_total, "percent": pct(Some(disk_used), Some(disk_total))}) } else { Value::Null },
            "workers": metrics["workers"],
            "unschedulable": metrics["unschedulable"],
        },
        "orgs": org_rows,
        "nodes": nodes,
        "alarms": current,
        "repaired": done,
        "alarm_counts": counts,
        "thresholds": {"warn": WARN_AT, "crit": CRIT_AT},
    }))
}

/// GET /v1/instance/fleet: everything the instance pages show.
pub async fn fleet(State(app): St, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_deployment_admin(&app, &headers).await?;
    Ok(Json(gather(&app).await?))
}

/// GET /v1/instance/alarms: the alarms and their counts, for the nav foot.
pub async fn alarms_now(State(app): St, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_deployment_admin(&app, &headers).await?;
    let all = gather(&app).await?;
    Ok(Json(json!({
        "alarms": all["alarms"], "repaired": all["repaired"], "alarm_counts": all["alarm_counts"],
    })))
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default)]
    node: Option<String>,
    #[serde(default)]
    window: Option<String>,
}

/// GET /v1/instance/history?node=&window=1h|24h|7d: CPU, memory and disk in
/// percent over time, of a node or of all of them.
pub async fn history(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> ApiResult<Json<Value>> {
    require_deployment_admin(&app, &headers).await?;
    let window = q.window.unwrap_or_else(|| "24h".into());
    if !matches!(window.as_str(), "1h" | "24h" | "7d") {
        return Err(ApiError::bad("window is 1h, 24h or 7d"));
    }
    let node = q.node.unwrap_or_default();
    if !node_name(&node) {
        return Err(ApiError::bad("not a node name"));
    }
    let Some(clusters) = app.clusters.clone() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_metrics",
            "this Quark Cloud has no Quark Cluster",
        ));
    };
    match clusters
        .fleet(&format!("history?node={node}&window={window}"))
        .await
    {
        Ok((200, v)) => Ok(Json(v)),
        Ok((s, v)) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "no_metrics",
            v["error"]["message"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("the Quark Cluster answered {s}")),
        )),
        Err(e) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "no_metrics",
            format!("{e:#}"),
        )),
    }
}

/// PUT /v1/instance/nodes/{node}/hold: nothing new wakes on the node; what
/// runs there stays until it sleeps.
pub async fn hold_node(
    State(app): St,
    headers: HeaderMap,
    Path(node): Path<String>,
) -> ApiResult<StatusCode> {
    let who = require_deployment_admin(&app, &headers).await?;
    let by = app.db.user(&who.sub).await?.map(|u| u.name);
    set_hold(&app, "PUT", &node, Some(json!({"by": by}))).await
}

/// DELETE /v1/instance/nodes/{node}/hold: the node takes new wakes again.
pub async fn release_node(
    State(app): St,
    headers: HeaderMap,
    Path(node): Path<String>,
) -> ApiResult<StatusCode> {
    require_deployment_admin(&app, &headers).await?;
    set_hold(&app, "DELETE", &node, None).await
}

fn node_name(node: &str) -> bool {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.';
    node.len() <= 253 && node.chars().all(ok)
}

async fn set_hold(
    app: &App,
    method: &str,
    node: &str,
    body: Option<Value>,
) -> ApiResult<StatusCode> {
    if node.is_empty() || !node_name(node) {
        return Err(ApiError::bad("not a node name"));
    }
    let failed = |why: String| ApiError::new(StatusCode::BAD_GATEWAY, "unavailable", why);
    let Some(clusters) = &app.clusters else {
        return Err(failed("this Quark Cloud has no Quark Cluster".into()));
    };
    match clusters.nodes(method, &format!("/{node}/hold"), body).await {
        Ok((200..=299, _)) => Ok(StatusCode::NO_CONTENT),
        // Its own word for a node it doesn't know. An older one has no such
        // path, and says that in another way.
        Ok((404, v)) if v["error"]["message"] == "no runtime can wake on that node" => {
            Err(ApiError::not_found("node"))
        }
        Ok((s, v)) => Err(failed(
            v["error"]["message"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("the Quark Cluster answered {s}")),
        )),
        Err(e) => Err(failed(format!("{e:#}"))),
    }
}

#[derive(Deserialize)]
pub struct Snooze {
    /// Hours, 1 to 168.
    hours: i64,
}

/// PUT /v1/instance/alarms/{id}/snooze {hours}; DELETE wakes it again.
pub async fn snooze(
    State(app): St,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<Snooze>>,
) -> ApiResult<StatusCode> {
    let who = require_deployment_admin(&app, &headers).await?;
    if id.is_empty() || id.len() > 400 {
        return Err(ApiError::bad("not an alarm id"));
    }
    let until = match body {
        Some(Json(s)) if (1..=168).contains(&s.hours) => {
            Some(OffsetDateTime::now_utc() + time::Duration::hours(s.hours))
        }
        Some(_) => return Err(ApiError::bad("hours is 1 to 168")),
        None => None,
    };
    app.db.snooze_alarm(&id, until, &who.sub).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::User;

    fn at(s: &str) -> OffsetDateTime {
        parse(s).unwrap()
    }

    fn runtime(id: &str, status: &str) -> InstanceRuntime {
        InstanceRuntime {
            id: id.into(),
            org_id: "org_1".into(),
            status: status.into(),
            delete_attempts: 0,
            last_delete_attempt_at: None,
            deleting_since: None,
            version: None,
            last_seen: Some(at("2026-12-18T09:59:00Z")),
            created_at: at("2026-12-18T08:00:00Z"),
            owner: Some(User {
                id: "usr_1".into(),
                name: "Dana Ruiz".into(),
                login: Some("dana".into()),
                avatar_url: None,
            }),
        }
    }

    fn machine(name: &str, state: &str) -> Machine {
        Machine {
            name: name.into(),
            state: state.into(),
            node: None,
        }
    }

    fn base() -> Seen {
        Seen {
            now: Some(at("2026-12-18T10:00:00Z")),
            orgs: vec![InstanceOrg {
                id: "org_1".into(),
                name: "Acme".into(),
                slug: "acme".into(),
                created_at: at("2026-12-01T00:00:00Z"),
                people: 3,
            }],
            cluster_reachable: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_quiet_fleet_has_no_alarms() {
        let mut s = base();
        s.runtimes = vec![runtime("dp_1", "active")];
        s.cluster.insert(
            "dp_1".into(),
            RuntimeSeen {
                state: Some("running".into()),
                hosts: Some(vec![machine("w1", "running")]),
                ..Default::default()
            },
        );
        s.nodes = vec![NodeSeen {
            name: "n1".into(),
            ready: Some(true),
            memory: Some(50.0),
            disk: Some(20.0),
        }];
        assert_eq!(alarms(&s), vec![]);
    }

    fn deleting(id: &str, since: &str, attempts: i32) -> InstanceRuntime {
        let mut r = runtime(id, "deleting");
        r.deleting_since = Some(at(since));
        r.delete_attempts = attempts;
        r
    }

    fn deleting_alarms(s: &Seen) -> Vec<Alarm> {
        alarms(s)
            .into_iter()
            .filter(|a| a.id.starts_with("runtime-deleting:"))
            .collect()
    }

    #[test]
    fn deleting_alarm_below_and_at_the_try_limit() {
        // Just below 1 hour, even with 5 tries: nothing.
        let mut s = base();
        s.runtimes = vec![deleting("dp_1", "2026-12-18T09:00:01Z", 5)];
        assert!(deleting_alarms(&s).is_empty());
        // At 1 hour but only 4 tries: nothing.
        s.runtimes = vec![deleting("dp_1", "2026-12-18T09:00:00Z", 4)];
        assert!(deleting_alarms(&s).is_empty());
        // At 1 hour with 5 tries: the alarm, since deleting_since.
        s.runtimes = vec![deleting("dp_1", "2026-12-18T09:00:00Z", 5)];
        let a = &deleting_alarms(&s)[0];
        assert_eq!(a.id, "runtime-deleting:dp_1");
        assert_eq!(a.state, "needs");
        assert_eq!(a.title, "A runtime can't be deleted");
        assert_eq!(a.since.as_deref(), Some("2026-12-18T09:00:00Z"));
        assert_eq!(a.org.as_deref(), Some("org_1"));
        assert_eq!(a.runtime.as_deref(), Some("dp_1"));
        assert_eq!(a.place, "Acme · Dana Ruiz's runtime");
        assert_eq!(a.told, None);
        assert_eq!(
            a.note,
            "Quark has tried 5 times and keeps trying. Check the gateway in the cluster. If that Quark Cluster is gone for good, choose \"Remove from Quark Cloud anyway\" on the Fleet page."
        );
        assert!(a.link.is_none());
    }

    #[test]
    fn deleting_alarm_many_tries_within_minutes_raises_nothing() {
        let mut s = base();
        s.runtimes = vec![deleting("dp_1", "2026-12-18T09:59:00Z", 9)];
        assert!(alarms(&s).is_empty());
    }

    #[test]
    fn deleting_alarm_after_six_hours_without_failed_tries() {
        let mut s = base();
        // Just below 6 hours, busy only: nothing.
        s.runtimes = vec![deleting("dp_1", "2026-12-18T04:00:01Z", 0)];
        assert!(deleting_alarms(&s).is_empty());
        // At 6 hours, still no failed try: the busy note.
        s.runtimes = vec![deleting("dp_1", "2026-12-18T04:00:00Z", 0)];
        let a = &deleting_alarms(&s)[0];
        assert_eq!(a.state, "needs");
        assert_eq!(
            a.note,
            "The Quark Cluster has been busy deleting it for 6 hours. Quark keeps asking. Check the gateway in the cluster."
        );
        // The whole hours grow with it: 27 hours here.
        s.runtimes = vec![deleting("dp_1", "2026-12-17T07:00:00Z", 0)];
        let a = &deleting_alarms(&s)[0];
        assert_eq!(
            a.note,
            "The Quark Cluster has been busy deleting it for 27 hours. Quark keeps asking. Check the gateway in the cluster."
        );
        // The singular (one try can only alarm via the six-hour rule),
        // and no other alarm for the same runtime.
        s.runtimes = vec![deleting("dp_1", "2026-12-18T04:00:00Z", 1)];
        s.now = Some(at("2026-12-18T10:00:00Z"));
        let all = alarms(&s);
        assert_eq!(all.len(), 1);
        assert!(all[0]
            .note
            .contains("Quark has tried 1 time and keeps trying. Check the gateway in the cluster. If that Quark Cluster is gone for good, choose \"Remove from Quark Cloud anyway\" on the Fleet page."));
    }

    #[test]
    fn deleting_alarm_needs_a_known_start() {
        let mut s = base();
        let mut r = runtime("dp_1", "deleting");
        r.delete_attempts = 9;
        s.runtimes = vec![r];
        assert!(alarms(&s).is_empty());
    }

    #[test]
    fn node_thresholds() {
        let mut s = base();
        let node = |name: &str, m: f64, d: f64| NodeSeen {
            name: name.into(),
            ready: Some(true),
            memory: Some(m),
            disk: Some(d),
        };
        s.nodes = vec![
            node("a", 79.9, 79.9),
            node("b", 80.0, 85.0),
            node("c", 93.0, 91.0),
        ];
        let got: Vec<(String, String)> = alarms(&s).into_iter().map(|a| (a.id, a.state)).collect();
        assert_eq!(
            got,
            vec![
                ("node-memory:b".into(), "warn".into()),
                ("node-disk:b".into(), "warn".into()),
                ("node-memory:c".into(), "busy".into()),
                ("node-disk:c".into(), "needs".into()),
            ]
        );
    }

    #[test]
    fn a_repair_becomes_the_admins_after_its_deadline() {
        let mut s = base();
        s.runtimes = vec![runtime("dp_1", "active")];
        s.cluster.insert(
            "dp_1".into(),
            RuntimeSeen {
                state: Some("suspended".into()),
                wake_error: Some("no worker has room".into()),
                wake_error_since: Some("2026-12-18T09:50:00Z".into()),
                ..Default::default()
            },
        );
        let a = &alarms(&s)[0];
        assert_eq!(a.id, "runtime-wake:dp_1");
        assert_eq!(a.state, "busy");
        assert_eq!(a.told.as_deref(), Some("owner"));
        assert_eq!(a.escalates_at.as_deref(), Some("2026-12-18T10:05:00Z"));
        assert_eq!(a.place, "Acme · Dana Ruiz's runtime");
        s.now = Some(at("2026-12-18T10:06:00Z"));
        let a = &alarms(&s)[0];
        assert_eq!(a.state, "needs");
        assert_eq!(a.escalates_at, None);
    }

    #[test]
    fn first_seen_carries_the_start_of_a_lasting_alarm() {
        let mut s = base();
        s.unschedulable = 2.0;
        s.first_seen
            .insert("unschedulable:pods".into(), at("2026-12-18T09:40:00Z"));
        let a = &alarms(&s)[0];
        assert_eq!(a.title, "2 pods wait for a node with room");
        assert_eq!(a.state, "needs"); // 20 minutes, over its 10
    }

    #[test]
    fn platform_faults_need_the_admin_at_once() {
        let mut s = base();
        s.runtimes = vec![runtime("dp_1", "active")];
        s.cluster_reachable = false;
        s.metrics_problem = Some("Prometheus timed out".into());
        let ids: Vec<(String, String)> = alarms(&s).into_iter().map(|a| (a.id, a.state)).collect();
        assert_eq!(
            ids,
            vec![
                ("metrics:prometheus".into(), "warn".into()),
                ("cluster:unreachable".into(), "needs".into()),
            ]
        );
    }

    #[test]
    fn metrics_never_set_up_raise_no_alarm() {
        let mut s = base();
        s.metrics_problem = Some("Prometheus is not set up (PROMETHEUS_URL)".into());
        s.metrics_not_set_up = true;
        assert!(alarms(&s).is_empty());
    }

    #[test]
    fn down_worker_hosts_and_silent_runtimes() {
        let mut s = base();
        let mut silent = runtime("dp_2", "active");
        silent.last_seen = Some(at("2026-12-18T09:30:00Z"));
        s.runtimes = vec![runtime("dp_1", "active"), silent];
        s.cluster.insert(
            "dp_1".into(),
            RuntimeSeen {
                state: Some("running".into()),
                hosts: Some(vec![machine("w1", "crashed"), machine("w2", "suspended")]),
                ..Default::default()
            },
        );
        s.cluster.insert(
            "dp_2".into(),
            RuntimeSeen {
                state: Some("running".into()),
                ..Default::default()
            },
        );
        let ids: Vec<String> = alarms(&s).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, vec!["worker-host:dp_1/w1", "runtime-silent:dp_2"]);
    }

    #[test]
    fn atespaces_map_to_runtimes() {
        assert_eq!(runtime_of("dp-01ab").as_deref(), Some("dp_01ab"));
        assert_eq!(runtime_of("u-jane"), None);
    }
}
