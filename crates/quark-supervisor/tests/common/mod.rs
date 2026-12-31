//! Test parts: a git repo with real linked worktrees, a fake agent that
//! speaks the file protocol, and a supervisor wired to them.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use quark_core::isolation::ProcessSpec;
use quark_core::session::SessionBackend;
use quark_core::worktree::{
    Holder, LandedWork, ProviderStatus, ReturnOutcome, Worktree, WorktreeProvider, WorktreeRequest,
};
use quark_core::{
    CoreError, EventLog, HostId, Isolation, IsolationMode, ProjectId, Result, TaskId,
};
use quark_harness::ManifestRegistry;
use quark_supervisor::{Assignment, Config, SpawnRequest, Supervisor};

/// Write a stand-in script through a child process, so the
/// file is closed (and executable) before any test runs it:
/// writing it from this process and running it at once races
/// with another thread's child still holding it open
/// ("Text file busy").
pub fn write_script(path: &Path, script: impl AsRef<str>) {
    use std::io::Write;
    let mut sh = std::process::Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = sh.stdin.take().unwrap();
    stdin.write_all(script.as_ref().as_bytes()).unwrap();
    drop(stdin);
    assert!(sh.wait().unwrap().success(), "writing {}", path.display());
}

/// A fake agent: prints a prompt, logs its arguments and every line it
/// reads next to its status file, and acts on a few words. A line that
/// starts with a bare Escape before a paste (an interrupt, then a message)
/// is logged as `<interrupt>` first.
const AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
# Tests read the token the supervisor gave this worker, and only
# this; it is never printed and no hash is compared.
if [ -n "$QUARK_WORKER_TOKEN" ]; then printf '%s' "$QUARK_WORKER_TOKEN" > "$dir/token.tmp" && mv -f "$dir/token.tmp" "$dir/token"; fi
echo "args: $*" >> "$dir/received"
echo "fake agent ready"
esc=$(printf '\033')
while IFS= read -r line; do
  case "$line" in "$esc$esc"*) echo "<interrupt>" >> "$dir/received" ;; esac
  clean=$(printf '%s' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g')
  printf '%s\n' "$clean" >> "$dir/received"
  case "$clean" in
    /exit) exit 0 ;;
    # Clear first: the brief a spawn types and the note a recovery types
    # are echoed on the screen, and would otherwise make two exits on the
    # same agent state show different screens.
    crash*) printf '\033[2J\033[H'; echo "fake agent ready"; echo "crashing on: $clean"; exit 3 ;;
    ask*) echo "needs-decision [key=k1]: which way?" >> "$QUARK_STATUS_FILE" ;;
    block*) echo "blocked: waiting on a token" >> "$QUARK_STATUS_FILE" ;;
    resume*) echo "working: back at it" >> "$QUARK_STATUS_FILE" ;;
    ship*) echo "done: PR https://github.com/o/r/pull/7 checks green" >> "$QUARK_STATUS_FILE" ;;
    finish*) echo "done: finished" >> "$QUARK_STATUS_FILE" ;;
    none*) echo "done: no pull request is meant; report only" >> "$QUARK_STATUS_FILE" ;;
    commit*) echo x > file.txt && git add file.txt && git commit -qm x ;;
    printenv*) printf 'SIDECAR_URL=%s\n' "${SIDECAR_URL:-}" >> "$dir/received" ;;
  esac
done
"#;

pub struct Env {
    pub dir: tempfile::TempDir,
    pub repo: PathBuf,
    pub agent: PathBuf,
    pub manifests: Arc<ManifestRegistry>,
    pub worktrees: Arc<GitWorktrees>,
}

