//! Worker hosts as the supervisor sees them: where a remote worker's
//! generation files go and how it reaches quarkd
//! (`docs/engine/remote-workers.md`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use quark_core::{HarnessManifest, HostId, ProjectId, Result};

use crate::launch::WorkerUrls;

/// File the remote launcher sources the worker's environment from, in the
/// generation directory. It removes it once read.
pub const ENV_FILE: &str = "env";

/// The worker hosts quarkd is connected to.
#[async_trait]
pub trait WorkerHosts: Send + Sync {
    /// `host`, connected: woken first if it is asleep, then waited for
    /// while it connects. An error when it does not come up in time.
    async fn ready(&self, host: &HostId) -> Result<Arc<dyn HostPlace>>;

    /// `host` while it is connected, without waking it.
    fn connected(&self, host: &HostId) -> Option<Arc<dyn HostPlace>>;

    /// Ask `host` to wake and connect, without waiting for it: a worker
    /// there has something to be told.
    fn wake(&self, host: &HostId);

    /// Whether a worker lost with `host` may be started there again now.
    /// Everyone lost with a host at once, started again at once, can take it
    /// down the same way; `false` keeps one waiting for the next pass.
    fn may_restart(&self, _host: &HostId) -> bool {
        true
    }
}

/// What a worker host's worktree check says about commits on no remote.
/// `NotAsked` is a relay too old to know the question; `Unknown` is a
/// relay that answered but git could not say. Neither is "nothing
/// there", and neither may block a task or a merge for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unpushed {
    Known(u32),
    Unknown,
    NotAsked,
}

/// One connected worker host.
#[async_trait]
pub trait HostPlace: Send + Sync {
    /// Where generations' files live on the host, as the supervisor's
    /// `state_dir` is here.
    fn state_dir(&self) -> PathBuf;

    /// Where workers on the host reach the worker protocol.
    fn worker_urls(&self) -> WorkerUrls;

    /// Write `bytes` to `path` on the host, readable by its user only,
    /// making its directory (also private) first.
    async fn write_private(&self, path: &Path, bytes: &[u8]) -> Result<()>;

    /// Variables `project`'s workers there start with, such as references
    /// to the Project's credentials (`QUARK_SECRET_<VAR>=keychain:<service>`).
    fn env(&self, _project: &ProjectId) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// The bytes of `path` on the host from `offset` to its end, and where
    /// they start: `offset`, or `0` when the file is now shorter (it was
    /// replaced). A missing file is empty.
    async fn read_from(&self, path: &Path, offset: u64) -> Result<(u64, Vec<u8>)>;

    /// As [`HostPlace::read_from`], with the file's identity when it can be
    /// read, so a status-file line carries its position in the file.
    /// `None` identity when it cannot: lines then answer as before.
    async fn read_from_marked(
        &self,
        path: &Path,
        offset: u64,
    ) -> Result<(u64, Vec<u8>, Option<String>)> {
        let (start, bytes) = self.read_from(path, offset).await?;
        Ok((start, bytes, None))
    }

    /// The file's identity and length as it stands now, when they can be
    /// read: the mark a delivery records for it. `None` when they cannot
    /// be read (missing file, older relay): delivery then records no
    /// mark and status-file lines answer as before.
    async fn file_mark(&self, _path: &Path) -> Result<Option<quark_core::worker::StatusMark>> {
        Ok(None)
    }

    /// Remove `path` on the host; absent is fine.
    async fn remove(&self, path: &Path) -> Result<()>;

