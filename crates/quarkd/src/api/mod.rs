//! The `/v1` HTTP API and event stream.

mod accounts;
mod activity;
mod artifacts;
mod attachments;
pub(crate) mod audit;
mod audit_log;
pub(crate) mod automation;
mod beads;
mod classifier_key;
mod clear;
mod cloud_account;
mod collections;
mod credentials;
mod dashboard;
mod decision_beads;
mod decision_records;
mod decisions;
mod devices;
mod diagnostics;
mod dispatch;
mod error;
mod events;
mod firstmate_import;
mod harnesses;
mod hosts;
mod idempotency;
mod issue_hooks;
mod lifecycle;
mod long_answer;
mod memory;
mod memory_curator;
mod memory_triage;
mod merge_targets;
mod metrics;
mod openapi;
mod overview;
mod owners;
mod pairing;
mod personas;
mod preferences;
mod process_only;
mod project_export;
mod project_import;
mod project_links;
mod project_move;
mod project_parents;
mod project_repos;
mod project_secrets;
mod project_split;
mod project_transfer;
pub mod pull_requests;
mod repositories;
mod routes;
mod setup;
mod side_chats;
mod status;
pub mod system_health;
mod task_issues;
mod telemetry;
mod terminals;
mod update;

use std::sync::Arc;

/// Refuses a change to a kept secret while this daemon keeps none, saying
/// why. The code is from when the Keychain was the only store.
fn ensure_secrets(rt: &crate::runtime::DaemonRuntime) -> Result<(), ApiError> {
    if rt.capabilities.keychain {
        return Ok(());
    }
    let why = rt
        .capabilities
        .secrets_off
        .unwrap_or(quark_systems::SecretsOff::Disabled);
    Err(ApiError::new(
        axum::http::StatusCode::NOT_IMPLEMENTED,
        "keychain_disabled",
        why.to_string(),
    ))
}

use crate::chat::CoordinatorInput;
use crate::engine::EngineAdapter;
use crate::harness::HarnessRegistry;
use crate::sessions::Sessions;
use axum::http::{header, HeaderValue, Method};
use axum::routing::get;
use axum::Router;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;

use crate::store::Store;

pub use decision_beads::{reconcile as reconcile_decision_beads, spawn as spawn_decision_beads};
pub use decision_records::reconcile as reconcile_decision_records;
pub use error::ApiError;
pub use issue_hooks::spawn_poller as spawn_issue_poller;
pub use issue_hooks::HOOK_PATH as ISSUE_HOOK_PATH;
pub use memory_curator::spawn as spawn_memory_curator;
pub use memory_triage::spawn as spawn_memory_triage;
pub use openapi::ApiDoc;
pub(crate) use project_move::at_work;
pub use task_issues::spawn as spawn_task_issues;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub engine: Arc<dyn EngineAdapter>,
    pub harnesses: Arc<HarnessRegistry>,
    /// Accounts, pools and quota per harness.
    pub accounts: Arc<crate::accounts::Accounts>,
    pub sessions: Sessions,
    /// Where new Project workspaces and Project repos go.
    pub layout: crate::provision::Layout,
    /// Delivers chat input to coordinator sessions.
    pub chat: Arc<dyn CoordinatorInput>,
    /// Reads pull requests from their forge.
    pub forge: Arc<dyn crate::forge::Forge>,
    /// The native event log (`events.db`) the dashboard reads.
    pub events: quark_eventlog::SqliteEventLog,
    /// Inbox, trigger rules and away policy (slice 7); `None` when that
    /// engine is off.
    pub triggers: Option<Arc<quark_triggers::Engine>>,
    /// When each coordinator is compacted, and how full its context is.
    pub compaction: Arc<crate::compaction::Compactor>,
    /// Each Project's Beads database: issues, decision beads and memories.
    pub beads: Arc<crate::beads::Beads>,
    /// The native coordinator's wakes and turns; `None` when that engine
    /// is off.
    pub coordinator: Option<Arc<quark_coordinator::Coordinator>>,
    /// Side chats with the coordinators; `None` serves 503 on their routes.
    pub side_chats: Option<Arc<crate::side_chats::SideChats>>,
    /// Whether this quarkd has a push key of its own ([`crate::own_push`]).
    pub pushes: bool,
}

/// One API module: its routes and its part of the OpenAPI document.
struct Module {
    router: fn() -> Router<AppState>,
    openapi: fn() -> utoipa::openapi::OpenApi,
}

