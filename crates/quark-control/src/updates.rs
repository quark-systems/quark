//! How an org's runtimes move to a new Quark Cloud release. A new release (src/releases.rs) brings new runtime images,
//! but a runtime moves to them only when it is upgraded: the Quark Cluster suspends it (a snapshot first), repoints
//! it and it cold-boots on its next use with its files kept. An org admin picks who does that:
//!
//! - `manual`: someone presses Upgrade on the console's Updates page (the default);
//! - `asleep`: Quark Cloud upgrades a runtime while it sleeps, so it wakes on the new release and nothing running is
//!   stopped;
//! - `weekly`: Quark Cloud upgrades every runtime in a weekly window (a day and an hour, UTC), asleep or not.
//!
//! A sweep every few minutes ([`spawn`]) does the automatic ones.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use quark_auth::Role;
use serde::Deserialize;
use serde_json::{json, Value};
use time::OffsetDateTime;

use crate::api::{require_role, session, ApiError, ApiResult, St};
use crate::clusters::{ClusterAction, ClusterState, Clusters};
use crate::App;

pub const MODES: &[&str] = &["manual", "asleep", "weekly"];
/// How long the weekly window lasts.
pub const WINDOW_HOURS: i64 = 2;
/// How often the sweep looks.
const EVERY: Duration = Duration::from_secs(5 * 60);
/// How long the sweep leaves a runtime alone after trying to upgrade it.
const RETRY_AFTER: time::Duration = time::Duration::minutes(30);

/// An org's policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub mode: String,
    /// 0 = Sunday, UTC.
    pub day: i16,
    /// 0-23, UTC.
    pub hour: i16,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: "manual".into(),
            day: 0,
            hour: 3,
        }
    }
}

impl Policy {
    /// Whether `now` is in the weekly window.
    pub fn in_window(&self, now: OffsetDateTime) -> bool {
        let now = now.to_offset(time::UtcOffset::UTC);
        let week = 7 * 24;
        let at = now.weekday().number_days_from_sunday() as i64 * 24 + now.hour() as i64;
        let start = self.day as i64 * 24 + self.hour as i64;
        (at - start).rem_euclid(week) < WINDOW_HOURS
    }

    /// Whether Quark Cloud upgrades a runtime in `state` now.
    pub fn due(&self, state: &ClusterState, now: OffsetDateTime) -> bool {
        if state.current != Some(false) {
            return false; // on the newest image, or it can't be told
        }
        match self.mode.as_str() {
            "asleep" => state.state == "suspended",
            "weekly" => self.in_window(now),
            _ => false,
        }
    }
}

/// Upgrades those of `runtimes` that `policy` says are due, and returns them. `tried` remembers when each was last
/// tried, so one that keeps failing is tried again only after a while.
pub async fn sweep_org(
    clusters: &dyn Clusters,
    policy: &Policy,
    runtimes: &[String],
    now: OffsetDateTime,
    tried: &mut HashMap<String, OffsetDateTime>,
) -> Vec<String> {
    let mut upgraded = vec![];
    for dp in runtimes {
        if tried.get(dp).is_some_and(|t| now - *t < RETRY_AFTER) {
            continue;
        }
        let state = match clusters.state(dp).await {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(data_plane = %dp, error = %format!("{e:#}"), "update sweep: runtime state");
                continue;
            }
        };
        if !policy.due(&state, now) {
            continue;
        }
        tried.insert(dp.clone(), now);
        match clusters.act(dp, ClusterAction::Upgrade).await {
            Ok(()) => {
                tracing::info!(data_plane = %dp, mode = %policy.mode, "upgraded the runtime to the newest release");
                upgraded.push(dp.clone());
            }
            Err(e) => {
                tracing::warn!(data_plane = %dp, error = %format!("{e:#}"), "update sweep: upgrade failed")
            }
        }
    }
    upgraded
}

