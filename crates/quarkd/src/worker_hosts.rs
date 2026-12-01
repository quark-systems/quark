//! Worker hosts: machines beyond this one that run the native engine's
//! workers (`docs/engine/remote-workers.md`).
//!
//! Each host in `<home>/hosts.yaml` is reached through one relay link
//! (`quark-relay serve` on the machine, over a carrier: `boxd machine exec`
//! for a backend's machine, `ssh -T` otherwise). While the link is up the
//! host's terminals (tmux over the link) and clones are served through the
//! supervisor's [`RoutedSessions`] and [`RoutedWorktrees`], and the host is
//! healthy in the host registry, so admission control can place workers
//! there. When the link ends the host goes dark (its sessions are unknown,
//! not ended) and is connected again with backoff.
//!
//! ```yaml
//! # <home>/hosts.yaml
//! hosts:
//!   - id: nyc-1
//!     backend: boxd          # created or woken through the backend
//!     machine: quark-nyc-1
//!     projects: [prj_…]      # only these Projects run here; empty for all
//!     max_workers: 4
//!   - id: devbox
//!     ssh: me@devbox.example # carrier: ssh -T
//!
//! # <home>/backends.yaml
//! boxd:
//!   region: nyc
//!   vcpu: 4
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{bail, Context};
use quark_backends::boxd::{self, Boxd, KeySource};
use quark_backends::{Backend, MachineSpec, MachineState};
use quark_core::host::{Capacity, Health, Host, HostRegistry, Platform, RuntimeKind};
use quark_core::{CoreError, HostId, ProjectId};
use quark_relay::{Link, RelayRuntime};
use quark_runtime::{
    CloneWorktrees, Cmd, Exec, LocalRuntime, RoutedSessions, RoutedWorktrees, TmuxSessions,
};
use serde::Deserialize;

pub const HOSTS_FILE: &str = "hosts.yaml";
pub const BACKENDS_FILE: &str = "backends.yaml";
/// Where `quark-relay` is on a boxd machine, unless the host says.
pub const BOXD_RELAY: &str = "/home/boxd/.quark/bin/quark-relay";
/// Where `quark-relay` is over SSH, from the login's home.
pub const SSH_RELAY: &str = ".quark/bin/quark-relay";
/// Where workers on a host reach quarkd, unless the host says.
pub const RELAY_PORT: u16 = 47_311;

fn default_relay_port() -> u16 {
    RELAY_PORT
}

/// The tmux server workers run in on a worker host.
pub const TMUX_SOCKET: &str = "quark";
/// Waits between connection attempts, doubling to the last.
const BACKOFF: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];

/// `<home>/hosts.yaml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostsFile {
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
}

/// One worker host.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    pub id: HostId,
    /// The backend whose machine this is, such as `boxd`.
    #[serde(default)]
    pub backend: Option<String>,
    /// The backend's machine name.
    #[serde(default)]
    pub machine: Option<String>,
    /// `ssh` destination, for a host reached over SSH instead.
    #[serde(default)]
    pub ssh: Option<String>,
    /// Path of `quark-relay` on the host.
    #[serde(default)]
    pub relay: Option<String>,
    /// Port on the host's loopback where workers reach quarkd. Fixed, so a
    /// worker's URLs still work after the link is started again.
    #[serde(default = "default_relay_port")]
    pub relay_port: u16,
    /// Projects placed here; empty for any.
    #[serde(default)]
    pub projects: Vec<ProjectId>,
    /// Most workers here at once; `0` for no cap.
    #[serde(default)]
    pub max_workers: u32,
    #[serde(default)]
    pub cpus: u32,
}

/// `<home>/backends.yaml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendsFile {
    #[serde(default)]
    pub boxd: Option<BoxdSettings>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoxdSettings {
    /// boxd region (`nyc`, `fra`); boxd picks when unset.
    #[serde(default)]
    pub region: Option<String>,
    /// vCPUs of a machine Quark creates.
    #[serde(default)]
    pub vcpu: Option<u32>,
    /// Snapshot new machines start from, such as one with the harnesses
    /// installed.
    #[serde(default)]
    pub snapshot: Option<String>,
    /// The `boxd` CLI, when not on quarkd's `PATH`.
    #[serde(default)]
    pub cli: Option<String>,
}

