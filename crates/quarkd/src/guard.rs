//! Request guards (`Host` / `Origin` validation for Q1 and Q2) and the hosted
//! web-app listener router (Q2).
//!
//! - **Loopback listener (Q1):** wraps the entire loopback router (including
//!   `/v1/events`, `/v1/worker/*`, `/v1/coordinator/*`, and `/v1/internal/*`).
//!   Requires a loopback `Host` header (ignoring port) and, when `Origin` is
//!   present, requires it to be in `APP_ORIGINS` or `--allow-origin`.
//! - **Hosted listener (Q2):** mounts *only* the browser `/v1` router plus the
//!   static web app from `--web-dir` (injecting `<meta name="quark-hosted" content="1">`
//!   into `index.html`). Never mounts `/v1/worker/*`, `/v1/coordinator/*`, or
//!   `/v1/internal/*`. Requires `Origin` host to match `Host` whenever `Origin`
//!   is present.

use std::path::PathBuf;
use std::sync::Arc;

use crate::runtime::ActivityTracker;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use quark_systems::{ErrorBody, ErrorDetail};
use tower_http::services::ServeDir;

use crate::api::APP_ORIGINS;

/// Meta tag injected into `index.html` when served by the hosted listener so
/// the web app locks onto `location.origin` and ignores `?daemon=` / saved URLs.
pub const HOSTED_META_TAG: &str = r#"<meta name="quark-hosted" content="1" />"#;

/// Wraps a loopback router with Q1 `Host` and `Origin` validation.
pub fn apply_loopback_guard(router: Router, extra_origins: Vec<String>) -> Router {
    let allowed: Arc<Vec<String>> = Arc::new(
        APP_ORIGINS
            .iter()
            .map(|s| s.trim_end_matches('/').to_string())
            .chain(
                extra_origins
                    .into_iter()
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty()),
            )
            .collect(),
    );
    router.layer(middleware::from_fn(move |req: Request, next: Next| {
        let allowed = allowed.clone();
        async move { loopback_check(req, next, &allowed).await }
    }))
}

async fn loopback_check(req: Request, next: Next, allowed_origins: &[String]) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    if !host.is_some_and(is_loopback_host) {
        tracing::warn!(host = ?host, path = %req.uri().path(), "rejected non-loopback Host");
        return forbidden("host_not_allowed", "Host header must be a loopback address");
    }
    if let Some(origin_hv) = req.headers().get(header::ORIGIN) {
        let origin = origin_hv
            .to_str()
            .ok()
            .map(|s| s.trim().trim_end_matches('/'));
        let ok = origin.is_some_and(|o| allowed_origins.iter().any(|a| a == o));
        if !ok {
            tracing::warn!(origin = ?origin, path = %req.uri().path(), "rejected disallowed Origin");
            return forbidden("origin_not_allowed", "Origin is not allowed");
        }
    }
    next.run(req).await
}

/// True when `host` (with optional `:port`) names a loopback host.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    if host.is_empty() {
        return false;
    }
    let name = strip_port(host);
    matches!(
        name.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

/// Extracts the bare hostname from a `Host` header value (stripping optional
/// `:port` and IPv6 brackets).
fn strip_port(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        // IPv6 literal: `[::1]` or `[::1]:7380`
        rest.split(']').next().unwrap_or("")
    } else if let Some((h, _port)) = authority.rsplit_once(':') {
        // Reject unbracketed IPv6 (contains more than one colon)
        if h.contains(':') {
            ""
        } else {
            h
        }
    } else {
        authority
    }
}

/// Builds the Q2 hosted listener router: browser `/v1` API + static web app
/// (when `web_dir` is given), protected by same-origin `Origin`/`Host` matching.
///
/// Agent callback routes (`/v1/worker/*`, `/v1/coordinator/*`) and loopback
/// internal probes (`/v1/internal/*`) are intentionally never mounted here, and
/// any unmatched `/v1/*` path returns JSON 404 rather than `index.html`.
pub fn hosted_router(api_router: Router, web_dir: Option<PathBuf>) -> Router {
    let index_html = web_dir.as_ref().and_then(|dir| {
        let raw = std::fs::read_to_string(dir.join("index.html")).ok()?;
        Some(Arc::new(inject_hosted_meta(&raw)))
    });
    let serve_dir = web_dir.map(ServeDir::new);

    let router = api_router.fallback(move |req: Request| {
        let serve_dir = serve_dir.clone();
        let index_html = index_html.clone();
        async move { hosted_fallback(req, serve_dir, index_html).await }
    });

    router.layer(middleware::from_fn(hosted_origin_check))
}

