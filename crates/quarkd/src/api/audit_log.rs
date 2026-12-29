//! Reading the audit log and setting how long it is kept.
//!
//! Administrators only: `remote_core::action_for` gives every
//! method under `/v1/audit-log` `Action::Admin`, and the hosted
//! listener that checks nobody refuses the route in `hosted_auth`.
//! Reading is a `POST` with a JSON body, not a `GET` with query
//! parameters: a person filter can be an e-mail address, and
//! addresses in a request line end up in access logs. Entries
//! never leave through events, activity, exports, side chats,
//! log lines or telemetry; this is the only read path. Values
//! from the body go into no log line and no logged error text:
//! validation errors name the field only, never its value.

use axum::extract::{Extension, State};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_systems::ErrorBody;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{db, ApiError, AppState};
use crate::person::Person;
use crate::store::{AuditLogEntry, AuditLogQuery, AuditPerson, AuditPruneMark, TiePerson};

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;

/// One person in an audit entry. `proven` is false for a person
/// with proof `declared` (not confirmed) and for anyone without a
/// proof; `proof` always says which it is.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PersonDto {
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub proof: Option<String>,
    pub proven: bool,
}

fn person_dto(p: &AuditPerson) -> PersonDto {
    PersonDto {
        issuer: p.issuer.clone(),
        subject: p.subject.clone(),
        name: p.name.clone(),
        email: p.email.clone(),
        proven: matches!(p.proof.as_deref(), Some("oidc" | "quark_cloud" | "gateway")),
        proof: p.proof.clone(),
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct TieDto {
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub proof: Option<String>,
}

fn tie_dto(t: &TiePerson) -> TieDto {
    TieDto {
        issuer: t.issuer.clone(),
        subject: t.subject.clone(),
        proof: t.proof.clone(),
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ActorDto {
    pub kind: String,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub proof: Option<String>,
    pub proven: bool,
    pub device_id: Option<String>,
    pub id: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AccountableDto {
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub proof: Option<String>,
    pub proven: bool,
    pub source: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AuditEntryDto {
    pub seq: i64,
    pub id: String,
    pub format_version: i64,
    /// True when the row's format is newer than this build knows:
    /// the common fields below are as stored, nothing is guessed.
    pub unknown_format: bool,
    pub ts: String,
    pub project_id: Option<String>,
    pub action: String,
    pub result: String,
    pub target_kind: String,
    pub target_id: String,
    pub actor: ActorDto,
    pub accountable: AccountableDto,
    pub before: Option<TieDto>,
    pub after: Option<TieDto>,
    pub count: Option<i64>,
}

fn entry_dto(e: &AuditLogEntry) -> AuditEntryDto {
    let actor = person_dto(&e.actor);
    let accountable = person_dto(&e.accountable);
    AuditEntryDto {
        seq: e.seq,
        id: e.id.clone(),
        format_version: e.format_version,
        unknown_format: e.unknown_format,
        ts: e.ts.clone(),
        project_id: e.project_id.clone(),
        action: e.action.clone(),
        result: e.result.clone(),
        target_kind: e.target_kind.clone(),
        target_id: e.target_id.clone(),
        actor: ActorDto {
            kind: e.actor_kind.clone(),
            issuer: actor.issuer,
            subject: actor.subject,
            name: actor.name,
            email: actor.email,
            proof: actor.proof,
            proven: actor.proven,
            device_id: e.actor_device_id.clone(),
            id: e.actor_id.clone(),
        },
        accountable: AccountableDto {
            issuer: accountable.issuer,
            subject: accountable.subject,
            name: accountable.name,
            email: accountable.email,
            proof: accountable.proof,
            proven: accountable.proven,
            source: e.accountable_source.clone(),
        },
        before: e.before.as_ref().map(tie_dto),
        after: e.after.as_ref().map(tie_dto),
        count: e.count,
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct PruneDto {
    /// Highest `seq` deleted by age.
    pub max_deleted_seq: i64,
    /// Time of the newest entry deleted by age.
    pub latest_deleted_ts: String,
    pub total_deleted: i64,
    pub pruned_at: String,
}

fn prune_dto(m: &AuditPruneMark) -> PruneDto {
    PruneDto {
        max_deleted_seq: m.max_deleted_seq,
        latest_deleted_ts: m.latest_deleted_ts.clone(),
        total_deleted: m.total_deleted,
        pruned_at: m.pruned_at.clone(),
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AuditListResponse {
    pub entries: Vec<AuditEntryDto>,
    pub has_more: bool,
    /// Last `seq` returned, when `has_more`: page on with `before`
    /// (newest first) or `after` (oldest first).
    pub next_cursor: Option<i64>,
    /// What deletion by age has removed, or null if nothing ever
    /// was. A hole in `seq` at or below `max_deleted_seq` is
    /// explained by deletion; one above it is not.
    pub pruned: Option<PruneDto>,
    /// Current retention: days, or null for keep everything.
    pub retention_days: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AuditSettingsResponse {
    /// Days kept, or null for keep everything.
    pub retention_days: Option<i64>,
}

fn no_store<T: Serialize>(body: T) -> Response {
    let mut res = Json(body).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn parse_ts(v: &str, name: &str) -> Result<OffsetDateTime, ApiError> {
    OffsetDateTime::parse(v, &time::format_description::well_known::Rfc3339)
        .map_err(|_| ApiError::invalid(format!("{name} is not an RFC 3339 time")))
}

fn check_seq(v: i64, name: &str) -> Result<i64, ApiError> {
    if v >= 1 {
        Ok(v)
    } else {
        Err(ApiError::invalid(format!("{name} must be a positive seq")))
    }
}

fn valid_action(v: &str) -> bool {
    !v.is_empty()
        && v.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        })
}

/// Search body for `POST /v1/audit-log/search`. Unknown fields
/// are refused, so a misspelled filter cannot silently search
/// everything. An empty object gives the newest page.
#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AuditSearchBody {
    /// `newest` (default) or `oldest`.
    pub order: Option<String>,
    /// Only entries with `seq` below this one.
    pub before: Option<i64>,
    /// Only entries with `seq` above this one.
    pub after: Option<i64>,
    /// Page size: default 50, at most 200.
    pub limit: Option<usize>,
    pub project_id: Option<String>,
    /// Exact action (`secret.create`) or a domain (`secret.`).
    pub action: Option<String>,
    /// `done`, `failed`, `refused` or `requested`.
    pub result: Option<String>,
    pub target_kind: Option<String>,
    pub target_id: Option<String>,
    /// A person, as actor or accountable: `issuer` and `subject`
    /// together.
    pub issuer: Option<String>,
    pub subject: Option<String>,
    /// RFC 3339 time range, compared as times: `from` inclusive,
    /// `to` exclusive.
    pub from: Option<String>,
    pub to: Option<String>,
}

impl AuditSearchBody {
    fn into_store(self) -> Result<AuditLogQuery, ApiError> {
        let oldest_first = match self.order.as_deref() {
            None | Some("newest") => false,
            Some("oldest") => true,
            Some(_) => {
                return Err(ApiError::invalid("order must be newest or oldest"));
            }
        };
        let limit = match self.limit {
            None => DEFAULT_LIMIT,
            Some(0) => return Err(ApiError::invalid("limit must be a positive number")),
            Some(n) => n.min(MAX_LIMIT),
        };
        let before = self.before.map(|v| check_seq(v, "before")).transpose()?;
        let after = self.after.map(|v| check_seq(v, "after")).transpose()?;
        let action = match &self.action {
            Some(a) => {
                // One name (`secret.create`), or one domain with
                // exactly one dot at the end (`secret.`).
                let ok = if a.ends_with('.') {
                    !a.ends_with("..") && valid_action(&a[..a.len() - 1])
                } else {
                    valid_action(a)
                };
                if !ok {
                    return Err(ApiError::invalid(
                        "action must be a name or a domain such as secret.",
                    ));
                }
                Some(a.clone())
            }
            None => None,
        };
        if let Some(r) = &self.result {
            if !matches!(r.as_str(), "done" | "failed" | "refused" | "requested") {
                return Err(ApiError::invalid(
                    "result must be done, failed, refused or requested",
                ));
            }
        }
        if self.issuer.is_some() != self.subject.is_some() {
            return Err(ApiError::invalid(
                "issuer and subject go together: name a person by both",
            ));
        }
        let from = match &self.from {
            Some(v) => Some(parse_ts(v, "from")?),
            None => None,
        };
        let to = match &self.to {
            Some(v) => Some(parse_ts(v, "to")?),
            None => None,
        };
        if let (Some(from), Some(to)) = (from, to) {
            if to <= from {
                return Err(ApiError::invalid("to must be later than from"));
            }
        }
        Ok(AuditLogQuery {
            oldest_first,
            before,
            after,
            limit,
            project_id: self.project_id,
            action,
            result: self.result,
            target_kind: self.target_kind,
            target_id: self.target_id,
            issuer: self.issuer,
            subject: self.subject,
            from,
            to,
        })
    }
}

/// Audit entries, newest first by default. Administrators only.
/// A `POST` with a JSON body, so person filters (which can be
/// e-mail addresses) never appear in a request line or access
/// log; an empty object gives the newest page.
#[utoipa::path(
    post,
    path = "/v1/audit-log/search",
    tag = "daemon",
    request_body = AuditSearchBody,
    responses(
        (status = 200, body = AuditListResponse),
        (status = 400, body = ErrorBody)
    )
)]
pub async fn search(
    State(state): State<AppState>,
    body: Result<Json<AuditSearchBody>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, ApiError> {
    // A malformed or unknown-field body is a 400, not the
    // extractor's 422; the error names no value from the body.
    let Json(q) = body.map_err(|_| ApiError::invalid("search body is malformed"))?;
    let query = q.into_store()?;
    let (page, retention_days, pruned) = db(&state, move |s| {
        let page = s.list_audit_log(&query)?;
        let retention_days = s.audit_retention_raw()?;
        let pruned = s.audit_prune_mark()?;
        Ok((page, retention_days, pruned))
    })
    .await?;
    Ok(no_store(AuditListResponse {
        entries: page.entries.iter().map(entry_dto).collect(),
        has_more: page.has_more,
        next_cursor: page.next_cursor,
        pruned: pruned.as_ref().map(prune_dto),
        retention_days,
    }))
}

/// The retention period: days, or null for keep everything.
/// Administrators only.
#[utoipa::path(
    get,
    path = "/v1/audit-log/settings",
    tag = "daemon",
    responses(
        (status = 200, body = AuditSettingsResponse),
        (status = 400, body = ErrorBody)
    )
)]
pub async fn get_settings(State(state): State<AppState>) -> Result<Response, ApiError> {
    let retention = db(&state, |s| s.audit_retention()).await?;
    Ok(no_store(AuditSettingsResponse {
        retention_days: retention.as_days(),
    }))
}

/// Set the retention period. The change is recorded in the audit
/// log in the same transaction. Administrators only.
#[utoipa::path(
    put,
    path = "/v1/audit-log/settings",
    tag = "daemon",
    request_body = AuditSettingsResponse,
    responses(
        (status = 200, body = AuditSettingsResponse),
        (status = 400, body = ErrorBody)
    )
)]
pub async fn put_settings(
    State(state): State<AppState>,
    person: Option<Extension<Person>>,
    access: Option<Extension<crate::pairing::Access>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Response, ApiError> {
    let new = match body {
        serde_json::Value::Object(map) if map.len() == 1 => match map.get("retention_days") {
            Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Number(n)) => Some(
                n.as_i64()
                    .ok_or_else(|| ApiError::invalid("retention_days must be a whole number"))?,
            ),
            _ => {
                return Err(ApiError::invalid(
                    "retention_days must be a whole number of days or null",
                ));
            }
        },
        _ => {
            return Err(ApiError::invalid(
                "body must be {\"retention_days\": <days or null>}",
            ));
        }
    };
    let person = person.map(|Extension(p)| p);
    let access = access.map(|Extension(a)| a);
    // The declared person, when this Quark has one and the request
    // carried no person: resolved before the transaction, which
    // cannot call back into the store. `local_person()` returns
    // `None` where a gate verifies people.
    let declared = if person.is_none() {
        db(&state, |s| s.local_person()).await.unwrap_or(None)
    } else {
        None
    };
    let retention = db(&state, move |s| {
        s.change_audit_retention(new, |old, new| {
            let fmt = |d: Option<i64>| d.map_or_else(|| "keep_all".to_string(), |d| d.to_string());
            let mut entry = crate::store::AuditEntry::new(
                "audit_log.change_retention",
                "audit_log",
                format!("retention:{}->{}", fmt(old), fmt(new)),
            )
            .with_result(crate::store::AuditResult::Done);
            let actor = person.clone().or_else(|| declared.clone());
            match actor {
                Some(person) => {
                    let device = access.as_ref().map(|a| a.device.clone());
                    entry = entry.by_person(person.clone(), device);
                    if person.is_proven() {
                        entry = entry.asked_by(person);
                    } else {
                        // No project, so the writer's fallback is
                        // the declared person on the entry.
                        entry.declared = Some(person);
                    }
                }
                None => match &access {
                    Some(a) => {
                        entry = entry.by_device(a.device.clone());
                    }
                    None => {
                        entry.actor_kind = crate::store::AuditActorKind::Unknown;
                    }
                },
            }
            entry
        })
    })
    .await?;
    Ok(no_store(AuditSettingsResponse {
        retention_days: retention.as_days(),
    }))
}

/// This module's endpoints.
#[derive(utoipa::OpenApi)]
#[openapi(paths(search, get_settings, put_settings))]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/audit-log/search", post(search))
        .route(
            "/v1/audit-log/settings",
            get(get_settings).put(put_settings),
        )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::http::StatusCode;

    use super::*;

    fn store_query(q: AuditSearchBody) -> Result<AuditLogQuery, ApiError> {
        q.into_store()
    }

    #[test]
    fn bad_values_are_clear_errors() {
        for q in [
            AuditSearchBody {
                order: Some("sideways".into()),
                ..Default::default()
            },
            AuditSearchBody {
                limit: Some(0),
                ..Default::default()
            },
            AuditSearchBody {
                result: Some("ok".into()),
                ..Default::default()
            },
            AuditSearchBody {
                action: Some("secret; drop".into()),
                ..Default::default()
            },
            AuditSearchBody {
                action: Some("secret..".into()),
                ..Default::default()
            },
            AuditSearchBody {
                action: Some(".secret".into()),
                ..Default::default()
            },
            AuditSearchBody {
                issuer: Some("https://id.example".into()),
                ..Default::default()
            },
            AuditSearchBody {
                before: Some(0),
                ..Default::default()
            },
            AuditSearchBody {
                from: Some("yesterday".into()),
                ..Default::default()
            },
        ] {
            assert!(store_query(q).is_err());
        }
        // A domain and a limit over the maximum are fine (clamped).
        let q = store_query(AuditSearchBody {
            action: Some("secret.".into()),
            limit: Some(9999),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(q.limit, MAX_LIMIT);
        assert_eq!(q.action.as_deref(), Some("secret."));
        // An empty object gives the newest page.
        let q = store_query(AuditSearchBody::default()).unwrap();
        assert_eq!(q.limit, DEFAULT_LIMIT);
        assert!(!q.oldest_first);
    }

    #[test]
    fn unknown_fields_are_refused() {
        assert!(serde_json::from_str::<AuditSearchBody>(r#"{"surprise": 1}"#).is_err());
        assert!(serde_json::from_str::<AuditSearchBody>(r#"{"limit": "50"}"#).is_err());
        assert!(serde_json::from_str::<AuditSearchBody>(r#"{}"#).is_ok());
    }

    #[test]
    fn bad_value_answers_do_not_repeat_the_value() {
        // Errors name the field only: a value (which can be an
        // e-mail address) never comes back in the answer.
        for (body, value) in [
            (
                AuditSearchBody {
                    order: Some("sideways".into()),
                    ..Default::default()
                },
                "sideways",
            ),
            (
                AuditSearchBody {
                    action: Some("secret; drop".into()),
                    ..Default::default()
                },
                "secret; drop",
            ),
            (
                AuditSearchBody {
                    result: Some("logcheck-result-9".into()),
                    ..Default::default()
                },
                "logcheck-result-9",
            ),
            (
                AuditSearchBody {
                    from: Some("logcheck-from-9".into()),
                    ..Default::default()
                },
                "logcheck-from-9",
            ),
            (
                AuditSearchBody {
                    to: Some("logcheck-to-9".into()),
                    ..Default::default()
                },
                "logcheck-to-9",
            ),
        ] {
            let err = store_query(body).unwrap_err();
            assert!(
                !err.message().contains(value),
                "error repeated {value}: {}",
                err.message()
            );
        }
    }

    #[tokio::test]
    async fn search_values_go_into_no_log_line() {
        use tower::ServiceExt as _;
        let buf = crate::test_logs::install();
        let store = Arc::new(crate::store::Store::open_in_memory().unwrap());
        let home = tempfile::tempdir().unwrap();
        let harnesses = Arc::new(crate::harness::HarnessRegistry::new(
            crate::harness::builtin(),
            crate::harness::HostEnv::default(),
        ));
        let state = super::super::AppState {
            store: store.clone(),
            engine: Arc::new(crate::engine::StubEngine::new()),
            harnesses: harnesses.clone(),
            accounts: Arc::new(crate::accounts::Accounts::new(
                store.clone(),
                harnesses,
                Arc::new(crate::accounts::StubQuota::new()),
                &["CLAUDE_CONFIG_DIR"],
            )),
            sessions: crate::sessions::Sessions::disabled("not used in this test"),
            layout: crate::provision::Layout::new(home.path()),
            chat: Arc::new(crate::chat::RecordingInput::new()),
            forge: Arc::new(crate::forge::StubForge::new()),
            events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
            triggers: None,
            compaction: Default::default(),
            beads: Default::default(),
            coordinator: None,
            side_chats: None,
            pushes: true,
        };
        let app = super::router().with_state(state);
        let post = |body: String| {
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/audit-log/search")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap()
        };
        // A made-up issuer and subject, in a valid search and in
        // one refused as invalid: neither reaches the log.
        let issuer = "https://logcheck.example";
        let subject = "logcheck-subject-42";
        let res = app
            .clone()
            .oneshot(post(format!(
                r#"{{"issuer": "{issuer}", "subject": "{subject}"}}"#
            )))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let res = app
            .clone()
            .oneshot(post(format!(
                r#"{{"issuer": "{issuer}", "subject": "{subject}", "result": "bogus"}}"#
            )))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let logs = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(!logs.contains(issuer), "issuer leaked into the log");
        assert!(!logs.contains(subject), "subject leaked into the log");
        assert!(!logs.contains("logcheck"));
    }

    #[test]
    fn retention_bounds_match_the_store() {
        assert_eq!(
            crate::store::AuditRetention::Days(365).as_days(),
            Some(crate::store::AUDIT_RETENTION_DEFAULT_DAYS)
        );
        assert_eq!(crate::store::AuditRetention::KeepAll.as_days(), None);
    }
}
