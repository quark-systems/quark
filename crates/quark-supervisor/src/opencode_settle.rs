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
use std::time::Duration;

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
    json!({"providers": map}).to_string()
}

/// The provider ids in `opencode models` output (`provider/model` lines).
pub fn provider_ids(models: &str) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for line in models.lines() {
        if let Some((provider, _)) = line.trim().split_once('/') {
            if !provider.is_empty() {
                out.insert(provider.to_string());
            }
        }
    }
    out.into_iter().collect()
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
    let deadline = tokio::time::Instant::now() + wait;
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

/// The provider ids `opencode models` lists, or `None` when the binary
/// cannot say: settling without the dead-provider override could reach a
/// real provider, so the caller leaves the session marked instead.
pub async fn discover_providers() -> Option<Vec<String>> {
    let out = tokio::process::Command::new("opencode")
        .arg("models")
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let providers = provider_ids(&String::from_utf8_lossy(&out.stdout));
    (!providers.is_empty()).then_some(providers)
}

/// A free local port for the private server.
fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .ok()?
        .local_addr()
        .ok()
        .map(|a| a.port())
}

/// Settle one OpenCode session on a private bare server. Never starts
/// `--service`, and never names any session but `session`.
pub async fn settle(session: &str) -> bool {
    let Some(providers) = discover_providers().await else {
        tracing::warn!(session, "not settling: cannot list OpenCode providers");
        return false;
    };
    let Some(port) = free_port() else {
        return false;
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
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(session, error = %e, "not settling: cannot start a private OpenCode server");
            return false;
        }
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return false;
    };
    // Wait for the listening line, which carries the password.
    let password = async {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut lines = BufReader::new(&mut stdout).lines();
        let mut got = None;
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(pw) = server_password(&line) {
                got = Some(pw);
                break;
            }
        }
        got
    }
    .await;
    let Some(password) = password else {
        let _ = child.kill().await;
        return false;
    };
    let api = CliApi {
        base: format!("http://127.0.0.1:{port}"),
        password,
    };
    let settled = settle_with(&api, session).await;
    let _ = child.kill().await;
    settled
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
            .env("OPENCODE_PASSWORD", &self.password);
        for (k, v) in params {
            cmd.args(["--param", &format!("{k}={v}")]);
        }
        if let Some(data) = data {
            cmd.args(["--data", &data.to_string()]);
        }
        let out = cmd.output().await.map_err(|e| e.to_string())?;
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
    fn providers_come_from_models_output() {
        assert_eq!(
            provider_ids("fake/test\ngenesis/glimmer\nopencode/big-pickle\n\nbad-line\n"),
            ["fake", "genesis", "opencode"]
        );
        assert!(provider_ids("").is_empty());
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