/// Counts the open requests of people that change something, so the platform
/// can wait for them before it pauses this sandbox: a pause cuts connections,
/// and nobody could tell whether a request that was cut had been carried out.
pub fn count_writes(router: Router, activity: Arc<ActivityTracker>) -> Router {
    router.layer(middleware::from_fn(move |req: Request, next: Next| {
        let open = (!req.method().is_safe()).then(|| activity.begin_write());
        async move {
            let response = next.run(req).await;
            drop(open);
            response
        }
    }))
}

async fn hosted_fallback(
    req: Request,
    serve_dir: Option<ServeDir>,
    index_html: Option<Arc<String>>,
) -> Response {
    let path = req.uri().path();
    // Never fall back `/v1` or `/v1/*` to `index.html`: unmounted routes like
    // `/v1/worker/*` and `/v1/coordinator/*` must be 404.
    if path == "/v1" || path.starts_with("/v1/") {
        return not_found();
    }
    if path == "/" || path == "/index.html" {
        return serve_index(index_html.as_deref().map(String::as_str));
    }
    let is_asset = path.starts_with("/assets/");
    if let Some(mut dir) = serve_dir {
        if let Ok(res) = dir.try_call(req).await {
            if res.status() != StatusCode::NOT_FOUND {
                return res.into_response();
            }
        }
    }
    // SPA fallback for client-side routes if we have index.html; otherwise 404.
    if index_html.is_some() && !is_asset {
        return serve_index(index_html.as_deref().map(String::as_str));
    }
    not_found()
}

fn serve_index(html: Option<&str>) -> Response {
    let Some(html) = html else {
        return not_found();
    };
    let mut res = Response::new(Body::from(html.to_owned()));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// Inserts [`HOSTED_META_TAG`] right after `<head>` (or at the top if absent).
pub fn inject_hosted_meta(html: &str) -> String {
    if html.contains(r#"name="quark-hosted""#) {
        return html.to_string();
    }
    if let Some(pos) = html.find("<head>") {
        let insert_at = pos + "<head>".len();
        let mut out = String::with_capacity(html.len() + HOSTED_META_TAG.len() + 6);
        out.push_str(&html[..insert_at]);
        out.push_str("\n    ");
        out.push_str(HOSTED_META_TAG);
        out.push_str(&html[insert_at..]);
        out
    } else {
        format!("{HOSTED_META_TAG}\n{html}")
    }
}

async fn hosted_origin_check(req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        return forbidden("host_missing", "Host header is required");
    };
    if let Some(origin_hv) = req.headers().get(header::ORIGIN) {
        let ok = origin_hv
            .to_str()
            .ok()
            .is_some_and(|origin| origin_matches_host(origin, host) || is_app_origin(origin));
        if !ok {
            tracing::warn!(origin = ?origin_hv, %host, path = %req.uri().path(), "rejected cross-origin request on hosted listener");
            return forbidden(
                "origin_not_allowed",
                "Origin host must match the request Host",
            );
        }
    }
    next.run(req).await
}

/// The desktop app reaches a Quark Cluster's core from its own origin (`tauri://localhost`,
/// or the Vite dev server), always with a bearer token: Quark Cloud's gateway refuses its
/// session cookie from those origins, so allowing them here lets in no ambient credential.
fn is_app_origin(origin: &str) -> bool {
    crate::api::APP_ORIGINS.contains(&origin.trim())
}

/// True when `origin` parses as an `http`/`https` URI whose host (and effective
/// port, accounting for default scheme ports) matches `host`.
pub fn origin_matches_host(origin: &str, host: &str) -> bool {
    let Ok(uri) = origin.trim().parse::<Uri>() else {
        return false;
    };
    let Some(scheme) = uri.scheme_str() else {
        return false;
    };
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    let Some(auth) = uri.authority() else {
        return false;
    };
    let origin_host = auth.host();
    let req_host = strip_port(host.trim());
    if !origin_host.eq_ignore_ascii_case(req_host) {
        return false;
    }
    // Also check ports when both are explicit (normalize default ports 80/443).
    let default_port: u16 = if scheme == "https" { 443 } else { 80 };
    let origin_port = auth.port_u16().unwrap_or(default_port);
    let req_port = extract_port(host.trim()).unwrap_or(default_port);
    origin_port == req_port
}

