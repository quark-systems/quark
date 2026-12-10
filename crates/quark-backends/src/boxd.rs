//! boxd (boxd.sh) machines, driven through the `boxd` CLI.
//!
//! The CLI is boxd's documented client and prints JSON with `--json`, so
//! this driver needs no gRPC stack; a direct API client can replace it
//! behind the same [`Backend`] later. The account's API key (`bxd_…`) is
//! exchanged for a one-hour token (`POST /api/v1/auth/token`) that the CLI
//! reads from `BOXD_TOKEN`; the key itself is sent only on that request's
//! stdin and never put on a command line. With no key ([`CliLogin`], or a
//! [`KeySource`] answering `NotFound`) the CLI uses its own `boxd login`.
//!
//! Machines are reached through `boxd machine exec`, which goes through
//! boxd's API, not SSH: corporate VPNs that block SSH to boxd's high ports
//! let it through (`docs/engine/remote-workers.md`, "Why not SSH").
//!
//! boxd's states map as: pending, starting, migrating and waking are
//! [`MachineState::Starting`]; suspended (the CLI's "standby"),
//! hibernating and hibernated are [`MachineState::Sleeping`]. Shapes
//! checked against boxd 0.3.10: `machine list` entries carry no `id`,
//! `machine new` prints no status, and a missing machine is a plain-text
//! error on stderr even with `--json`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_core::{CoreError, Result};
use quark_runtime::{Cmd, Exec, Output};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::{Backend, Capabilities, Machine, MachineSpec, MachineState};

/// The Keychain service quarkd keeps the boxd API key under.
pub const KEY_SERVICE: &str = "quark/backends/boxd";
/// Where boxd exchanges an API key for a token.
pub const TOKEN_URL: &str = "https://app.boxd.sh/api/v1/auth/token";
/// boxd tokens live an hour; renew well before that.
const TOKEN_TTL: Duration = Duration::from_secs(50 * 60);
/// Creating a machine boots it; give the CLI room.
const CREATE_TIMEOUT: Duration = Duration::from_secs(120);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Where the API key comes from, such as the Keychain.
#[async_trait]
pub trait KeySource: Send + Sync {
    async fn key(&self) -> Result<String>;
}

/// No key: the CLI uses the person's own `boxd login`.
pub struct CliLogin;

#[async_trait]
impl KeySource for CliLogin {
    async fn key(&self) -> Result<String> {
        Err(CoreError::NotFound("boxd API key".into()))
    }
}

/// A key held in memory, for tests and for `BOXD_API_KEY`.
pub struct StaticKey(pub String);

#[async_trait]
impl KeySource for StaticKey {
    async fn key(&self) -> Result<String> {
        Ok(self.0.clone())
    }
}

/// Settings for [`Boxd`].
#[derive(Debug, Clone)]
pub struct Config {
    /// The `boxd` CLI.
    pub cli: String,
    /// `curl`, for the token exchange.
    pub curl: String,
    pub token_url: String,
    /// boxd region id (`fra`, `nyc`); boxd picks when `None`.
    pub region: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cli: "boxd".into(),
            curl: "curl".into(),
            token_url: TOKEN_URL.into(),
            region: None,
        }
    }
}

/// boxd as a [`Backend`].
pub struct Boxd {
    exec: Arc<dyn Exec>,
    key: Arc<dyn KeySource>,
    config: Config,
    token: Mutex<Option<(String, Instant)>>,
}

impl Boxd {
    /// Runs the CLI and `curl` through `exec`, normally this machine's
    /// `quark_runtime::LocalRuntime`.
    pub fn new(exec: Arc<dyn Exec>, key: Arc<dyn KeySource>, config: Config) -> Self {
        Self {
            exec,
            key,
            config,
            token: Mutex::new(None),
        }
    }

