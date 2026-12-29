//! Hearing about changes made in a Project's external tracker.
//!
//! - On a Quark Cluster the tracker calls `POST /v1/hooks/issues/{project}`
//!   with a webhook signed by the Project's hook secret (GitHub
//!   `X-Hub-Signature-256`, Jira `X-Hub-Signature`, Linear
//!   `Linear-Signature`, each an HMAC-SHA256 of the body). The path needs no
//!   sign-in; the signature is the check.
//! - Everywhere (a Mac has no public address) a poller reads each external
//!   tracker every few minutes and announces a change when its issues
//!   differ from the last read.
//!
//! Either way Quark forgets its cached listing and emits `beads.changed`
//! (op `tracker`), so clients and the coordinator read the issues again.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use hmac::{Hmac, Mac};
use quark_systems::{ErrorBody, IssueHook, IssueProviderKind, IssueTracking};
use sha2::Sha256;

use super::beads::issues;
use super::{ensure_secrets, ApiError, AppState};
use crate::credentials::PROJECT;
use crate::runtime::DaemonRuntime;

/// The Keychain kind of a Project's webhook secret.
pub const HOOK_SECRET: &str = "issue-hook-secret";

/// Where trackers post. Signed by the Project's hook secret, so it needs
/// no sign-in: every listener lets it through to [`tracker_hook`].
pub const HOOK_PATH: &str = "/v1/hooks/issues/";
/// How often each external tracker is read for changes.
const POLL: Duration = Duration::from_secs(120);
/// Longest wait after failures.
const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

/// The header carrying the signature for `provider`, and its prefix.
fn signature_header(provider: IssueProviderKind) -> Option<(&'static str, &'static str)> {
    match provider {
        IssueProviderKind::Github => Some(("x-hub-signature-256", "sha256=")),
        IssueProviderKind::Jira => Some(("x-hub-signature", "sha256=")),
        IssueProviderKind::Linear => Some(("linear-signature", "")),
        IssueProviderKind::Builtin => None,
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Whether `body` carries a valid signature for `secret`, as `provider`
/// signs its webhooks.
pub fn verify(provider: IssueProviderKind, secret: &str, headers: &HeaderMap, body: &[u8]) -> bool {
    let Some((name, prefix)) = signature_header(provider) else {
        return false;
    };
    let Some(sig) = headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix(prefix))
        .and_then(unhex)
    else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

fn not_here() -> ApiError {
    // One answer for every refusal, so the endpoint tells a caller nothing.
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such hook")
}

/// A webhook from the Project's tracker: something changed there. Signed
/// with the Project's hook secret; needs no sign-in.
#[utoipa::path(
    post,
    path = "/v1/hooks/issues/{project}",
    tag = "beads",
    params(("project" = String, Path, description = "Project id")),
    request_body(content = Vec<u8>, content_type = "application/json", description = "The tracker's own event"),
    responses(
        (status = 204, description = "Heard: clients read the issues again"),
        (status = 404, body = ErrorBody, description = "No hook here, or the signature is not the Project's")
    )
)]
pub async fn tracker_hook(
    State(state): State<AppState>,
    Path(project): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let issues = issues(&state);
    let tracking = issues.tracking(&project);
    if tracking.is_builtin() {
        return Err(not_here());
    }
    let creds = state.accounts.credentials().clone();
    let Some(secret) = creds.project_token(&project, HOOK_SECRET).await else {
        return Err(not_here());
    };
    if !verify(tracking.provider, &secret, &headers, &body) {
        tracing::info!(%project, "refused a tracker webhook with a bad signature");
        return Err(not_here());
    }
    issues.provider(&project).forget();
    announce(&state, &project);
    Ok(StatusCode::NO_CONTENT)
}

/// Make a new webhook secret for the Project's tracker (replacing any
/// earlier one) and say where the tracker should send its webhooks.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/issue-tracking:hook",
    tag = "beads",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = IssueHook),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`builtin`: the Project keeps its issues in Beads")
    )
)]
pub async fn make_hook(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    person: Option<Extension<crate::person::Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Path(id): Path<String>,
) -> Result<Json<IssueHook>, ApiError> {
    ensure_secrets(&rt)?;
    let audit = super::audit::AuditCall::for_request(&state, person, access).await;
    let pid = id.clone();
    super::db(&state, move |s| s.get_project(&pid)).await?;
    let tracking = issues(&state).tracking(&id);
    if tracking.is_builtin() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "builtin",
            "the Project keeps its issues in Beads; webhooks are for an external tracker",
        ));
    }
    let secret = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let action = match state.accounts.credentials().kept(PROJECT, &id, HOOK_SECRET) {
        Ok(Some(_)) => "replaced",
        Ok(None) => "created",
        Err(_) => "set",
    };
    state
        .accounts
        .credentials()
        .set(PROJECT, &id, HOOK_SECRET, &secret)
        .await?;
    audit
        .record_after(
            &state,
            audit.record(
                "project_credential",
                action,
                HOOK_SECRET.to_string(),
                Some(id.clone()),
            ),
        )
        .await;
    let path = format!("/v1/hooks/issues/{id}");
    Ok(Json(IssueHook {
        how: how(&tracking, &path),
        path,
        secret,
    }))
}

