//! Embeddings of memories, from a model on this machine when it has one.
//!
//! Quark asks an Ollama server on this machine (`QUARK_EMBED_URL`,
//! `http://127.0.0.1:11434` unless set; `off` never asks) for
//! `QUARK_EMBED_MODEL` (`nomic-embed-text` unless set). Without it, memories
//! are found by their words alone, so nothing waits on it: a server that
//! does not answer is left alone for a while.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::Deserialize;

use crate::store::{BookEntry, Store};

/// Longest a question waits for its embedding.
const QUERY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Longest one batch of memories may take.
const BATCH_TIMEOUT: Duration = Duration::from_secs(60);
const BATCH: usize = 16;
/// How long a server that failed is left alone.
const REST_SECS: i64 = 600;
/// Most characters of a text that are embedded.
const MAX_CHARS: usize = 6000;

struct Server {
    url: String,
    model: String,
    http: reqwest::Client,
    /// Unix time until which it is left alone.
    rest_until: AtomicI64,
}

static SERVER: LazyLock<Option<Server>> = LazyLock::new(|| {
    let url = std::env::var("QUARK_EMBED_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:11434".into());
    if url.trim() == "off" {
        return None;
    }
    Some(Server {
        url: url.trim().trim_end_matches('/').to_string(),
        model: std::env::var("QUARK_EMBED_MODEL")
            .ok()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "nomic-embed-text".into()),
        http: reqwest::Client::new(),
        rest_until: AtomicI64::new(0),
    })
});

#[derive(Deserialize)]
struct Embedded {
    embeddings: Vec<Vec<f32>>,
}

/// What a text is embedded for; some models are told in words.
#[derive(Clone, Copy)]
enum For {
    Memory,
    Question,
}

impl Server {
    fn input(&self, text: &str, what: For) -> String {
        let text: String = text.chars().take(MAX_CHARS).collect();
        if !self.model.starts_with("nomic-embed-text") {
            return text;
        }
        match what {
            For::Memory => format!("search_document: {text}"),
            For::Question => format!("search_query: {text}"),
        }
    }

    async fn embed(&self, input: Vec<String>, timeout: Duration) -> Option<Vec<Vec<f32>>> {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        if now < self.rest_until.load(Ordering::Relaxed) {
            return None;
        }
        let want = input.len();
        let asked = async {
            self.http
                .post(format!("{}/api/embed", self.url))
                .timeout(timeout)
                .json(&serde_json::json!({ "model": self.model, "input": input }))
                .send()
                .await?
                .error_for_status()?
                .json::<Embedded>()
                .await
        };
        match asked.await {
            Ok(e) if e.embeddings.len() == want => Some(e.embeddings),
            Ok(_) => None,
            Err(e) => {
                tracing::debug!(error = %e.without_url(), "no local embeddings; memories are found by their words");
                self.rest_until.store(now + REST_SECS, Ordering::Relaxed);
                None
            }
        }
    }
}

/// The model and embedding of a question, when the machine has one.
pub async fn question(text: &str) -> Option<(String, Vec<f32>)> {
    let s = SERVER.as_ref()?;
    let v = s
        .embed(vec![s.input(text, For::Question)], QUERY_TIMEOUT)
        .await?
        .pop()?;
    Some((s.model.clone(), v))
}

/// Embeds, in the background, the memories of `entries` the model has not
/// embedded yet.
pub fn catch_up(store: &Arc<Store>, project_id: &str, entries: &[BookEntry]) {
    static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    let Some(s) = SERVER.as_ref() else { return };
    let missing: Vec<(String, String)> = entries
        .iter()
        .filter(|e| e.embedding.is_none() || e.embedding_model.as_deref() != Some(&s.model))
        .map(|e| (e.key.clone(), e.text.clone()))
        .collect();
    if missing.is_empty() {
        return;
    }
    if !BUSY.lock().unwrap().insert(project_id.to_string()) {
        return;
    }
    let (store, project) = (store.clone(), project_id.to_string());
    tokio::spawn(async move {
        for batch in missing.chunks(BATCH) {
            let input = batch.iter().map(|(_, t)| s.input(t, For::Memory)).collect();
            let Some(made) = s.embed(input, BATCH_TIMEOUT).await else {
                break;
            };
            let rows: Vec<_> = batch
                .iter()
                .zip(made)
                .map(|((k, t), v)| (k.clone(), t.clone(), v))
                .collect();
            if let Err(e) = store.set_memory_embeddings(&project, &s.model, &rows) {
                tracing::warn!(%project, error = %e, "embeddings of memories were not kept");
                break;
            }
        }
        BUSY.lock().unwrap().remove(&project);
    });
}
