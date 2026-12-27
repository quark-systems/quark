//! Projects' custom secrets: keys a project's tools read from an environment variable, such as `HF_TOKEN`, for services
//! Quark has no connection for. A project keeps them in Quark's project Settings > Secrets; quarkd, in the project's
//! runtime, keeps the list.
//!
//! Quark Cloud keeps no values. A secret at the edge (the default) goes from the runtime's core through here to the Quark
//! Cluster (workspace-gateway project_secrets.go), which seals it with KMS and swaps it into requests from the project's
//! own worker hosts to the hosts the secret allows; its workers hold a stand-in. A secret with the real value in the
//! worker stays in the runtime and only its shape is recorded here.
//!
//! An org admin sets the policy (the console's Connections > Custom secrets): whether projects may keep any, whether the
//! real value is allowed, and which hosts a secret may go to. Quark Cloud checks every secret against it, and pushes it
//! to the Quark Cluster, which applies it at the edge too: off, no worker host's egress carries any secret.
//!
//! Routes:
//!
//! - `GET|PUT /v1/orgs/{org}/secret-policy`: any member reads, admins set.
//! - `GET /v1/data-planes/{dp}/secret-policy`: the core reads its org's.
//! - `PUT|DELETE /v1/data-planes/{dp}/projects/{project}/secrets/{id}`: the core adds, changes or removes one.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use quark_auth::Role;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{core_caller, org_clusters, require_role, session, ApiError, ApiResult, St};
use crate::App;

/// An org's policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub allowed: bool,
    pub value_mode: bool,
    /// `None`: any host. A listed name covers its subdomains; `*.name` only its subdomains.
    pub hosts: Option<Vec<String>>,
    pub blocked: Vec<String>,
}

impl Default for Policy {
    /// Allowed, as environment variables or at the edge, to any host. An admin can allow only the edge.
    fn default() -> Self {
        Self {
            allowed: true,
            value_mode: true,
            hosts: None,
            blocked: vec![],
        }
    }
}

