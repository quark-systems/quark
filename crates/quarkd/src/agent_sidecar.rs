//! A deployment's agent sidecar on a Quark Cluster
//! (docs/configuration/agent-sidecar.md).
//!
//! A deployment may run a daemon of its own beside the coding agents in
//! every actor of a Cluster: its core and each worker host. The workspace
//! image starts it, and it reads its settings from [`DIR`]/[`CONFIG_FILE`].
//! Quark Cloud holds those settings and the variables agents need to reach
//! the sidecar (quark-control's `agent_sidecar`). The core asks for them at
//! start and every few minutes after ([`EVERY`]), and:
//!
//! - writes the settings file on its own machine: one `KEY='value'` line
//!   each, which the sidecar's supervisor (workspace image) parses and a shell
//!   reads alike with `set -a; . config.env`, with the
//!   runtime owner's ids ([`USER_ID_KEY`], [`ORG_ID_KEY`]) and the actor's
//!   own ([`RUNTIME_ID_KEY`]). It replaces the whole file (a temporary file
//!   renamed over it), and only when it changes;
//! - writes the file on each worker host, over its relay, when the host
//!   connects and after every ask ([`AgentSidecar::push`]);
//! - gives the variables to every agent it starts from then on
//!   ([`deployment_env`], which the supervisor's launch plan and the
//!   coordinator's launch read).
//!
//! In an actor [`DIR`] is on tmpfs: a memory snapshot keeps it and a cold
//! boot drops it. A cold boot restarts quarkd on the core and the relay link
//! to a worker host, and either writes the file again.
//!
//! Where Quark Cloud has no sidecar for this runtime (a data plane that isn't
//! a Quark Cluster, an older Quark Cloud, a deployment that set none), nothing
//! is written, no agent gets a variable and no worker host is sent a command.
//! A sidecar this core had on and that is then turned off has its files
//! removed.
//!
//! More files can go beside [`CONFIG_FILE`], such as a token file with a
//! person's rotating credentials. Each is one more entry in [`files`] and its
//! name in [`FILES`] (so turning the sidecar off removes it too); writing,
//! pushing to worker hosts and removing work the same for every file.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use quark_runtime::{Cmd, Exec};
use quark_supervisor::DeploymentEnv;
use serde::Deserialize;

/// Where the sidecar's files are, in every actor.
pub const DIR: &str = "/tmp/quark-agent-sidecar";
/// The sidecar's settings.
pub const CONFIG_FILE: &str = "config.env";
/// Every file written in [`DIR`]: turning the sidecar off removes each.
pub const FILES: &[&str] = &[CONFIG_FILE];

/// Every key in the settings file starts with this.
pub const KEY_PREFIX: &str = "AGENT_SIDECAR_";
/// The runtime owner's Quark Cloud user id, which Quark adds to the settings.
pub const USER_ID_KEY: &str = "AGENT_SIDECAR_USER_ID";
/// Their org's id.
pub const ORG_ID_KEY: &str = "AGENT_SIDECAR_ORG_ID";
/// This actor's own id, which Quark adds to the settings: the same across
/// cold boots and snapshot resumes, and different in every actor
/// ([`runtime_id`]).
pub const RUNTIME_ID_KEY: &str = "AGENT_SIDECAR_RUNTIME_ID";
/// The core's part of its [`runtime_id`]; a worker host's is its host id.
pub const CORE_ACTOR: &str = "core";
/// A command line the sidecar's start runs first, when the deployment sets
/// one (workspace-entrypoint reads it).
pub const SETUP_COMMAND_KEY: &str = "AGENT_SIDECAR_SETUP_COMMAND";

/// How often the core asks again.
pub const EVERY: Duration = Duration::from_secs(5 * 60);
/// How soon it asks again after a failed ask.
const RETRY: Duration = Duration::from_secs(30);
/// Longest the first ask holds up quarkd's start.
const FIRST_WAIT: Duration = Duration::from_secs(10);

/// Quark Cloud's answer (`GET /v1/data-planes/{dp}/agent-sidecar`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Answer {
    /// Whether the deployment set a sidecar up.
    pub enabled: bool,
    /// Its settings, `AGENT_SIDECAR_*` keys.
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    /// What every agent starts with.
    #[serde(default)]
    pub agent_env: BTreeMap<String, String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub org_id: Option<String>,
}

