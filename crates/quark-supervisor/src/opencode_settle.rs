//! Clearing a suspended OpenCode session, through OpenCode's own API.
//!
//! A worker stopped or killed mid-turn leaves its session marked
//! `time_suspended` in OpenCode's database (the mark is set while a session
//! runs, and only a run that ends clears it). The next `opencode serve
//! --service` Quark did not start then resumes every marked session, not
//! just workers'. Quark therefore never starts `--service` against the
//! shared database, and settles its own sessions itself: on a private
//! bare server (which resumes nothing by itself), with every provider
//! pointed at a closed local port, one synthetic message starts the named
//! session and an interrupt ends it, which clears the mark. No request
//! reaches a real provider and no tool from the old turn runs.
//!
//! Only the session id Quark recorded is ever named. Other sessions in
//! the database — the person's own, or one live in another server — are
//! not touched.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

/// How long to wait for the synthetic run to start and for the interrupt
/// to finish it.
const WAIT: Duration = Duration::from_secs(20);

/// The configuration that keeps every provider from being reached: each
/// provider's base URL is a closed local port, so a model call fails at
/// once instead of reaching a real provider. Only the providers named
/// are overridden; the rest of the person's configuration is untouched.
pub fn dead_provider_config(providers: &[String]) -> String {
    let mut map = serde_json::Map::new();
    for p in providers {
        map.insert(
            p.clone(),
            json!({"settings": {"baseURL": "http://127.0.0.1:1/v1", "apiKey": "quark-settle"}}),
        );
    }
    // A dummy provider that exists only in this configuration, for
    // sessions whose own provider cannot be blocked by an override
    // (built-in providers): the settle run switches to it, then back.
    map.insert(
        DUMMY_PROVIDER.into(),
        json!({"name": "Quark settle", "package": "@ai-sdk/openai-compatible",
               "settings": {"baseURL": "http://127.0.0.1:1/v1", "apiKey": "quark-settle"},
               "models": {"dummy": {"name": "dummy", "limit": {"context": 1000, "output": 100}}}}),
    );
    // No plugins and no MCP servers in the private server: the settle
    // run needs neither, and a plugin or server from the person's
    // configuration must not act in it.
    json!({"providers": map, "plugin": [], "mcp": {"servers": {}}}).to_string()
}

/// The settle-only dummy provider, switched to and back from.
pub const DUMMY_PROVIDER: &str = "quark-settle";
pub const DUMMY_MODEL: &str = "dummy";

/// This machine's last boot, in epoch milliseconds, from `/proc/stat`.
pub fn boot_ms() -> Option<i64> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse::<i64>().ok().map(|s| s * 1000);
        }
    }
    None
}

/// Whether the last claim (`time_busy`) is safe to settle: it falls
/// inside a run of Quark's own that has ended (`claim_deadline`), or
/// before this machine last booted. A later claim was made by another
/// server after Quark's run ended, so settling would start a second
/// run beside it. With no recorded end, only a pre-boot claim is
/// safe: the safe side.
pub fn claim_is_safe(
    claim_ms: Option<i64>,
    claim_deadline: Option<SystemTime>,
    boot: Option<i64>,
) -> bool {
    let Some(claim) = claim_ms else {
        return false;
    };
    if let Some(boot) = boot {
        if claim < boot {
            return true;
        }
    }
    match claim_deadline {
        Some(deadline) => {
            let deadline_ms = deadline
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(i64::MAX);
            claim <= deadline_ms
        }
        None => false,
    }
}

/// What a settle attempt ended in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    /// The mark was set, and is clear afterwards.
    Settled,
    /// Not settled, and no harm done: unmarked, live, or a provider
    /// that cannot be blocked for sure.
    Skipped,
    /// The mark was set but the settle did not clear it.
    Failed,
}

/// Whether a session should be settled: marked, not live, and its
/// provider can be blocked by the dead-provider override.
pub fn should_settle(
    mark: quark_harness::opencode::SuspendedMark,
    live_changed: bool,
    provider_blockable: bool,
) -> bool {
    mark == quark_harness::opencode::SuspendedMark::Marked && !live_changed && provider_blockable
}