/// Whether `h` is a lowercase DNS name with at least two labels, or one with `*` as its whole leftmost label and at
/// least two after: what the Quark Cluster's edge takes (workspace-gateway hostPattern).
pub fn host_ok(h: &str) -> bool {
    let bare = h.strip_prefix("*.").unwrap_or(h);
    let labels: Vec<&str> = bare.split('.').collect();
    if h.len() > 253 || labels.len() < 2 {
        return false;
    }
    let tld = labels[labels.len() - 1];
    (2..=63).contains(&tld.len())
        && tld.bytes().all(|c| c.is_ascii_lowercase())
        && labels.iter().all(|l| {
            let b = l.as_bytes();
            !b.is_empty()
                && b.len() <= 63
                && b.iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}

/// Whether policy entry `d` covers host pattern `h`: a name covers itself and its subdomains, `*.name` only its
/// subdomains. Keep in step with workspace-gateway's coversHost.
pub fn covers(d: &str, h: &str) -> bool {
    let bare = h.strip_prefix("*.").unwrap_or(h);
    match d.strip_prefix("*.") {
        Some(sub) => h == d || bare.ends_with(&format!(".{sub}")),
        None => bare == d || bare.ends_with(&format!(".{d}")),
    }
}

impl Policy {
    /// Whether a secret may go to `host`.
    pub fn allows(&self, host: &str) -> bool {
        self.allowed
            && !self.blocked.iter().any(|b| covers(b, host))
            && self
                .hosts
                .as_ref()
                .is_none_or(|hs| hs.iter().any(|d| covers(d, host)))
    }

    /// Why a secret in `mode` to `hosts` breaks the policy, or `None`.
    pub fn refuses(&self, mode: &str, hosts: &[String]) -> Option<String> {
        if !self.allowed {
            return Some("your org doesn't allow custom secrets".into());
        }
        if mode == "value" && !self.value_mode {
            return Some("your org allows custom secrets only at the edge, not their real value in the worker".into());
        }
        hosts
            .iter()
            .find(|h| !self.allows(h))
            .map(|h| format!("your org doesn't allow secrets to {h}"))
    }

    /// What the Quark Cluster's edge applies (workspace-gateway secretPolicy).
    fn edge(&self) -> Value {
        json!({"allowed": self.allowed, "hosts": self.hosts, "blocked": self.blocked})
    }
}

async fn policy_of(
    app: &App,
    org: &str,
) -> ApiResult<(Policy, Option<crate::db::SecretPolicyRow>)> {
    let row = app.db.secret_policy(org).await?;
    let p = row
        .as_ref()
        .map(|r| Policy {
            allowed: r.allowed,
            value_mode: r.value_mode,
            hosts: r.hosts.clone(),
            blocked: r.blocked.clone(),
        })
        .unwrap_or_default();
    Ok((p, row))
}

async fn view(app: &App, org: &str) -> ApiResult<Json<Value>> {
    let (p, row) = policy_of(app, org).await?;
    let (secrets, projects, value_secrets) = app.db.project_secret_counts(org).await?;
    Ok(Json(json!({
        "allowed": p.allowed,
        "value_mode": p.value_mode,
        "hosts": p.hosts,
        "blocked": p.blocked,
        "secrets": secrets,
        "projects": projects,
        "value_secrets": value_secrets,
        "set_by": row.as_ref().and_then(|r| r.set_by_name.clone()),
        "set_at": row.as_ref().map(|r| r.set_at.format(&time::format_description::well_known::Rfc3339).unwrap_or_default()),
    })))
}

/// The org's custom secrets policy, with how many secrets its projects keep. Any member.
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
    allowed: bool,
    value_mode: bool,
    hosts: Option<Vec<String>>,
    #[serde(default)]
    blocked: Vec<String>,
}

fn clean(hosts: Vec<String>) -> ApiResult<Vec<String>> {
    if hosts.len() > 256 {
        return Err(ApiError::bad("at most 256 hosts"));
    }
    let mut out: Vec<String> = vec![];
    for h in hosts {
        let h = h.trim().to_ascii_lowercase();
        if !host_ok(&h) {
            return Err(ApiError::bad(format!("{h} is not a host name")));
        }
        if !out.contains(&h) {
            out.push(h);
        }
    }
    Ok(out)
}

/// Sets the org's policy (admins) and applies it at the edge of each of the org's runtimes.
pub async fn set_policy(
    State(app): St,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(b): Json<PolicyBody>,
) -> ApiResult<Json<Value>> {
    let who = session(&app, &headers)?;
    require_role(&app, &org, &who.sub, Role::Admin).await?;
    let p = Policy {
        allowed: b.allowed,
        value_mode: b.value_mode,
        hosts: b.hosts.map(clean).transpose()?,
        blocked: clean(b.blocked)?,
    };
    // Kept here first, so a tighter policy holds for new secrets even if a Quark Cluster can't be reached.
    app.db
        .set_secret_policy(
            &org,
            p.allowed,
            p.value_mode,
            p.hosts.as_deref(),
            &p.blocked,
            &who.sub,
        )
        .await?;
    if let Some(clusters) = &app.clusters {
        for dp in org_clusters(&app, &org).await? {
            push_policy(clusters.as_ref(), &dp, &p).await?;
        }
    }
    view(&app, &org).await
}

async fn push_policy(
    clusters: &dyn crate::clusters::Clusters,
    dp: &str,
    p: &Policy,
) -> ApiResult<()> {
    match clusters
        .secrets(dp, "PUT", "/secret-policy", Some(p.edge()))
        .await
    {
        Ok((200..=299, _)) => Ok(()),
        Ok((status, body)) => Err(cluster_answered(dp, status, &body)),
        Err(e) => {
            tracing::warn!(data_plane = %dp, error = %format!("{e:#}"), "secret policy: the Quark Cluster");
            Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                "the Quark Cluster didn't take the change; try again",
            ))
        }
    }
}