/// One sweep over every org with automatic updates.
pub async fn sweep(
    app: &App,
    now: OffsetDateTime,
    tried: &mut HashMap<String, OffsetDateTime>,
) -> anyhow::Result<()> {
    let Some(clusters) = app.clusters.clone() else {
        return Ok(());
    };
    for p in app.db.automatic_update_policies().await? {
        let runtimes: Vec<String> = app
            .db
            .data_planes_of(&p.org_id)
            .await?
            .into_iter()
            .filter(|d| d.status == "active" && d.region == "cluster")
            .map(|d| d.id)
            .collect();
        let policy = Policy {
            mode: p.mode,
            day: p.day,
            hour: p.hour,
        };
        sweep_org(clusters.as_ref(), &policy, &runtimes, now, tried).await;
    }
    Ok(())
}

/// Starts the sweep, when this Quark Cloud runs its runtimes on a Quark Cluster.
pub fn spawn(app: Arc<App>) {
    if app.clusters.is_none() {
        return;
    }
    tokio::spawn(async move {
        let mut tried = HashMap::new();
        loop {
            tokio::time::sleep(EVERY).await;
            if let Err(e) = sweep(&app, OffsetDateTime::now_utc(), &mut tried).await {
                tracing::warn!(error = %format!("{e:#}"), "update sweep");
            }
        }
    });
}

async fn view(app: &App, org: &str) -> ApiResult<Json<Value>> {
    let stored = app.db.update_policy(org).await?;
    let p = stored
        .as_ref()
        .map(|s| Policy {
            mode: s.mode.clone(),
            day: s.day,
            hour: s.hour,
        })
        .unwrap_or_default();
    let rfc = |t: OffsetDateTime| {
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    };
    Ok(Json(json!({
        "mode": p.mode,
        "day": p.day,
        "hour": p.hour,
        "window_hours": WINDOW_HOURS,
        // Runtimes on a Quark Cluster: without one there is nothing to upgrade.
        "available": app.clusters.is_some(),
        "set_by": stored.as_ref().and_then(|s| s.set_by_name.clone().or(s.set_by.clone())),
        "set_at": stored.as_ref().map(|s| rfc(s.set_at)),
    })))
}

/// The org's update policy. Any member.
pub async fn get_policy(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Viewer).await?;
    view(&app, &org).await
}

#[derive(Deserialize)]
pub struct PolicyBody {
    mode: String,
    #[serde(default)]
    day: Option<i16>,
    #[serde(default)]
    hour: Option<i16>,
}

