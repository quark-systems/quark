//! The native gate runner against real git repositories.

use std::path::Path;
use std::process::Command;

use quark_core::verify::{Change, GateStage, VerifyPipeline};
use quark_core::ProjectId;
use quark_verify::{
    CheckGate, HoldoutGate, NativePipeline, PipelineTarget, ReplayConflict, RepoGates,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, file: &str, body: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), body).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

struct Fixture {
    _tmp: tempfile::TempDir,
    work: std::path::PathBuf,
    checkout: std::path::PathBuf,
    scratch: std::path::PathBuf,
}

/// An origin with `main` (README) and a `feature` branch (feature.txt)
/// forked from it, then a new commit on main (main.txt). `checkout` is a
/// clone the pipeline verifies from; `work` pushes to origin.
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin.git");
    let work = tmp.path().join("work");
    git(
        tmp.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    git(&work, &["checkout", "-q", "-b", "main"]);
    commit(&work, "README", "hello\n", "init");
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["checkout", "-q", "-b", "feature"]);
    commit(&work, "feature.txt", "feature\n", "feature");
    git(&work, &["push", "-q", "origin", "feature"]);
    git(&work, &["checkout", "-q", "main"]);
    commit(&work, "main.txt", "main\n", "main moves");
    git(&work, &["push", "-q", "origin", "main"]);
    let checkout = tmp.path().join("checkout");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            checkout.to_str().unwrap(),
        ],
    );
    let scratch = tmp.path().join("scratch");
    Fixture {
        work,
        checkout,
        scratch,
        _tmp: tmp,
    }
}

fn target(f: &Fixture, gates: RepoGates) -> PipelineTarget {
    PipelineTarget {
        checkout: f.checkout.clone(),
        remote: "origin".into(),
        repo_name: "app".into(),
        base: "main".into(),
        tip: None,
        gates,
        push_rebased: false,
        on_replay_conflict: ReplayConflict::Report,
        on_rebased: None,
    }
}

fn check(name: &str, run: &str) -> CheckGate {
    CheckGate {
        name: name.into(),
        run: run.into(),
        timeout_s: Some(30),
    }
}

fn change(f: &Fixture) -> Change {
    Change {
        project: "p".into(),
        task: "t1".into(),
        pull_request: None,
        branch: "feature".into(),
        head: git(&f.work, &["rev-parse", "feature"]),
    }
}

#[tokio::test]
async fn verifies_the_head_and_the_rebased_head() {
    let f = fixture();
    let p = NativePipeline::new(&f.scratch);
    p.set_target(
        ProjectId::from("p"),
        target(
            &f,
            RepoGates {
                checks: vec![
                    check("feature", "test -f feature.txt"),
                    check("main", "test -f main.txt"),
                ],
                ..Default::default()
            },
        ),
    );
    let c = change(&f);

    // On its own head the branch lacks main's new file.
    let v = p.verify(&c).await.unwrap();
    assert_eq!(v.head, c.head);
    assert!(!v.passed());
    assert_eq!(v.stages[0].stage, GateStage::RepoChecks);
    assert_eq!(
        v.stages[0].summary,
        "feature: passed; main: failed (exit 1)"
    );

    // Rebased onto main it passes, on a new head that contains main's tip.
    let v = p.rebase_and_reverify(&c).await.unwrap();
    assert!(v.passed(), "{v:?}");
    assert_ne!(v.head, c.head);
    let tip = git(&f.work, &["rev-parse", "main"]);
    git(&f.checkout, &["fetch", "-q", "origin"]);
    git(&f.checkout, &["merge-base", "--is-ancestor", &tip, &v.head]);

    // Scratch worktrees are cleaned up and the checkout is untouched.
    assert_eq!(git(&f.checkout, &["worktree", "list"]).lines().count(), 1);
    assert_eq!(git(&f.checkout, &["status", "--porcelain"]), "");
}

struct RecordingRecorder {
    seen: std::sync::Mutex<Vec<(String, String, String)>>,
    /// The origin's feature head when the record was made: still the old
    /// head, so the record precedes the push.
    head_at_record: std::sync::Mutex<Option<String>>,
    origin: std::path::PathBuf,
    fail: bool,
}

#[async_trait::async_trait]
impl quark_verify::RebasedRecorder for RecordingRecorder {
    async fn record(
        &self,
        pull_request: &str,
        from_sha: &str,
        to_sha: &str,
    ) -> quark_core::Result<()> {
        if self.fail {
            return Err(quark_core::CoreError::Backend("recording failed".into()));
        }
        *self.head_at_record.lock().unwrap() = Some(git(&self.origin, &["rev-parse", "feature"]));
        self.seen
            .lock()
            .unwrap()
            .push((pull_request.into(), from_sha.into(), to_sha.into()));
        Ok(())
    }
}