fn extract_port(authority: &str) -> Option<u16> {
    if let Some(rest) = authority.strip_prefix('[') {
        let after = rest.split_once(']')?.1;
        after.strip_prefix(':')?.parse().ok()
    } else {
        let (_, port) = authority.rsplit_once(':')?;
        port.parse().ok()
    }
}

fn forbidden(code: &str, message: &str) -> Response {
    let body = ErrorBody {
        error: ErrorDetail {
            code: code.into(),
            message: message.into(),
        },
    };
    (StatusCode::FORBIDDEN, axum::Json(body)).into_response()
}

fn not_found() -> Response {
    let body = ErrorBody {
        error: ErrorDetail {
            code: "route_not_found".into(),
            message: "not found".into(),
        },
    };
    (StatusCode::NOT_FOUND, axum::Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    #[test]
    fn loopback_host_checks() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("localhost:7380"));
        assert!(is_loopback_host("LOCALHOST:9999"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.0.1:7380"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("[::1]:7380"));
        assert!(!is_loopback_host(""));
        assert!(!is_loopback_host("evil.example"));
        assert!(!is_loopback_host("evil.example:7380"));
        assert!(!is_loopback_host("127.0.0.2:7380"));
        assert!(!is_loopback_host("localhost.evil.example"));
    }

    #[test]
    fn hosted_origin_matching() {
        assert!(origin_matches_host(
            "https://ws.quark.example",
            "ws.quark.example"
        ));
        assert!(origin_matches_host(
            "https://ws.quark.example:443",
            "ws.quark.example"
        ));
        assert!(origin_matches_host(
            "http://127.0.0.1:8080",
            "127.0.0.1:8080"
        ));
        assert!(!origin_matches_host(
            "https://evil.example",
            "ws.quark.example"
        ));
        assert!(!origin_matches_host(
            "http://127.0.0.1:9999",
            "127.0.0.1:8080"
        ));
        assert!(!origin_matches_host("null", "ws.quark.example"));
    }

    #[tokio::test]
    async fn hosted_listener_lets_the_desktop_app_in() {
        use tower::ServiceExt;
        let app = hosted_router(
            axum::Router::new().route("/v1/health", axum::routing::get(|| async { "ok" })),
            None,
        );
        let call = |origin: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    axum::http::Request::get("/v1/health")
                        .header(header::HOST, "apptio.quark-systems.cloud")
                        .header(header::ORIGIN, origin)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
            }
        };
        for origin in crate::api::APP_ORIGINS {
            assert_eq!(call(origin).await, axum::http::StatusCode::OK, "{origin}");
        }
        assert_eq!(
            call("https://apptio.quark-systems.cloud").await,
            axum::http::StatusCode::OK
        );
        assert_eq!(
            call("https://evil.example").await,
            axum::http::StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn injects_hosted_meta_once() {
        let html = "<!doctype html><html><head><title>Quark</title></head><body></body></html>";
        let injected = inject_hosted_meta(html);
        assert!(injected.contains(HOSTED_META_TAG));
        assert_eq!(inject_hosted_meta(&injected), injected);
    }

    #[tokio::test]
    async fn open_writes_are_counted_until_answered() {
        let activity = Arc::new(ActivityTracker::new());
        let seen = activity.clone();
        let app = count_writes(
            Router::new().route(
                "/",
                axum::routing::any(move || async move { seen.open_writes().to_string() }),
            ),
            activity.clone(),
        );
        for (method, during) in [("GET", "0"), ("POST", "1"), ("DELETE", "1")] {
            let req = Request::builder()
                .method(method)
                .uri("/")
                .body(Body::empty())
                .unwrap();
            let body = app.clone().oneshot(req).await.unwrap().into_body();
            let body = axum::body::to_bytes(body, 64).await.unwrap();
            assert_eq!(body, during, "{method}");
            assert_eq!(activity.open_writes(), 0);
        }
    }
}