/// Sets the org's update policy. Admin.
pub async fn set_policy(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(b): Json<PolicyBody>,
) -> ApiResult<Json<Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    if !MODES.contains(&b.mode.as_str()) {
        return Err(ApiError::bad("mode must be manual, asleep or weekly"));
    }
    let was = app.db.update_policy(&org).await?;
    let day = b.day.or(was.as_ref().map(|w| w.day)).unwrap_or(0);
    let hour = b.hour.or(was.as_ref().map(|w| w.hour)).unwrap_or(3);
    if !(0..=6).contains(&day) || !(0..=23).contains(&hour) {
        return Err(ApiError::bad(
            "day must be 0-6 (Sunday first) and hour 0-23, UTC",
        ));
    }
    app.db
        .set_update_policy(&org, &b.mode, day, hour, &who.sub)
        .await?;
    view(&app, &org).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn at(t: &str) -> OffsetDateTime {
        OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).unwrap()
    }

    fn state(state: &str, current: Option<bool>) -> ClusterState {
        ClusterState {
            state: state.into(),
            current,
            wake_error: None,
            wake_error_since: None,
            node: None,
            memory: None,
        }
    }

    fn policy(mode: &str, day: i16, hour: i16) -> Policy {
        Policy {
            mode: mode.into(),
            day,
            hour,
        }
    }

    #[test]
    fn the_weekly_window_is_two_hours_from_its_start_and_wraps_the_week() {
        // 2026-12-20 is a Sunday.
        let sat_late = policy("weekly", 6, 23);
        assert!(sat_late.in_window(at("2026-12-19T23:30:00Z")));
        assert!(sat_late.in_window(at("2026-12-20T00:59:00Z")));
        assert!(!sat_late.in_window(at("2026-12-20T01:00:00Z")));
        let sun3 = policy("weekly", 0, 3);
        assert!(!sun3.in_window(at("2026-12-20T02:59:00Z")));
        assert!(sun3.in_window(at("2026-12-20T03:00:00Z")));
        assert!(!sun3.in_window(at("2026-12-21T03:00:00Z")));
        // Another offset is the same instant.
        assert!(sun3.in_window(at("2026-12-19T19:30:00-08:00")));
    }

    #[test]
    fn only_a_runtime_behind_is_due_asleep_when_it_sleeps_weekly_in_the_window() {
        let now = at("2026-12-17T12:00:00Z"); // a Thursday
        let behind_asleep = state("suspended", Some(false));
        let behind_awake = state("running", Some(false));
        assert!(!policy("manual", 0, 0).due(&behind_asleep, now));
        assert!(policy("asleep", 0, 0).due(&behind_asleep, now));
        assert!(!policy("asleep", 0, 0).due(&behind_awake, now));
        assert!(!policy("asleep", 0, 0).due(&state("suspended", Some(true)), now));
        assert!(!policy("asleep", 0, 0).due(&state("suspended", None), now));
        assert!(policy("weekly", 4, 11).due(&behind_awake, now));
        assert!(policy("weekly", 4, 12).due(&behind_asleep, now));
        assert!(!policy("weekly", 4, 13).due(&behind_awake, now));
        assert!(!policy("weekly", 4, 11).due(&state("running", Some(true)), now));
    }

    #[derive(Default)]
    struct Fake {
        states: HashMap<String, ClusterState>,
        fail: Vec<String>,
        upgraded: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl Clusters for Fake {
        async fn provision(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn delete(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn is_cluster(&self, _: &str) -> bool {
            false
        }
        fn github_at_egress(&self) -> bool {
            false
        }
        async fn set_org_agent(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
            _: &[String],
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn state(&self, dp: &str) -> anyhow::Result<Option<ClusterState>> {
            Ok(self.states.get(dp).cloned())
        }
        async fn act(&self, dp: &str, action: ClusterAction) -> anyhow::Result<()> {
            assert_eq!(action, ClusterAction::Upgrade);
            self.upgraded.lock().unwrap().push(dp.into());
            if self.fail.iter().any(|f| f == dp) {
                anyhow::bail!("the Quark Cluster answered 502");
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_sweep_upgrades_sleeping_runtimes_behind_and_waits_before_retrying_a_failure() {
        let mut fake = Fake::default();
        fake.states
            .insert("dp_a".into(), state("suspended", Some(false)));
        fake.states
            .insert("dp_b".into(), state("running", Some(false)));
        fake.states
            .insert("dp_c".into(), state("suspended", Some(true)));
        fake.states
            .insert("dp_d".into(), state("suspended", Some(false)));
        fake.fail.push("dp_d".into());
        let all: Vec<String> = ["dp_a", "dp_b", "dp_c", "dp_d", "dp_gone"]
            .map(String::from)
            .into();
        let mut tried = HashMap::new();
        let now = at("2026-12-17T12:00:00Z");
        let up = sweep_org(&fake, &policy("asleep", 0, 3), &all, now, &mut tried).await;
        assert_eq!(up, vec!["dp_a".to_string()]);
        assert_eq!(*fake.upgraded.lock().unwrap(), vec!["dp_a", "dp_d"]);
        // Ten minutes on, the failed one is left alone; forty minutes on, it is tried again.
        fake.upgraded.lock().unwrap().clear();
        sweep_org(
            &fake,
            &policy("asleep", 0, 3),
            &all,
            now + time::Duration::minutes(10),
            &mut tried,
        )
        .await;
        assert!(fake.upgraded.lock().unwrap().is_empty());
        sweep_org(
            &fake,
            &policy("asleep", 0, 3),
            &all,
            now + time::Duration::minutes(40),
            &mut tried,
        )
        .await;
        assert_eq!(*fake.upgraded.lock().unwrap(), vec!["dp_a", "dp_d"]);
    }
}