    /// A token for the key, or `None` when there is no key and the CLI's
    /// own `boxd login` is used instead.
    async fn token(&self) -> Result<Option<String>> {
        let mut held = self.token.lock().await;
        if let Some((t, at)) = held.as_ref() {
            if at.elapsed() < TOKEN_TTL {
                return Ok(Some(t.clone()));
            }
        }
        let key = match self.key.key().await {
            Ok(k) => k,
            Err(CoreError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let body = serde_json::json!({ "api_key": key }).to_string();
        let out = self
            .exec
            .run(
                &Cmd::new([
                    self.config.curl.as_str(),
                    "-sS",
                    "--fail",
                    "-X",
                    "POST",
                    "-H",
                    "content-type: application/json",
                    "--data-binary",
                    "@-",
                    self.config.token_url.as_str(),
                ])
                .stdin(body)
                .timeout(CALL_TIMEOUT),
            )
            .await?
            .check("getting a boxd token")?;
        #[derive(Deserialize)]
        struct TokenResponse {
            token: String,
        }
        let t: TokenResponse = serde_json::from_slice(&out.stdout)
            .map_err(|e| CoreError::Backend(format!("boxd token response: {e}")))?;
        *held = Some((t.token.clone(), Instant::now()));
        Ok(Some(t.token))
    }

    /// `boxd <args> --json [--region r]` with the token in its environment.
    async fn cli(&self, args: &[&str], timeout: Duration) -> Result<Output> {
        let token = self.token().await?;
        let mut argv: Vec<String> = std::iter::once(self.config.cli.clone())
            .chain(args.iter().map(|a| a.to_string()))
            .collect();
        argv.push("--json".into());
        if let Some(r) = &self.config.region {
            argv.extend(["--region".into(), r.clone()]);
        }
        let mut cmd = Cmd::new(argv).timeout(timeout);
        if let Some(t) = token {
            cmd = cmd.env("BOXD_TOKEN", t);
        }
        self.exec.run(&cmd).await
    }

    async fn machine_cmd(&self, verb: &str, name: &str) -> Result<()> {
        check_name(name)?;
        self.cli(&["machine", verb, name], CALL_TIMEOUT)
            .await?
            .check(&format!("boxd machine {verb} {name}"))?;
        Ok(())
    }
}

#[async_trait]
impl Backend for Boxd {
    fn name(&self) -> &'static str {
        "boxd"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            persistent_disk: true,
            hibernate: true,
            fork: true,
            snapshot: true,
            ssh: true,
            max_lifetime: None,
            dials_in: false,
        }
    }

    async fn create(&self, spec: &MachineSpec) -> Result<Machine> {
        check_name(&spec.name)?;
        let cpus = spec.cpus.map(|c| c.to_string());
        let mut args = vec!["machine", "new", spec.name.as_str()];
        if let Some(c) = &cpus {
            args.extend(["--vcpu", c.as_str()]);
        }
        if let Some(image) = &spec.image {
            args.extend(["--from-snapshot", image.as_str()]);
        }
        let labels: Vec<String> = spec
            .labels
            .iter()
            .map(|(k, v)| {
                check_label(k)?;
                Ok(format!("{k}={v}"))
            })
            .collect::<Result<_>>()?;
        for l in &labels {
            args.extend(["--label", l.as_str()]);
        }
        let out = self
            .cli(&args, CREATE_TIMEOUT)
            .await?
            .check(&format!("creating boxd machine {}", spec.name))?;
        // `new` prints no status or size; read the machine back for them.
        let made = parse_machine(&json(&out)?)?;
        match self.get(&spec.name).await {
            Ok(Some(m)) => Ok(m),
            _ => Ok(Machine {
                state: MachineState::Starting,
                labels: spec.labels.clone(),
                ..made
            }),
        }
    }

    async fn get(&self, name: &str) -> Result<Option<Machine>> {
        check_name(name)?;
        let out = self.cli(&["machine", "get", name], CALL_TIMEOUT).await?;
        if !out.success() && not_found(&out) {
            return Ok(None);
        }
        let out = out.check(&format!("boxd machine get {name}"))?;
        parse_machine(&json(&out)?).map(Some)
    }