fn cluster_answered(dp: &str, status: u16, body: &Value) -> ApiError {
    let message = body
        .pointer("/error/message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    tracing::warn!(data_plane = %dp, status, message = %message, "project secrets: the Quark Cluster refused");
    if status == 422 {
        return ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", message);
    }
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "cluster_error",
        format!("the Quark Cluster answered {status}: {message}"),
    )
}

/// The core's view of its org's policy: what its projects' secrets may be.
pub async fn core_policy(
    State(app): St,
    headers: HeaderMap,
    Path(dp): Path<String>,
) -> ApiResult<Json<Value>> {
    let d = core_caller(&app, &headers, &dp).await?;
    let (p, _) = policy_of(&app, &d.org_id).await?;
    Ok(Json(json!({
        "allowed": p.allowed,
        "value_mode": p.value_mode,
        "hosts": p.hosts,
        "blocked": p.blocked,
        // Whether this runtime's secrets can be kept at the edge.
        "edge": d.region == "cluster" && app.clusters.is_some(),
    })))
}

/// quarkd's project id.
pub(crate) fn project_ok(p: &str) -> bool {
    let b = p.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

/// quarkd's secret id: `sec_` and 6-40 lowercase letters or digits.
fn secret_ok(s: &str) -> bool {
    s.strip_prefix("sec_").is_some_and(|r| {
        (6..=40).contains(&r.len())
            && r.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

#[derive(Deserialize)]
pub struct SecretBody {
    mode: String,
    hosts: Vec<String>,
    #[serde(default)]
    header: String,
    #[serde(default)]
    prefix: String,
    /// An edge secret's value: new, or replaced. Never for the real-value mode.
    value: Option<String>,
}

/// The core adds or changes a project's secret. At the edge, the value goes on to the Quark Cluster; with the real
/// value, only its shape is recorded, and a value is refused.
pub async fn core_put_secret(
    State(app): St,
    headers: HeaderMap,
    Path((dp, project, id)): Path<(String, String, String)>,
    Json(b): Json<SecretBody>,
) -> ApiResult<StatusCode> {
    let d = core_caller(&app, &headers, &dp).await?;
    if !project_ok(&project) || !secret_ok(&id) {
        return Err(ApiError::bad("not a project or secret id"));
    }
    if b.mode != "edge" && b.mode != "value" {
        return Err(ApiError::bad("mode must be edge or value"));
    }
    // At the edge a secret goes only to its hosts; a real value goes wherever the tool sends it, so hosts are optional.
    if (b.mode == "edge" && b.hosts.is_empty()) || b.hosts.len() > 16 {
        return Err(ApiError::bad("a secret at the edge needs 1 to 16 hosts"));
    }
    let hosts = clean(b.hosts)?;
    let (p, _) = policy_of(&app, &d.org_id).await?;
    if let Some(why) = p.refuses(&b.mode, &hosts) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "policy", why));
    }
    if b.mode == "value" {
        if b.value.is_some() {
            return Err(ApiError::bad("a real-value secret stays in its runtime"));
        }
    } else {
        let clusters = match (&app.clusters, d.region.as_str()) {
            (Some(c), "cluster") => c,
            _ => return Err(ApiError::not_found("an edge on this data plane")),
        };
        // The edge applies the policy too, so it gets the newest before the secret.
        push_policy(clusters.as_ref(), &d.id, &p).await?;
        let mut body = json!({"hosts": hosts, "header": b.header, "prefix": b.prefix});
        if let Some(v) = b.value {
            body["value"] = json!(v);
        }
        let path = format!("/projects/{project}/secrets/{id}");
        match clusters.secrets(&d.id, "PUT", &path, Some(body)).await {
            Ok((200..=299, _)) => {}
            Ok((status, body)) => return Err(cluster_answered(&d.id, status, &body)),
            Err(e) => {
                tracing::warn!(data_plane = %d.id, error = %format!("{e:#}"), "project secret: the Quark Cluster");
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "unavailable",
                    "the Quark Cluster didn't take the secret; try again",
                ));
            }
        }
    }
    app.db
        .put_project_secret(&d.id, &project, &id, &b.mode, &hosts)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The core removes a project's secret: from the edge (a real-value one was never there) and from the record.