/// The server password from a `serve` process's first lines.
pub fn server_password(line: &str) -> Option<String> {
    line.split("server password ")
        .nth(1)?
        .split_whitespace()
        .next()
        .map(str::to_string)
}

/// The calls the settle makes, one named session at a time. Kept behind a
/// trait so tests drive it without an OpenCode server.
#[async_trait::async_trait]
pub trait SettleApi: Send + Sync {
    /// Background jobs of `session`, as their ids.
    async fn jobs(&self, session: &str) -> Result<Vec<String>, String>;
    /// Cancel job `id`, quietly: no cancellation notice is queued.
    async fn cancel_job(&self, id: &str) -> Result<(), String>;
    /// Start the session with a synthetic message (it claims the session
    /// and runs until interrupted).
    async fn synthetic(&self, session: &str) -> Result<(), String>;
    /// Whether `session` is running in this server.
    async fn running(&self, session: &str) -> Result<bool, String>;
    /// Interrupt the session's running execution.
    async fn interrupt(&self, session: &str) -> Result<(), String>;
    /// Switch the session's model, for the settle run only.
    async fn switch_model(&self, session: &str, provider: &str, model: &str) -> Result<(), String>;
}

/// Settle `session`: cancel its background jobs quietly, start it with a
/// synthetic message, and interrupt it as soon as it runs. Returns
/// whether the run started and was interrupted. A session that never
/// starts (already clean, or the server cannot claim it) is left alone.
pub async fn settle_with(api: &dyn SettleApi, session: &str) -> bool {
    settle_with_wait(api, session, WAIT).await
}

pub async fn settle_with_wait(api: &dyn SettleApi, session: &str, wait: Duration) -> bool {
    if let Ok(jobs) = api.jobs(session).await {
        for job in jobs {
            // A job that cannot be cancelled is not a reason to leave the
            // session marked; the interrupt below still settles it.
            let _ = api.cancel_job(&job).await;
        }
    }
    if api.synthetic(session).await.is_err() {
        return false;
    }
    // A run that fails at once (dead provider) can end before a poll
    // sees it; the caller judges by the mark afterwards, so only
    // wait briefly for the run to appear before giving up.
    let deadline = tokio::time::Instant::now() + wait.min(Duration::from_secs(2));
    while tokio::time::Instant::now() < deadline {
        match api.running(session).await {
            Ok(true) => {
                if api.interrupt(session).await.is_err() {
                    return false;
                }
                let end = tokio::time::Instant::now() + wait;
                while tokio::time::Instant::now() < end {
                    match api.running(session).await {
                        Ok(false) => return true,
                        Err(_) => return false,
                        Ok(true) => tokio::time::sleep(Duration::from_millis(200)).await,
                    }
                }
                return false;
            }
            Ok(false) => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(_) => return false,
        }
    }
    false
}

/// The provider ids in `opencode debug config` output: the providers
/// in each loaded document (the person's and a project folder's), so a
/// project-level provider is covered too.
pub fn providers_from_debug_config(text: &str) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    if let Ok(Value::Array(docs)) = serde_json::from_str::<Value>(text) {
        for doc in docs {
            if let Some(providers) = doc
                .get("info")
                .and_then(|i| i.get("providers"))
                .and_then(Value::as_object)
            {
                out.extend(providers.keys().cloned());
            }
        }
    }
    out.into_iter().collect()
}

/// The providers a session in `dir` can use, or `None` when OpenCode
/// cannot say: settling without the dead-provider override could reach
/// a real provider, so the caller leaves the session marked instead.
/// Bounded: a stuck `opencode` cannot block the settle.
pub async fn discover_providers(dir: Option<&std::path::Path>) -> Option<Vec<String>> {
    let mut cmd = tokio::process::Command::new("opencode");
    cmd.args(["debug", "config", "--standalone"])
        .kill_on_drop(true);
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let providers = providers_from_debug_config(&String::from_utf8_lossy(&out.stdout));
    (!providers.is_empty()).then_some(providers)
}

