//! Sends queued events to PostHog's batch endpoint.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::mpsc;

/// Events per request.
const BATCH: usize = 50;
/// The longest an event waits for its batch to fill.
const FLUSH: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Outgoing {
    pub event: String,
    pub distinct_id: String,
    pub timestamp: String,
    pub properties: Map<String, Value>,
}

#[derive(Serialize)]
struct Body<'a> {
    api_key: &'a str,
    batch: &'a [Outgoing],
}

pub(crate) async fn run(mut rx: mpsc::Receiver<Outgoing>, host: String, key: String) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("quark-telemetry")
        .build()
        .unwrap_or_default();
    let url = format!("{host}/batch/");
    let mut batch: Vec<Outgoing> = Vec::with_capacity(BATCH);
    // When the oldest event in `batch` must go, at the latest.
    let mut due: Option<tokio::time::Instant> = None;
    loop {
        let wait = async {
            match due {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let closed = tokio::select! {
            got = rx.recv() => match got {
                Some(e) => {
                    due.get_or_insert_with(|| tokio::time::Instant::now() + FLUSH);
                    batch.push(e);
                    false
                }
                None => true,
            },
            _ = wait => false,
        };
        let expired = due.is_some_and(|at| tokio::time::Instant::now() >= at);
        if !batch.is_empty() && (batch.len() >= BATCH || closed || expired) {
            send(&client, &url, &key, &batch).await;
            batch.clear();
            due = None;
        }
        if closed {
            return;
        }
    }
}

async fn send(client: &reqwest::Client, url: &str, key: &str, batch: &[Outgoing]) {
    let body = Body {
        api_key: key,
        batch,
    };
    // One retry; telemetry is never worth more than that.
    for attempt in 0..2 {
        match client.post(url).json(&body).send().await {
            Ok(r) if r.status().is_success() => return,
            Ok(r) => tracing::debug!(status = %r.status(), attempt, "telemetry: batch refused"),
            Err(e) => tracing::debug!(error = %e, attempt, "telemetry: batch failed"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn batches_reach_posthog_with_the_key() {
        let got: Arc<Mutex<Vec<Value>>> = Arc::default();
        let seen = got.clone();
        let app = axum::Router::new().route(
            "/batch/",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(body);
                    "ok"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let (tx, rx) = mpsc::channel(8);
        for n in 0..3 {
            tx.send(Outgoing {
                event: format!("e{n}"),
                distinct_id: "install".into(),
                timestamp: "2026-12-16T00:00:00Z".into(),
                properties: Map::new(),
            })
            .await
            .unwrap();
        }
        drop(tx);
        run(rx, host, "phc_test".into()).await;

        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1, "one batch");
        assert_eq!(got[0]["api_key"], "phc_test");
        assert_eq!(got[0]["batch"].as_array().unwrap().len(), 3);
        assert_eq!(got[0]["batch"][2]["event"], "e2");
    }
}