    /// Put back the conversation of the stopped worker in `cwd`, from its
    /// copy off the host, if the host lost it since `since` (it was
    /// replaced, or came back as it was earlier). Returns whether it did.
    async fn restore_conversation(
        &self,
        _manifest: &HarnessManifest,
        _cwd: &Path,
        _since: Option<std::time::SystemTime>,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Whether the harness has logged a conversation in `cwd` on the host
    /// at or after `since`, as [`crate::Conversations`] reads this machine,
    /// so a worker there can resume it. A host that cannot tell says no.
    async fn has_conversation(
        &self,
        _manifest: &HarnessManifest,
        _cwd: &Path,
        _since: Option<std::time::SystemTime>,
    ) -> Result<bool> {
        Ok(false)
    }

    /// Whether the host's OpenCode database holds a session with exactly
    /// `session`, as [`crate::Conversations::session_exists`] reads this
    /// machine, so a worker there that resumes by id can resume, be
    /// parked and be woken like a local one. `None` when the host's relay
    /// is too old to know the question: not proof, so the caller starts
    /// fresh at once and does not park. [`quark_harness::opencode::SessionState::Unknown`]
    /// when it cannot tell (a locked or unreadable database, a malformed
    /// id): the caller asks again over about a minute before starting
    /// fresh. An `Err` means the check did not run (the link ended) and
    /// is likewise "cannot tell".
    async fn opencode_session_exists(
        &self,
        _session: &str,
    ) -> Result<Option<quark_harness::opencode::SessionState>> {
        Ok(None)
    }

    /// Whether the host's OpenCode database has a background job still
    /// running for `session` created at or after `since_ms` (the start
    /// of the current generation). `None` when the relay is too old to
    /// know the question: not proof that nothing runs, so the caller
    /// treats it as cannot-tell. An `Err` means the check did not run.
    async fn opencode_running_jobs(
        &self,
        _session: &str,
        _since_ms: i64,
    ) -> Result<Option<quark_harness::opencode::BackgroundJobs>> {
        Ok(None)
    }

    /// Whether each OpenCode configuration variable is set in the
    /// environment a worker's session there starts with, as a session
    /// made exactly as a worker's reports it — never a value, which can
    /// hold API keys. `None` when it could not be told (the probe did
    /// not run or did not answer); an `Err` means the link ended. Both
    /// are "not proven", so the caller starts OpenCode without Quark's
    /// tools rather than take over a variable the person may use.
    async fn opencode_config_set(&self) -> Result<Option<quark_harness::opencode::ConfigPresence>> {
        Ok(None)
    }

    /// Whether the worker screen process `pid` still has its own
    /// `opencode serve --stdio` child, and whether `session` is
    /// claimed by another server, as the host's relay reports.
    /// `None` when the relay is too old to know the question:
    /// "cannot tell", never gone.
    async fn opencode_server(
        &self,
        _pid: u32,
        _session: &str,
        _gone_since_ms: Option<i64>,
        _last_turn_ms: Option<i64>,
        _mark_only: bool,
    ) -> Result<Option<ServerAnswer>> {
        Ok(None)
    }

    /// Settle one of Quark's own ended workers' OpenCode sessions in
    /// the host's database, as on this machine. `None` when the
    /// host's relay is too old to know the request: not a failure, so
    /// the caller does not retry. An `Err` means the settle did not
    /// run (the link ended, it timed out, or the answer was
    /// unreadable) and is retried by the caller.
    async fn opencode_settle(
        &self,
        _session: &str,
        _claim_deadline: Option<std::time::SystemTime>,
    ) -> Result<Option<crate::opencode_settle::SettleOutcome>> {
        Ok(None)
    }

    /// Ask a settle of `session` running there to stop cleanly and
    /// wait, bounded, until it has. `None` when the relay is too
    /// old to know the request (it never ran a settle, so nothing
    /// waits).
    async fn opencode_settle_cancel(
        &self,
        _session: &str,
        _within: std::time::Duration,
    ) -> Result<Option<SettleCancel>> {
        Ok(None)
    }

    /// Commits in `worktree` that are on no remote, as the relay's
    /// `worktree` command reads them there (the same check as this
    /// machine's [`quark_worktree::checks::unpushed_commits_in`]).
    /// `NotAsked` when the relay is too old to know the question. An
    /// `Err` means the check did not run (the link ended or timed out).
    async fn unpushed_commits(
        &self,
        _worktree: &quark_core::worktree::Worktree,
    ) -> Result<Unpushed> {
        Ok(Unpushed::NotAsked)
    }

    /// What `worktree` holds past `head_sha`, by content, as
    /// [`quark_worktree::checks::local_work_in`] reads it here.
    /// `None` when the relay is too old to know the question. An `Err`
    /// means the check did not run (the link ended or timed out).
    async fn local_work(
        &self,
        _worktree: &quark_core::worktree::Worktree,
        _head_sha: &str,
        _query: &quark_worktree::checks::LocalWorkQuery,
    ) -> Result<Option<quark_worktree::checks::LocalWork>> {
        Ok(None)
    }

    /// Prepare the harness's own config there for `folder` as
    /// `quark_harness::prepare_folder` does here. `Some(true)` when the
    /// harness's hooks reach quarkd, as `quark_harness::hooks_reach_quark`.
    async fn prepare(
        &self,
        manifest: &HarnessManifest,
        folder: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<Option<bool>>;
}

/// What a worker host's relay said about an OpenCode worker's
/// server and session, as [`HostPlace::opencode_server`] returns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerAnswer {
    pub state: quark_harness::opencode::ServerState,
    pub claimed: quark_harness::opencode::Claimed,
    pub claim_ms: Option<i64>,
    /// The host's time when it answered, epoch ms: the domain a
    /// first-Gone time must be kept in for its clock.
    pub now_ms: Option<i64>,
}

/// What a host's cancel of a settle found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleCancel {
    /// Clear to resume as usual.
    Clear,
    /// Clear, but the session is on the settle dummy model with
    /// nothing remembered to restore it: start a new conversation.
    ClearStartFresh,
    /// A settle did not stop in time, or a remembered original
    /// could not be confirmed restored: do not resume beside it.
    NotClear,
}

