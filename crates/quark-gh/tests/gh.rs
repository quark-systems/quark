//! quarkd's own `gh` calls with the system keyring in every state. Each test
//! has a bus of its own with a fake Secret Service, and a fake `gh`: never
//! the keyring or the login of the person running them.
#![cfg(target_os = "linux")]

mod fake;

use std::path::Path;
use std::time::{Duration, Instant};

use fake::{Bus, FakeKeyring};
use quark_gh::keyring::Trouble;
use quark_gh::{Error, Gh};

/// Longer than any answer here takes, far shorter than the prompt.
const LIMIT: Duration = Duration::from_secs(10);

fn gh(dir: &Path, bus: &str) -> Gh {
    Gh::new(fake::gh(dir).to_str().unwrap())
        .on_bus(bus, Duration::from_millis(500))
        .env("GH_CONFIG_DIR", dir.join("config").to_str().unwrap())
        .env("GH_TOKEN", "")
        .env("GITHUB_TOKEN", "")
}

async fn found_login(gh: &Gh) -> String {
    let a = gh.run(&["auth", "token"], LIMIT).await.unwrap();
    assert!(a.ok, "{}", a.error());
    String::from_utf8(a.stdout).unwrap().trim().to_string()
}

#[tokio::test]
async fn an_unlocked_keyring_keeps_people_signed_in() {
    let (dir, bus) = (tempfile::tempdir().unwrap(), Bus::start());
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| {
        k.items.insert(1, Default::default());
    });
    fake::gh_login(dir.path(), false);
    let gh = gh(dir.path(), &bus.address);
    assert_eq!(found_login(&gh).await, "keyring");
    assert_eq!(gh.locked_out().await, None);
}

/// The bug: this `gh` waits for a prompt nobody answers.
#[tokio::test]
async fn a_locked_keyring_is_never_waited_for() {
    let (dir, bus) = (tempfile::tempdir().unwrap(), Bus::start());
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| k.locked = true);
    let gh = gh(dir.path(), &bus.address);

    // With its login in the file, it works.
    fake::gh_login(dir.path(), true);
    let started = Instant::now();
    assert_eq!(found_login(&gh).await, "file");
    assert!(started.elapsed() < LIMIT / 2);

    // With its login in the keyring, it says so and what to do.
    fake::gh_login(dir.path(), false);
    let a = gh.run(&["api", "user"], LIMIT).await.unwrap();
    assert!(!a.ok);
    let said = a.error();
    for part in ["keyring is locked", "Unlock", quark_gh::SIGN_IN] {
        assert!(said.contains(part), "{said}");
    }
    // GitHub's "not found" for someone without a login is no answer.
    assert!(a.stderr.contains("404") && !said.contains("404"), "{said}");
    assert_eq!(gh.locked_out().await, Some(said));
    // A pull request read says the same, not just `gh api`.
    let a = gh.run(&["pr", "view", "1"], LIMIT).await.unwrap();
    assert!(!a.ok);
    let said = a.error();
    for part in ["keyring is locked", "Unlock", quark_gh::SIGN_IN] {
        assert!(said.contains(part), "{said}");
    }
    // Any other refusal is passed on: callers act on it.
    let a = gh.run(&["api", "invalid"], LIMIT).await.unwrap();
    assert_eq!(a.error(), "gh: Validation Failed (HTTP 422)");

    // A token in the environment needs no login.
    let with_token = gh.clone().env("GH_TOKEN", "made-up");
    assert_eq!(found_login(&with_token).await, "env");
    assert_eq!(with_token.locked_out().await, None);

    assert_eq!(keyring.prompts_shown(), 0, "nobody was asked");
}

/// A refreshable login in the file (gh 2.108, no `oauth_token` anywhere)
/// is in the file, so a locked keyring gives no advice.
#[tokio::test]
async fn a_refreshable_login_in_the_file_needs_no_keyring() {
    let (dir, bus) = (tempfile::tempdir().unwrap(), Bus::start());
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| k.locked = true);
    fake::gh_login_refreshable(dir.path());
    let gh = gh(dir.path(), &bus.address);
    assert_eq!(found_login(&gh).await, "file");
    assert_eq!(gh.locked_out().await, None);
    assert_eq!(keyring.prompts_shown(), 0);
}

/// `gh` uses the collection named `login`, whatever the default one is.
#[tokio::test]
async fn it_looks_at_the_collection_gh_uses() {
    let (dir, bus) = (tempfile::tempdir().unwrap(), Bus::start());
    let keyring = FakeKeyring::start(&bus).await;
    fake::gh_login(dir.path(), true);
    keyring.change(|k| (k.locked, k.other_default) = (true, true));
    assert_eq!(found_login(&gh(dir.path(), &bus.address)).await, "file");
    keyring.change(|k| (k.locked, k.no_login) = (true, true));
    assert_eq!(found_login(&gh(dir.path(), &bus.address)).await, "file");
    assert_eq!(keyring.prompts_shown(), 0);
}

