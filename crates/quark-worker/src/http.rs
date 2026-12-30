//! HTTP endpoints for the MCP and hook transports.
//!
//! quarkd nests [`router`] under its worker prefix and puts the resulting
//! URLs in each worker's MCP config and hook commands:
//!
//! - `POST /mcp/{task}/{generation}`: MCP streamable HTTP. Each POST is one
//!   JSON-RPC message; requests get a JSON response, notifications `202`.
//!   `GET` (a server-sent stream) is `405`, which the spec allows.
//! - `POST /hooks/{task}/{generation}/{event}`: one hook call; the body is
//!   the harness's hook payload (may be empty). An `Idempotency-Key` header
//!   holding a UUID makes a retried POST record once. `200` once recorded,
//!   `409` for a replaced worker, `404` for an unknown task, `400` for a bad
//!   hook or body, `503` when the log failed (retry).
//! - `GET /memory/{task}/{generation}`: the Project's memory as plain text,
//!   what the MCP `recall` tool answers: `?key=` for one memory, `?query=` to
//!   search, neither for the list. For workers whose harness has no MCP
//!   server for Quark; the worker's `quark-memory` script, which sends the
//!   worker token as a curl `--config -` header. Read only.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::Query;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use quark_core::{CoreError, EventId};
use serde_json::{json, Value};

use crate::mcp::{codes, error, McpServer};
use crate::recorder::{Access, Recorder, WorkerIdentity};

/// The worker transport routes over `recorder`.
pub fn router(recorder: Arc<Recorder>) -> Router {
    Router::new()
        .route("/mcp/{task}/{generation}", post(mcp))
        .route("/hooks/{task}/{generation}/{event}", post(hook))
        .route(
            "/hooks/{task}/{generation}/permission-answer/{request_id}",
            get(permission_answer),
        )
        .route(
            "/hooks/{task}/{generation}/form-answer/{form_id}",
            get(form_answer),
        )
        .route(
            "/hooks/{task}/{generation}/form-cancel/{form_id}",
            get(form_cancel),
        )
        .route("/memory/{task}/{generation}", get(memory))
        .with_state(recorder)
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let v = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?
        .trim();
    (!v.is_empty()).then(|| v.to_string())
}
fn who(task: String, generation: String, headers: &HeaderMap) -> WorkerIdentity {
    let w = WorkerIdentity::new(task, generation);
    match bearer(headers) {
        Some(t) => w.with_token(t),
        None => w,
    }
}

async fn mcp(
    State(recorder): State<Arc<Recorder>>,
    Path((task, generation)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let message: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(error(Value::Null, codes::PARSE_ERROR, &e.to_string())),
            )
                .into_response()
        }
    };
    let who = who(task, generation, &headers);
    match McpServer::new(recorder).handle(&who, message).await {
        Some(response) => Json(response).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

#[derive(serde::Deserialize)]
struct MemoryQuery {
    key: Option<String>,
    query: Option<String>,
}

async fn memory(
    State(recorder): State<Arc<Recorder>>,
    Path((task, generation)): Path<(String, String)>,
    headers: HeaderMap,
    Query(q): Query<MemoryQuery>,
) -> Response {
    let who = who(task, generation, &headers);
    if let Err(e) = recorder.authorize(&who, Access::Other).await {
        return reply(e);
    }
    let arg = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (key, query) = (arg(&q.key), arg(&q.query));
    match recorder
        .recall(&who, "http", key.as_deref(), query.as_deref())
        .await
    {
        Ok(text) => (
            StatusCode::OK,
            [(
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8",
            )],
            text,
        )
            .into_response(),
        Err(e) => reply(e),
    }
}

async fn hook(
    State(recorder): State<Arc<Recorder>>,
    Path((task, generation, event)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Null
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return reply(CoreError::Invalid(format!("hook body: {e}"))),
        }
    };
    let id = match headers.get("idempotency-key") {
        None => None,
        Some(v) => match v.to_str().ok().and_then(|s| s.parse().ok()) {
            Some(uuid) => Some(EventId(uuid)),
            None => return reply(CoreError::Invalid("Idempotency-Key must be a UUID".into())),
        },
    };
    let who = who(task, generation, &headers);
    match crate::hook::ingest(&recorder, &who, &event, &body, id).await {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(e) => reply(e),
    }
}

