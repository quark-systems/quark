//! `gh` as a worker, git and Setup meet it under a real quarkd or
//! `quarkd gh-shim`, with a locked system keyring. Each test has a bus of its
//! own with a fake Secret Service, and a fake `gh`: never the keyring or the
//! login of the person running them.
#![cfg(target_os = "linux")]

#[path = "../../quark-gh/tests/fake/mod.rs"]
mod fake;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use fake::{Bus, FakeKeyring};
use tokio::process::Command;

/// Far shorter than the prompt nobody answers, longer than all else here.
const LIMIT: Duration = Duration::from_secs(20);

/// A home with a fake `gh`, Quark's wrapper before it, and nothing of the
/// person's own environment.
struct Machine {
    dir: tempfile::TempDir,
    bus: String,
}

impl Machine {
    fn new(bus: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fake::gh(dir.path());
        fake::gh_login(dir.path(), true);
        quark_gh::shim::install(&dir.path().join("shims"), Path::new(quarkd())).unwrap();
        Self {
            dir,
            bus: bus.into(),
        }
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// `program` with the wrapper first on `PATH`, or without it.
    fn command(&self, program: &str, wrapped: bool) -> Command {
        let mut path = format!("{}:/usr/bin:/bin", self.at("bin").display());
        if wrapped {
            path = format!("{}:{path}", self.at("shims").display());
        }
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("GH_CONFIG_DIR", self.at("config"))
            .env("DBUS_SESSION_BUS_ADDRESS", &self.bus)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.dir.path())
            .stdin(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        c
    }
}

fn quarkd() -> &'static str {
    env!("CARGO_BIN_EXE_quarkd")
}

/// What `c` printed, or `None` when it was still running at `limit`.
async fn said(c: &mut Command, limit: Duration) -> Option<(String, String)> {
    let child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let group = rustix::process::Pid::from_raw(child.id().unwrap() as i32).unwrap();
    match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(out) => {
            let out = out.unwrap();
            let text = |b| String::from_utf8_lossy(b).trim().to_string();
            Some((text(&out.stdout), text(&out.stderr)))
        }
        Err(_) => {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            None
        }
    }
}

#[tokio::test]
async fn a_workers_gh_never_waits_for_a_prompt() {
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    let m = Machine::new(&bus.address);
    let token = ["auth", "token"];

    // Unlocked: the login in the keyring is used, as without Quark.
    keyring.change(|k| {
        k.items.insert(1, Default::default());
    });
    let out = said(m.command("gh", true).args(token), LIMIT).await;
    assert_eq!(out, Some(("keyring".into(), String::new())));

    keyring.change(|k| k.locked = true);
    let out = said(m.command("gh", true).args(token), LIMIT).await;
    assert_eq!(out, Some(("file".into(), String::new())));

    // Its login is in the keyring: the worker reads why, and what to do.
    fake::gh_login(m.dir.path(), false);
    let (_, why) = said(m.command("gh", true).args(token), LIMIT)
        .await
        .unwrap();
    assert!(why.contains("the system keyring is locked"), "{why}");
    assert!(why.contains(quark_gh::SIGN_IN), "{why}");

    // A token in the environment is all it needs.
    let mut c = m.command("gh", true);
    let out = said(c.args(token).env("GH_TOKEN", "made-up"), LIMIT).await;
    assert_eq!(out, Some(("env".into(), String::new())));
    assert_eq!(keyring.prompts_shown(), 0, "nobody was asked");

    // A keyring that never answers.
    fake::gh_login(m.dir.path(), true);
    keyring.change(|k| k.silent = true);
    let out = said(m.command("gh", true).args(token), LIMIT).await;
    assert_eq!(out, Some(("file".into(), String::new())));
    keyring.change(|k| k.silent = false);

    // The bug these are about: `gh` itself asks, and waits.
    let bare = said(m.command("gh", false).args(token), Duration::from_secs(2)).await;
    assert_eq!(bare, None, "the fake gh waits without the wrapper");
    assert!(keyring.prompts_shown() > 0);
}

/// A refreshable login in the file needs no advice from the shim, and a
/// command that succeeds gets none even when the login is keyring-only.
#[tokio::test]
async fn the_shim_advises_only_after_a_login_failure() {
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| k.locked = true);
    let m = Machine::new(&bus.address);
    fake::gh_login_refreshable(m.dir.path());
    let out = said(m.command("gh", true).args(["auth", "token"]), LIMIT).await;
    assert_eq!(out, Some(("file".into(), String::new())));

    // Keyring-only login, but this `gh` succeeds: no advice in front of it.
    fake::gh_login(m.dir.path(), false);
    std::fs::write(m.at("bin/gh"), "#!/bin/sh\necho ok\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(m.at("bin/gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = said(m.command("gh", true).args(["auth", "token"]), LIMIT).await;
    assert_eq!(out, Some(("ok".into(), String::new())));

    // The same login, now failing for want of a login: advice follows it.
    std::fs::write(
        m.at("bin/gh"),
        "#!/bin/sh\necho 'To get started with GitHub CLI, please run:  gh auth login' >&2\nexit 4\n",
    )
    .unwrap();
    let (_, why) = said(m.command("gh", true).args(["auth", "token"]), LIMIT)
        .await
        .unwrap();
    assert!(why.contains(quark_gh::SIGN_IN), "{why}");
    assert_eq!(keyring.prompts_shown(), 0, "nobody was asked");
}