impl Env {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("README"), "hi\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "init"]);
        let agent = dir.path().join("agent.sh");
        std::fs::write(&agent, AGENT).unwrap();
        let manifest = |id: &str, efforts: &str, interrupt: &str| {
            quark_harness::parse(&format!(
                r#"
schema = 1
id = "{id}"
name = "Fake agent"
efforts = {efforts}
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}"]
prompt_via = "paste"
resume = ["--continue"]
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["fake agent ready"]
stall_patterns = ["connection was interrupted"]
fatal_patterns = ["Variant unavailable"]
[keys]
interrupt = ["{interrupt}"]
exit = "/exit"
"#,
                agent = agent.display()
            ))
            .unwrap()
        };
        // Like OpenCode: Quark picks the conversation's id, and a resume
        // is the same command with that id and the model.
        let ses = quark_harness::parse(&format!(
            r#"
schema = 1
id = "ses"
name = "Fake session agent"
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}", "--prompt={{prompt}}"]
prompt_via = "argv"
resume_argv = ["sh", "{agent}", "--prompt={{prompt}}"]
optional = [["--model", "{{model}}"], ["--session", "{{agent_session}}"]]
session_id = "ses_{{uuid}}"
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["fake agent ready"]
stall_patterns = ["connection was interrupted"]
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
            agent = agent.display()
        ))
        .unwrap();
        // Like Claude Code and IBM Bob: `prepare_folder` writes their
        // settings under `agent_home`, so a corrupt settings file fails
        // the launch and a Bob settings file without the outside-workspace
        // opt-in warns without failing it.
        let prepared = |id: &str, install: &str| {
            quark_harness::parse(&format!(
                r#"
schema = 1
id = "{id}"
name = "Prepared fake agent"
efforts = ["low", "high"]
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}"]
prompt_via = "paste"
resume = ["--continue"]
[hooks]
install = "{install}"
events = {{ Stop = "turn_end" }}
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["fake agent ready"]
stall_patterns = ["connection was interrupted"]
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
                agent = agent.display()
            ))
            .unwrap()
        };
        // Like OpenCode: Quark picks the session id, and the harness is
        // wired through a plugin install, which is what the settle
        // decision keys on.
        let oc = quark_harness::parse(&format!(
            r#"
schema = 1
id = "oc"
name = "Fake OpenCode"
efforts = ["low", "high"]
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}", "--prompt={{prompt}}"]
prompt_via = "argv"
resume_argv = ["sh", "{agent}", "--prompt={{prompt}}"]
optional = [["--model", "{{model}}"], ["--session", "{{agent_session}}"]]
session_id = "ses_{{uuid}}"
[hooks]
install = "opencode-plugin"
events = {{ Stop = "turn_end" }}
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["fake agent ready"]
stall_patterns = ["connection was interrupted"]
fatal_patterns = ["Variant unavailable"]
[keys]
interrupt = ["Escape", "Escape"]
exit = "/exit"
"#,
            agent = agent.display()
        ))
        .unwrap();
        let worktrees = Arc::new(GitWorktrees::new(dir.path().join("pool")));
        Self {
            manifests: Arc::new(ManifestRegistry::with([
                // Like Bob: a second Enter after a paste, so the gate
                // on that Enter is exercised.
                quark_harness::parse(&format!(
                    r#"
schema = 1
id = "enter"
name = "Fake agent with a second Enter"
efforts = ["low", "high"]
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}"]
prompt_via = "paste"
resume = ["--continue"]
enter_again_ms = 200
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["fake agent ready"]
stall_patterns = ["connection was interrupted"]
fatal_patterns = ["Variant unavailable"]
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
                    agent = agent.display()
                ))
                .unwrap(),
                manifest("fake", r#"["low", "high"]"#, "C-c"),
                // Like Bob: no model or effort to choose.
                manifest("plain", "[]", "C-c"),
                // Like Kiro: Escape interrupts a turn and leaves it running.
                manifest("esc", r#"["low", "high"]"#, "Escape"),
                oc,
                ses,
                prepared("claudeish", "claude-settings"),
                prepared("bobish", "bob-settings"),
            ])),
            dir,
            repo,
            agent,
            worktrees,
        }
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir.path().join("events.db")
    }

    pub fn log(&self) -> Arc<dyn EventLog> {
        Arc::new(quark_eventlog::SqliteEventLog::open(self.log_path()).unwrap())
    }

    pub fn config(&self) -> Config {
        let mut c = Config::new(HostId::from("h"), self.dir.path().join("state"));
        c.agent_home = Some(self.dir.path().join("agent-home"));
        c.ready_timeout = Duration::from_secs(5);
        c.ready_quiet = Duration::from_millis(200);
        c.ready_settle = Duration::from_millis(100);
        c.exit_grace = Duration::from_millis(500);
        c
    }

    pub async fn supervisor(&self, sessions: Arc<dyn SessionBackend>) -> Supervisor {
        self.supervisor_with(sessions, self.config()).await
    }

    pub async fn supervisor_with(
        &self,
        sessions: Arc<dyn SessionBackend>,
        config: Config,
    ) -> Supervisor {
        self.supervisor_with_isolation(sessions, config, Arc::new(NativeOnly))
            .await
    }

    pub async fn supervisor_with_isolation(
        &self,
        sessions: Arc<dyn SessionBackend>,
        config: Config,
        isolation: Arc<dyn Isolation>,
    ) -> Supervisor {
        Supervisor::open(
            self.log(),
            self.manifests.clone(),
            self.worktrees.clone(),
            sessions,
            isolation,
            config,
        )
        .await
        .unwrap()
    }

    pub fn request(&self, task: &str) -> SpawnRequest {
        SpawnRequest {
            project: ProjectId::from("p"),
            task: TaskId::from(task),
            assignment: Assignment {
                title: format!("task {task}"),
                brief: "Fix the parser.".into(),
                repo: self.repo.clone(),
                branch: format!("quark/{task}"),
                base: None,
                harness: "fake".into(),
                model: None,
                effort: Some("high".into()),
                isolation: IsolationMode::Native,
                policy: Default::default(),
                env: BTreeMap::new(),
                host: None,
            },
        }
    }
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Linked worktrees made with `git worktree add`, with the landed-work
/// check on return.
pub struct GitWorktrees {
    root: PathBuf,
    held: Mutex<BTreeMap<String, Worktree>>,
}