/// The answer a person gave the permission request `request_id`, for the
/// harness's plugin to pick up and reply to the harness with. `404` while
/// no answer is waiting, so the plugin keeps polling.
async fn permission_answer(
    State(recorder): State<Arc<Recorder>>,
    Path((task, generation, request_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let who = who(task, generation, &headers);
    if let Err(e) = recorder.authorize(&who, Access::Other).await {
        return reply(e);
    }
    match recorder.binding_of(&who.task, &who.generation).await {
        Ok(binding) if binding.generation == who.generation => {}
        Ok(_) => return reply(CoreError::Refused("worker generation was replaced".into())),
        Err(e) => return reply(e),
    }
    match recorder.permission_answer(&who.task, &who.generation, &request_id) {
        Some(decision) => Json(json!({ "decision": decision })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn form_answer(
    State(recorder): State<Arc<Recorder>>,
    Path((task, generation, form_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let who = who(task, generation, &headers);
    if let Err(e) = recorder.authorize(&who, Access::Other).await {
        return reply(e);
    }
    match recorder.binding_of(&who.task, &who.generation).await {
        Ok(binding) if binding.generation == who.generation => {}
        Ok(_) => return reply(CoreError::Refused("worker generation was replaced".into())),
        Err(e) => return reply(e),
    }
    match recorder.form_answer(&who.task, &who.generation, &form_id) {
        Some((id, answer)) => Json(json!({ "id": id, "answer": answer })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn form_cancel(
    State(recorder): State<Arc<Recorder>>,
    Path((task, generation, form_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let who = who(task, generation, &headers);
    if let Err(e) = recorder.authorize(&who, Access::Other).await {
        return reply(e);
    }
    match recorder.binding_of(&who.task, &who.generation).await {
        Ok(binding) if binding.generation == who.generation => {}
        Ok(_) => return reply(CoreError::Refused("worker generation was replaced".into())),
        Err(e) => return reply(e),
    }
    match recorder.form_cancel_requested(&who.task, &who.generation, &form_id) {
        Some(id) => Json(json!({ "id": id, "cancel": true })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn reply(e: CoreError) -> Response {
    let status = if matches!(&e, CoreError::Refused(m) if m.starts_with("unauthorized")) {
        StatusCode::UNAUTHORIZED
    } else {
        match e {
            CoreError::Invalid(_) | CoreError::IllegalTransition(_) => StatusCode::BAD_REQUEST,
            CoreError::NotFound(_) => StatusCode::NOT_FOUND,
            CoreError::Refused(_) => StatusCode::CONFLICT,
            CoreError::Unsupported(_) => StatusCode::NOT_IMPLEMENTED,
            CoreError::Backend(_) | CoreError::Unreachable(_) => StatusCode::SERVICE_UNAVAILABLE,
        }
    };
    (status, Json(json!({ "error": e.to_string() }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::tests::setup;
    use crate::recorder::TaskDirectory;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    fn post(uri: &str, body: &str) -> Request<Body> {
        Request::post(uri)
            .header("content-type", "application/json")
            .header("authorization", "Bearer tok-g2")
            .body(Body::from(body.to_string()))
            .unwrap()
    }
    fn post_no_token(uri: &str, body: &str) -> Request<Body> {
        Request::post(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }
    fn get(uri: &str) -> Request<Body> {
        Request::get(uri)
            .header("authorization", "Bearer tok-g2")
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn mcp_over_http() {
        let (rec, log, _) = setup();
        let app = router(rec);
        let (s, b) = send(
            &app,
            post(
                "/mcp/t1/g2",
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"report","arguments":{"state":"working"}}}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["result"]["isError"], false);
        assert_eq!(log.events().len(), 1);

        let (s, _) = send(
            &app,
            post(
                "/mcp/t1/g2",
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::ACCEPTED);

        let (s, b) = send(&app, post("/mcp/t1/g2", "{nope")).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(b["error"]["code"], codes::PARSE_ERROR);

        let get = Request::get("/mcp/t1/g2").body(Body::empty()).unwrap();
        assert_eq!(send(&app, get).await.0, StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn hooks_over_http() {
        let (rec, log, _) = setup();
        let app = router(rec);
        assert_eq!(
            send(
                &app,
                post("/hooks/t1/g2/Stop", r#"{"hook_event_name":"Stop"}"#)
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            send(&app, post("/hooks/t1/g2/busy", "")).await.0,
            StatusCode::OK
        );
        // A replaced generation with its own token is recorded, then
        // refused; with the current generation's token it is refused
        // before recording.
        let req = Request::post("/hooks/t1/g1/Stop")
            .header("authorization", "Bearer tok-g1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, req).await.0, StatusCode::CONFLICT);
        assert_eq!(
            send(&app, post("/hooks/t1/g1/Stop", "")).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(&app, post("/hooks/nope/g2/Stop", "")).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&app, post("/hooks/t1/g2/Unknown", "")).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(log.events().len(), 3);

        let key = EventId::new().to_string();
        for _ in 0..2 {
            let req = Request::post("/hooks/t1/g2/Stop")
                .header("authorization", "Bearer tok-g2")
                .header("idempotency-key", &key)
                .body(Body::empty())
                .unwrap();
            assert_eq!(send(&app, req).await.0, StatusCode::OK);
        }
        assert_eq!(log.events().len(), 4);
    }

    #[tokio::test]
    async fn plugin_events_over_http() {
        // Every event name the OpenCode plugin posts, through the
        // real hook route: each must be accepted and recorded as
        // its message, so a refused answer reaches the coordinator.
        let (rec, log, _) = setup();
        let app = router(rec);
        let cases: Vec<(&str, &str, quark_core::worker::WorkerMessage)> = vec![
            (
                "permission_asked",
                r#"{"tool":"permission_asked","request_id":"per_1","session_id":"ses_1","action":"read","resources":["*.env"],"save":[]}"#,
                quark_core::worker::WorkerMessage::PermissionAsked {
                    request_id: "per_1".into(),
                    session_id: "ses_1".into(),
                    action: "read".into(),
                    resources: vec!["*.env".into()],
                    save: vec![],
                },
            ),
            (
                "permission_replied",
                r#"{"tool":"permission_replied","request_id":"per_1","session_id":"ses_1","reply":"once"}"#,
                quark_core::worker::WorkerMessage::PermissionReplied {
                    request_id: "per_1".into(),
                    session_id: "ses_1".into(),
                    reply: "once".into(),
                },
            ),
            (
                "form_asked",
                r#"{"tool":"form_asked","form_id":"frm_1","session_id":"ses_1","title":"Pick","fields":[{"key":"q0","title":"Pick one?","type":"string","options":[{"value":"a","label":"A"}]}],"dropped":[],"nested":false}"#,
                quark_core::worker::WorkerMessage::FormAsked {
                    form_id: "frm_1".into(),
                    session_id: "ses_1".into(),
                    title: "Pick".into(),
                    fields: vec![quark_core::worker::FormField {
                        key: "q0".into(),
                        title: "Pick one?".into(),
                        description: String::new(),
                        field_type: "string".into(),
                        options: vec![quark_core::worker::FormOption {
                            value: "a".into(),
                            label: "A".into(),
                            description: String::new(),
                        }],
                        required: false,
                        custom: false,
                        min: None,
                        max: None,
                        min_length: None,
                        max_length: None,
                        pattern: None,
                        min_items: None,
                        max_items: None,
                        url: None,
                    }],
                    dropped: vec![],
                    nested: false,
                },
            ),
            (
                "form_replied",
                r#"{"tool":"form_replied","form_id":"frm_1","session_id":"ses_1","answer":{"q0":"a"}}"#,
                quark_core::worker::WorkerMessage::FormReplied {
                    form_id: "frm_1".into(),
                    session_id: "ses_1".into(),
                    answer: serde_json::json!({"q0": "a"}),
                },
            ),
            (
                "form_cancelled",
                r#"{"tool":"form_cancelled","form_id":"frm_1","session_id":"ses_1"}"#,
                quark_core::worker::WorkerMessage::FormCancelled {
                    form_id: "frm_1".into(),
                    session_id: "ses_1".into(),
                },
            ),
            (
                "form_reply_failed",
                r#"{"tool":"form_reply_failed","form_id":"frm_1","session_id":"ses_1","error":"refused by OpenCode","answer_id":"ans_1"}"#,
                quark_core::worker::WorkerMessage::FormReplyFailed {
                    form_id: "frm_1".into(),
                    session_id: "ses_1".into(),
                    error: "refused by OpenCode".into(),
                    answer_id: Some("ans_1".into()),
                },
            ),
        ];
        for (event, body, _want) in &cases {
            let (status, _) = send(&app, post(&format!("/hooks/t1/g2/{event}"), body)).await;
            assert_eq!(status, StatusCode::OK, "{event}: {status}");
        }
        assert_eq!(log.events().len(), cases.len());
        for ((name, _, want), recorded) in cases.iter().zip(log.events().iter()) {
            let env: quark_core::worker::WorkerEnvelope = recorded.decode().unwrap();
            assert_eq!(&env.message, want, "{name}");
        }
    }

    #[tokio::test]
    async fn permission_answers_wait_for_the_plugin() {
        let (rec, _, _) = setup();
        let app = router(rec.clone());
        let get = |uri: &str| get(uri);
        assert_eq!(
            send(&app, get("/hooks/t1/g2/permission-answer/per_1"))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        rec.set_permission_answer(&quark_core::TaskId::from("t1"), "g2", "per_1", "reject");
        let (s, b) = send(&app, get("/hooks/t1/g2/permission-answer/per_1")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["decision"], "reject");
        // A replaced generation does not pick up the answer.
        let req = Request::get("/hooks/t1/g1/permission-answer/per_1")
            .header("authorization", "Bearer tok-g1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, req).await.0, StatusCode::CONFLICT);
        rec.clear_permission_answer(&quark_core::TaskId::from("t1"), "g2", "per_1");
        assert_eq!(
            send(&app, get("/hooks/t1/g2/permission-answer/per_1"))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    struct Fixed;

    #[async_trait::async_trait]
    impl crate::memory::ProjectMemory for Fixed {
        async fn memories(
            &self,
            _: &quark_core::ProjectId,
        ) -> quark_core::Result<std::collections::BTreeMap<String, String>> {
            Ok([("gates".to_string(), "Run the gates.".to_string())].into())
        }
    }

    #[tokio::test]
    async fn memory_over_plain_http() {
        let (_, log, tasks) = setup();
        let rec = Recorder::new(
            Arc::new(log.clone()),
            Arc::new(tasks),
            quark_core::HostId::from("h"),
        )
        .with_memory(Arc::new(Fixed));
        let app = router(Arc::new(rec));
        let get = |uri: &str| get(uri);
        let text = |res: Response| async move {
            let status = res.status();
            let b = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8(b.to_vec()).unwrap())
        };
        let r = app
            .clone()
            .oneshot(get("/memory/t1/g2?key=gates"))
            .await
            .unwrap();
        assert_eq!(text(r).await, (StatusCode::OK, "Run the gates.".into()));
        let r = app.clone().oneshot(get("/memory/t1/g2")).await.unwrap();
        assert_eq!(
            text(r).await,
            (StatusCode::OK, "- `gates`: Run the gates.\n".into())
        );
        let req = Request::get("/memory/t1/g1")
            .header("authorization", "Bearer tok-g1")
            .body(Body::empty())
            .unwrap();
        let (s, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::CONFLICT);
        let (s, _) = send(&app, get("/memory/nope/g1")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(log.events().len(), 2, "one memory.read per answer");
        assert_eq!(log.events()[0].payload["found"], 1);
    }

    #[tokio::test]
    async fn ended_generation_hooks_have_a_grace_but_memory_does_not() {
        let (rec, log, tasks) = setup();
        let mut b = tasks
            .binding(&quark_core::TaskId::from("t1"))
            .await
            .unwrap()
            .unwrap();
        b.ended_at = Some(std::time::SystemTime::now() - std::time::Duration::from_secs(5));
        tasks.bind("t1", b);
        let app = router(rec);
        // A hook within the grace is still recorded.
        assert_eq!(
            send(&app, post("/hooks/t1/g2/Stop", "")).await.0,
            StatusCode::OK
        );
        assert_eq!(log.events().len(), 1);
        // Memory gets no grace.
        assert_eq!(
            send(&app, get("/memory/t1/g2")).await.0,
            StatusCode::CONFLICT
        );
        // Past the grace the hook is refused too.
        let mut b = tasks
            .binding(&quark_core::TaskId::from("t1"))
            .await
            .unwrap()
            .unwrap();
        b.ended_at = Some(std::time::SystemTime::now() - std::time::Duration::from_secs(60));
        tasks.bind("t1", b);
        assert_eq!(
            send(&app, post("/hooks/t1/g2/Stop", "")).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(log.events().len(), 1);
    }

    #[tokio::test]
    async fn token_required_for_new_generation_and_wrong_token_refused() {
        let (rec, _, _) = setup();
        let app = router(rec);
        // no token -> tool error, not recorded
        let (s, b) = send(&app, post_no_token("/mcp/t1/g2", r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"report","arguments":{"state":"working"}}}"#)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(b["result"]["isError"], true);
        // memory without token -> 401
        assert_eq!(
            send(
                &app,
                Request::get("/memory/t1/g2").body(Body::empty()).unwrap()
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        // wrong token -> 401
        let req = Request::get("/memory/t1/g2")
            .header("authorization", "Bearer wrong")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, req).await.0, StatusCode::UNAUTHORIZED);
        // generation id alone (old g1) refused
        let req = Request::get("/memory/t1/g1")
            .header("authorization", "Bearer tok-g1")
            .body(Body::empty())
            .unwrap();
        let (s, _) = send(&app, req).await;
        assert_eq!(s, StatusCode::CONFLICT);
    }
}