/// Every API module. A new group of endpoints gets its own module with an
/// `Api` and a `router()`, and one line here.
const MODULES: &[Module] = &[
    Module {
        router: cloud_account::router,
        openapi: <cloud_account::Api as OpenApi>::openapi,
    },
    Module {
        router: project_secrets::router,
        openapi: <project_secrets::Api as OpenApi>::openapi,
    },
    Module {
        router: classifier_key::router,
        openapi: <classifier_key::Api as OpenApi>::openapi,
    },
    Module {
        router: routes::router,
        openapi: <routes::Api as OpenApi>::openapi,
    },
    Module {
        router: dispatch::router,
        openapi: <dispatch::Api as OpenApi>::openapi,
    },
    Module {
        router: process_only::router,
        openapi: <process_only::Api as OpenApi>::openapi,
    },
    Module {
        router: decisions::router,
        openapi: <decisions::Api as OpenApi>::openapi,
    },
    Module {
        router: memory::router,
        openapi: <memory::Api as OpenApi>::openapi,
    },
    Module {
        router: memory_curator::router,
        openapi: <memory_curator::Api as OpenApi>::openapi,
    },
    Module {
        router: firstmate_import::router,
        openapi: <firstmate_import::Api as OpenApi>::openapi,
    },
    Module {
        router: project_export::router,
        openapi: <project_export::Api as OpenApi>::openapi,
    },
    Module {
        router: project_import::router,
        openapi: <project_import::Api as OpenApi>::openapi,
    },
    Module {
        router: project_move::router,
        openapi: <project_move::Api as OpenApi>::openapi,
    },
    Module {
        router: project_split::router,
        openapi: <project_split::Api as OpenApi>::openapi,
    },
    Module {
        router: project_transfer::router,
        openapi: <project_transfer::Api as OpenApi>::openapi,
    },
    Module {
        router: project_links::router,
        openapi: <project_links::Api as OpenApi>::openapi,
    },
    Module {
        router: project_parents::router,
        openapi: <project_parents::Api as OpenApi>::openapi,
    },
    Module {
        router: pull_requests::router,
        openapi: <pull_requests::Api as OpenApi>::openapi,
    },
    Module {
        router: repositories::router,
        openapi: <repositories::Api as OpenApi>::openapi,
    },
    Module {
        router: harnesses::router,
        openapi: <harnesses::Api as OpenApi>::openapi,
    },
    Module {
        router: accounts::router,
        openapi: <accounts::Api as OpenApi>::openapi,
    },
    Module {
        router: personas::router,
        openapi: <personas::Api as OpenApi>::openapi,
    },
    Module {
        router: terminals::router,
        openapi: <terminals::Api as OpenApi>::openapi,
    },
    Module {
        router: dashboard::router,
        openapi: <dashboard::Api as OpenApi>::openapi,
    },
    Module {
        router: metrics::router,
        openapi: <metrics::Api as OpenApi>::openapi,
    },
    Module {
        router: automation::router,
        openapi: <automation::Api as OpenApi>::openapi,
    },
    Module {
        router: overview::router,
        openapi: <overview::Api as OpenApi>::openapi,
    },
    Module {
        router: activity::router,
        openapi: <activity::Api as OpenApi>::openapi,
    },
    Module {
        router: hosts::router,
        openapi: <hosts::Api as OpenApi>::openapi,
    },
    Module {
        router: status::router,
        openapi: <status::Api as OpenApi>::openapi,
    },
    Module {
        router: system_health::router,
        openapi: <system_health::Api as OpenApi>::openapi,
    },
    Module {
        router: diagnostics::router,
        openapi: <diagnostics::Api as OpenApi>::openapi,
    },
    Module {
        router: setup::router,
        openapi: <setup::Api as OpenApi>::openapi,
    },
    Module {
        router: events::router,
        openapi: <events::Api as OpenApi>::openapi,
    },
    Module {
        router: beads::router,
        openapi: <beads::Api as OpenApi>::openapi,
    },
    Module {
        router: lifecycle::router,
        openapi: <lifecycle::Api as OpenApi>::openapi,
    },
    Module {
        router: clear::router,
        openapi: <clear::Api as OpenApi>::openapi,
    },
    Module {
        router: artifacts::router,
        openapi: <artifacts::Api as OpenApi>::openapi,
    },
    Module {
        router: attachments::router,
        openapi: <attachments::Api as OpenApi>::openapi,
    },
    Module {
        router: update::router,
        openapi: <update::Api as OpenApi>::openapi,
    },
    Module {
        router: collections::router,
        openapi: <collections::Api as OpenApi>::openapi,
    },
    Module {
        router: devices::router,
        openapi: <devices::Api as OpenApi>::openapi,
    },
    Module {
        router: preferences::router,
        openapi: <preferences::Api as OpenApi>::openapi,
    },
    Module {
        router: telemetry::router,
        openapi: <telemetry::Api as OpenApi>::openapi,
    },
    Module {
        router: merge_targets::router,
        openapi: <merge_targets::Api as OpenApi>::openapi,
    },
    Module {
        router: project_repos::router,
        openapi: <project_repos::Api as OpenApi>::openapi,
    },
    Module {
        router: credentials::router,
        openapi: <credentials::Api as OpenApi>::openapi,
    },
    Module {
        router: issue_hooks::router,
        openapi: <issue_hooks::Api as OpenApi>::openapi,
    },
    Module {
        router: side_chats::router,
        openapi: <side_chats::Api as OpenApi>::openapi,
    },
    Module {
        router: owners::router,
        openapi: <owners::Api as OpenApi>::openapi,
    },
    Module {
        router: pairing::router,
        openapi: <pairing::Api as OpenApi>::openapi,
    },
    Module {
        router: audit_log::router,
        openapi: <audit_log::Api as OpenApi>::openapi,
    },
];

