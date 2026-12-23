//! Answering a request whose work takes minutes, such as importing a group
//! of Projects.
//!
//! What stands between two Quarks gives up on a connection that stays
//! silent: CloudFront after 60 seconds. So the answer starts after
//! [`QUIET`] even when the work goes on: a 200 whose JSON body has a space
//! in front every [`BEAT`], which JSON allows. The status is sent by then,
//! so work that fails later answers its [`ErrorBody`] in that 200; a caller
//! looks for `error` first (see [`parse`]).
//!
//! The work is its own task: a caller that goes away does not stop it half
//! way.

use std::convert::Infallible;
use std::future::Future;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_systems::ErrorBody;
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::ApiError;

/// How long the caller waits for the plain answer, with its own status.
const QUIET: Duration = Duration::from_secs(20);
/// Between two spaces once the answer has started.
const BEAT: Duration = Duration::from_secs(10);

pub async fn answer<T, F>(work: F) -> Response
where
    T: Serialize + Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    answer_after(QUIET, BEAT, work).await
}

async fn answer_after<T, F>(quiet: Duration, beat: Duration, work: F) -> Response
where
    T: Serialize + Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    let mut task = tokio::spawn(async move {
        match work.await {
            Ok(v) => Json(v).into_response(),
            Err(e) => e.into_response(),
        }
    });
    let done = |r: Result<Response, tokio::task::JoinError>| {
        r.unwrap_or_else(|e| ApiError::internal(e.to_string()).into_response())
    };
    if let Ok(r) = tokio::time::timeout(quiet, &mut task).await {
        return done(r);
    }
    let body = futures_util::stream::unfold(Some(task), move |task| async move {
        let mut task = task?;
        let (bytes, next) = match tokio::time::timeout(beat, &mut task).await {
            Err(_) => (Bytes::from_static(b" "), Some(task)),
            Ok(r) => {
                let whole = axum::body::to_bytes(done(r).into_body(), usize::MAX).await;
                (whole.unwrap_or_default(), None)
            }
        };
        Some((Ok::<_, Infallible>(bytes), next))
    });
    (
        [(CONTENT_TYPE, "application/json")],
        Body::from_stream(body),
    )
        .into_response()
}

/// Reads an answer made by [`answer`]: `Err` holds what went wrong, or that
/// it is not the JSON expected.
pub fn parse<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    if let Ok(e) = serde_json::from_str::<ErrorBody>(text) {
        return Err(e.error.message);
    }
    serde_json::from_str(text).map_err(|e| format!("not the answer expected: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use serde_json::{json, Value};

    const SHORT: Duration = Duration::from_millis(20);

    async fn text(r: Response) -> String {
        let b = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(b.to_vec()).unwrap()
    }

    fn refused() -> ApiError {
        ApiError::new(StatusCode::CONFLICT, "moved", "it moved")
    }

    #[tokio::test]
    async fn quick_work_answers_with_its_own_status() {
        let r = answer(async { Ok(json!({"a": 1})) }).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(text(r).await, r#"{"a":1}"#);
        let r = answer(async { Err::<Value, _>(refused()) }).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn slow_work_keeps_the_connection_busy_until_it_is_done() {
        let r = answer_after(SHORT, SHORT, async {
            tokio::time::sleep(SHORT * 10).await;
            Ok(json!({"a": 1}))
        })
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        let t = text(r).await;
        assert!(t.starts_with("  "), "{t:?}");
        assert_eq!(parse::<Value>(&t).unwrap(), json!({"a": 1}));

        let r = answer_after(SHORT, SHORT, async {
            tokio::time::sleep(SHORT * 5).await;
            Err::<Value, _>(refused())
        })
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(parse::<Value>(&text(r).await).unwrap_err(), "it moved");
    }

    #[tokio::test]
    async fn work_goes_on_when_the_caller_leaves() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let r = answer_after(SHORT, SHORT, async move {
            tokio::time::sleep(SHORT * 5).await;
            tx.send(()).unwrap();
            Ok(json!(1))
        })
        .await;
        drop(r);
        rx.await.unwrap();
    }
}