/// Where the settings come from: Quark Cloud, for this runtime.
#[async_trait::async_trait]
pub trait Source: Send + Sync {
    /// `None` where this runtime runs no sidecar.
    async fn ask(&self) -> anyhow::Result<Option<Answer>>;
}

#[async_trait::async_trait]
impl Source for crate::remote_core::Core {
    async fn ask(&self) -> anyhow::Result<Option<Answer>> {
        self.agent_sidecar().await
    }
}

static DEPLOYMENT_ENV: LazyLock<DeploymentEnv> = LazyLock::new(DeploymentEnv::default);

/// The variables every agent this quarkd starts gets from the deployment:
/// the agent sidecar's, on a Quark Cluster's core that has one; none
/// elsewhere.
pub fn deployment_env() -> DeploymentEnv {
    DEPLOYMENT_ENV.clone()
}

/// The id of one actor of a data plane: its core ([`CORE_ACTOR`]) or a
/// worker host (its host id, such as `worker-host-1`), never a hostname. Both
/// parts outlast a cold boot or a snapshot resume, so the id does too.
pub fn runtime_id(data_plane: &str, actor: &str) -> String {
    format!("{data_plane}-{actor}")
}

/// What the sidecar's directory should hold.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Wanted {
    /// Quark Cloud hasn't answered yet: nothing is touched.
    Unknown,
    /// No sidecar: none of [`FILES`].
    Off,
    /// Quark Cloud's answer, which each actor's files are made from.
    On(Answer),
}

impl Wanted {
    /// Each of [`FILES`] for the actor with `runtime_id`: its contents, or
    /// `None` for no file.
    fn files(&self, runtime_id: &str) -> Vec<Update> {
        let on = match self {
            Wanted::On(a) => files(a, runtime_id),
            _ => Vec::new(),
        };
        FILES
            .iter()
            .map(|n| {
                let bytes = on.iter().find(|(m, _)| m == n).map(|(_, b)| b.clone());
                (*n, bytes)
            })
            .collect()
    }
}