    async fn list(&self) -> Result<Vec<Machine>> {
        let out = self
            .cli(&["machine", "list"], CALL_TIMEOUT)
            .await?
            .check("boxd machine list")?;
        let v = json(&out)?;
        let items = match &v {
            Value::Array(a) => a.clone(),
            Value::Object(o) => o
                .get("machines")
                .or_else(|| o.get("vms"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        items.iter().map(parse_machine).collect()
    }

    async fn wake(&self, name: &str) -> Result<()> {
        let m = self
            .get(name)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("boxd machine {name}")))?;
        match m.state {
            MachineState::Running | MachineState::Starting => Ok(()),
            MachineState::Stopped => self.machine_cmd("start", name).await,
            // `resume` refuses a hibernated machine; `wake` takes both.
            MachineState::Sleeping => self.machine_cmd("wake", name).await,
            s => Err(CoreError::Invalid(format!(
                "boxd machine {name} cannot be woken from {s:?}"
            ))),
        }
    }

    async fn hibernate(&self, name: &str) -> Result<()> {
        self.machine_cmd("hibernate", name).await
    }

    async fn destroy(&self, name: &str) -> Result<()> {
        check_name(name)?;
        let out = self
            .cli(&["machine", "remove", name, "-y"], CALL_TIMEOUT)
            .await?;
        if !out.success() && not_found(&out) {
            return Ok(());
        }
        out.check(&format!("boxd machine remove {name}"))?;
        Ok(())
    }

    /// `boxd machine exec <name> [--region r] -- <command>` in plain mode
    /// (`--json` would merge stderr into stdout and buffer the output).
    /// boxd checks the token when the stream opens, so a stream outlives
    /// the token's hour.
    async fn carrier(&self, name: &str, command: &[String]) -> Result<Cmd> {
        check_name(name)?;
        if command.is_empty() {
            return Err(CoreError::Invalid("empty carrier command".into()));
        }
        let token = self.token().await?;
        let mut argv = vec![
            self.config.cli.clone(),
            "machine".into(),
            "exec".into(),
            name.into(),
        ];
        if let Some(r) = &self.config.region {
            argv.extend(["--region".into(), r.clone()]);
        }
        argv.push("--".into());
        argv.extend(command.iter().cloned());
        let mut cmd = Cmd::new(argv);
        if let Some(t) = token {
            cmd = cmd.env("BOXD_TOKEN", t);
        }
        Ok(cmd)
    }
}

/// boxd machine names go on command lines and into host aliases.
fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(CoreError::Invalid(format!("boxd machine name {name:?}")))
    }
}

/// boxd 0.3.10 says `error: no machine "<name>" in <region>`, on stderr
/// as plain text even with `--json`.
fn not_found(out: &Output) -> bool {
    let e = format!("{} {}", out.stderr_str(), out.stdout_str()).to_lowercase();
    e.contains("no machine \"") || e.contains("not found") || e.contains("notfound")
}

/// boxd label keys: lowercase a-z, 0-9, `.`, `_`, `/`, `-`.
fn check_label(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '/' | '-')
        });
    if ok {
        Ok(())
    } else {
        Err(CoreError::Invalid(format!("boxd label key {key:?}")))
    }
}

fn json(out: &Output) -> Result<Value> {
    serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("boxd printed something other than JSON: {e}")))
}

/// A machine from the CLI's JSON: the API's `Machine` object, possibly
/// wrapped as `{"machine": …}`.
fn parse_machine(v: &Value) -> Result<Machine> {
    let v = v.get("machine").or_else(|| v.get("vm")).unwrap_or(v);
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let name =
        s("name").ok_or_else(|| CoreError::Backend(format!("boxd machine without a name: {v}")))?;
    let res = v.get("resources").unwrap_or(v);
    let n = |k: &str| res.get(k).and_then(Value::as_u64).unwrap_or(0);
    let labels = v
        .get("labels")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
        .unwrap_or_default();
    Ok(Machine {
        id: s("id").unwrap_or_else(|| name.clone()),
        state: state(s("status").or_else(|| s("state")).as_deref()),
        name,
        cpus: n("vcpu") as u32,
        memory_bytes: n("memory_bytes"),
        disk_bytes: n("disk_bytes"),
        labels,
    })
}