/// How one host is reached, checked.
#[derive(Debug, Clone, PartialEq)]
enum Reach {
    Machine { backend: String, machine: String },
    Ssh(String),
}

impl HostConfig {
    fn reach(&self) -> anyhow::Result<Reach> {
        if self.id.as_str().is_empty()
            || !self
                .id
                .as_str()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            bail!(
                "host id {:?}: use letters, digits, '-', '_' or '.'",
                self.id.as_str()
            );
        }
        if self.id == crate::host() {
            bail!("host id {} is this machine's", self.id);
        }
        match (&self.backend, &self.machine, &self.ssh) {
            (Some(b), Some(m), None) => Ok(Reach::Machine {
                backend: b.clone(),
                machine: m.clone(),
            }),
            (None, None, Some(s)) if !s.starts_with('-') => Ok(Reach::Ssh(s.clone())),
            _ => bail!(
                "host {}: give either `backend` and `machine`, or `ssh`",
                self.id
            ),
        }
    }

    fn relay(&self, reach: &Reach) -> String {
        self.relay.clone().unwrap_or_else(|| {
            match reach {
                Reach::Machine { .. } => BOXD_RELAY,
                Reach::Ssh(_) => SSH_RELAY,
            }
            .into()
        })
    }
}

fn read_yaml<T: Default + serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(T::default()),
        Ok(text) => serde_yaml_ng::from_str(&text).with_context(|| format!("{}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("{}", path.display())),
    }
}

/// The settings files under `home`.
pub fn load(home: &Path) -> anyhow::Result<(HostsFile, BackendsFile)> {
    let hosts: HostsFile = read_yaml(&home.join(HOSTS_FILE))?;
    let mut seen = BTreeSet::new();
    for h in &hosts.hosts {
        h.reach()?;
        if !seen.insert(h.id.clone()) {
            bail!("host {} is listed twice", h.id);
        }
    }
    Ok((hosts, read_yaml(&home.join(BACKENDS_FILE))?))
}

/// The boxd API key in the Keychain; the CLI's own login without one.
struct KeychainKey;

#[async_trait::async_trait]
impl KeySource for KeychainKey {
    async fn key(&self) -> quark_core::Result<String> {
        if let Ok(k) = std::env::var("BOXD_API_KEY") {
            return Ok(k);
        }
        use quark_supervisor::Secrets;
        crate::secrets::Keychain::default()
            .get(boxd::KEY_SERVICE)
            .await
            .map_err(CoreError::NotFound)
    }
}

/// What connected hosts plug into.
#[derive(Clone)]
pub struct Wiring {
    pub sessions: Arc<RoutedSessions>,
    pub worktrees: Arc<RoutedWorktrees>,
    pub registry: Arc<dyn HostRegistry>,
    /// Hosts the dispatcher may spawn on besides this one.
    pub remotes: Arc<RwLock<BTreeSet<HostId>>>,
    /// quarkd's own address, which workers reach through each relay.
    pub upstream: SocketAddr,
    /// What the supervisor launches remote workers through.
    pub places: Places,
    /// Where worker host samples are recorded.
    pub log: Arc<dyn quark_core::EventLog>,
    /// Where the host credentials are kept (the Keychain).
    pub secrets: Arc<dyn quark_supervisor::Secrets>,
}

/// Each connected host, as the supervisor launches workers there.
#[derive(Clone, Default)]
pub struct Places(Arc<RwLock<BTreeMap<HostId, Arc<Place>>>>);

impl quark_supervisor::WorkerHosts for Places {
    fn place(&self, host: &HostId) -> Option<Arc<dyn quark_supervisor::HostPlace>> {
        self.0
            .read()
            .unwrap()
            .get(host)
            .map(|p| p.clone() as Arc<dyn quark_supervisor::HostPlace>)
    }
}

/// One connected host.
pub struct Place {
    link: Arc<Link>,
    exec: Arc<dyn Exec>,
    /// The login's home there.
    home: PathBuf,
    relay: String,
    /// What every worker there starts with: references to the host
    /// credentials kept in the Keychain.
    env: BTreeMap<String, String>,
}

#[async_trait::async_trait]
impl quark_supervisor::HostPlace for Place {
    fn env(&self) -> BTreeMap<String, String> {
        self.env.clone()
    }