#[tokio::test]
async fn no_keyring_or_a_silent_one_leaves_the_file() {
    let (dir, bus) = (tempfile::tempdir().unwrap(), Bus::start());
    let nothing = format!("unix:path={}", dir.path().join("no-bus").display());
    for address in [&nothing, &bus.address] {
        let gh = gh(dir.path(), address);
        fake::gh_login(dir.path(), true);
        assert_eq!(found_login(&gh).await, "file");
        // Never signed in here: gh's own words, nothing about a keyring.
        std::fs::remove_file(dir.path().join("config/hosts.yml")).unwrap();
        let said = gh.run(&["pr", "view"], LIMIT).await.unwrap().error();
        assert!(said.starts_with("To get started"), "{said}");
        // Signed in while there was one.
        fake::gh_login(dir.path(), false);
        let said = gh.run(&["api"], LIMIT).await.unwrap().error();
        assert!(said.contains("isn't running here"), "{said}");
    }

    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| k.silent = true);
    let gh = gh(dir.path(), &bus.address);
    fake::gh_login(dir.path(), true);
    let started = Instant::now();
    assert_eq!(found_login(&gh).await, "file");
    // A keyring that can't be used isn't asked again at once.
    let first = started.elapsed();
    assert_eq!(found_login(&gh).await, "file");
    assert!(started.elapsed() - first < Duration::from_millis(500));
    fake::gh_login(dir.path(), false);
    let said = gh.run(&["api"], LIMIT).await.unwrap().error();
    assert!(said.contains("didn't answer"), "{said}");
}

#[tokio::test]
async fn a_keyring_that_locks_or_unlocks_later_is_noticed() {
    let (dir, bus) = (tempfile::tempdir().unwrap(), Bus::start());
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| {
        k.items.insert(1, Default::default());
    });
    fake::gh_login(dir.path(), true);
    let gh = gh(dir.path(), &bus.address);
    assert_eq!(found_login(&gh).await, "keyring");
    // Usable is never remembered: the next call already stays off it.
    keyring.change(|k| k.locked = true);
    assert_eq!(found_login(&gh).await, "file");
    keyring.change(|k| k.locked = false);
    gh.look_again().await;
    assert_eq!(found_login(&gh).await, "keyring");
    assert_eq!(keyring.prompts_shown(), 0);
}

/// A `gh` that stalls all the same is stopped, with what it started.
#[tokio::test]
async fn a_gh_that_stalls_is_stopped_and_reaped() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake::gh(dir.path());
    let script = format!(
        "#!/bin/sh\necho $$ >>{pids}\nsleep 600 & echo $! >>{pids}\nwait\n",
        pids = dir.path().join("pids").display()
    );
    std::fs::write(&bin, script).unwrap();
    let nothing = format!("unix:path={}", dir.path().join("no-bus").display());
    let gh = Gh::new(bin.to_str().unwrap()).on_bus(&nothing, Duration::from_millis(500));

    let started = Instant::now();
    let limit = Duration::from_millis(500);
    let e = gh.run(&["api"], limit).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(matches!(e, Error::TimedOut { keyring: None, .. }), "{e:?}");
    assert_eq!(e.to_string(), "gh gave no answer in 0.5 s");
    // The child itself is reaped already; init reaps what it had started.
    gone(dir.path()).await;

    // So is one nobody waits for any more.
    drop(tokio::time::timeout(limit, gh.run(&["api"], LIMIT)).await);
    gone(dir.path()).await;
}

async fn gone(dir: &Path) {
    let pids = std::fs::read_to_string(dir.join("pids")).unwrap();
    assert!(pids.lines().count() >= 2, "it started: {pids:?}");
    for _ in 0..100 {
        if fake::gh_running(dir).is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("left behind: {:?}", fake::gh_running(dir));
}

#[tokio::test]
async fn a_missing_gh_is_told_apart() {
    let gh = Gh::new("/nowhere/gh");
    assert_eq!(gh.run(&["api"], LIMIT).await.unwrap_err(), Error::Missing);
    let t = Error::TimedOut {
        limit: LIMIT,
        keyring: Some(Trouble::Locked),
    };
    assert!(
        t.to_string().contains("the system keyring is locked"),
        "{t}"
    );
}

/// The real `gh`, with a made-up login, the fake keyring and no network.
/// Run it to check a new version: `cargo test -p quark-gh -- --ignored`.
#[tokio::test]
#[ignore = "needs the real gh"]
async fn the_real_gh_waits_for_the_prompt_unless_quark_runs_it() {
    let (dir, bus) = (tempfile::tempdir().unwrap(), Bus::start());
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| k.locked = true);
    let real = quark_gh::find(std::env::var_os("PATH").as_deref()).unwrap();
    for (in_file, args) in [
        (true, &["auth", "status"][..]),
        (true, &["api", "user"]),
        (true, &["auth", "token"]),
        (false, &["auth", "token"]),
        (false, &["api", "user"]),
        (false, &["auth", "status", "--json", "hosts"]),
    ] {
        fake::gh_login(dir.path(), in_file);
        let vars = [
            ("GH_CONFIG_DIR", dir.path().join("config")),
            ("XDG_STATE_HOME", dir.path().join("state")),
            ("HTTPS_PROXY", "http://127.0.0.1:1".into()),
            ("GH_TOKEN", "".into()),
            ("GITHUB_TOKEN", "".into()),
        ];
        let mut gh = Gh::new(real.to_str().unwrap()).on_bus(&bus.address, LIMIT);
        let mut bare = tokio::process::Command::new(&real);
        bare.args(args)
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        for (k, v) in &vars {
            gh = gh.env(k, v.to_str().unwrap());
            bare.env(k, v);
        }
        let asked = keyring.prompts_shown();
        let started = Instant::now();
        let a = gh.run(args, LIMIT).await.unwrap();
        println!(
            "gh {args:?}, token in the file: {in_file}\n  by Quark: {:?} in {:?}: {}",
            a.ok,
            started.elapsed(),
            if a.ok { "" } else { &a.stderr }
        );
        assert_eq!(keyring.prompts_shown(), asked, "nobody was asked");
        let waits = tokio::time::timeout(Duration::from_secs(4), bare.output()).await;
        let asked = keyring.prompts_shown() - asked;
        println!("  alone: waits {}, asked {asked} times", waits.is_err());
    }
}