impl GitWorktrees {
    pub fn new(root: PathBuf) -> Self {
        std::fs::create_dir_all(&root).unwrap();
        Self {
            root,
            held: Mutex::default(),
        }
    }

    pub fn held(&self) -> usize {
        self.held.lock().unwrap().len()
    }

    /// Kept while it has unlanded work; with `merged`, unpushed commits
    /// alone do not keep it.
    fn give_back(&self, id: &str, merged: bool) -> Result<ReturnOutcome> {
        let wt = self
            .held
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(id.into()))?;
        let dirty = !git(&wt.path, &["status", "--porcelain"]).trim().is_empty();
        let ahead: u32 = git(&wt.path, &["rev-list", "--count", "main..HEAD"])
            .trim()
            .parse()
            .unwrap();
        let work = LandedWork {
            uncommitted: dirty,
            unpushed_commits: ahead,
        };
        if dirty || (!merged && !work.is_landed()) {
            return Ok(ReturnOutcome::Kept { work });
        }
        git(
            &wt.repo,
            &["worktree", "remove", "--force", wt.path.to_str().unwrap()],
        );
        self.held.lock().unwrap().remove(id);
        Ok(ReturnOutcome::Returned)
    }
}

#[async_trait]
impl WorktreeProvider for GitWorktrees {
    async fn get(&self, r: &WorktreeRequest) -> Result<Worktree> {
        let id = format!("wt-{}", r.task);
        let path = self.root.join(&id);
        // Taken again, like the clone provider: the same worktree, or, when
        // its directory is gone, the task's branch checked out again.
        if let Some(wt) = self.held.lock().unwrap().get(&id).cloned() {
            if !wt.path.exists() {
                git(&r.repo, &["worktree", "prune"]);
                git(
                    &r.repo,
                    &["worktree", "add", "-q", path.to_str().unwrap(), &r.branch],
                );
            }
            return Ok(wt);
        }
        git(
            &r.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &r.branch,
                path.to_str().unwrap(),
                r.base.as_deref().unwrap_or("HEAD"),
            ],
        );
        let wt = Worktree {
            id: id.clone(),
            path,
            repo: r.repo.clone(),
            branch: r.branch.clone(),
            holder: Holder::Task {
                task: r.task.clone(),
            },
        };
        self.held.lock().unwrap().insert(id, wt.clone());
        Ok(wt)
    }

    async fn return_worktree(&self, wt: &Worktree) -> Result<ReturnOutcome> {
        self.give_back(&wt.id, false)
    }

    async fn return_merged(&self, wt: &Worktree) -> Result<ReturnOutcome> {
        self.give_back(&wt.id, true)
    }

    async fn discard_worktree(&self, wt: &Worktree) -> Result<ReturnOutcome> {
        let id = wt.id.as_str();
        let wt = self
            .held
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| CoreError::NotFound(id.into()))?;
        git(
            &wt.repo,
            &["worktree", "remove", "--force", wt.path.to_str().unwrap()],
        );
        Ok(ReturnOutcome::Returned)
    }

    async fn lease(&self, _r: &WorktreeRequest, _owner: &str) -> Result<Worktree> {
        Err(CoreError::Unsupported("lease".into()))
    }

    async fn status(&self) -> Result<ProviderStatus> {
        Ok(ProviderStatus::default())
    }
}

/// The real host isolation (sandbox detection plus the
/// process-only wrapper), for tests that exercise the wrapper.
pub struct RealIsolation(pub std::sync::Arc<quark_isolation::HostIsolation>);

