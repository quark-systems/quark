//! Startup refusal for a hosted listener with no caller check.
//!
//! The gate runs before the gh wrapper, logging and `serve`, so a refusal
//! must create nothing in the home and touch no database. These spawn the
//! built binary on a temporary home and free ports only.

use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::Duration;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spawn(home: &std::path::Path, args: &[&str]) -> std::process::Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_quarkd"));
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("QUARK")) {
        cmd.env_remove(k);
    }
    cmd.env("HOME", home.parent().unwrap())
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent-quarkd-test-bus",
        )
        .arg("--home")
        .arg(home)
        .args([
            "--engine",
            "stub",
            "--listen",
            &format!("127.0.0.1:{}", free_port()),
        ])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    cmd.spawn().unwrap()
}

async fn waits_for_health(port: u16) -> bool {
    for _ in 0..200 {
        if reqwest::get(format!("http://127.0.0.1:{port}/v1/health"))
            .await
            .is_ok()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn unchecked_hosted_listener_refuses_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("quark");
    for hosted in [
        format!("127.0.0.1:{}", free_port()),
        format!("0.0.0.0:{}", free_port()),
    ] {
        let child = spawn(&home, &["--hosted-listen", &hosted]);
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success(), "status {:?}", out.status);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("refusing to start"), "{stderr}");
        assert!(stderr.contains("--hosted-oidc-issuer"), "{stderr}");
        assert!(stderr.contains("--hosted-trust-gateway"), "{stderr}");
        assert!(stderr.contains("--hosted-allow-anyone-unsafe"), "{stderr}");
        assert!(stderr.contains("terminals"), "{stderr}");
        // Nothing opened, changed or recovered: no home at all.
        assert!(!home.exists(), "refusal created {}", home.display());
    }
}

#[tokio::test]
async fn override_trust_gateway_and_oidc_start() {
    for extra in [
        vec!["--hosted-allow-anyone-unsafe".to_string()],
        vec!["--hosted-trust-gateway".to_string()],
        vec![
            "--hosted-oidc-issuer".into(),
            "https://id.example".into(),
            "--hosted-oidc-audience".into(),
            "quark".into(),
        ],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("quark");
        let port = free_port();
        let hosted = format!("127.0.0.1:{port}");
        let mut args: Vec<&str> = vec!["--hosted-listen", &hosted];
        args.extend(extra.iter().map(String::as_str));
        let mut child = spawn(&home, &args);
        let ok = waits_for_health(port).await;
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        assert!(
            ok,
            "did not start with {extra:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
