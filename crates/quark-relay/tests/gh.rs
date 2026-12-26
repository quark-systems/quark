//! A worker's `gh` on a worker host whose system keyring is locked: a fake
//! Secret Service on a bus of its own, a fake `gh`, and a home of its own.
#![cfg(target_os = "linux")]

#[path = "../../quark-gh/tests/fake/mod.rs"]
mod fake;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fake::{Bus, FakeKeyring};

#[tokio::test(flavor = "multi_thread")]
async fn a_workers_gh_on_a_host_never_waits_for_a_prompt() {
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| k.locked = true);
    let dir = tempfile::tempdir().unwrap();
    fake::gh(dir.path());
    fake::gh_login(dir.path(), true);

    // Readying a worker's folder puts the wrapper there.
    let req = quark_relay::prepare::Request {
        manifest: quark_harness::builtin()[0].as_ref().clone(),
        folder: dir.path().join("work"),
        env: Default::default(),
    };
    let mut prepare = Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .arg("prepare")
        .env("HOME", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    serde_json::to_writer(prepare.stdin.take().unwrap(), &req).unwrap();
    assert!(prepare.wait().unwrap().success());

    // Even in a login shell that sets PATH anew.
    let path = format!("{}:/usr/bin:/bin", dir.path().join("bin").display());
    std::fs::write(dir.path().join(".bash_profile"), format!("PATH={path}\n")).unwrap();
    let nested = &["sh", "-c", "bash -lc \"$0\""][..];
    for shell in [&["sh", "-c"][..], &["bash", "-lc"], nested] {
        let mut worker = Command::new(dir.path().join(".quark/gh-env"))
            .args(shell)
            .arg("gh auth token")
            .env_clear()
            .env("HOME", dir.path())
            .env("PATH", &path)
            .env("GH_CONFIG_DIR", dir.path().join("config"))
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        while worker.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(20) {
                worker.kill().unwrap();
                panic!("gh waits in {shell:?}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let out = worker.wait_with_output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "file\n", "{shell:?}");
    }
    assert_eq!(keyring.prompts_shown(), 0, "nobody was asked");
}
