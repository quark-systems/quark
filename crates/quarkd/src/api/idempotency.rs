//! Writes a client may send again without doing them twice.
//!
//! A phone that loses its network after sending a message cannot know whether
//! it arrived. It sends an `Idempotency-Key` it made up for that message, and
//! the same key when it tries again: the second request gets the first one's
//! answer (with `Idempotent-Replayed: true`) and nothing is sent twice.
//!
//! - Only what [`REPEATABLE`] lists takes a key; elsewhere it is ignored.
//! - Only a success is kept, for [`KEPT`]. A refused or failed request runs
//!   again when it is sent again.
//! - A key names one request: the same key with another path or body is a 422.
//! - A repeat that arrives while the first is still at work waits for it, and
//!   the first finishes even when its client has gone.
//! - quarkd stopping between doing the work and keeping its answer lets a
//!   repeat run again: a message twice is better than a message lost.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use axum::body::{Body, Bytes};
use axum::extract::{MatchedPath, Request, State};
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;

use super::ApiError;
use crate::store::{RequestAnswer, Store};

pub(super) const KEY_HEADER: HeaderName = HeaderName::from_static("idempotency-key");
const REPLAYED_HEADER: HeaderName = HeaderName::from_static("idempotent-replayed");

/// The `POST` routes that take a key: what a person sends from a phone. None
/// of them answers with a secret, which would then be kept.
const REPEATABLE: &[&str] = &[
    "/v1/coordinators/{id}/messages",
    "/v1/tasks/{id}/messages",
    "/v1/side-chats/{id}/messages",
    // `/v1/decisions/{id}:answer` and the other decision actions.
    "/v1/decisions/{id}",
];

/// How long an answer is kept.
const KEPT: time::Duration = time::Duration::days(7);
const KEY_MAX: usize = 128;
/// The largest request and answer handled, as axum's own limit for JSON bodies.
const BODY_MAX: usize = 2 * 1024 * 1024;

/// One lock per key being worked on. Every listener has a router of its own
/// (loopback, public, hosted) over the one store, so this is the process's.
static AT_WORK: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

#[derive(Clone)]
pub(super) struct Idempotency {
    store: Arc<Store>,
}

impl Idempotency {
    pub(super) fn new(store: Arc<Store>) -> Self {
        Self { store }
    }

    async fn run(self, key: String, req: Request, next: Next) -> Result<Response, ApiError> {
        let (parts, body) = req.into_parts();
        let body = axum::body::to_bytes(body, BODY_MAX).await.map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "the request could not be read whole",
            )
        })?;
        let fingerprint = fingerprint(parts.uri.path(), &body);

        let lock = lock_of(&key);
        let _held = lock.lock().await;
        let expired = (time::OffsetDateTime::now_utc() - KEPT)
            .format(&Rfc3339)
            .expect("UTC formats");
        let (store, k, since) = (self.store.clone(), key.clone(), expired.clone());
        if let Some(kept) = blocking(move || store.request_answer(&k, &since)).await? {
            return replay(kept, &fingerprint);
        }

        let res = next.run(Request::from_parts(parts, Body::from(body))).await;
        if !res.status().is_success() {
            return Ok(res);
        }
        let (parts, body) = res.into_parts();
        let body = axum::body::to_bytes(body, BODY_MAX)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let answer = RequestAnswer {
            fingerprint,
            status: parts.status.as_u16(),
            body: body.to_vec(),
        };
        // The work is done: failing to note that must not read as a failure,
        // which would have the client send it again.
        let store = self.store.clone();
        if let Err(e) = blocking(move || store.keep_request_answer(&key, &answer, &expired)).await {
            tracing::warn!(error = e.message(), "a request's answer was not kept");
        }
        Ok(Response::from_parts(parts, Body::from(body)))
    }
}

fn lock_of(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut at_work = AT_WORK.lock().unwrap_or_else(|e| e.into_inner());
    at_work.retain(|_, l| l.strong_count() > 0);
    if let Some(l) = at_work.get(key).and_then(Weak::upgrade) {
        return l;
    }
    let l = Arc::new(tokio::sync::Mutex::new(()));
    at_work.insert(key.to_string(), Arc::downgrade(&l));
    l
}

/// The middleware: see the module docs.
pub(super) async fn layer(State(idem): State<Idempotency>, req: Request, next: Next) -> Response {
    let repeatable = req.method() == Method::POST
        && req
            .extensions()
            .get::<MatchedPath>()
            .is_some_and(|p| REPEATABLE.contains(&p.as_str()));
    let key = match req.headers().get(KEY_HEADER) {
        Some(k) if repeatable => k.to_str().unwrap_or_default().trim().to_string(),
        _ => return next.run(req).await,
    };
    if key.is_empty() || key.len() > KEY_MAX {
        return ApiError::invalid(format!(
            "Idempotency-Key must be 1 to {KEY_MAX} visible ASCII characters"
        ))
        .into_response();
    }
    // On its own task: a client that hangs up drops its request, not the work.
    match tokio::spawn(idem.run(key, req, next)).await {
        Ok(Ok(res)) => res,
        Ok(Err(e)) => e.into_response(),
        Err(e) => ApiError::internal(e.to_string()).into_response(),
    }
}

fn replay(kept: RequestAnswer, fingerprint: &str) -> Result<Response, ApiError> {
    if kept.fingerprint != fingerprint {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "idempotency_key_reused",
            "this Idempotency-Key was used for another request",
        ));
    }
    let status = StatusCode::from_u16(kept.status).unwrap_or(StatusCode::OK);
    let mut res = Response::new(Body::from(kept.body.clone()));
    *res.status_mut() = status;
    if !kept.body.is_empty() {
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }
    res.headers_mut()
        .insert(REPLAYED_HEADER, HeaderValue::from_static("true"));
    Ok(res)
}

fn fingerprint(path: &str, body: &Bytes) -> String {
    let mut h = Sha256::new();
    h.update(path.as_bytes());
    h.update([0]);
    h.update(body);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> crate::store::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(ApiError::from)
}