/// One of [`FILES`] and what it should hold: its contents, or `None` for no
/// file.
type Update = (&'static str, Option<Vec<u8>>);

struct State {
    wanted: Wanted,
    /// Whether this quarkd has had the sidecar on, so that turning it off
    /// removes its files from worker hosts too.
    was_on: bool,
}

/// A Quark Cluster core's agent sidecar.
pub struct AgentSidecar {
    source: Arc<dyn Source>,
    /// The core's data plane, which every actor's [`runtime_id`] starts with.
    data_plane: String,
    /// [`DIR`], on this machine and on every worker host.
    dir: PathBuf,
    env: DeploymentEnv,
    state: Mutex<State>,
}

impl AgentSidecar {
    pub fn new(
        source: Arc<dyn Source>,
        data_plane: &str,
        dir: PathBuf,
        env: DeploymentEnv,
    ) -> Self {
        Self {
            source,
            data_plane: data_plane.to_string(),
            dir,
            env,
            state: Mutex::new(State {
                wanted: Wanted::Unknown,
                was_on: false,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ask Quark Cloud and apply the answer here: the agents' variables and
    /// the files on this machine. A failed ask changes nothing.
    pub async fn refresh(&self) -> anyhow::Result<()> {
        let (wanted, env) = match self.source.ask().await? {
            Some(a) if a.enabled => {
                let env = agent_env(&a);
                (Wanted::On(a), env)
            }
            _ => (Wanted::Off, BTreeMap::new()),
        };
        self.env.set(env);
        {
            let mut st = self.state();
            st.was_on |= matches!(wanted, Wanted::On(_));
            st.wanted = wanted.clone();
        }
        let on = wanted != Wanted::Off;
        for (name, bytes) in wanted.files(&runtime_id(&self.data_plane, CORE_ACTOR)) {
            let done = match bytes {
                Some(bytes) => write_local(&self.dir, name, &bytes),
                None => remove_local(&self.dir, name),
            };
            if done.map_err(|e| anyhow::anyhow!("{}: {e}", self.dir.join(name).display()))? {
                tracing::info!(file = %self.dir.join(name).display(), on, "agent sidecar file updated");
            }
        }
        Ok(())
    }

    /// The first ask, at start: so agents started after a cold boot have the
    /// variables, it waits for the answer, but at most [`FIRST_WAIT`].
    pub async fn first(&self) {
        match tokio::time::timeout(FIRST_WAIT, self.refresh()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!(error = %format!("{e:#}"), "asking for the agent sidecar's settings failed; asking again soon")
            }
            Err(_) => tracing::warn!(
                "Quark Cloud didn't say in time whether this runtime has an agent sidecar; asking again soon"
            ),
        }
    }

    /// What worker host `host`'s directory should hold: each file's
    /// contents, or `None` to remove it. `None` overall leaves hosts alone:
    /// before the first answer, and while no sidecar has been on here.
    fn host_files(&self, host: &str) -> Option<Vec<Update>> {
        let st = self.state();
        match &st.wanted {
            Wanted::Unknown => None,
            Wanted::Off if !st.was_on => None,
            w => Some(w.files(&runtime_id(&self.data_plane, host))),
        }
    }

    /// Bring a worker host's directory in line with this core's, with the
    /// host's own [`runtime_id`]: when it connects, and after every ask.
    pub async fn push(&self, rt: &dyn Exec) -> quark_core::Result<()> {
        let Some(files) = self.host_files(rt.host().as_str()) else {
            return Ok(());
        };
        let dir = self.dir.to_string_lossy().into_owned();
        for (name, bytes) in files {
            let cmd = match bytes {
                Some(b) => Cmd::sh(HOST_WRITE, [dir.as_str(), name]).stdin(b),
                None => Cmd::sh(HOST_REMOVE, [dir.as_str(), name]),
            };
            rt.run(&cmd)
                .await?
                .check(&format!("updating the agent sidecar's {name}"))?;
        }
        Ok(())
    }

    /// Ask every [`EVERY`] (sooner after a failure), then bring every
    /// connected worker host in line.
    pub fn spawn(
        self: Arc<Self>,
        places: Option<crate::worker_hosts::Places>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut wait = match self.state().wanted {
                Wanted::Unknown => RETRY,
                _ => EVERY,
            };
            loop {
                tokio::time::sleep(wait).await;
                wait = match self.refresh().await {
                    Ok(()) => EVERY,
                    Err(e) => {
                        tracing::warn!(error = %format!("{e:#}"), "asking for the agent sidecar's settings failed");
                        RETRY
                    }
                };
                for (host, rt) in places.iter().flat_map(|p| p.execs()) {
                    if let Err(e) = self.push(rt.as_ref()).await {
                        tracing::warn!(%host, error = %e, "could not update the agent sidecar's settings on a worker host");
                    }
                }
            }
        })
    }
}

/// Writes stdin to `$1/$2` unless it holds that already, as
/// [`write_local`] does: through a temporary file renamed over it, and
/// private to the user.
const HOST_WRITE: &str = r#"set -e; umask 077; mkdir -p "$1"; t=$(mktemp "$1/.$2.XXXXXX"); trap 'rm -f "$t"' EXIT; cat > "$t"; cmp -s "$t" "$1/$2" || mv -f "$t" "$1/$2""#;
/// Removes `$1/$2`; absent is fine.
const HOST_REMOVE: &str = r#"rm -f -- "$1/$2""#;

/// The files the sidecar's directory holds for `a`, in the actor with
/// `runtime_id`.
fn files(a: &Answer, runtime_id: &str) -> Vec<(&'static str, Vec<u8>)> {
    vec![(CONFIG_FILE, config_env(a, runtime_id).into_bytes())]
}

/// A name a shell takes as a variable.
fn is_shell_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A value that stays on its line.
fn one_line(value: &str) -> bool {
    !value.contains(['\n', '\r', '\0'])
}

/// A value the settings file can hold in single quotes so that a shell
/// (`set -a; . config.env`) and the sidecar's supervisor, which only strips
/// the quotes (deploy/k8s/images/base/rootfs/usr/local/bin/agent-sidecar-supervisor),
/// read the same value: one line, no `'`.
fn fits_file(value: &str) -> bool {
    one_line(value) && !value.contains('\'')
}

/// The settings file for the actor with `runtime_id`: one `KEY='value'` line
/// per setting, in key order, the owner's ids and the actor's among them. A
/// setting Quark Cloud sent that the file can't hold as it is (a key outside
/// `AGENT_SIDECAR_*`, a value with a line break or a `'`) is left out;
/// quark-control refuses those when it starts.
pub fn config_env(a: &Answer, runtime_id: &str) -> String {
    let mut settings: BTreeMap<&str, &str> = BTreeMap::new();
    for (k, v) in &a.config {
        if k.starts_with(KEY_PREFIX) && is_shell_name(k) && fits_file(v) {
            settings.insert(k, v);
        } else {
            tracing::warn!(key = %k, "agent sidecar setting left out: not an AGENT_SIDECAR_* setting of one line without '");
        }
    }
    let runtime_id = Some(runtime_id.to_string());
    for (k, v) in [
        (USER_ID_KEY, &a.user_id),
        (ORG_ID_KEY, &a.org_id),
        (RUNTIME_ID_KEY, &runtime_id),
    ] {
        match v.as_deref().filter(|v| fits_file(v)) {
            Some(v) => settings.insert(k, v),
            None => settings.remove(k),
        };
    }
    let mut out = String::from(
        "# The agent sidecar's settings, from Quark Cloud. quarkd replaces this file when they change.\n",
    );
    for (k, v) in settings {
        out.push_str(&format!("{k}='{v}'\n"));
    }
    out
}

/// The variables every agent gets: Quark Cloud's, without any a launch
/// couldn't carry (not a variable name, more than one line) or that are
/// Quark's own (`QUARK_*`).
fn agent_env(a: &Answer) -> BTreeMap<String, String> {
    a.agent_env
        .iter()
        .filter(|(k, v)| {
            let ok = is_shell_name(k) && !k.starts_with("QUARK_") && one_line(v);
            if !ok {
                tracing::warn!(variable = %k, "agent sidecar variable left out");
            }
            ok
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// `bytes` in `dir/name` unless it holds them already: written to a
/// temporary file beside it and renamed over it, so a reader finds the old
/// file or the new one, never part of either. The directory and the file are
/// the user's only. Whether it wrote.
fn write_local(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<bool> {
    let path = dir.join(name);
    if std::fs::read(&path).is_ok_and(|have| have == bytes) {
        return Ok(false);
    }
    let mut d = std::fs::DirBuilder::new();
    d.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut d, 0o700);
    d.create(dir)?;
    // A new temporary file is the user's only (0600).
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.persist(&path).map_err(|e| e.error)?;
    Ok(true)
}

/// Remove `dir/name`; whether it was there.
fn remove_local(dir: &Path, name: &str) -> std::io::Result<bool> {
    match std::fs::remove_file(dir.join(name)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_core::host::{Health, Runtime, RuntimeKind};
    use quark_core::HostId;
    use quark_runtime::{LocalRuntime, Output};

    /// Quark Cloud, saying what the test set last.
    #[derive(Default)]
    struct Cloud(Mutex<Option<anyhow::Result<Option<Answer>>>>);

    impl Cloud {
        fn says(&self, a: anyhow::Result<Option<Answer>>) {
            *self.0.lock().unwrap() = Some(a);
        }
    }

    #[async_trait::async_trait]
    impl Source for Cloud {
        async fn ask(&self) -> anyhow::Result<Option<Answer>> {
            match self.0.lock().unwrap().as_ref().expect("an answer set") {
                Ok(a) => Ok(a.clone()),
                Err(e) => Err(anyhow::anyhow!("{e}")),
            }
        }
    }

    /// A worker host: commands run here, with its directory at `root`, and
    /// each one is recorded.
    struct Host {
        root: PathBuf,
        local: LocalRuntime,
        ran: Mutex<Vec<Cmd>>,
    }

    impl Host {
        fn new(root: &Path) -> Self {
            Self {
                root: root.to_path_buf(),
                local: LocalRuntime::new(HostId::from("worker-host-1")),
                ran: Mutex::default(),
            }
        }

        fn file(&self) -> Option<String> {
            std::fs::read_to_string(self.root.join(CONFIG_FILE)).ok()
        }

        fn commands(&self) -> usize {
            self.ran.lock().unwrap().len()
        }
    }

    #[async_trait::async_trait]
    impl Runtime for Host {
        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Hosted
        }
        fn host(&self) -> &HostId {
            self.local.host()
        }
        async fn health(&self) -> quark_core::Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait::async_trait]
    impl Exec for Host {
        async fn run(&self, cmd: &Cmd) -> quark_core::Result<Output> {
            self.ran.lock().unwrap().push(cmd.clone());
            // `sh -c <script> sh <dir> <name>`: the host's own directory.
            let mut cmd = cmd.clone();
            cmd.argv[4] = self.root.to_string_lossy().into_owned();
            self.local.run(&cmd).await
        }
    }

    fn on() -> Answer {
        Answer {
            enabled: true,
            config: BTreeMap::from([
                (
                    SETUP_COMMAND_KEY.to_string(),
                    r#"sidecar setup --name "a b" --home "$HOME""#.to_string(),
                ),
                (
                    "AGENT_SIDECAR_URL".to_string(),
                    "https://sidecar.example/a=b".to_string(),
                ),
                // Quark's own, and ones a shell couldn't take, are left out.
                (USER_ID_KEY.to_string(), "usr_forged".to_string()),
                (RUNTIME_ID_KEY.to_string(), "forged".to_string()),
                ("PATH".to_string(), "/evil".to_string()),
                ("AGENT_SIDECAR_TWO".to_string(), "a\nb".to_string()),
                ("AGENT_SIDECAR_QUOTE".to_string(), "it's".to_string()),
            ]),
            agent_env: BTreeMap::from([
                (
                    "SIDECAR_URL".to_string(),
                    "http://127.0.0.1:4141".to_string(),
                ),
                ("QUARK_MCP_URL".to_string(), "http://elsewhere".to_string()),
                ("BAD-NAME".to_string(), "x".to_string()),
            ]),
            user_id: Some("usr_1".into()),
            org_id: Some("org_1".into()),
        }
    }

    fn sidecar(cloud: &Arc<Cloud>, dir: &Path) -> (AgentSidecar, DeploymentEnv) {
        let env = DeploymentEnv::default();
        let s = AgentSidecar::new(cloud.clone(), "dp_1", dir.join("sidecar"), env.clone());
        (s, env)
    }

    #[tokio::test]
    async fn without_a_sidecar_nothing_is_written_given_or_run() {
        let d = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud::default());
        let (s, env) = sidecar(&cloud, d.path());
        let host = Host::new(&d.path().join("host"));
        // Before Quark Cloud answers, and once it says there is none (not a
        // Quark Cluster, an older Quark Cloud) or that the deployment set none.
        s.push(&host).await.unwrap();
        for answer in [None, Some(Answer::default())] {
            cloud.says(Ok(answer));
            s.refresh().await.unwrap();
            s.push(&host).await.unwrap();
        }
        assert!(!d.path().join("sidecar").exists(), "no directory made");
        assert!(env.get().is_empty(), "no variable for agents");
        assert_eq!(host.commands(), 0, "no command on a worker host");
        assert!(!host.root.exists());
    }

    #[tokio::test]
    async fn a_sidecars_settings_reach_this_machine_its_hosts_and_its_agents() {
        let d = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud::default());
        let (s, env) = sidecar(&cloud, d.path());
        cloud.says(Ok(Some(on())));
        s.refresh().await.unwrap();

        let path = d.path().join("sidecar").join(CONFIG_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "# The agent sidecar's settings, from Quark Cloud. quarkd replaces this file when they change.\n\
             AGENT_SIDECAR_ORG_ID='org_1'\n\
             AGENT_SIDECAR_RUNTIME_ID='dp_1-core'\n\
             AGENT_SIDECAR_SETUP_COMMAND='sidecar setup --name \"a b\" --home \"$HOME\"'\n\
             AGENT_SIDECAR_URL='https://sidecar.example/a=b'\n\
             AGENT_SIDECAR_USER_ID='usr_1'\n"
        );
        // A shell reading it with `set -a` gets every value as it was sent.
        let out = std::process::Command::new("sh")
            .args([
                "-c",
                r#"set -a; . "$1"; set +a; sh -c 'printf "%s|%s|%s" "$AGENT_SIDECAR_SETUP_COMMAND" "$AGENT_SIDECAR_URL" "$AGENT_SIDECAR_USER_ID"'"#,
                "sh",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            r#"sidecar setup --name "a b" --home "$HOME"|https://sidecar.example/a=b|usr_1"#
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        assert_eq!(
            env.get(),
            BTreeMap::from([(
                "SIDECAR_URL".to_string(),
                "http://127.0.0.1:4141".to_string()
            )])
        );

        // A worker host gets the same settings, with its own id.
        let host = Host::new(&d.path().join("host"));
        s.push(&host).await.unwrap();
        let host_text = text.replace("'dp_1-core'", "'dp_1-worker-host-1'");
        assert_eq!(host.file().as_deref(), Some(host_text.as_str()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = host.root.join(CONFIG_FILE);
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // The same settings again replace nothing, here or there.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ino = |p: &Path| std::fs::metadata(p).unwrap().ino();
            let (here, there) = (ino(&path), ino(&host.root.join(CONFIG_FILE)));
            s.refresh().await.unwrap();
            s.push(&host).await.unwrap();
            assert_eq!(ino(&path), here);
            assert_eq!(ino(&host.root.join(CONFIG_FILE)), there);
            let left: Vec<_> = std::fs::read_dir(&host.root).unwrap().collect();
            assert_eq!(left.len(), 1, "no temporary file left: {left:?}");
        }

        // Changed settings replace the file; a cold boot that dropped it
        // gets it back on the next ask.
        let mut changed = on();
        changed
            .config
            .insert("AGENT_SIDECAR_URL".into(), "https://other.example".into());
        cloud.says(Ok(Some(changed)));
        std::fs::remove_file(&path).unwrap();
        s.refresh().await.unwrap();
        s.push(&host).await.unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("AGENT_SIDECAR_URL='https://other.example'\n"),
            "{text}"
        );
        let host_text = text.replace("'dp_1-core'", "'dp_1-worker-host-1'");
        assert_eq!(host.file().as_deref(), Some(host_text.as_str()));

        // Each actor's id outlasts a restart of quarkd (a cold boot): it is
        // made of the data plane's id and the actor's, never a hostname.
        let (again, _) = sidecar(&cloud, d.path());
        std::fs::remove_file(&path).unwrap();
        again.refresh().await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(runtime_id("dp_1", "worker-host-1"), "dp_1-worker-host-1");
    }

    #[tokio::test]
    async fn a_failed_ask_keeps_the_last_answer_and_turning_it_off_removes_it() {
        let d = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud::default());
        let (s, env) = sidecar(&cloud, d.path());
        let host = Host::new(&d.path().join("host"));
        cloud.says(Ok(Some(on())));
        s.refresh().await.unwrap();
        s.push(&host).await.unwrap();
        let path = d.path().join("sidecar").join(CONFIG_FILE);

        cloud.says(Err(anyhow::anyhow!("Quark Cloud answered 502")));
        assert!(s.refresh().await.is_err());
        assert!(path.exists());
        assert!(!env.get().is_empty());

        // Turned off: gone here, from connected hosts and from one that
        // connects later, and agents started from now on get nothing.
        cloud.says(Ok(Some(Answer::default())));
        s.refresh().await.unwrap();
        assert!(!path.exists());
        assert!(env.get().is_empty());
        s.push(&host).await.unwrap();
        assert_eq!(host.file(), None);
        let later = Host::new(&d.path().join("later"));
        std::fs::create_dir_all(&later.root).unwrap();
        std::fs::write(later.root.join(CONFIG_FILE), "old").unwrap();
        s.push(&later).await.unwrap();
        assert_eq!(later.file(), None);
    }
}