fn rebasing_target(f: &Fixture, recorder: std::sync::Arc<RecordingRecorder>) -> PipelineTarget {
    let mut t = target(f, RepoGates::default());
    t.push_rebased = true;
    t.on_rebased = Some(recorder as std::sync::Arc<dyn quark_verify::RebasedRecorder>);
    t
}

#[tokio::test]
async fn a_rebased_head_is_recorded_before_it_is_pushed() {
    let f = fixture();
    let origin = git(&f.work, &["config", "--get", "remote.origin.url"]);
    let recorder = std::sync::Arc::new(RecordingRecorder {
        seen: std::sync::Mutex::default(),
        head_at_record: std::sync::Mutex::default(),
        origin: std::path::PathBuf::from(&origin),
        fail: false,
    });
    let p = NativePipeline::new(&f.scratch);
    p.set_target(ProjectId::from("p"), rebasing_target(&f, recorder.clone()));
    let mut c = change(&f);
    c.pull_request = Some("https://github.com/o/app/pull/1".into());
    let old = c.head.clone();
    let v = p.rebase_and_reverify(&c).await.unwrap();
    assert_ne!(v.head, old);
    assert_eq!(
        *recorder.seen.lock().unwrap(),
        vec![(
            "https://github.com/o/app/pull/1".into(),
            old.clone(),
            v.head.clone()
        )]
    );
    assert_eq!(
        git(std::path::Path::new(&origin), &["rev-parse", "feature"]),
        v.head
    );
    // At record time the push had not happened yet.
    assert_eq!(*recorder.head_at_record.lock().unwrap(), Some(old));
}

#[tokio::test]
async fn a_recording_failure_stops_the_push() {
    let f = fixture();
    let origin = git(&f.work, &["config", "--get", "remote.origin.url"]);
    let recorder = std::sync::Arc::new(RecordingRecorder {
        seen: std::sync::Mutex::default(),
        head_at_record: std::sync::Mutex::default(),
        origin: std::path::PathBuf::from(&origin),
        fail: true,
    });
    let p = NativePipeline::new(&f.scratch);
    p.set_target(ProjectId::from("p"), rebasing_target(&f, recorder));
    let c = change(&f);
    assert!(p.rebase_and_reverify(&c).await.is_err());
    // Nothing was pushed: origin still has the old head.
    assert_eq!(
        git(std::path::Path::new(&origin), &["rev-parse", "feature"]),
        c.head
    );
}

#[tokio::test]
async fn a_conflicting_rebase_is_reported() {
    let f = fixture();
    git(&f.work, &["checkout", "-q", "main"]);
    commit(&f.work, "feature.txt", "main's version\n", "conflict");
    git(&f.work, &["push", "-q", "origin", "main"]);
    let p = NativePipeline::new(&f.scratch);
    p.set_target(ProjectId::from("p"), target(&f, RepoGates::default()));
    let v = p.rebase_and_reverify(&change(&f)).await.unwrap();
    assert!(!v.passed());
    assert!(v
        .conflict
        .as_deref()
        .unwrap()
        .contains("could not rebase onto origin/main"));
    assert_eq!(git(&f.checkout, &["worktree", "list"]).lines().count(), 1);
}

/// The branch changed a line main also changed, then merged main in and
/// settled it: the forge calls it mergeable, but its first commit conflicts
/// when replayed onto main's newest commit.
fn settled_by_a_merge(f: &Fixture) -> Change {
    git(&f.work, &["checkout", "-q", "main"]);
    commit(&f.work, "feature.txt", "main's version\n", "conflict");
    git(&f.work, &["push", "-q", "origin", "main"]);
    git(&f.work, &["checkout", "-q", "feature"]);
    git(
        &f.work,
        &["merge", "-q", "-s", "ours", "-m", "settle", "main"],
    );
    git(&f.work, &["push", "-q", "origin", "feature"]);
    let head = git(&f.work, &["rev-parse", "HEAD"]);
    git(&f.work, &["checkout", "-q", "main"]);
    commit(&f.work, "later.txt", "later\n", "main moves again");
    git(&f.work, &["push", "-q", "origin", "main"]);
    git(&f.checkout, &["fetch", "-q", "origin"]);
    Change { head, ..change(f) }
}