pub async fn core_remove_secret(
    State(app): St,
    headers: HeaderMap,
    Path((dp, project, id)): Path<(String, String, String)>,
) -> ApiResult<StatusCode> {
    let d = core_caller(&app, &headers, &dp).await?;
    if !project_ok(&project) || !secret_ok(&id) {
        return Err(ApiError::bad("not a project or secret id"));
    }
    if let (Some(clusters), "cluster") = (&app.clusters, d.region.as_str()) {
        let path = format!("/projects/{project}/secrets/{id}");
        match clusters.secrets(&d.id, "DELETE", &path, None).await {
            Ok((200..=299 | 404, _)) => {}
            Ok((status, body)) => return Err(cluster_answered(&d.id, status, &body)),
            Err(e) => {
                tracing::warn!(data_plane = %d.id, error = %format!("{e:#}"), "project secret: the Quark Cluster");
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "unavailable",
                    "the Quark Cluster didn't remove the secret; try again",
                ));
            }
        }
    }
    app.db.remove_project_secret(&d.id, &project, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(h: &[&str]) -> Vec<String> {
        h.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn host_names() {
        for (h, ok) in [
            ("huggingface.co", true),
            ("*.huggingface.co", true),
            ("api.groq.com", true),
            ("*", false),
            ("*.co", false),
            ("localhost", false),
            ("HuggingFace.co", false),
            ("a..co", false),
            ("-a.co", false),
            ("a.c0", false),
            ("api.*.co", false),
        ] {
            assert_eq!(host_ok(h), ok, "{h}");
        }
    }

    #[test]
    fn the_policy_decides_each_host_and_mode() {
        let any = Policy::default();
        assert_eq!(any.refuses("edge", &hosts(&["huggingface.co"])), None);
        assert_eq!(any.refuses("value", &hosts(&[])), None);
        let edge_only = Policy {
            value_mode: false,
            ..Policy::default()
        };
        assert!(edge_only.refuses("value", &hosts(&[])).is_some());
        let off = Policy {
            allowed: false,
            ..Policy::default()
        };
        assert!(off.refuses("edge", &hosts(&["huggingface.co"])).is_some());
        let listed = Policy {
            hosts: Some(hosts(&["huggingface.co", "*.groq.com"])),
            blocked: hosts(&["cdn.huggingface.co"]),
            value_mode: true,
            ..Policy::default()
        };
        for (h, ok) in [
            ("huggingface.co", true),
            ("*.huggingface.co", true),
            ("api.huggingface.co", true),
            ("cdn.huggingface.co", false),
            ("x.cdn.huggingface.co", false),
            ("api.groq.com", true),
            ("groq.com", false),
            ("face.co", false),
            ("evilhuggingface.co", false),
        ] {
            assert_eq!(listed.allows(h), ok, "{h}");
        }
        assert_eq!(listed.refuses("value", &hosts(&["api.groq.com"])), None);
        let none = Policy {
            hosts: Some(vec![]),
            ..Policy::default()
        };
        assert!(!none.allows("huggingface.co"));
    }

    #[test]
    fn ids() {
        assert!(project_ok("prj_01a0fe6f61ca72a5803eeb6b29a2b60a"));
        assert!(!project_ok("../x"));
        assert!(!project_ok(""));
        assert!(secret_ok("sec_hf0001"));
        assert!(!secret_ok("sec_HF0001"));
        assert!(!secret_ok("sec_a"));
    }
}