const AWS_CREDENTIALS_URI: &str = "AWS_CONTAINER_CREDENTIALS_FULL_URI";
const AWS_CREDENTIALS_TOKEN: &str = "AWS_CONTAINER_AUTHORIZATION_TOKEN";

/// A launch's environment as a worker host needs it: an account's config
/// directory is this machine's, so it is dropped, references left for
/// worker hosts (`QUARK_HOST_SECRET_<VAR>`, such as the account's host
/// token) become ordinary ones, AWS credentials served on this machine's
/// loopback give way to the host's own URI for them (through its relay), or
/// are dropped when it has none, and the host's variables are added.
pub fn host_env(
    env: &mut BTreeMap<String, String>,
    manifest: &HarnessManifest,
    host: BTreeMap<String, String>,
) {
    if let Some(var) = manifest.account.as_ref().and_then(|a| a.env.as_ref()) {
        env.remove(var);
    }
    // Credentials served on this machine's loopback aren't on the host's.
    if env
        .get(AWS_CREDENTIALS_URI)
        .is_some_and(|u| u.starts_with("http://127.0.0.1"))
    {
        env.remove(AWS_CREDENTIALS_URI);
    }
    let for_hosts: Vec<String> = env
        .keys()
        .filter(|k| k.starts_with(crate::secrets::HOST_PREFIX))
        .cloned()
        .collect();
    for k in for_hosts {
        let v = env.remove(&k).unwrap_or_default();
        let var = &k[crate::secrets::HOST_PREFIX.len()..];
        if !var.is_empty() {
            env.insert(format!("{}{var}", crate::secrets::PREFIX), v);
        }
    }
    for (k, v) in host {
        env.entry(k).or_insert(v);
    }
    if !env.contains_key(AWS_CREDENTIALS_URI) {
        env.remove(AWS_CREDENTIALS_TOKEN);
    }
}

/// `env` as a file for `sh`'s `.`: one `export K='v'` per line.
pub fn env_file(env: &BTreeMap<String, String>) -> Result<String> {
    let mut out = String::new();
    for (k, v) in env {
        if k.is_empty()
            || k.starts_with(|c: char| c.is_ascii_digit())
            || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(quark_core::CoreError::Invalid(format!(
                "environment variable name {k:?}"
            )));
        }
        out.push_str(&format!("export {k}='{}'\n", v.replace('\'', r"'\''")));
    }
    Ok(out)
}

/// Exit code of a host launch whose worktree is not there: the worker's
/// session ends at once, and recovery takes the worktree again (restoring
/// it from its checkpoint) before the next launch.
pub const NO_WORKTREE: i32 = 97;

/// Under a worker host's home: runs a command so that its `gh` never waits
/// on a keyring prompt there (`quark_gh::shim`). `quark-relay prepare`
/// writes it.
pub const GH_LAUNCHER: &str = ".quark/gh-env";