fn how(t: &IssueTracking, path: &str) -> String {
    match t.provider {
        IssueProviderKind::Github => format!(
            "In {} › Settings › Webhooks, add a webhook to <this Cluster's address>{path} with content type application/json, this secret, and the Issues, Issue comments and Sub-issues events.",
            t.github.as_ref().map_or("the repository", |g| g.repository.as_str())
        ),
        IssueProviderKind::Jira => format!(
            "In Jira › Settings › System › WebHooks, create a webhook to <this Cluster's address>{path} with this secret, the JQL `project = {}`, and the Issue, Comment and Issue link events.",
            t.jira.as_ref().map_or("?", |j| j.project.as_str())
        ),
        IssueProviderKind::Linear => format!(
            "In Linear › Settings › API › Webhooks, add a webhook to <this Cluster's address>{path} for the {} team with the Issues and Comments resource types, then set its signing secret to this one.",
            t.linear.as_ref().map_or("?", |l| l.team.as_str())
        ),
        IssueProviderKind::Builtin => String::new(),
    }
}

/// Tells clients to read the Project's issues again.
pub(super) fn announce(state: &AppState, project_id: &str) {
    let payload = serde_json::to_value(quark_systems::BeadsChanged {
        project_id: project_id.to_string(),
        issue_id: None,
        op: "tracker".into(),
    })
    .unwrap_or_default();
    if let Err(e) = state.store.emit(
        Some(project_id),
        quark_systems::EventType::BeadsChanged,
        payload,
    ) {
        tracing::warn!(error = %e, "recording a beads.changed event failed");
    }
}

/// What a listing looks like, to tell whether anything changed.
fn fingerprint(list: &[quark_systems::Issue]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for i in list {
        (
            &i.id,
            &i.status,
            &i.updated_at,
            &i.title,
            i.priority,
            &i.blocked_by,
        )
            .hash(&mut h);
    }
    h.finish()
}

/// Reads each external tracker every few minutes and announces changes.
/// The first read of a tracker only remembers it.
pub fn spawn_poller(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // project -> (tracking, fingerprint, failures, next read)
        let mut seen: HashMap<String, (IssueTracking, u64, u32, tokio::time::Instant)> =
            HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(15));
        loop {
            tick.tick().await;
            let now = tokio::time::Instant::now();
            let trackers = match state.store.external_issue_tracking() {
                Ok(t) => t,
                Err(e) => {
                    tracing::debug!(error = %e, "listing external trackers failed");
                    continue;
                }
            };
            seen.retain(|pid, _| trackers.iter().any(|(p, _)| p == pid));
            for (pid, tracking) in trackers {
                if let Some((t, _, _, next)) = seen.get(&pid) {
                    if *t == tracking && now < *next {
                        continue;
                    }
                }
                let issues = issues(&state);
                let provider = issues.provider_for(&pid, &tracking);
                provider.forget();
                match provider.list().await {
                    Ok(list) => {
                        let fp = fingerprint(&list);
                        let changed = matches!(seen.get(&pid), Some((t, old, _, _)) if *t == tracking && *old != fp);
                        seen.insert(pid.clone(), (tracking, fp, 0, now + POLL));
                        if changed {
                            announce(&state, &pid);
                        }
                    }
                    Err(e) => {
                        let (fp, failures) =
                            seen.get(&pid).map_or((0, 0), |(_, fp, f, _)| (*fp, *f));
                        let failures = failures + 1;
                        let wait = (POLL * 2u32.saturating_pow(failures.min(6))).min(MAX_BACKOFF);
                        tracing::info!(project = %pid, error = %e, ?wait, "reading the tracker failed");
                        seen.insert(pid, (tracking, fp, failures, now + wait));
                    }
                }
            }
        }
    })
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(tracker_hook, make_hook),
    components(schemas(quark_systems::IssueHook))
)]
pub(super) struct Api;

pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::post;
    axum::Router::new()
        .route("/v1/hooks/issues/{project}", post(tracker_hook))
        .route("/v1/projects/{id}/issue-tracking:hook", post(make_hook))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn each_tracker_signs_its_own_way() {
        let body = br#"{"action":"opened"}"#;
        let sig = sign("s3cret", body);
        let with = |name: &str, value: String| {
            let mut h = HeaderMap::new();
            h.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
            h
        };
        let gh = with("X-Hub-Signature-256", format!("sha256={sig}"));
        assert!(verify(IssueProviderKind::Github, "s3cret", &gh, body));
        assert!(!verify(IssueProviderKind::Github, "other", &gh, body));
        assert!(!verify(IssueProviderKind::Github, "s3cret", &gh, b"{}"));
        let jira = with("X-Hub-Signature", format!("sha256={sig}"));
        assert!(verify(IssueProviderKind::Jira, "s3cret", &jira, body));
        assert!(!verify(IssueProviderKind::Github, "s3cret", &jira, body));
        let linear = with("Linear-Signature", sig.clone());
        assert!(verify(IssueProviderKind::Linear, "s3cret", &linear, body));
        assert!(!verify(IssueProviderKind::Builtin, "s3cret", &linear, body));
        assert!(!verify(
            IssueProviderKind::Linear,
            "s3cret",
            &with("Linear-Signature", "zz".into()),
            body
        ));
    }
}
