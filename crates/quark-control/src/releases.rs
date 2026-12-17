//! Quark Cloud releases. Every deploy that changes what runs is a release with a dated id (`2026.12.17.1`), the
//! build and commit it runs, the pull requests merged since the one before and its images. The deploy
//! (deploy/k8s/scripts/eks.py) hands quark-control its release in `QUARK_CONTROL_RELEASE`; quark-control records it
//! when it starts and serves the history at `GET /v1/releases`, so admins and members see what changed and when.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use crate::api::{session, ApiResult, St};

/// One pull request in a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// Its number, when the commit names one (`… (#585)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u32>,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// `2026.12.17.1`: the UTC date it was deployed, then a counter.
    pub id: String,
    /// The build it runs (crates/quark-build): `0.5.0+51.gdefcd16d17d2`.
    pub version: String,
    /// The full commit hash it was built from.
    pub commit: String,
    /// The release it replaced.
    #[serde(default)]
    pub previous: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub deployed_at: OffsetDateTime,
    #[serde(default)]
    pub deployed_by: Option<String>,
    /// Built from a commit not on main.
    #[serde(default)]
    pub hotfix: bool,
    /// Pull requests merged since `previous`, newest first.
    #[serde(default)]
    pub changes: Vec<Change>,
    /// Image references by repository, pinned by digest.
    #[serde(default)]
    pub images: BTreeMap<String, String>,
}

static CURRENT: OnceLock<Release> = OnceLock::new();

/// The release this quark-control runs, from `QUARK_CONTROL_RELEASE`; `None` for a deploy that names none (kind,
/// or a Quark Cloud deployed before releases).
pub fn current() -> Option<&'static Release> {
    CURRENT.get()
}

/// Reads `QUARK_CONTROL_RELEASE` (a release as JSON; empty: none) and remembers it as the current release.
pub fn set_current(raw: Option<&str>) -> anyhow::Result<Option<&'static Release>> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let r: Release =
        serde_json::from_str(raw).map_err(|e| anyhow::anyhow!("QUARK_CONTROL_RELEASE: {e}"))?;
    Ok(Some(CURRENT.get_or_init(|| r)))
}

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /v1/releases`: the current release and the history, newest first, for anyone signed in.
pub async fn list(
    State(app): St,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    session(&app, &headers)?;
    let releases = app.db.releases(q.limit.unwrap_or(50).clamp(1, 200)).await?;
    Ok(Json(json!({"current": current(), "releases": releases})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_eks_py_writes() {
        let r: Release = serde_json::from_str(
            r#"{"id":"2026.12.17.1","version":"0.5.0+51.gdefcd16d17d2","commit":"defcd16d17d2","previous":null,
                "deployed_at":"2026-12-17T17:00:00Z","deployed_by":"Matt","hotfix":false,
                "changes":[{"pr":585,"title":"AWS region"},{"title":"Direct commit"}],
                "images":{"quark-cloud/quark-control":"r/q@sha256:1"}}"#,
        )
        .unwrap();
        assert_eq!(r.changes[0].pr, Some(585));
        assert_eq!(r.changes[1].pr, None);
        assert_eq!(
            serde_json::to_value(&r).unwrap()["deployed_at"],
            "2026-12-17T17:00:00Z"
        );
    }
}
