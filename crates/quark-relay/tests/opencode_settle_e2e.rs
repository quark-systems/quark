//! End-to-end proof that the relay settles an ended worker's
//! OpenCode session on the host's own database.
//!
//! Ignored: needs `opencode` 2.6.7 on `PATH`. Run with
//! `cargo test -p quark-relay --test opencode_settle_e2e -- --ignored`.
//! Uses only a temporary HOME/XDG home and a fake provider that
//! streams one chunk and then hangs, so no real provider is ever
//! reached and the user's real OpenCode data is never touched.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use quark_settle::SettleOutcome;

async fn fake_provider(hits: Arc<AtomicUsize>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let hits = hits.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 8192];
                let _ = stream.read(&mut buf).await;
                hits.fetch_add(1, Ordering::SeqCst);
                let chunk = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"test\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n";
                let _ = stream.write_all(chunk.as_bytes()).await;
                let _ = stream.flush().await;
                tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            });
        }
    });
    port
}

fn env_for(home: &std::path::Path) -> std::collections::HashMap<String, String> {
    [
        ("HOME", home.to_str().unwrap().to_string()),
        (
            "XDG_DATA_HOME",
            home.join(".local/share").to_str().unwrap().to_string(),
        ),
        (
            "XDG_CONFIG_HOME",
            home.join(".config").to_str().unwrap().to_string(),
        ),
        (
            "XDG_STATE_HOME",
            home.join(".local/state").to_str().unwrap().to_string(),
        ),
        (
            "XDG_CACHE_HOME",
            home.join(".cache").to_str().unwrap().to_string(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn api(env: &std::collections::HashMap<String, String>, port: u16, password: &str, args: &[&str]) {
    let server = format!("http://127.0.0.1:{port}");
    let mut full = vec!["api", "--server", server.as_str()];
    full.extend_from_slice(args);
    let mut cmd = std::process::Command::new("opencode");
    cmd.args(full).envs(env).env("OPENCODE_PASSWORD", password);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "api {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Start a bare server, create a session on the fake provider, prompt
/// it, and wait until the turn is claimed (marked). Returns the child,
/// password and database path. The caller kills the child to end the
/// worker, or keeps it to leave the session in use.
async fn marked_session(
    env: &std::collections::HashMap<String, String>,
    port: u16,
    id: &str,
) -> (std::process::Child, String, std::path::PathBuf) {
    let mut child = std::process::Command::new("opencode")
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--hostname",
            "127.0.0.1",
        ])
        .envs(env)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let password = {
        use std::io::BufRead;
        let mut lines = std::io::BufReader::new(&mut stdout).lines();
        loop {
            let line = lines.next().unwrap().unwrap();
            if let Some(pw) = line.split("server password ").nth(1) {
                break pw.split_whitespace().next().unwrap().to_string();
            }
        }
    };
    api(
        env,
        port,
        &password,
        &[
            "session.create",
            "--data",
            &format!(
                r#"{{"id":"{id}","title":"e2e","model":{{"providerID":"fake","id":"test"}},"location":{{"directory":"{}"}}}}"#,
                env["HOME"]
            ),
        ],
    );
    api(
        env,
        port,
        &password,
        &[
            "session.prompt",
            "--param",
            &format!("sessionID={id}"),
            "--data",
            r#"{"id":"msg_e1","text":"hello","delivery":"queue"}"#,
        ],
    );
    let db = std::path::Path::new(&env["HOME"]).join(".local/share/opencode/opencode.db");
    for _ in 0..50 {
        if quark_harness::opencode::suspended_mark(&db, id)
            == quark_harness::opencode::SuspendedMark::Marked
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(
        quark_harness::opencode::suspended_mark(&db, id),
        quark_harness::opencode::SuspendedMark::Marked,
        "the turn never claimed the session"
    );
    (child, password, db)
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn an_ended_worker_session_is_settled_through_the_relay() {
    let hits = Arc::new(AtomicUsize::new(0));
    let port = fake_provider(hits.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{"providers":{{"fake":{{"name":"Fake","package":"@ai-sdk/openai-compatible","settings":{{"baseURL":"http://127.0.0.1:{port}/v1","apiKey":"test"}},"models":{{"test":{{"name":"test","limit":{{"context":100000,"output":1000}}}}}}}}}}}}"#
        ),
    )
    .unwrap();
    let env = env_for(&home);
    for (k, v) in &env {
        std::env::set_var(k, v);
    }
    let (mut child, _password, db) = marked_session(&env, 18_997, "ses_relay_ended").await;
    let before = hits.load(Ordering::SeqCst);
    // The worker ends: its server is killed.
    child.kill().unwrap();
    let _ = child.wait();

    let answer = quark_relay::opencode_settle::run(
        &quark_relay::opencode_settle::Request {
            session: "ses_relay_ended".into(),
            claim_deadline_ms: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as i64,
            ),
        },
        Some(&db),
        Some(&home),
    )
    .await;
    assert_eq!(answer.outcome, SettleOutcome::Settled, "{answer:?}");
    assert_eq!(
        quark_harness::opencode::suspended_mark(&db, "ses_relay_ended"),
        quark_harness::opencode::SuspendedMark::Unmarked
    );
    // The model is back on the worker's own provider, and the settle
    // reached no provider at all.
    assert_eq!(
        quark_harness::opencode::session_model(&db, "ses_relay_ended"),
        Some(quark_harness::opencode::SessionModel {
            provider: "fake".into(),
            id: "test".into(),
            variant: None,
        })
    );
    assert_eq!(hits.load(Ordering::SeqCst), before, "a model call escaped");
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn a_session_in_use_is_left_alone() {
    let hits = Arc::new(AtomicUsize::new(0));
    let port = fake_provider(hits).await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/opencode");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("opencode.json"),
        format!(
            r#"{{"providers":{{"fake":{{"name":"Fake","package":"@ai-sdk/openai-compatible","settings":{{"baseURL":"http://127.0.0.1:{port}/v1","apiKey":"test"}},"models":{{"test":{{"name":"test","limit":{{"context":100000,"output":1000}}}}}}}}}}}}"#
        ),
    )
    .unwrap();
    let env = env_for(&home);
    for (k, v) in &env {
        std::env::set_var(k, v);
    }
    // A deadline before the prompt: the claim that marked the session
    // came after it, so another server holds the session.
    let deadline = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let (mut child, _password, db) = marked_session(&env, 18_998, "ses_relay_live").await;

    let answer = quark_relay::opencode_settle::run(
        &quark_relay::opencode_settle::Request {
            session: "ses_relay_live".into(),
            claim_deadline_ms: Some(deadline),
        },
        Some(&db),
        Some(&home),
    )
    .await;
    assert_eq!(answer.outcome, SettleOutcome::Live, "{answer:?}");
    // Still marked, still on its own model: nothing was touched.
    assert_eq!(
        quark_harness::opencode::suspended_mark(&db, "ses_relay_live"),
        quark_harness::opencode::SuspendedMark::Marked
    );
    assert_eq!(
        quark_harness::opencode::session_model(&db, "ses_relay_live"),
        Some(quark_harness::opencode::SessionModel {
            provider: "fake".into(),
            id: "test".into(),
            variant: None,
        })
    );
    child.kill().unwrap();
    let _ = child.wait();
}