    fn state_dir(&self) -> PathBuf {
        self.home.join(".quark").join("workers")
    }

    fn worker_urls(&self) -> quark_supervisor::WorkerUrls {
        quark_supervisor::WorkerUrls {
            base: format!(
                "http://127.0.0.1:{}{}",
                self.link.listen_port(),
                crate::native::WORKER_PREFIX
            ),
        }
    }

    async fn write_private(&self, path: &Path, bytes: &[u8]) -> quark_core::Result<()> {
        let path = path.to_string_lossy().into_owned();
        self.exec
            .run(
                &Cmd::sh(
                    r#"umask 077 && mkdir -p "$(dirname "$1")" && cat > "$1""#,
                    [path.clone()],
                )
                .stdin(bytes.to_vec()),
            )
            .await?
            .check(&format!("writing {path}"))?;
        Ok(())
    }

    async fn remove(&self, path: &Path) -> quark_core::Result<()> {
        let path = path.to_string_lossy().into_owned();
        self.exec
            .run(&Cmd::new(["rm", "-f", "--", path.as_str()]))
            .await?
            .check(&format!("removing {path}"))?;
        Ok(())
    }

    async fn prepare(
        &self,
        manifest: &quark_core::HarnessManifest,
        folder: &Path,
        env: &BTreeMap<String, String>,
    ) -> quark_core::Result<Option<bool>> {
        let req = quark_relay::prepare::Request {
            manifest: manifest.clone(),
            folder: folder.to_path_buf(),
            env: env.clone(),
        };
        let body = serde_json::to_vec(&req).map_err(|e| CoreError::Invalid(e.to_string()))?;
        let out = self
            .exec
            .run(&Cmd::new([self.relay.as_str(), "prepare"]).stdin(body))
            .await?
            .check("quark-relay prepare")?;
        let answer: quark_relay::prepare::Answer = serde_json::from_slice(&out.stdout)
            .map_err(|e| CoreError::Backend(format!("quark-relay prepare: {e}")))?;
        if let Some(e) = answer.error {
            return Err(CoreError::Backend(e));
        }
        Ok(answer.hooks_reach_quark)
    }
}

