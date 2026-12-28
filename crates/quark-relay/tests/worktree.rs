//! `quark-relay worktree` against a real linked worktree, as the relay's
//! own host: only the worktree it is asked about is read, and an
//! unknown command is the usage text an older relay prints.

use std::io::Write;
use std::process::{Command, Stdio};

fn sh(dir: &std::path::Path, cmd: &str) {
    let ok = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "{cmd}");
}

fn feat_worktree() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    sh(
        dir.path(),
        "git init -q -b main && git config user.email t@example.com && git config user.name T \
         && printf base > base.txt && git add . && git commit -qm base",
    );
    let wt = dir.path().join("wt");
    sh(
        dir.path(),
        &format!("git worktree add -q -b feat {}", wt.display()),
    );
    std::fs::write(wt.join("a.txt"), "a\n").unwrap();
    sh(&wt, "git add a.txt && git commit -qm 'add a'");
    (dir, wt)
}

fn relay(stdin: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .arg("worktree")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn head_of(path: &std::path::Path, rev: &str) -> String {
    String::from_utf8_lossy(
        &Command::new("git")
            .args(["-C", path.to_str().unwrap(), "rev-parse", rev])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string()
}

#[test]
fn answers_unpushed_and_local_work_and_zero_when_pushed() {
    let (_dir, wt) = feat_worktree();
    let head = head_of(&wt, "HEAD~1");
    let out = relay(&serde_json::json!({"worktree": wt, "head_sha": head}).to_string());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let got: quark_relay::worktree::Answer = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got.unpushed_commits, Some(1), "{got:?}");
    assert_eq!(got.local_work.unwrap().commits, vec!["add a".to_string()]);
    // Pushed: a real remote, then the branch with upstream, so nothing
    // is unpushed, and the head is HEAD, so nothing is local.
    let bare = _dir.path().join("remote.git");
    sh(
        _dir.path(),
        &format!("git init -q --bare -b main {}", bare.display()),
    );
    sh(
        &wt,
        &format!(
            "git remote add origin {} && git push -q origin main && git push -q -u origin feat",
            bare.display()
        ),
    );
    let out =
        relay(&serde_json::json!({"worktree": wt, "head_sha": head_of(&wt, "HEAD")}).to_string());
    let got: quark_relay::worktree::Answer = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(got.unpushed_commits, Some(0), "{got:?}");
    assert_eq!(got.local_work.unwrap().commits, Vec::<String>::new());
}

#[test]
fn a_primary_checkout_answers_and_a_bad_head_is_an_error_not_zero() {
    let (dir, wt) = feat_worktree();
    // A primary checkout is a standalone clone root, as on a worker
    // host: it answers, even when git cannot count its unpushed work.
    let out = relay(&serde_json::json!({"worktree": dir.path()}).to_string());
    let got: quark_relay::worktree::Answer = serde_json::from_slice(&out.stdout).unwrap();
    assert!(got.error.is_none(), "{got:?}");
    for stdin in [
        serde_json::json!({"worktree": wt, "head_sha": "HEAD"}).to_string(),
        serde_json::json!({"worktree": wt, "head_sha": "../etc"}).to_string(),
    ] {
        let out = relay(&stdin);
        assert!(out.status.success(), "{stdin}");
        let got: quark_relay::worktree::Answer = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            got.error.is_some() && got.unpushed_commits.is_none(),
            "{stdin}: {got:?}"
        );
    }
}

#[test]
fn an_unknown_command_is_usage_like_an_older_relay() {
    let out = Command::new(env!("CARGO_BIN_EXE_quark-relay"))
        .arg("worktree-older")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage: quark-relay"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("worktree"));
}