/// Whether the session's rows changed during a one-second watch: a
/// session live in another server writes as it works. A stopped one
/// does not change. Relies on `time_updated`/`time_busy`/message count
/// moving while a turn runs; a live session between turns can look
/// stopped, so callers re-check right before starting.
pub async fn session_is_live(db: &std::path::Path, session: &str) -> bool {
    let Some(first) = quark_harness::opencode::session_activity(db, session) else {
        return false;
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    quark_harness::opencode::session_activity(db, session).is_some_and(|second| second != first)
}

/// A free local port for the private server.
fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .ok()?
        .local_addr()
        .ok()
        .map(|a| a.port())
}

/// Settle one OpenCode session on a private bare server, decided by
/// its suspended mark in the database at `db`. Never starts
/// `--service`, and never names any session but `session`. The whole
/// settle is bounded, and the server is killed on every exit path.
pub async fn settle(
    db: &std::path::Path,
    session: &str,
    claim_deadline: Option<SystemTime>,
) -> SettleOutcome {
    let mark = quark_harness::opencode::suspended_mark(db, session);
    if mark == quark_harness::opencode::SuspendedMark::Unmarked {
        return SettleOutcome::Skipped;
    }
    if mark == quark_harness::opencode::SuspendedMark::Unknown {
        tracing::warn!(session, "not settling: cannot read the suspended mark");
        return SettleOutcome::Failed;
    }
    // Who made the last claim? A claim after Quark's own run ended
    // (or after boot, when no end was recorded) was made by another
    // server, so settling would start a second run beside it.
    if !claim_is_safe(
        quark_harness::opencode::session_claim_ms(db, session),
        claim_deadline,
        boot_ms(),
    ) {
        tracing::info!(
            session,
            "not settling: the last claim was made after Quark's run ended"
        );
        return SettleOutcome::Skipped;
    }
    if session_is_live(db, session).await {
        tracing::info!(
            session,
            "not settling yet: the session is live in another server"
        );
        return SettleOutcome::Skipped;
    }
    let dir = quark_harness::opencode::session_directory(db, session);
    // The folder is often gone (worktree returned or reused). Then
    // discover from the person's configuration only; a provider only
    // a project folder defined cannot be blocked, and the dummy
    // switch below covers the rest.
    let discover_dir = dir.as_deref().filter(|d| d.is_dir());
    let Some(providers) = discover_providers(discover_dir).await else {
        tracing::warn!(session, "not settling: cannot list OpenCode providers");
        return SettleOutcome::Failed;
    };
    let original = quark_harness::opencode::session_model(db, session);
    let overrideable = original
        .as_ref()
        .is_some_and(|(provider, _)| providers.contains(provider));
    let Some(port) = free_port() else {
        return SettleOutcome::Failed;
    };
    let mut child = match tokio::process::Command::new("opencode")
        .args([
            "serve",
            "--port",
            &port.to_string(),
            "--hostname",
            "127.0.0.1",
        ])
        .env("OPENCODE_CONFIG_CONTENT", dead_provider_config(&providers))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(session, error = %e, "not settling: cannot start a private OpenCode server");
            return SettleOutcome::Failed;
        }
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return SettleOutcome::Failed;
    };
    // Wait for the listening line, which carries the password.
    let password = tokio::time::timeout(Duration::from_secs(15), async {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut lines = BufReader::new(&mut stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(pw) = server_password(&line) {
                return Some(pw);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    let Some(password) = password else {
        let _ = child.kill().await;
        return SettleOutcome::Failed;
    };
    let api = CliApi {
        base: format!("http://127.0.0.1:{port}"),
        password,
    };
    // A provider the override cannot block (built-in) is switched to
    // the settle-only dummy for the run, then back, whatever happens.
    let use_dummy = !overrideable;
    if use_dummy
        && api
            .switch_model(session, DUMMY_PROVIDER, DUMMY_MODEL)
            .await
            .is_err()
    {
        let _ = child.kill().await;
        return SettleOutcome::Failed;
    }
    let _ran = tokio::time::timeout(Duration::from_secs(90), settle_with(&api, session))
        .await
        .unwrap_or(false);
    if use_dummy {
        if let Some((provider, model)) = &original {
            let _ = api.switch_model(session, provider, model).await;
        }
    }
    let _ = child.kill().await;
    // Settled only when the mark is clear afterwards, whether or not
    // a poll caught the run.
    if quark_harness::opencode::suspended_mark(db, session)
        == quark_harness::opencode::SuspendedMark::Unmarked
    {
        SettleOutcome::Settled
    } else {
        SettleOutcome::Failed
    }
}

/// [`SettleApi`] over the `opencode api` CLI, against one private server.
struct CliApi {
    base: String,
    password: String,
}

impl CliApi {
    async fn call(
        &self,
        operation: &str,
        params: &[(&str, &str)],
        data: Option<Value>,
    ) -> Result<String, String> {
        let mut cmd = tokio::process::Command::new("opencode");
        cmd.args(["api", "--server", &self.base, operation])
            .env("OPENCODE_PASSWORD", &self.password)
            .kill_on_drop(true);
        for (k, v) in params {
            cmd.args(["--param", &format!("{k}={v}")]);
        }
        if let Some(data) = data {
            cmd.args(["--data", &data.to_string()]);
        }
        let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
            .await
            .map_err(|_| "opencode api timed out".to_string())?
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[async_trait::async_trait]
impl SettleApi for CliApi {
    async fn jobs(&self, session: &str) -> Result<Vec<String>, String> {
        let raw = self
            .call("experimental.job.list", &[("sessionID", session)], None)
            .await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let mut ids = Vec::new();
        if let Some(data) = value.get("data").and_then(Value::as_array) {
            for job in data {
                if let Some(id) = job.get("id").and_then(Value::as_str) {
                    ids.push(id.to_string());
                }
            }
        }
        Ok(ids)
    }

    async fn cancel_job(&self, id: &str) -> Result<(), String> {
        self.call(
            "experimental.job.cancel",
            &[("id", id), ("quiet", "true")],
            None,
        )
        .await
        .map(|_| ())
    }

    async fn synthetic(&self, session: &str) -> Result<(), String> {
        self.call(
            "session.synthetic",
            &[("sessionID", session)],
            Some(json!({
                "id": format!("msg_quark_settle_{}", uuid::Uuid::new_v4()),
                "text": "Quark is settling this session so it is not resumed by mistake.",
                "description": "Quark settling",
                "delivery": "steer",
                "resume": true,
            })),
        )
        .await
        .map(|_| ())
    }

    async fn running(&self, session: &str) -> Result<bool, String> {
        let raw = self.call("session.active", &[], None).await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        Ok(value
            .get("data")
            .and_then(Value::as_object)
            .is_some_and(|data| data.contains_key(session)))
    }

    async fn interrupt(&self, session: &str) -> Result<(), String> {
        self.call("session.interrupt", &[("sessionID", session)], None)
            .await
            .map(|_| ())
    }

    async fn switch_model(&self, session: &str, provider: &str, model: &str) -> Result<(), String> {
        self.call(
            "session.switchModel",
            &[("sessionID", session)],
            Some(json!({"model": {"providerID": provider, "id": model}})),
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake {
        calls: Mutex<Vec<String>>,
        running_after: u32,
        polls: Mutex<u32>,
        fail_synthetic: bool,
    }

    #[async_trait::async_trait]
    impl SettleApi for Fake {
        async fn jobs(&self, session: &str) -> Result<Vec<String>, String> {
            self.calls.lock().unwrap().push(format!("jobs:{session}"));
            Ok(vec!["job_1".into(), "job_2".into()])
        }
        async fn cancel_job(&self, id: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("cancel:{id}:quiet"));
            Ok(())
        }
        async fn synthetic(&self, session: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("synthetic:{session}"));
            if self.fail_synthetic {
                Err("no such session".into())
            } else {
                Ok(())
            }
        }
        async fn running(&self, session: &str) -> Result<bool, String> {
            let mut polls = self.polls.lock().unwrap();
            *polls += 1;
            // Running on the second poll, done on the second poll after
            // the interrupt (tracked by call count).
            let interrupted = self
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c == &format!("interrupt:{session}"));
            if interrupted {
                Ok(*polls % 2 == 0)
            } else {
                Ok(*polls > self.running_after)
            }
        }
        async fn interrupt(&self, session: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("interrupt:{session}"));
            Ok(())
        }
        async fn switch_model(
            &self,
            session: &str,
            provider: &str,
            model: &str,
        ) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("switch:{session}:{provider}/{model}"));
            Ok(())
        }
    }

    #[tokio::test]
    async fn settles_one_session_cancel_jobs_quietly_then_interrupts() {
        let api = Fake {
            calls: Mutex::new(vec![]),
            running_after: 1,
            polls: Mutex::new(0),
            fail_synthetic: false,
        };
        assert!(settle_with(&api, "ses_1").await);
        let calls = api.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                "jobs:ses_1",
                "cancel:job_1:quiet",
                "cancel:job_2:quiet",
                "synthetic:ses_1",
                "interrupt:ses_1",
            ]
        );
    }

    #[tokio::test]
    async fn a_session_that_never_runs_is_not_interrupted() {
        let api = Fake {
            calls: Mutex::new(vec![]),
            running_after: u32::MAX,
            polls: Mutex::new(0),
            fail_synthetic: false,
        };
        assert!(!settle_with_wait(&api, "ses_1", Duration::from_millis(300)).await);
        let calls = api.calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|c| !c.starts_with("interrupt:")),
            "{calls:?}"
        );
        // Jobs were still cancelled quietly first.
        assert_eq!(
            &calls[..3],
            ["jobs:ses_1", "cancel:job_1:quiet", "cancel:job_2:quiet"]
        );
    }

    #[tokio::test]
    async fn a_failed_synthetic_means_no_interrupt() {
        let api = Fake {
            calls: Mutex::new(vec![]),
            running_after: 0,
            polls: Mutex::new(0),
            fail_synthetic: true,
        };
        assert!(!settle_with_wait(&api, "ses_1", Duration::from_millis(300)).await);
        assert!(api
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|c| !c.starts_with("interrupt:")));
    }

    #[test]
    fn a_claim_after_quarks_run_ended_is_another_servers() {
        let boot = Some(1_000);
        let ended = SystemTime::UNIX_EPOCH + Duration::from_millis(2_000);
        // Claimed inside Quark's run: safe.
        assert!(claim_is_safe(Some(1_500), Some(ended), boot));
        // Claimed after Quark's run ended: another server.
        assert!(!claim_is_safe(Some(2_500), Some(ended), boot));
        // Before boot: Quark's run died with the machine.
        assert!(claim_is_safe(Some(500), None, boot));
        // After boot with no recorded end: the safe side is no.
        assert!(!claim_is_safe(Some(1_500), None, boot));
        assert!(!claim_is_safe(None, Some(ended), boot));
    }

    #[test]
    fn only_a_marked_idle_blockable_session_is_settled() {
        use quark_harness::opencode::SuspendedMark::*;
        assert!(should_settle(Marked, false, true));
        assert!(!should_settle(Unmarked, false, true));
        assert!(!should_settle(Unknown, false, true));
        assert!(!should_settle(Marked, true, true));
        assert!(!should_settle(Marked, false, false));
    }

    #[test]
    fn providers_come_from_loaded_documents_including_a_project() {
        let text = r#"[
          {"type": "document", "path": "/home/u/.config/opencode/opencode.json",
           "info": {"providers": {"fake": {}}}},
          {"type": "document", "path": "/work/opencode.json",
           "info": {"providers": {"proj": {}, "fake": {}}}},
          {"type": "directory", "path": "/work"}
        ]"#;
        assert_eq!(providers_from_debug_config(text), ["fake", "proj"]);
        assert!(providers_from_debug_config("not json").is_empty());
    }

    #[test]
    fn dead_config_points_every_provider_at_a_closed_port() {
        let cfg: Value =
            serde_json::from_str(&dead_provider_config(&["fake".into(), "genesis".into()]))
                .unwrap();
        assert_eq!(
            cfg["providers"]["fake"]["settings"]["baseURL"],
            "http://127.0.0.1:1/v1"
        );
        assert_eq!(
            cfg["providers"]["genesis"]["settings"]["baseURL"],
            "http://127.0.0.1:1/v1"
        );
    }

    #[test]
    fn password_is_read_from_the_listening_line() {
        assert_eq!(
            server_password("server password abc-123_X"),
            Some("abc-123_X".to_string())
        );
        assert_eq!(
            server_password("server listening on http://127.0.0.1:1"),
            None
        );
    }
}
