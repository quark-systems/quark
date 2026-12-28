//! End-to-end settle proof against a real `opencode` binary.
//!
//! Ignored: needs `opencode` 2.6.7 on `PATH`. Run with
//! `cargo test -p quark-supervisor --test settle_e2e -- --ignored`.
//! Uses only a temporary HOME/XDG home and a fake provider that
//! streams one chunk and then hangs, so no real provider is ever
//! reached.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use quark_supervisor::opencode_settle::{settle, SettleOutcome};

/// A fake provider: streams one SSE chunk, then hangs, counting hits.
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
        (
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string()),
        ),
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
    cmd.args(full)
        .env_clear()
        .envs(env)
        .env("OPENCODE_PASSWORD", password);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "api {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
#[ignore = "needs opencode 2.6.7 on PATH; uses only a temporary home"]
async fn cancelling_a_settle_restores_the_model_and_makes_no_model_call() {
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
    // `settle()` spawns its own server inheriting this process's
    // environment, so point it at the same isolated home.
    for (k, v) in &env {
        std::env::set_var(k, v);
    }
    let serve_port = 18_996;
    let mut child = std::process::Command::new("opencode")
        .args([
            "serve",
            "--port",
            &serve_port.to_string(),
            "--hostname",
            "127.0.0.1",
        ])
        .env_clear()
        .envs(&env)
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
    let dir = tmp.path().join("work");
    std::fs::create_dir_all(&dir).unwrap();
    api(
        &env,
        serve_port,
        &password,
        &[
            "session.create",
            "--data",
            &format!(
                r#"{{"id":"ses_e2e_cancel","title":"e2e","model":{{"providerID":"fake","id":"test"}},"location":{{"directory":"{}"}}}}"#,
                dir.display()
            ),
        ],
    );
    api(
        &env,
        serve_port,
        &password,
        &[
            "session.prompt",
            "--param",
            "sessionID=ses_e2e_cancel",
            "--data",
            r#"{"id":"msg_e1","text":"hello","delivery":"queue"}"#,
        ],
    );
    // Wait until the turn is claimed (marked), then kill the server.
    let db = home.join(".local/share/opencode/opencode.db");
    for _ in 0..50 {
        if quark_harness::opencode::suspended_mark(&db, "ses_e2e_cancel")
            == quark_harness::opencode::SuspendedMark::Marked
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(
        quark_harness::opencode::suspended_mark(&db, "ses_e2e_cancel"),
        quark_harness::opencode::SuspendedMark::Marked
    );
    child.kill().unwrap();
    let _ = child.wait();
    let before = hits.load(Ordering::SeqCst);

    // Settle in the background; cancel it while it runs.
    let cancel = Arc::new(AtomicBool::new(false));
    let settle_task = tokio::spawn({
        let cancel = cancel.clone();
        let db = db.clone();
        async move {
            settle(
                &db,
                "ses_e2e_cancel",
                Some(std::time::SystemTime::now()),
                &cancel,
            )
            .await
        }
    });
    // Wait until the settle has switched to the dummy provider.
    for _ in 0..100 {
        if quark_harness::opencode::session_model(&db, "ses_e2e_cancel")
            .is_some_and(|m| m.provider == "quark-settle")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(
        quark_harness::opencode::session_model(&db, "ses_e2e_cancel").map(|m| m.provider),
        Some("quark-settle".to_string()),
        "settle never switched to the dummy provider"
    );
    cancel.store(true, Ordering::SeqCst);
    assert_eq!(settle_task.await.unwrap(), SettleOutcome::Cancelled);
    // Model restored whole, and nothing reached the original provider.
    assert_eq!(
        quark_harness::opencode::session_model(&db, "ses_e2e_cancel"),
        Some(quark_harness::opencode::SessionModel {
            provider: "fake".into(),
            id: "test".into(),
            variant: None,
        })
    );
    assert_eq!(hits.load(Ordering::SeqCst), before, "a model call escaped");
}