pub fn router(state: AppState) -> Router {
    router_with_runtime(
        state,
        Arc::new(crate::runtime::DaemonRuntime::default()),
        &[],
    )
}

/// Builds the `/v1` browser API router with runtime flags (`DaemonRuntime`)
/// attached via `Extension` and optional extra CORS origins.
pub fn router_with_runtime(
    state: AppState,
    runtime: Arc<crate::runtime::DaemonRuntime>,
    extra_origins: &[String],
) -> Router {
    build_router(state, runtime, extra_origins, true)
}

/// Cores provide Project terminals. Plain shells belong to local and hosted workspaces.
pub fn core_router(
    state: AppState,
    runtime: Arc<crate::runtime::DaemonRuntime>,
    extra_origins: &[String],
) -> Router {
    build_router(state, runtime, extra_origins, false)
}

/// The span a request is traced under: method, version and the path
/// without its query, as in [`quark_redact::trace_path`].
fn request_span<B>(request: &axum::http::Request<B>) -> tracing::Span {
    tracing::span!(
        tracing::Level::DEBUG,
        "request",
        method = %request.method(),
        version = ?request.version(),
        path = %quark_redact::trace_path(request.uri().path()),
    )
}

fn build_router(
    state: AppState,
    runtime: Arc<crate::runtime::DaemonRuntime>,
    extra_origins: &[String],
    workspace_shells: bool,
) -> Router {
    let mut router = Router::new().route("/v1/openapi.json", get(openapi::serve));
    if workspace_shells {
        router = router.merge(terminals::shell_router());
    }
    for m in MODULES {
        router = router.merge((m.router)());
    }
    router
        .layer(axum::middleware::from_fn_with_state(
            idempotency::Idempotency::new(state.store.clone()),
            idempotency::layer,
        ))
        .layer(axum::Extension(runtime))
        .layer(cors(extra_origins))
        .layer(TraceLayer::new_for_http().make_span_with(request_span))
        .with_state(state)
}

/// Origins of the desktop app: the Tauri webview (macOS/Linux and Windows) and the
/// Vite dev server. Browsers do not send `Origin` for WebSocket upgrades through CORS,
/// so [`crate::guard::apply_loopback_guard`] enforces `Origin` and `Host` across
/// the full loopback router (including `/v1/events` WebSockets).
pub const APP_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "http://localhost:1420",
    "http://127.0.0.1:1420",
];

fn cors(extra_origins: &[String]) -> CorsLayer {
    let mut origins: Vec<HeaderValue> = APP_ORIGINS
        .iter()
        .map(|o| HeaderValue::from_static(o))
        .collect();
    for extra in extra_origins {
        let trimmed = extra.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            if let Ok(hv) = HeaderValue::from_str(trimmed) {
                if !origins.contains(&hv) {
                    origins.push(hv);
                }
            }
        }
    }
    CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::AUTHORIZATION,
            header::HeaderName::from_static("x-quark-wake"),
            idempotency::KEY_HEADER,
        ])
        .expose_headers([header::HeaderName::from_static(
            crate::remote_core::SOCKET_AUTH_HEADER,
        )])
}

/// Runs a blocking store call off the async runtime.
pub(crate) async fn db<T, F>(state: &AppState, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> crate::store::Result<T> + Send + 'static,
{
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || f(&store))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
        .map_err(ApiError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn request_trace_shows_path_without_query() {
        // The made-up query value is this test's alone, so the shared
        // log buffer can be searched for it in any order tests run in.
        let buf = crate::test_logs::install();
        let app = Router::new()
            .route("/v1/trace-check", get(|()| async { "ok" }))
            .layer(TraceLayer::new_for_http().make_span_with(request_span));
        let res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/v1/trace-check?access_token=tracequery_made-up_12345")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::OK);
        let logs = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(
            logs.contains("request") && logs.contains("/v1/trace-check"),
            "path missing from trace: {logs}"
        );
        assert!(
            !logs.contains("tracequery_made-up_12345"),
            "query value reached the trace: {logs}"
        );
    }
}
