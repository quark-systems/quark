//! The library's page sandbox: a second loopback listener, so artifact pages
//! (agent-written HTML) load from an origin apart from the API and the app.
//! The app shows them in `<iframe sandbox="allow-scripts">`; the response's
//! CSP lets inline script and style run and nothing else: no network, no
//! forms, no popups, no frames, no same-origin access.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use tokio::net::TcpListener;

use crate::store::Store;

/// What a page may do: run its own inline script and style, draw data: and
/// blob: images and fonts. `sandbox allow-scripts` repeats the iframe's
/// sandbox for a page opened on its own.
pub const PAGE_CSP: &str =
    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
img-src data: blob:; font-src data:; media-src data: blob:; form-action 'none'; base-uri 'none'; \
sandbox allow-scripts";

static ORIGIN: OnceLock<String> = OnceLock::new();

/// The comment picker every page gets: it reports selected words and pinned
/// elements to the app that framed the page, and marks comment threads'
/// spots, by postMessage only.
pub const PICKER: &str = include_str!("sandbox_picker.js");

/// `html` with the comment picker added before its closing `</body>`, or at
/// the end when it has none.
pub fn with_picker(html: &[u8]) -> Vec<u8> {
    let script = format!("<script data-quark-picker>{PICKER}</script>");
    let lower = html.to_ascii_lowercase();
    let at = lower
        .windows(7)
        .rposition(|w| w == b"</body>")
        .unwrap_or(html.len());
    let mut out = Vec::with_capacity(html.len() + script.len());
    out.extend_from_slice(&html[..at]);
    out.extend_from_slice(script.as_bytes());
    out.extend_from_slice(&html[at..]);
    out
}

/// `http://127.0.0.1:<port>` once the sandbox listens.
pub fn origin() -> Option<&'static str> {
    ORIGIN.get().map(String::as_str)
}

/// Where version `n` of a page shows.
pub fn page_url(origin: &str, project_id: &str, artifact_id: &str, n: i64) -> String {
    format!("{origin}/{project_id}/{artifact_id}/{n}")
}

/// Binds the sandbox on loopback (an ephemeral port) and serves it until
/// the process ends. Logs and returns `None` when it cannot bind; the app
/// then shows pages as static documents.
pub async fn start(store: Arc<Store>) -> Option<SocketAddr> {
    let listener =
        match TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "library page sandbox not started");
                return None;
            }
        };
    let addr = listener.local_addr().ok()?;
    let _ = ORIGIN.set(format!("http://{addr}"));
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router(store)).await {
            tracing::warn!(error = %e, "library page sandbox stopped");
        }
    });
    tracing::info!(%addr, "library page sandbox listening");
    Some(addr)
}

pub fn router(store: Arc<Store>) -> Router {
    Router::new()
        .route("/{project}/{artifact}/{n}", get(page))
        .with_state(store)
}

async fn page(
    State(store): State<Arc<Store>>,
    Path((pid, art, n)): Path<(String, String, i64)>,
) -> Response {
    let found = tokio::task::spawn_blocking(move || {
        let a = store.get_artifact(&pid, &art).ok()?;
        let v = store.artifact_version(&a.id, n).ok()?;
        if !v.mime.starts_with("text/html") {
            return None;
        }
        let project = store.get_project(&pid).ok()?;
        crate::artifacts::read_version(&project, &v).ok()
    })
    .await
    .ok()
    .flatten();
    let Some(bytes) = found else {
        return (StatusCode::NOT_FOUND, "not a page in this library").into_response();
    };
    let mut res = Response::new(Body::from(with_picker(&bytes)));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(PAGE_CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picker_goes_before_the_body_closes() {
        let out = String::from_utf8(with_picker(b"<html><BODY>hi</Body></html>")).unwrap();
        assert!(out.starts_with("<html><BODY>hi<script data-quark-picker>"));
        assert!(out.ends_with("</script></Body></html>"));
        let bare = String::from_utf8(with_picker(b"<p>x")).unwrap();
        assert!(bare.starts_with("<p>x<script data-quark-picker>"));
    }
    use crate::artifacts::{publish, NewVersion};
    use axum::http::Request;
    use tower::ServiceExt;

    #[tokio::test]
    async fn serves_pages_with_the_sandbox_policy_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let (store, pid) = crate::artifacts::tests::project_with_repo(dir.path());
        let page = publish(
            &store,
            &pid,
            NewVersion {
                title: Some("Board".into()),
                created_by: "coordinator".into(),
                file_name: "board.html".into(),
                body: b"<!doctype html><script>document.title='x'</script>".to_vec(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .artifact;
        let doc = publish(
            &store,
            &pid,
            NewVersion {
                title: Some("Notes".into()),
                created_by: "coordinator".into(),
                file_name: "notes.md".into(),
                body: b"# Notes".to_vec(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .artifact;
        let app = router(store);
        let get = |uri: String| {
            let app = app.clone();
            async move {
                app.oneshot(Request::get(uri).body(Body::empty()).unwrap())
                    .await
                    .unwrap()
            }
        };
        let res = get(format!("/{pid}/{}/1", page.id)).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        let csp = res.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.starts_with("default-src 'none'"), "{csp}");
        assert!(!csp.contains("connect-src"), "no network: {csp}");
        assert!(csp.ends_with("sandbox allow-scripts"), "{csp}");
        // Only pages: a document, an unknown version or artifact is not served.
        assert_eq!(
            get(format!("/{pid}/{}/1", doc.id)).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(format!("/{pid}/{}/2", page.id)).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(format!("/{pid}/board/1")).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            get("/other/board/1".into()).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}