#[tokio::test]
async fn a_branch_that_merges_but_does_not_replay_is_brought_up_to_date_by_a_merge() {
    let f = fixture();
    let c = settled_by_a_merge(&f);
    let p = NativePipeline::new(&f.scratch);
    let mut t = target(&f, RepoGates::default());
    p.set_target(ProjectId::from("p"), t.clone());
    let v = p.rebase_and_reverify(&c).await.unwrap();
    assert!(v
        .conflict
        .unwrap()
        .starts_with(quark_verify::REPLAY_CONFLICT));

    t.on_replay_conflict = ReplayConflict::Merge;
    t.push_rebased = true;
    p.set_target(ProjectId::from("p"), t);
    let v = p.rebase_and_reverify(&c).await.unwrap();
    assert!(v.passed(), "{:?}", v.conflict);
    assert_ne!(v.head, c.head);
    git(&f.checkout, &["fetch", "-q", "origin"]);
    assert_eq!(
        git(&f.checkout, &["rev-parse", "origin/feature"]),
        v.head,
        "pushed"
    );
    // It holds main's tip and the branch's own commits, unrewritten.
    for inside in ["origin/main", c.head.as_str()] {
        git(
            &f.checkout,
            &["merge-base", "--is-ancestor", inside, &v.head],
        );
    }
    assert_eq!(
        git(&f.checkout, &["show", "origin/feature:feature.txt"]),
        "feature"
    );
}

#[tokio::test]
async fn for_a_rebase_merge_a_settled_branch_becomes_one_commit() {
    let f = fixture();
    let c = settled_by_a_merge(&f);
    let p = NativePipeline::new(&f.scratch);
    let mut t = target(&f, RepoGates::default());
    t.on_replay_conflict = ReplayConflict::Squash;
    t.push_rebased = true;
    p.set_target(ProjectId::from("p"), t);
    let v = p.rebase_and_reverify(&c).await.unwrap();
    assert!(v.passed(), "{:?}", v.conflict);
    git(&f.checkout, &["fetch", "-q", "origin"]);
    let show = |what: &str| git(&f.checkout, &["show", "-s", what, "origin/feature"]);
    assert_eq!(show("--format=%H"), v.head);
    // One commit on main's tip, with the branch's content and message.
    assert_eq!(
        show("--format=%P"),
        git(&f.checkout, &["rev-parse", "origin/main"])
    );
    assert_eq!(show("--format=%B"), "feature");
    assert_eq!(
        show("--format=%an"),
        git(&f.work, &["show", "-s", "--format=%an", "feature"])
    );
    for (file, holds) in [("feature.txt", "feature"), ("later.txt", "later")] {
        let at = format!("origin/feature:{file}");
        assert_eq!(git(&f.checkout, &["show", &at]), holds);
    }
}

#[tokio::test]
async fn a_real_conflict_is_still_reported_when_merging_is_allowed() {
    let f = fixture();
    git(&f.work, &["checkout", "-q", "main"]);
    commit(&f.work, "feature.txt", "main's version\n", "conflict");
    git(&f.work, &["push", "-q", "origin", "main"]);
    let p = NativePipeline::new(&f.scratch);
    let mut t = target(&f, RepoGates::default());
    t.push_rebased = true;
    let c = change(&f);
    for way in [ReplayConflict::Merge, ReplayConflict::Squash] {
        t.on_replay_conflict = way;
        p.set_target(ProjectId::from("p"), t.clone());
        let v = p.rebase_and_reverify(&c).await.unwrap();
        assert!(v.conflict.is_some());
        assert_eq!(v.head, c.head);
    }
    assert_eq!(
        git(&f.work, &["ls-remote", "origin", "feature"])[..40],
        c.head
    );
}

#[tokio::test]
async fn no_gates_pass_with_a_note_and_holdout_hides_its_output() {
    let f = fixture();
    let p = NativePipeline::new(&f.scratch);
    p.set_target(ProjectId::from("p"), target(&f, RepoGates::default()));
    let v = p.verify(&change(&f)).await.unwrap();
    assert!(v.passed());
    assert_eq!(v.stages[0].summary, "no gates are configured for app");

    // A holdout repo with two categories, one failing.
    let holdout = f.scratch.parent().unwrap().join("holdout");
    std::fs::create_dir_all(&holdout).unwrap();
    git(&holdout, &["init", "-q", "-b", "main"]);
    for (cat, body) in [
        ("api", "test -f \"$GATE_TARGET/feature.txt\""),
        ("ui", "echo secret-test-name; exit 1"),
    ] {
        let dir = holdout.join("holdout/app").join(cat);
        std::fs::create_dir_all(&dir).unwrap();
        let run = dir.join("run");
        std::fs::write(&run, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(&holdout, &["add", "."]);
    git(
        &holdout,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-q",
            "-m",
            "tests",
        ],
    );
    p.set_target(
        ProjectId::from("p"),
        target(
            &f,
            RepoGates {
                holdout: Some(HoldoutGate {
                    repo: holdout.to_str().unwrap().into(),
                    git_ref: Some("main".into()),
                    path: None,
                    timeout_s: Some(30),
                }),
                ..Default::default()
            },
        ),
    );
    let v = p.verify(&change(&f)).await.unwrap();
    assert!(!v.passed());
    assert_eq!(v.stages[0].stage, GateStage::Holdout);
    assert_eq!(v.stages[0].summary, "api: passed; ui: failed");
}