#[async_trait]
impl Isolation for RealIsolation {
    fn modes(&self) -> Vec<IsolationMode> {
        self.0.modes()
    }

    async fn wrap(&self, spec: &ProcessSpec) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        self.0.wrap(spec).await
    }

    async fn wrap_process_only(
        &self,
        spec: &ProcessSpec,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        <quark_isolation::HostIsolation as Isolation>::wrap_process_only(&self.0, spec).await
    }

    async fn check_process_only(&self) -> Result<(), String> {
        <quark_isolation::HostIsolation as Isolation>::check_process_only(&self.0).await
    }

    async fn process_only_exe(&self) -> Result<std::path::PathBuf, String> {
        <quark_isolation::HostIsolation as Isolation>::process_only_exe(&self.0).await
    }

    async fn wrap_process_only_at(
        &self,
        spec: &ProcessSpec,
        exe: &std::path::Path,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        <quark_isolation::HostIsolation as Isolation>::wrap_process_only_at(&self.0, spec, exe)
            .await
    }

    fn sandbox_backend(&self) -> quark_core::SandboxBackend {
        self.0.sandbox_backend()
    }

    async fn sandbox_exe(&self) -> Result<PathBuf, String> {
        <quark_isolation::HostIsolation as Isolation>::sandbox_exe(&self.0).await
    }

    async fn wrap_sandbox_at(
        &self,
        spec: &ProcessSpec,
        exe: &std::path::Path,
        token: &std::path::Path,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        <quark_isolation::HostIsolation as Isolation>::wrap_sandbox_at(&self.0, spec, exe, token)
            .await
    }
}

/// What a fake process-only host answers, so the supervisor's
/// launch decision is tested the same way on every host, not only
/// where bubblewrap really works.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FakeProcessOnly {
    /// The check passes and wrapping returns the command as given
    /// (marked in the environment, like the real wrapper).
    Usable,
    /// The check says the mode cannot be used.
    CheckNo,
    /// The check passes but wrapping fails.
    WrapFails,
}

pub struct FakeIsolation(pub FakeProcessOnly);

#[async_trait]
impl Isolation for FakeIsolation {
    fn modes(&self) -> Vec<IsolationMode> {
        vec![IsolationMode::Native]
    }

    async fn wrap(&self, spec: &ProcessSpec) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        Ok((spec.argv.clone(), spec.env.clone()))
    }

    async fn wrap_process_only(
        &self,
        spec: &ProcessSpec,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        match self.0 {
            FakeProcessOnly::Usable => {
                let mut env = spec.env.clone();
                env.insert("QUARK_ISOLATION".into(), "bubblewrap-process-only".into());
                Ok((spec.argv.clone(), env))
            }
            FakeProcessOnly::CheckNo => Ok((spec.argv.clone(), spec.env.clone())),
            FakeProcessOnly::WrapFails => Err(quark_core::CoreError::Unsupported(
                "fake: wrapping failed".into(),
            )),
        }
    }

    async fn check_process_only(&self) -> Result<(), String> {
        match self.0 {
            FakeProcessOnly::Usable | FakeProcessOnly::WrapFails => Ok(()),
            FakeProcessOnly::CheckNo => Err("fake: no bubblewrap".into()),
        }
    }

    async fn process_only_exe(&self) -> Result<std::path::PathBuf, String> {
        match self.0 {
            FakeProcessOnly::Usable | FakeProcessOnly::WrapFails => {
                Ok(std::path::PathBuf::from("/fake/bwrap"))
            }
            FakeProcessOnly::CheckNo => Err("fake: no bubblewrap".into()),
        }
    }

    async fn wrap_process_only_at(
        &self,
        spec: &ProcessSpec,
        _exe: &std::path::Path,
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        self.wrap_process_only(spec).await
    }
}

/// Isolation that runs everything as given.
pub struct NativeOnly;

#[async_trait]
impl Isolation for NativeOnly {
    fn modes(&self) -> Vec<IsolationMode> {
        vec![IsolationMode::Native]
    }

    async fn wrap(&self, spec: &ProcessSpec) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        Ok((spec.argv.clone(), spec.env.clone()))
    }
}

/// Polls `f` until it returns true or a few seconds pass.
pub async fn eventually(what: &str, mut f: impl AsyncFnMut() -> bool) {
    for _ in 0..100 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Lines the fake agent of `generation` has read.
pub fn received(env: &Env, task: &str, generation: &str) -> Vec<String> {
    let path = env
        .dir
        .path()
        .join("state/p")
        .join(task)
        .join(generation)
        .join("received");
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}