fn state(s: Option<&str>) -> MachineState {
    match s.map(str::to_ascii_lowercase).as_deref() {
        Some("pending" | "starting" | "migrating" | "waking" | "resuming") => {
            MachineState::Starting
        }
        Some("running") => MachineState::Running,
        // `hibernate` answers `hibernating`, and `get` then says `standby`.
        Some("suspended" | "standby" | "hibernated" | "hibernating" | "suspending") => {
            MachineState::Sleeping
        }
        Some("stopped") => MachineState::Stopped,
        Some("failed") => MachineState::Failed,
        Some("destroyed") => MachineState::Destroyed,
        _ => MachineState::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use quark_core::host::{Health, Runtime, RuntimeKind};
    use quark_core::HostId;

    use super::*;

    /// Answers each command by its first matching rule and records it.
    struct Fake {
        host: HostId,
        rules: Vec<(&'static str, Output)>,
        seen: StdMutex<Vec<Cmd>>,
    }

    fn ok(stdout: &str) -> Output {
        Output {
            code: Some(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn fail(stderr: &str) -> Output {
        Output {
            code: Some(1),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    impl Fake {
        fn new(rules: Vec<(&'static str, Output)>) -> Arc<Self> {
            Arc::new(Self {
                host: HostId::from("mac"),
                rules,
                seen: StdMutex::new(Vec::new()),
            })
        }

        fn lines(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .map(|c| c.argv.join(" "))
                .collect()
        }
    }

    #[async_trait]
    impl Runtime for Fake {
        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Local
        }
        fn host(&self) -> &HostId {
            &self.host
        }
        async fn health(&self) -> Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait]
    impl Exec for Fake {
        async fn run(&self, cmd: &Cmd) -> Result<Output> {
            self.seen.lock().unwrap().push(cmd.clone());
            let line = cmd.argv.join(" ");
            self.rules
                .iter()
                .find(|(p, _)| line.contains(p))
                .map(|(_, o)| Ok(o.clone()))
                .unwrap_or_else(|| Err(CoreError::Backend(format!("unexpected: {line}"))))
        }
    }

    fn boxd(fake: Arc<Fake>, region: Option<&str>) -> Boxd {
        Boxd::new(
            fake,
            Arc::new(StaticKey("bxd_secret".into())),
            Config {
                region: region.map(Into::into),
                ..Config::default()
            },
        )
    }

    const TOKEN: &str = r#"{"token":"jwt-1","expires_at":"2026-11-30T20:00:00Z","user_id":"u"}"#;

    #[tokio::test]
    async fn key_goes_on_stdin_and_token_into_the_cli_env() {
        let fake = Fake::new(vec![
            ("curl", ok(TOKEN)),
            (
                "machine get w1",
                ok(
                    r#"{"name":"w1","id":"abc","status":"running","resources":{"vcpu":2,"memory_bytes":8589934592,"disk_bytes":107374182400}}"#,
                ),
            ),
        ]);
        let b = boxd(fake.clone(), None);
        let m = b.get("w1").await.unwrap().unwrap();
        assert_eq!(m.state, MachineState::Running);
        assert_eq!((m.cpus, m.id.as_str()), (2, "abc"));
        // A second call reuses the token.
        b.get("w1").await.unwrap();

        let seen = fake.seen.lock().unwrap().clone();
        let curls: Vec<_> = seen.iter().filter(|c| c.argv[0] == "curl").collect();
        assert_eq!(curls.len(), 1);
        assert!(!curls[0].argv.join(" ").contains("bxd_secret"));
        let body = String::from_utf8(curls[0].stdin.clone().unwrap()).unwrap();
        assert!(body.contains("bxd_secret"));
        let get = seen.iter().find(|c| c.argv[0] == "boxd").unwrap();
        assert_eq!(get.env.get("BOXD_TOKEN").map(String::as_str), Some("jwt-1"));
        assert!(get.argv.contains(&"--json".to_string()));
    }

    #[tokio::test]
    async fn missing_machine_is_none_and_destroy_of_it_is_fine() {
        let fake = Fake::new(vec![
            ("curl", ok(TOKEN)),
            ("machine get", fail("error: no machine \"w9\" in fra")),
            ("machine remove", fail("error: no machine \"w9\" in fra")),
        ]);
        let b = boxd(fake, None);
        assert_eq!(b.get("w9").await.unwrap(), None);
        b.destroy("w9").await.unwrap();
    }

    #[tokio::test]
    async fn without_a_key_the_cli_login_is_used() {
        let fake = Fake::new(vec![(
            "machine get",
            ok(r#"{"name":"w1","status":"running"}"#),
        )]);
        let b = Boxd::new(fake.clone(), Arc::new(CliLogin), Config::default());
        b.get("w1").await.unwrap();
        let seen = fake.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert!(!seen[0].env.contains_key("BOXD_TOKEN"));
    }

    #[tokio::test]
    async fn other_failures_are_errors() {
        let fake = Fake::new(vec![
            ("curl", ok(TOKEN)),
            ("machine get", fail("permission denied")),
        ]);
        assert!(boxd(fake, None).get("w1").await.is_err());
    }

    #[tokio::test]
    async fn wake_picks_the_verb_for_the_state() {
        for (status, verb) in [
            ("hibernated", Some("wake")),
            ("suspended", Some("wake")),
            ("stopped", Some("start")),
            ("running", None),
        ] {
            let get = format!(r#"{{"machine":{{"name":"w1","status":"{status}"}}}}"#);
            let fake = Fake::new(vec![
                ("curl", ok(TOKEN)),
                ("machine get", ok(&get)),
                ("machine wake", ok("{}")),
                ("machine start", ok("{}")),
            ]);
            boxd(fake.clone(), None).wake("w1").await.unwrap();
            let last = fake.lines().pop().unwrap();
            match verb {
                Some(v) => assert!(
                    last.starts_with(&format!("boxd machine {v} w1")),
                    "{status}: {last}"
                ),
                None => assert!(last.contains("machine get"), "{status}: {last}"),
            }
        }
    }

    #[tokio::test]
    async fn create_passes_size_snapshot_and_region() {
        let fake = Fake::new(vec![
            ("curl", ok(TOKEN)),
            (
                "machine new",
                ok(
                    r#"{"boot":"3ms","id":"x","name":"quark-t1","paused_automations":0,"source":"standalone","url":"quark-t1.boxd.sh"}"#,
                ),
            ),
            (
                "machine get",
                ok(
                    r#"{"name":"quark-t1","id":"x","status":"running","size":"4 vCPU · 16 GiB","labels":{"quark/task":"t1"},"vcpu":4,"memory_bytes":17179869184}"#,
                ),
            ),
        ]);
        let b = boxd(fake.clone(), Some("nyc"));
        let mut spec = MachineSpec {
            name: "quark-t1".into(),
            image: Some("quark-worker".into()),
            cpus: Some(4),
            ..Default::default()
        };
        spec.labels.insert("quark/task".into(), "t1".into());
        let m = b.create(&spec).await.unwrap();
        assert_eq!(m.labels.get("quark/task").map(String::as_str), Some("t1"));
        assert_eq!((m.state, m.cpus), (MachineState::Running, 4));
        assert_eq!(
            fake.lines()[1],
            "boxd machine new quark-t1 --vcpu 4 --from-snapshot quark-worker --label quark/task=t1 --json --region nyc"
        );
        let c = b
            .carrier(&m.name, &["quark-relay".into(), "serve".into()])
            .await
            .unwrap();
        assert_eq!(
            c.argv.join(" "),
            "boxd machine exec quark-t1 --region nyc -- quark-relay serve"
        );
        assert_eq!(c.env.get("BOXD_TOKEN").map(String::as_str), Some("jwt-1"));
    }

    #[tokio::test]
    async fn list_reads_an_array_or_a_wrapper() {
        for out in [
            r#"[{"name":"a","status":"running","size":"2x8G","url":"a.boxd.sh","source":"standalone","sharing":"private","ttl":"-","labels":{},"delete_at_ms":0,"vcpu":2,"memory_bytes":8589934592},{"name":"b","status":"standby"}]"#,
            r#"{"machines":[{"name":"a","status":"running"},{"name":"b","status":"standby"}]}"#,
        ] {
            let fake = Fake::new(vec![("curl", ok(TOKEN)), ("machine list", ok(out))]);
            let ms = boxd(fake, None).list().await.unwrap();
            assert_eq!(
                ms.iter()
                    .map(|m| (m.name.as_str(), m.state))
                    .collect::<Vec<_>>(),
                [("a", MachineState::Running), ("b", MachineState::Sleeping)]
            );
        }
    }

    #[tokio::test]
    async fn names_that_could_be_flags_are_refused() {
        let fake = Fake::new(vec![]);
        let b = boxd(fake.clone(), None);
        assert!(b.destroy("-y").await.is_err());
        assert!(b.get("a b").await.is_err());
        assert!(fake.lines().is_empty());
    }

    #[tokio::test]
    async fn live_api_when_a_key_is_set() {
        // Runs only with BOXD_API_KEY and the boxd CLI present.
        let Ok(key) = std::env::var("BOXD_API_KEY") else {
            return;
        };
        if std::process::Command::new("boxd")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let b = Boxd::new(
            Arc::new(quark_runtime::LocalRuntime::new(HostId::from("here"))),
            Arc::new(StaticKey(key)),
            Config::default(),
        );
        b.list().await.expect("listing boxd machines");
    }
}