/// `argv` started in `cwd` after sourcing and removing `env_file`. A
/// missing `cwd` ends it with [`NO_WORKTREE`]: tmux would otherwise start
/// it in the host's home, where the worker would carry on without its work.
/// It starts through [`GH_LAUNCHER`] where the host's relay left one.
pub fn sourced(env_file: &Path, cwd: &Path, argv: Vec<String>) -> Vec<String> {
    let mut v = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!(
            r#"f=$1; d=$2; shift 2; cd "$d" 2>/dev/null || {{ echo "Quark: this worker's worktree $d is not on this worker host" >&2; exit {NO_WORKTREE}; }}; . "$f" && rm -f "$f" || exit; g=$HOME/{GH_LAUNCHER}; [ -x "$g" ] && set -- "$g" "$@"; exec "$@""#
        ),
        "sh".to_string(),
        env_file.to_string_lossy().into_owned(),
        cwd.to_string_lossy().into_owned(),
    ];
    v.extend(argv);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_launch_drops_this_machines_account_dir_and_adds_the_hosts_env() {
        let m = quark_harness::builtin()
            .iter()
            .find(|m| {
                m.account
                    .as_ref()
                    .is_some_and(|a| a.env.as_deref() == Some("CLAUDE_CONFIG_DIR"))
            })
            .unwrap();
        let mut env = BTreeMap::from([
            (
                "CLAUDE_CONFIG_DIR".to_string(),
                "/Users/me/.quark/accounts/a".to_string(),
            ),
            ("A".to_string(), "mine".to_string()),
            (
                "QUARK_HOST_SECRET_CLAUDE_CODE_OAUTH_TOKEN".to_string(),
                "keychain:quark/accounts/a/host-token".to_string(),
            ),
        ]);
        let host = BTreeMap::from([
            ("A".to_string(), "theirs".to_string()),
            (
                "QUARK_SECRET_GH_TOKEN".to_string(),
                "keychain:x".to_string(),
            ),
        ]);
        host_env(&mut env, m, host);
        assert!(!env.contains_key("CLAUDE_CONFIG_DIR"));
        assert_eq!(env["A"], "mine");
        assert_eq!(env["QUARK_SECRET_GH_TOKEN"], "keychain:x");
        assert_eq!(
            env["QUARK_SECRET_CLAUDE_CODE_OAUTH_TOKEN"],
            "keychain:quark/accounts/a/host-token"
        );
        assert!(!env.keys().any(|k| k.starts_with("QUARK_HOST_SECRET_")));
    }

    #[test]
    fn a_host_launch_drops_credentials_served_on_this_machines_loopback() {
        let m = &quark_harness::builtin()[0];
        let mut env = BTreeMap::from([
            (
                AWS_CREDENTIALS_URI.to_string(),
                "http://127.0.0.1:4242/aws/p1".to_string(),
            ),
            (AWS_CREDENTIALS_TOKEN.to_string(), "t".to_string()),
        ]);
        host_env(&mut env, m, BTreeMap::new());
        assert!(env.is_empty(), "{env:?}");
    }

    #[test]
    fn a_host_launch_takes_the_hosts_credentials_uri_and_keeps_the_token() {
        let m = &quark_harness::builtin()[0];
        let mut env = BTreeMap::from([
            (
                AWS_CREDENTIALS_URI.to_string(),
                "http://127.0.0.1:4242/aws/p1".to_string(),
            ),
            (AWS_CREDENTIALS_TOKEN.to_string(), "t".to_string()),
        ]);
        let host = BTreeMap::from([(
            AWS_CREDENTIALS_URI.to_string(),
            "http://127.0.0.1:5151/v1/cloud-credentials/aws/p1".to_string(),
        )]);
        host_env(&mut env, m, host);
        assert_eq!(
            env[AWS_CREDENTIALS_URI],
            "http://127.0.0.1:5151/v1/cloud-credentials/aws/p1"
        );
        assert_eq!(env[AWS_CREDENTIALS_TOKEN], "t");
    }

    #[test]
    fn env_files_quote_values_and_refuse_odd_names() {
        let mut env = BTreeMap::new();
        env.insert("A_1".to_string(), "it's $x".to_string());
        assert_eq!(env_file(&env).unwrap(), "export A_1='it'\\''s $x'\n");
        env.insert("1A".to_string(), String::new());
        assert!(env_file(&env).is_err());
    }

    #[test]
    fn sourced_commands_run_with_the_env_and_remove_it() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(ENV_FILE);
        let mut env = BTreeMap::new();
        env.insert("Q".to_string(), "v w".to_string());
        std::fs::write(&f, env_file(&env).unwrap()).unwrap();
        let argv = sourced(
            &f,
            d.path(),
            vec![
                "sh".into(),
                "-c".into(),
                "printf '%s %s' \"$Q\" \"$PWD\"".into(),
            ],
        );
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir("/")
            .output()
            .unwrap();
        let pwd = d.path().canonicalize().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("v w {}", pwd.display())
        );
        assert!(!f.exists());
    }

    #[test]
    fn a_host_with_the_gh_launcher_starts_workers_through_it() {
        let d = tempfile::tempdir().unwrap();
        let launcher = d.path().join(GH_LAUNCHER);
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        // Written by a child: another test's fork would keep it busy.
        let made = std::process::Command::new("sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\nQ=guarded exec "$@"\n' >"$1" && chmod 755 "$1""#,
                "sh",
            ])
            .arg(&launcher)
            .status()
            .unwrap();
        assert!(made.success());
        let started = |home: &Path| {
            let f = d.path().join(ENV_FILE);
            std::fs::write(&f, "export Q=plain\n").unwrap();
            let argv = sourced(
                &f,
                d.path(),
                vec!["sh".into(), "-c".into(), "printf %s \"$Q\"".into()],
            );
            let out = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .env("HOME", home)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert_eq!(started(d.path()), "guarded");
        assert_eq!(started(&d.path().join("no-relay-yet")), "plain");
    }

    #[test]
    fn a_launch_whose_worktree_is_gone_ends_instead_of_starting_in_home() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(ENV_FILE);
        std::fs::write(&f, "").unwrap();
        let argv = sourced(
            &f,
            &d.path().join("gone"),
            vec!["sh".into(), "-c".into(), "echo started".into()],
        );
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(NO_WORKTREE));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("not on this worker host"));
    }
}