/// Every worker host's connection loop.
pub struct WorkerHosts {
    places: Places,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl WorkerHosts {
    /// Register each host of `home`'s settings and keep it connected. No
    /// hosts file, no hosts.
    pub async fn start(home: &Path, wiring: Wiring) -> anyhow::Result<Self> {
        let (file, backends) = load(home)?;
        let local: Arc<dyn Exec> = Arc::new(LocalRuntime::new(crate::host()));
        let boxd: Option<Arc<dyn Backend>> = file
            .hosts
            .iter()
            .any(|h| h.backend.as_deref() == Some("boxd"))
            .then(|| {
                let s = backends.boxd.clone().unwrap_or_default();
                let mut config = boxd::Config {
                    region: s.region,
                    ..Default::default()
                };
                if let Some(cli) = s.cli {
                    config.cli = cli;
                }
                Arc::new(Boxd::new(local.clone(), Arc::new(KeychainKey), config))
                    as Arc<dyn Backend>
            });
        let boxd_spec = backends.boxd.unwrap_or_default();
        let mut tasks = Vec::new();
        for h in file.hosts {
            let reach = h.reach()?;
            let backend = match &reach {
                Reach::Machine { backend, .. } if backend == "boxd" => boxd.clone(),
                Reach::Machine { backend, .. } => bail!("host {}: no backend {backend}", h.id),
                Reach::Ssh(_) => None,
            };
            wiring.sessions.expect_host(h.id.clone());
            wiring.remotes.write().unwrap().insert(h.id.clone());
            wiring
                .registry
                .register(Host {
                    id: h.id.clone(),
                    name: h.machine.clone().or(h.ssh.clone()).unwrap_or_default(),
                    runtime: match reach {
                        Reach::Machine { .. } => RuntimeKind::Hosted,
                        Reach::Ssh(_) => RuntimeKind::Ssh,
                    },
                    platform: Platform {
                        os: "linux".into(),
                        arch: String::new(),
                    },
                    capacity: Capacity {
                        cpus: h.cpus.max(boxd_spec.vcpu.unwrap_or(0)),
                        memory_bytes: 0,
                        disk_bytes: 0,
                        max_workers: h.max_workers,
                    },
                    health: Health::Unreachable {
                        reason: "connecting".into(),
                    },
                    projects: h.projects.clone(),
                    tasks: Vec::new(),
                })
                .await
                .with_context(|| format!("registering worker host {}", h.id))?;
            let conn = Connection {
                relay: h.relay(&reach),
                reach,
                host: h,
                backend,
                vcpu: boxd_spec.vcpu,
                snapshot: boxd_spec.snapshot.clone(),
                wiring: wiring.clone(),
                local: local.clone(),
                quark_home: home.to_path_buf(),
                secrets: wiring.secrets.clone(),
            };
            tasks.push(tokio::spawn(conn.run()));
        }
        Ok(Self {
            places: wiring.places.clone(),
            tasks,
        })
    }

    pub fn stop(self) {
        for t in self.tasks {
            t.abort();
        }
        for p in self.places.0.read().unwrap().values() {
            p.link.close();
        }
    }
}

struct Connection {
    /// quarkd's home, where relay builds for worker hosts are kept.
    quark_home: PathBuf,
    /// Where the host credentials are read.
    secrets: Arc<dyn quark_supervisor::Secrets>,
    host: HostConfig,
    reach: Reach,
    relay: String,
    backend: Option<Arc<dyn Backend>>,
    vcpu: Option<u32>,
    snapshot: Option<String>,
    wiring: Wiring,
    local: Arc<dyn Exec>,
}

impl Connection {
    async fn run(self) {
        let id = self.host.id.clone();
        let mut failures = 0usize;
        loop {
            match self.connect().await {
                Ok((link, rt, home)) => {
                    failures = 0;
                    tracing::info!(host = %id, relay = link.version(), port = link.listen_port(), home = %home.display(), "worker host connected");
                    let env = credentials(rt.as_ref(), &home, &self.secrets).await;
                    self.wiring.places.0.write().unwrap().insert(
                        id.clone(),
                        Arc::new(Place {
                            link: link.clone(),
                            exec: rt.clone(),
                            home,
                            relay: self.relay.clone(),
                            env,
                        }),
                    );
                    self.wiring.sessions.set_host(
                        id.clone(),
                        Arc::new(TmuxSessions::with_socket(rt.clone(), TMUX_SOCKET)),
                    );
                    self.wiring.worktrees.set_host(
                        id.clone(),
                        Arc::new(CloneWorktrees::new(rt.clone(), self.local.clone())),
                    );
                    self.health(Health::Healthy).await;
                    // Telemetry and health while the link is up.
                    tokio::select! {
                        _ = link.closed() => {}
                        _ = self.watch(rt.as_ref()) => {}
                    }
                    // A link that went silent is over but its carrier may
                    // still run; end it.
                    link.close();
                    tracing::warn!(host = %id, "worker host link ended; reconnecting");
                    self.wiring.places.0.write().unwrap().remove(&id);
                    self.wiring.sessions.unset_host(&id);
                    self.wiring.worktrees.unset_host(&id);
                    self.health(Health::Unreachable {
                        reason: "the relay link ended".into(),
                    })
                    .await;
                }
                Err(e) => {
                    let reason = format!("{e:#}");
                    tracing::warn!(host = %id, error = %reason, "worker host not connected");
                    self.health(Health::Unreachable { reason }).await;
                    tokio::time::sleep(BACKOFF[failures.min(BACKOFF.len() - 1)]).await;
                    failures += 1;
                }
            }
        }
    }

    /// Sample the host every [`SAMPLE_EVERY`] for admission control, and
    /// mark it degraded while its disk cannot be written (it can then take
    /// no clone or worker).
    async fn watch(&self, rt: &dyn Exec) {
        let mut degraded = false;
        loop {
            match sample(rt, &self.host.id).await {
                Ok((s, writable)) => {
                    match quark_hosts::recorder::sample_event(&s) {
                        Ok(e) => {
                            if let Err(e) = self.wiring.log.append(e).await {
                                tracing::warn!(host = %self.host.id, error = %e, "could not record a worker host sample");
                            }
                        }
                        Err(e) => tracing::warn!(error = %e, "worker host sample"),
                    }
                    if !writable && !degraded {
                        tracing::warn!(host = %self.host.id, "worker host's disk is read-only");
                        self.health(Health::Degraded {
                            reason: "its disk is read-only".into(),
                        })
                        .await;
                    } else if writable && degraded {
                        self.health(Health::Healthy).await;
                    }
                    degraded = !writable;
                }
                Err(e) => {
                    tracing::debug!(host = %self.host.id, error = %e, "worker host sample failed")
                }
            }
            tokio::time::sleep(SAMPLE_EVERY).await;
        }
    }

