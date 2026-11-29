//! The native pool in Quark's home: new slots there, the old `~/.treehouse`
//! pool drained without moving anything, and the sweep that keeps a few
//! returned slots warm. One test, because it points `HOME` at a temp dir.

#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use quark_worktree::{NativePool, Pool, Release, Retention};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn pools_move_home_and_old_ones_drain() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let home = base.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("HOME", &home);
    std::env::remove_var("TREEHOUSE_ROOT");

    git(&base, &["init", "-q", "--bare", "origin.git"]);
    git(&base, &["clone", "-q", "origin.git", "repo"]);
    let repo = base.join("repo");
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    git(&repo, &["push", "-q", "origin", "HEAD:main"]);
    git(&repo, &["remote", "set-head", "origin", "main"]);

    // What quarkd made before: slots under ~/.treehouse.
    let old = NativePool::new();
    let old_pool = old.pool_dir(&repo).unwrap();
    assert!(old_pool.starts_with(home.join(".treehouse")));
    let live = old.acquire(&repo, "live", None, None).await.unwrap();
    let returned = old.acquire(&repo, "returned", None, None).await.unwrap();
    let dirty = old.acquire(&repo, "dirty", None, None).await.unwrap();
    assert_eq!(
        old.release(&repo, &returned.path, &returned.lease_id)
            .await
            .unwrap(),
        Release::Returned
    );
    std::fs::write(dirty.path.join("notes.md"), "work\n").unwrap();

    let quark = home.join(".quark/worktrees");
    let pool = NativePool::in_home(&quark);
    assert!(pool.pool_dir(&repo).unwrap().starts_with(&quark));

    // The old slots are still listed, so leases there can be found...
    let listed = pool.list(&repo).await.unwrap();
    for p in [&live.path, &returned.path, &dirty.path] {
        assert!(
            listed.iter().any(|e| &e.path == p),
            "{} listed",
            p.display()
        );
    }
    // ...but a new task gets a new slot in Quark's home, not the idle old one.
    let new = pool.acquire(&repo, "new", None, None).await.unwrap();
    assert!(new.path.starts_with(&quark), "{}", new.path.display());

    // A Beads gate lock is not work: it does not keep a slot.
    std::fs::write(new.path.join(".beads.gate.lock"), "").unwrap();

    // The sweep reports, and with a dry run changes nothing: the idle old
    // slot goes; leased ones are not candidates.
    let plan = pool.sweep(true).await.unwrap();
    let planned: Vec<_> = plan.removed.iter().map(|r| r.path.clone()).collect();
    assert_eq!(planned, vec![returned.path.clone()]);
    assert!(returned.path.exists());

    // A slot released into the old pool is removed at once.
    assert_eq!(
        pool.release(&repo, &live.path, &live.lease_id)
            .await
            .unwrap(),
        Release::Returned
    );
    assert!(!live.path.exists(), "returned old slot removed");
    // One with uncommitted work is not returned, and stays.
    assert!(matches!(
        pool.release(&repo, &dirty.path, &dirty.lease_id)
            .await
            .unwrap(),
        Release::NotReturned(_)
    ));

    // A slot returned to the new pool stays warm through a sweep.
    assert_eq!(
        pool.release(&repo, &new.path, &new.lease_id).await.unwrap(),
        Release::Returned
    );
    let swept = pool.sweep(false).await.unwrap();
    assert!(swept.removed.iter().any(|r| r.path == returned.path));
    assert!(!returned.path.exists());
    assert!(new.path.exists(), "the recently returned slot is kept warm");
    assert!(dirty.path.join("notes.md").exists(), "work is never swept");

    // With nothing kept warm, it goes too.
    let cold = NativePool::in_home(&quark).with_retention(Retention {
        keep_idle: 0,
        max_idle: Duration::ZERO,
    });
    let swept = cold.sweep(false).await.unwrap();
    assert_eq!(
        swept.removed.iter().map(|r| &r.path).collect::<Vec<_>>(),
        vec![&new.path]
    );
    assert!(!new.path.exists());
    assert!(dirty.path.exists());

    // treehouse's own layout does not sweep.
    assert!(NativePool::new()
        .sweep(false)
        .await
        .unwrap()
        .removed
        .is_empty());
}