/// The other ways a worker gets to `gh`: a login shell that sets `PATH`
/// anew, and git, whose config names `gh` by its path. Through the
/// environment a real quarkd gives what it starts.
#[tokio::test]
async fn login_shells_and_git_use_the_wrapper_too() {
    let bus = Bus::start();
    let keyring = FakeKeyring::start(&bus).await;
    keyring.change(|k| k.locked = true);
    let m = Machine::new(&bus.address);
    let gh = m.at("bin/gh");
    // Debian's /etc/profile does this.
    std::fs::write(
        m.at(".bash_profile"),
        format!("PATH={}:/usr/bin:/bin\n", m.at("bin").display()),
    )
    .unwrap();
    std::fs::write(m.at("own-env"), "OWN=read\n").unwrap();
    // What `gh auth setup-git` writes, for a helper that says what it is.
    std::fs::write(
        m.at(".gitconfig"),
        format!(
            "[credential \"https://github.com\"]\n\thelper =\n\thelper = !{} auth git-credential\n",
            gh.display()
        ),
    )
    .unwrap();
    // Quark starts tmux to read its version; this one keeps what it got,
    // which is what a worker, a coordinator and a rule's command get.
    let got = m.at("environ");
    let tmux = m.at("bin/tmux");
    let made = std::process::Command::new("sh")
        .args(["-c", r#"printf '%s\n' '#!/bin/sh' "cat /proc/\$\$/environ >'$2.new' && mv '$2.new' '$2'" 'echo tmux 3.4' >"$1" && chmod 755 "$1""#, "sh"])
        .args([&tmux, &got])
        .status()
        .unwrap();
    assert!(made.success());
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let home = m.at("quark");
    let _quarkd = m
        .command(quarkd(), false)
        .arg("--home")
        .arg(&home)
        .args(["--engine", "stub", "--listen", &port.to_string()])
        .env("BASH_ENV", "$HOME/own-env")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let url = format!("http://{port}/v1/setup");
    let started = Instant::now();
    while reqwest::get(&url).await.is_err() {
        assert!(started.elapsed() < LIMIT * 2, "quarkd did not start");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let env = environment(&got);
    let run = |program: &str, args: &[&str]| {
        let mut c = m.command(program, false);
        c.args(args).envs(env.clone());
        c
    };

    let out = said(&mut run("bash", &["-lc", "gh auth token"]), LIMIT).await;
    assert_eq!(out, Some(("file".into(), String::new())));
    // As a coordinator starts: dash, then the agent's own `bash -lc`. The
    // person's own BASH_ENV is still read.
    for nested in ["gh auth token", "bash -lc 'gh auth token'"] {
        let out = said(&mut run("sh", &["-c", nested]), LIMIT).await;
        assert_eq!(out, Some(("file".into(), String::new())), "{nested}");
    }
    let out = said(&mut run("bash", &["-c", "echo $OWN"]), LIMIT).await;
    assert_eq!(out, Some(("read".into(), String::new())));

    let fill = "printf 'protocol=https\\nhost=github.com\\n\\n' | GIT_TERMINAL_PROMPT=0 git credential fill";
    // The fake answers with where its login was, which git can't use; that
    // git came back at all is the point.
    let out = said(&mut run("sh", &["-c", fill]), LIMIT).await;
    assert!(out.is_some(), "git waited for gh's prompt");
    assert_eq!(keyring.prompts_shown(), 0, "nobody was asked");
    // A repository's own helper, not the global `gh` one, is kept: the
    // helpers are read where git runs, not where quarkd started.
    let repo = m.at("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .env("PATH", "/usr/bin:/bin")
        .status()
        .unwrap();
    let own = m.at("own-helper");
    std::fs::write(
        &own,
        "#!/bin/sh\ncat >/dev/null\necho username=repo-override\necho password=repo-override\n",
    )
    .unwrap();
    std::process::Command::new("chmod")
        .args(["755"])
        .arg(&own)
        .status()
        .unwrap();
    std::fs::write(
        repo.join(".git/config"),
        format!("[credential]\n\thelper =\n\thelper = !{}\n", own.display()),
    )
    .unwrap();
    let mut c = m.command("sh", false);
    c.args(["-c", fill]).envs(env.clone()).current_dir(&repo);
    let out = said(&mut c, LIMIT).await;
    let Some((stdout, _stderr)) = out else {
        panic!("git waited for the global helper in a repository with its own");
    };
    assert!(stdout.contains("username=repo-override"), "{stdout}");
    assert_eq!(keyring.prompts_shown(), 0, "nobody was asked");
    let bare = said(
        m.command("sh", false).args(["-c", fill]),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(bare, None, "git waits without the wrapper");
}

/// The variables the wrapper needs, from a copy of `/proc/<pid>/environ`.
fn environment(file: &Path) -> Vec<(String, String)> {
    let text = std::fs::read(file).expect("quarkd did not look for tmux");
    let vars = String::from_utf8_lossy(&text).into_owned();
    let of_quark = |k: &str| {
        ["PATH", "QUARK_OWN_BASH_ENV"].contains(&k)
            || k.starts_with("GIT_CONFIG_")
            || k.starts_with("BASH_")
    };
    vars.split_terminator('\0')
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| of_quark(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}