    fn kind(&self) -> RuntimeKind {
        match self.reach {
            Reach::Machine { .. } => RuntimeKind::Hosted,
            Reach::Ssh(_) => RuntimeKind::Ssh,
        }
    }

    async fn health(&self, health: Health) {
        if let Err(e) = self.wiring.registry.set_health(&self.host.id, health).await {
            tracing::warn!(host = %self.host.id, error = %e, "could not record worker host health");
        }
    }

    /// The relay up, and the login's home through it.
    async fn connect(&self) -> anyhow::Result<(Arc<Link>, Arc<dyn Exec>, PathBuf)> {
        let link = self.start_relay().await?;
        let rt: Arc<dyn Exec> = Arc::new(RelayRuntime::new(
            self.host.id.clone(),
            self.kind(),
            link.clone(),
        ));
        let home = rt
            .run(&Cmd::sh(r#"printf %s "$HOME""#, Vec::<String>::new()))
            .await
            .and_then(|o| o.check("reading $HOME"));
        match home {
            Ok(o) if o.stdout_str().starts_with('/') => {
                let home = PathBuf::from(o.stdout_str());
                Ok((link, rt, home))
            }
            other => {
                link.close();
                bail!("no home directory on {}: {other:?}", self.host.id)
            }
        }
    }

    /// Bring the machine up if it is a backend's, then start the relay.
    async fn start_relay(&self) -> anyhow::Result<Arc<Link>> {
        if let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) {
            self.ensure_machine(b.as_ref(), machine).await?;
        }
        let command = vec![
            self.relay.clone(),
            "serve".into(),
            "--listen-port".into(),
            self.host.relay_port.to_string(),
        ];
        let first = Link::start(
            &self.carrier(&command).await?,
            upstream(self.wiring.upstream),
        )
        .await;
        let err = match first {
            Ok(link) if link.version() == RELAY_VERSION => return Ok(link),
            Ok(link) => {
                // An older relay works (the protocol matched); replace it
                // for the next link when this quarkd's build is at hand.
                if let Err(e) = self.install_relay().await {
                    tracing::info!(host = %self.host.id, have = link.version(), want = RELAY_VERSION, error = %format!("{e:#}"), "worker host keeps its relay");
                }
                return Ok(link);
            }
            Err(e) => e,
        };
        tracing::info!(host = %self.host.id, error = %err, "relay did not start; installing it");
        self.install_relay().await.with_context(|| {
            format!("installing quark-relay on {} (after: {err})", self.host.id)
        })?;
        Link::start(
            &self.carrier(&command).await?,
            upstream(self.wiring.upstream),
        )
        .await
        .with_context(|| format!("starting {} on {}", self.relay, self.host.id))
    }

    /// The carrier that runs `command` on the host.
    async fn carrier(&self, command: &[String]) -> anyhow::Result<Cmd> {
        Ok(match (&self.reach, &self.backend) {
            (Reach::Machine { machine, .. }, Some(b)) => b.carrier(machine, command).await?,
            (Reach::Ssh(dest), _) => ssh_carrier(dest, command),
            (Reach::Machine { backend, .. }, None) => bail!("no backend {backend}"),
        })
    }

    /// Run `command` on the host once over its carrier, without a relay.
    async fn run_once(&self, command: &[String], stdin: Option<Vec<u8>>) -> anyhow::Result<String> {
        let mut cmd = self
            .carrier(command)
            .await?
            .timeout(Duration::from_secs(180));
        cmd.stdin = stdin;
        let out = self
            .local
            .run(&cmd)
            .await?
            .check("running on the worker host")?;
        Ok(out.stdout_str())
    }

    /// Put this quarkd's build of `quark-relay` on the host.
    async fn install_relay(&self) -> anyhow::Result<()> {
        let arch = self
            .run_once(&["uname".into(), "-m".into()], None)
            .await?
            .trim()
            .to_string();
        let target = relay_target(&arch)?;
        let binary = relay_binary(&self.quark_home, &target, self.local.as_ref()).await?;
        let script = r#"set -e; d=$(dirname "$1"); mkdir -p "$d"; cat > "$1.new"; chmod 755 "$1.new"; mv -f "$1.new" "$1"; "$1" version"#;
        let version = self
            .run_once(
                &[
                    "sh".into(),
                    "-c".into(),
                    script.into(),
                    "sh".into(),
                    self.relay.clone(),
                ],
                Some(binary),
            )
            .await?;
        tracing::info!(host = %self.host.id, relay = %self.relay, version = version.trim(), "installed quark-relay");
        Ok(())
    }

    async fn ensure_machine(&self, b: &dyn Backend, name: &str) -> anyhow::Result<()> {
        match b.get(name).await? {
            None => {
                tracing::info!(host = %self.host.id, machine = name, "creating worker machine");
                let mut labels = BTreeMap::new();
                labels.insert("quark-host".to_string(), self.host.id.to_string());
                b.create(&MachineSpec {
                    name: name.into(),
                    image: self.snapshot.clone(),
                    cpus: self.vcpu,
                    labels,
                })
                .await?;
                Ok(())
            }
            Some(m) => match m.state {
                MachineState::Running | MachineState::Starting => Ok(()),
                MachineState::Sleeping | MachineState::Stopped => {
                    tracing::info!(host = %self.host.id, machine = name, "waking worker machine");
                    b.wake(name).await?;
                    Ok(())
                }
                other => bail!("machine {name} is {other:?}"),
            },
        }
    }
}

/// Keychain service of the Claude Code token workers on worker hosts use
/// (`claude setup-token`). Accounts' config directories are this machine's
/// and do not travel.
pub const CLAUDE_TOKEN_SERVICE: &str = "quark/hosts/claude-token";
/// Keychain service of the GitHub token workers on worker hosts clone,
/// push and open pull requests with: a fine-grained token for the repos
/// they work on.
pub const GITHUB_TOKEN_SERVICE: &str = "quark/hosts/github-token";

/// Ready a host's credentials and say what workers there start with.
/// The GitHub token is written to a private file the host's git reads
/// through a credential helper (so quarkd's clones work too); workers also
/// get it as `GH_TOKEN` for `gh`. Missing credentials are left out, with a
/// warning: workers then rely on whatever the host has itself.
async fn credentials(
    rt: &dyn Exec,
    home: &Path,
    secrets: &Arc<dyn quark_supervisor::Secrets>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    match secrets.get(CLAUDE_TOKEN_SERVICE).await {
        Ok(_) => {
            let (k, v) = quark_supervisor::secrets::reference(
                "CLAUDE_CODE_OAUTH_TOKEN",
                CLAUDE_TOKEN_SERVICE,
            );
            env.insert(k, v);
        }
        Err(e) => {
            tracing::warn!(service = CLAUDE_TOKEN_SERVICE, error = %e, "no Claude Code token for worker hosts")
        }
    }
    match secrets.get(GITHUB_TOKEN_SERVICE).await {
        Ok(token) => {
            let file = home.join(".quark").join("github-token");
            let script = r#"set -e; umask 077; mkdir -p "$(dirname "$1")"; cat > "$1"
git config --global credential.https://github.com.helper '!f() { test "$1" = get || exit 0; echo username=x-access-token; printf "password=%s
" "$(cat "$HOME/.quark/github-token")"; }; f'"#;
            let run = rt
                .run(
                    &Cmd::sh(script, [file.to_string_lossy().into_owned()])
                        .stdin(token.into_bytes()),
                )
                .await
                .and_then(|o| o.check("writing the GitHub token"));
            match run {
                Ok(_) => {
                    let (k, v) =
                        quark_supervisor::secrets::reference("GH_TOKEN", GITHUB_TOKEN_SERVICE);
                    env.insert(k, v);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "could not put the GitHub token on a worker host")
                }
            }
        }
        Err(e) => {
            tracing::warn!(service = GITHUB_TOKEN_SERVICE, error = %e, "no GitHub token for worker hosts")
        }
    }
    env
}

/// The relay this quarkd was built with.
pub const RELAY_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where release builds of the relay are published.
const RELAY_RELEASES: &str = "https://github.com/quark-systems/quark/releases/download";

/// The release target for a host's `uname -m`.
fn relay_target(arch: &str) -> anyhow::Result<String> {
    match arch {
        "x86_64" | "amd64" => Ok("x86_64-unknown-linux-musl".into()),
        "aarch64" | "arm64" => Ok("aarch64-unknown-linux-musl".into()),
        other => bail!("no quark-relay build for {other}"),
    }
}

/// This quarkd's relay for `target`: `<home>/bin/quark-relay-<target>`,
/// fetched from this version's release when it is not there yet.
async fn relay_binary(home: &Path, target: &str, local: &dyn Exec) -> anyhow::Result<Vec<u8>> {
    let path = home.join("bin").join(format!("quark-relay-{target}"));
    if let Ok(b) = std::fs::read(&path) {
        return Ok(b);
    }
    std::fs::create_dir_all(path.parent().unwrap_or(home))?;
    let url = format!("{RELAY_RELEASES}/v{RELAY_VERSION}/quark-relay-{target}");
    let part = path.with_extension("part");
    let part_s = part.to_string_lossy().into_owned();
    local
        .run(
            &Cmd::new([
                "curl",
                "-fsSL",
                "--max-time",
                "120",
                "-o",
                part_s.as_str(),
                url.as_str(),
            ])
            .timeout(Duration::from_secs(150)),
        )
        .await?
        .check(&format!(
            "downloading {url} (or put a build at {})",
            path.display()
        ))?;
    std::fs::rename(&part, &path)?;
    Ok(std::fs::read(&path)?)
}

/// How often a connected worker host is sampled.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(60);

/// One Linux host's load, memory and free disk, and whether its home can
/// be written.
const SAMPLE_SCRIPT: &str = r#"cpus=$(nproc 2>/dev/null || echo 1)
read l1 _ < /proc/loadavg
mt=$(awk '/^MemTotal:/{print $2}' /proc/meminfo)
ma=$(awk '/^MemAvailable:/{print $2}' /proc/meminfo)
df=$(df -Pk "$HOME" | awk 'NR==2{print $4}')
w=0
mkdir -p "$HOME/.quark" 2>/dev/null && : > "$HOME/.quark/.probe" 2>/dev/null && rm -f "$HOME/.quark/.probe" && w=1
echo "$cpus $l1 $mt $ma $df $w""#;

async fn sample(
    rt: &dyn Exec,
    host: &HostId,
) -> anyhow::Result<(quark_core::telemetry::HostSample, bool)> {
    let out = rt
        .run(&Cmd::sh(SAMPLE_SCRIPT, Vec::<String>::new()).timeout(Duration::from_secs(20)))
        .await?
        .check("sampling the host")?;
    parse_sample(&out.stdout_str(), host)
}

fn parse_sample(
    line: &str,
    host: &HostId,
) -> anyhow::Result<(quark_core::telemetry::HostSample, bool)> {
    let f: Vec<&str> = line.split_whitespace().collect();
    let [cpus, load, total, avail, free, writable] = f.as_slice() else {
        bail!("unexpected sample {line:?}");
    };
    let cpus: f64 = cpus.parse::<f64>().unwrap_or(1.0).max(1.0);
    let load: f64 = load.parse().unwrap_or(0.0);
    let total: u64 = total.parse().unwrap_or(0);
    let avail: u64 = avail.parse().unwrap_or(0);
    let free: u64 = free.parse().unwrap_or(0);
    let used = total.saturating_sub(avail);
    Ok((
        quark_core::telemetry::HostSample {
            host: host.clone(),
            ts: time::OffsetDateTime::now_utc(),
            cpu: (load / cpus).min(1.0),
            memory_used_bytes: used * 1024,
            memory_total_bytes: total * 1024,
            memory_pressure: if total == 0 {
                0.0
            } else {
                used as f64 / total as f64
            },
            disk_free_bytes: free * 1024,
            quark_disk: Default::default(),
            usage: Vec::new(),
        },
        *writable == "1",
    ))
}

/// `ssh -T` to `dest`, running `command` in its login shell.
fn ssh_carrier(dest: &str, command: &[String]) -> Cmd {
    let line = quark_runtime::quote::line(command);
    Cmd::new([
        "ssh",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ServerAliveInterval=15",
        "--",
        dest,
        &line,
    ])
}

/// quarkd as reached from this machine: a wildcard bind is reached on
/// loopback.
fn upstream(listen: SocketAddr) -> SocketAddr {
    if listen.ip().is_unspecified() {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), listen.port())
    } else {
        listen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn settings_load_and_are_checked() {
        let d = tempfile::tempdir().unwrap();
        let (h, b) = load(d.path()).unwrap();
        assert!(h.hosts.is_empty() && b.boxd.is_none());

        write(
            d.path(),
            HOSTS_FILE,
            "hosts:\n  - id: nyc-1\n    backend: boxd\n    machine: quark-nyc-1\n    projects: [p1]\n    max_workers: 4\n  - id: devbox\n    ssh: me@devbox\n",
        );
        write(d.path(), BACKENDS_FILE, "boxd:\n  region: nyc\n  vcpu: 4\n");
        let (h, b) = load(d.path()).unwrap();
        assert_eq!(h.hosts.len(), 2);
        assert_eq!(
            h.hosts[0].reach().unwrap(),
            Reach::Machine {
                backend: "boxd".into(),
                machine: "quark-nyc-1".into()
            }
        );
        assert_eq!(h.hosts[0].relay(&h.hosts[0].reach().unwrap()), BOXD_RELAY);
        assert_eq!(h.hosts[1].reach().unwrap(), Reach::Ssh("me@devbox".into()));
        assert_eq!(b.boxd.unwrap().region.as_deref(), Some("nyc"));

        for bad in [
            "hosts:\n  - id: a~b\n    ssh: x\n",
            "hosts:\n  - id: a\n    ssh: x\n    machine: m\n",
            "hosts:\n  - id: a\n    ssh: -oProxyCommand=x\n",
            "hosts:\n  - id: a\n    ssh: x\n  - id: a\n    ssh: y\n",
            "hosts:\n  - id: a\n    sssh: x\n",
        ] {
            write(d.path(), HOSTS_FILE, bad);
            assert!(load(d.path()).is_err(), "{bad}");
        }
    }

    #[test]
    fn samples_parse_and_say_whether_the_disk_is_writable() {
        let (s, w) =
            parse_sample("4 2.0 8000000 6000000 50000000 1\n", &HostId::from("h")).unwrap();
        assert!(w);
        assert_eq!(s.cpu, 0.5);
        assert_eq!(s.memory_total_bytes, 8_000_000 * 1024);
        assert!((s.memory_pressure - 0.25).abs() < 1e-9);
        assert_eq!(s.disk_free_bytes, 50_000_000 * 1024);
        assert!(!parse_sample("4 2.0 8 6 5 0", &HostId::from("h")).unwrap().1);
        assert!(parse_sample("oops", &HostId::from("h")).is_err());
    }

    #[tokio::test]
    async fn relay_builds_come_from_the_home_first() {
        assert_eq!(relay_target("x86_64").unwrap(), "x86_64-unknown-linux-musl");
        assert!(relay_target("riscv64").is_err());
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("bin")).unwrap();
        std::fs::write(
            d.path().join("bin/quark-relay-x86_64-unknown-linux-musl"),
            b"elf",
        )
        .unwrap();
        let local = LocalRuntime::new(HostId::from("here"));
        let b = relay_binary(d.path(), "x86_64-unknown-linux-musl", &local)
            .await
            .unwrap();
        assert_eq!(b, b"elf");
    }

    #[test]
    fn ssh_carriers_quote_the_command_and_wildcards_reach_loopback() {
        let c = ssh_carrier("me@h", &["/a b/quark-relay".into(), "serve".into()]);
        assert_eq!(c.argv.last().unwrap(), "'/a b/quark-relay' serve");
        assert_eq!(
            upstream("0.0.0.0:7777".parse().unwrap()),
            "127.0.0.1:7777".parse::<SocketAddr>().unwrap()
        );
    }
}
