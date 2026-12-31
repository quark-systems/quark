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
//! not ended) and is connected again with backoff. A backend's machine that
//! has no worker at work (queued or running) for `idle_minutes` is put
//! to sleep, workers waiting in review included, and stays so until a
//! placement asks [`Places`] for it or a worker there is sent a message.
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
//!
//! A core (`quarkd serve --role core`) can also run hosts on EC2 nodes in
//! its data plane (`backend: ec2`, `docs/engine/remote-nodes.md`). Those
//! dial in: the machine is launched or started with a one-time nonce, and
//! the host connects when the node's relay knocks on the core's node
//! listener instead of over a carrier.
//!
//! ```yaml
//! # <home>/backends.yaml
//! ec2:
//!   launch_template: quark-node-dp1
//!   family: m7g
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::checkpoints::SavedAt;
use anyhow::{bail, Context};
use quark_backends::boxd::{self, Boxd, KeySource};
use quark_backends::ec2::{self, Ec2};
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
/// Where `quark-relay` is on an EC2 node (the node image puts it there).
pub const EC2_RELAY: &str = "/usr/local/bin/quark-relay";
/// Where `quark-relay` is on a Quark Cluster's worker host (the workspace
/// image links it there, deploy/k8s/images/base/Containerfile).
pub const CLUSTER_RELAY: &str = "/usr/local/bin/quark-relay";
/// Where `quark-relay` is over SSH, from the login's home.
pub const SSH_RELAY: &str = ".quark/bin/quark-relay";
/// Where workers on a host reach quarkd, unless the host says.
pub const RELAY_PORT: u16 = 47_311;

fn default_relay_port() -> u16 {
    RELAY_PORT
}

/// Minutes a backend's machine sits idle before it sleeps, unless the host
/// says.
pub const IDLE_MINUTES: u32 = 15;
/// How long a placement waits for a host to wake and connect.
const READY_WAIT: Duration = Duration::from_secs(300);

/// How often a machine that has not dialled in is asked for again.
const LINK_AGAIN: Duration = Duration::from_secs(45);

/// The tmux server workers run in on a worker host.
pub const TMUX_SOCKET: &str = "quark";
/// Waits between connection attempts, doubling to the last.
/// How long a worker host may fail to come up before each repair step.
const REPAIR_AFTER: Duration = Duration::from_secs(5 * 60);

/// Longest a worker host takes to go to sleep (a 24 GiB host's snapshot is
/// about 7 minutes). Each wake meanwhile has the gateway finish a sleep that
/// failed part-way, so one still going to sleep after this is stuck, and is
/// replaced at once: Substrate can't revert a sleep that never finished.
const SLEEP_MAX: Duration = Duration::from_secs(15 * 60);

/// A step of repairing a worker host whose machine won't come up.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Repair {
    /// Asleep and awake again: its files and processes are kept. Only for a
    /// machine that runs, whose newest work the next steps would lose.
    #[default]
    Nap,
    /// Back to its last saved state: what it did since is thrown away. Not while
    /// that may have work that is nowhere else.
    Revert,
    /// A fresh machine; worktrees come back from their checkpoints. Not while
    /// the host may have work that is nowhere else.
    Replace,
    /// Nothing left to try: say so.
    GiveUp,
    /// Said so.
    Done,
}

impl Repair {
    /// Whether the step throws away what only the host has. Files `on_disk`
    /// don't go back with it; a new machine has a new disk.
    fn loses_work(self, on_disk: bool) -> bool {
        self == Self::Replace || (self == Self::Revert && !on_disk)
    }
}

/// When a worker host that keeps failing to come up is due its next repair
/// step: one after each [`REPAIR_AFTER`] of failing, in [`Repair`]'s order.
#[derive(Debug, Default)]
struct Doctor {
    /// Since when it is down, or its last step.
    since: Option<Instant>,
    next: Repair,
}

/// How a Quark Cluster says that every machine under it is full (its gateway's
/// `noMachineRoom`, and Substrate's own words from an older gateway).
const NO_ROOM: [&str; 2] = ["no machine has room", "no worker has room"];

/// How often a worker host that waits for room asks again. Asking is also what
/// has the Cluster add a machine.
const ROOM_RETRY: Duration = Duration::from_secs(15);

/// Whether a worker host is down only for want of a machine with room. It isn't
/// broken: a fresh one would need the same room, and lose what this one saved.
fn waits_for_room(reason: &str) -> bool {
    NO_ROOM.iter().any(|w| reason.contains(w))
}

impl Doctor {
    /// The host is stuck going to sleep: straight to a fresh one, unless
    /// that was tried already.
    fn stuck_asleep(&mut self, now: Instant) -> Option<Repair> {
        if self.next > Repair::Replace {
            return self.due(now, false);
        }
        if self.next == Repair::Replace {
            // Held back when it was last due.
            if let Some(false) = self.since.map(|s| now.duration_since(s) >= REPAIR_AFTER) {
                return None;
            }
        }
        self.since = Some(now);
        self.next = Repair::GiveUp;
        Some(Repair::Replace)
    }

    /// The host may not be replaced: look again after another
    /// [`REPAIR_AFTER`].
    fn hold(&mut self) {
        self.next = Repair::Replace;
    }

    /// The host is going to sleep: its next step is counted from the last
    /// time this was seen.
    fn asleep(&mut self, now: Instant) {
        self.since = Some(now);
    }

    /// The step due now, if any. `running`: the host's machine runs, only
    /// Quark can't reach it.
    fn due(&mut self, now: Instant, running: bool) -> Option<Repair> {
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < REPAIR_AFTER {
            return None;
        }
        let step = match self.next {
            Repair::Nap if !running => Repair::Revert,
            Repair::Done => return None,
            step => step,
        };
        self.next = match step {
            Repair::Nap => Repair::Revert,
            Repair::Revert => Repair::Replace,
            Repair::Replace => Repair::GiveUp,
            Repair::GiveUp | Repair::Done => Repair::Done,
        };
        self.since = Some(now);
        Some(step)
    }
}

const BACKOFF: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];

/// How many worker hosts a Quark Cluster's core has, as its gateway pushes
/// it (`workspace-pairing` writes it to the core's environment).
pub const CLUSTER_WORKER_HOSTS_ENV: &str = "QUARK_CLUSTER_WORKER_HOSTS";
/// Minutes such a worker host sits idle before it sleeps, if set.
pub const CLUSTER_WORKER_IDLE_ENV: &str = "QUARK_CLUSTER_WORKER_IDLE_MINUTES";
/// Most worker hosts a Quark Cluster's core gets this way.
const MAX_CLUSTER_WORKER_HOSTS: u32 = 8;

/// `file` with the Quark Cluster's worker hosts added, `worker-host-<n>` on
/// machine `w<n>`, unless it names some of its own.
fn with_cluster_hosts(mut file: HostsFile, count: Option<&str>, idle: Option<&str>) -> HostsFile {
    let n = count
        .and_then(|c| c.trim().parse::<u32>().ok())
        .unwrap_or(0)
        .min(MAX_CLUSTER_WORKER_HOSTS);
    if n == 0
        || file
            .hosts
            .iter()
            .any(|h| h.backend.as_deref() == Some("cluster"))
    {
        return file;
    }
    let idle_minutes = idle.and_then(|m| m.trim().parse::<u32>().ok());
    for i in 1..=n {
        file.hosts.push(HostConfig {
            id: HostId::from(format!("worker-host-{i}")),
            backend: Some("cluster".into()),
            machine: Some(format!("w{i}")),
            ssh: None,
            relay: None,
            relay_port: RELAY_PORT,
            projects: Vec::new(),
            max_workers: 0,
            cpus: 0,
            idle_minutes,
        });
    }
    file
}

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
    /// Minutes a backend's machine runs with no worker at work (queued or
    /// running; one waiting in review does not count) before it is put to
    /// sleep (placing a worker wakes it); `0` keeps it running. Hosts
    /// reached over SSH are never put to sleep.
    #[serde(default)]
    pub idle_minutes: Option<u32>,
}

/// `<home>/backends.yaml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendsFile {
    #[serde(default)]
    pub boxd: Option<BoxdSettings>,
    #[serde(default)]
    pub ec2: Option<Ec2Settings>,
}

/// EC2 nodes in a core's own data plane.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ec2Settings {
    /// The launch template nodes start from (`lt-…` or its name).
    pub launch_template: String,
    /// Instance family a host's `cpus` picks a size in, such as `m7g`;
    /// unset uses the template's type.
    #[serde(default)]
    pub family: Option<String>,
    /// Stop with hibernation (the template must enable it).
    #[serde(default)]
    pub hibernate: bool,
    /// The `aws` CLI, when not on quarkd's `PATH`.
    #[serde(default)]
    pub cli: Option<String>,
    /// Extra tags on every node and its volumes.
    #[serde(default)]
    pub tags: std::collections::BTreeMap<String, String>,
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

    /// How long the host may sit with no worker before its machine is put
    /// to sleep, if ever.
    fn idle_after(&self, reach: &Reach) -> Option<Duration> {
        match (reach, self.idle_minutes.unwrap_or(IDLE_MINUTES)) {
            (Reach::Ssh(_), _) | (_, 0) => None,
            (Reach::Machine { .. }, m) => Some(Duration::from_secs(u64::from(m) * 60)),
        }
    }

    fn relay(&self, reach: &Reach) -> String {
        self.relay.clone().unwrap_or_else(|| {
            match reach {
                Reach::Machine { backend, .. } if backend == "ec2" => EC2_RELAY,
                Reach::Machine { backend, .. } if backend == "cluster" => CLUSTER_RELAY,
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
        crate::secrets::default_store()
            .get(boxd::KEY_SERVICE)
            .await
            .map_err(CoreError::NotFound)
    }
}

/// The workers on a host, as `(project, task)`.
pub type WorkersOn =
    Arc<dyn Fn(&HostId) -> Vec<(quark_core::ProjectId, quark_core::TaskId)> + Send + Sync>;
/// The worktrees of the workers on a host: what is checkpointed.
pub type WorktreesOn = Arc<dyn Fn(&HostId) -> Vec<quark_supervisor::HostWorktree> + Send + Sync>;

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
    /// The Projects' credentials (their GitHub tokens).
    pub credentials: Arc<crate::credentials::Credentials>,
    /// Whether a worker on the host is at work (queued or running). A
    /// host with none sleeps after its idle time, even with workers
    /// waiting in review there.
    pub busy: Arc<dyn Fn(&HostId) -> bool + Send + Sync>,
    /// The workers placed on a host now, as `(project, task)`: its samples
    /// carry their share of it.
    pub workers: WorkersOn,
    /// Workers' worktrees, checkpointed to their origin every few minutes.
    pub worktrees_on: WorktreesOn,
    /// Set when this quarkd is a data plane's core: what EC2 nodes dial.
    pub nodes: Option<NodeWiring>,
    /// A core's agent sidecar, whose files each host gets when it connects.
    pub agent_sidecar: Option<Arc<crate::agent_sidecar::AgentSidecar>>,
}

/// A core's side of dial-in nodes.
#[derive(Clone)]
pub struct NodeWiring {
    /// The core's Quark Cloud, for a Quark Cluster's worker hosts.
    pub cluster: Option<Arc<dyn crate::cluster_machines::ClusterApi>>,
    /// The core's own signer, which mints node tokens.
    pub issuer: quark_auth::Issuer,
    pub data_plane: String,
    pub region: String,
    /// Where nodes' relays dial in.
    pub listen: SocketAddr,
    /// The `host:port` nodes are told to dial.
    pub address: String,
}

/// Each connected host, as the supervisor launches workers there, and the
/// wake requests of the ones that are not.
#[derive(Clone)]
pub struct Places {
    connected: Arc<RwLock<BTreeMap<HostId, Arc<Place>>>>,
    demand: Arc<RwLock<BTreeMap<HostId, Arc<Demand>>>>,
    /// Every worker host with its health and last sample, connected or not:
    /// what the heartbeat tells Quark Cloud (`fleet_report.rs`).
    seen: Arc<RwLock<BTreeMap<HostId, HostSeen>>>,
    /// Workers whose work could not be checkpointed when last tried.
    unsaved: Arc<std::sync::Mutex<BTreeMap<quark_core::TaskId, crate::checkpoints::Unsaved>>>,
    /// Lost workers started again on a host since its sample of that time.
    restarts: Arc<std::sync::Mutex<BTreeMap<HostId, (time::OffsetDateTime, u32)>>>,
    /// How long a placement waits for a host to connect.
    wait: Duration,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            connected: Arc::default(),
            demand: Arc::default(),
            seen: Arc::default(),
            unsaved: Arc::default(),
            restarts: Arc::default(),
            wait: READY_WAIT,
        }
    }
}

/// Settles an OpenCode session on a worker host through its relay.
/// A host that is not connected is `Unreached`, not an attempt: the
/// supervisor's settle queue retries it without counting it, so a
/// host asleep for days is settled when it comes back. An older
/// relay that does not know the request is `Skipped`, so it is not
/// retried. A cancel is sent to the host, where the relay's settle
/// stops cleanly and its lock goes away; a resume also asks the
/// host directly, so a settle a lost link hid from this machine is
/// still stopped before a resume starts beside it.
pub struct RelayHostSettle {
    pub places: Arc<Places>,
}

#[async_trait::async_trait]
impl quark_supervisor::HostOpencodeSettle for RelayHostSettle {
    async fn settle(
        &self,
        host: &HostId,
        session: &str,
        claim_deadline: Option<std::time::SystemTime>,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> quark_supervisor::opencode_settle::SettleOutcome {
        let Some(place) = quark_supervisor::WorkerHosts::connected(self.places.as_ref(), host)
        else {
            return quark_supervisor::opencode_settle::SettleOutcome::Unreached;
        };
        let result = host_settle_with_cancel(place, session, claim_deadline, cancel).await;
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return quark_supervisor::opencode_settle::SettleOutcome::Cancelled;
        }
        match result {
            Ok(Some(outcome)) => outcome,
            Ok(None) => quark_supervisor::opencode_settle::SettleOutcome::Skipped,
            Err(e) => {
                tracing::warn!(%host, session, error = %e, "could not settle an OpenCode session on its worker host");
                quark_supervisor::opencode_settle::SettleOutcome::Failed
            }
        }
    }
}

/// Settle `session` on `place`, forwarding a cancel to the host:
/// the settle there watches a cancel file and stops cleanly
/// (interrupted, model switched back, server ended) instead of
/// running on. A cancel sent before the settle took its lock is
/// lost (the relay takes the free lock and answers clear, and the
/// settle then runs in full), so stop only when the settle future
/// itself has ended: after any answer except an older relay's
/// `None`, wait about a second and send again while still
/// polling the settle.
async fn host_settle_with_cancel(
    place: std::sync::Arc<dyn quark_supervisor::HostPlace>,
    session: &str,
    claim_deadline: Option<std::time::SystemTime>,
    cancel: &std::sync::atomic::AtomicBool,
) -> quark_core::Result<Option<quark_supervisor::opencode_settle::SettleOutcome>> {
    let mut settle_fut = Box::pin(place.opencode_settle(session, claim_deadline));
    loop {
        tokio::select! {
            result = &mut settle_fut => break result,
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    match place.opencode_settle_cancel(session, Duration::from_secs(30)).await {
                        Ok(None) => break settle_fut.await,
                        Ok(_) | Err(_) => {
                            tokio::time::sleep(Duration::from_millis(1000)).await
                        }
                    }
                }
            }
        }
    }
}

/// A worker host as its connection last knew it.
#[derive(Debug, Clone)]
pub struct HostSeen {
    /// Its machine's name at the backend, or its SSH destination.
    pub machine: String,
    pub health: Health,
    /// When it last changed to this kind of health.
    pub since: time::OffsetDateTime,
    pub sample: Option<quark_core::telemetry::HostSample>,
}

/// Wake requests and connections of one host.
struct Demand {
    /// Bumped by each request for the host while it is not connected.
    wake: tokio::sync::watch::Sender<u64>,
    /// Told each time the host connects.
    up: tokio::sync::Notify,
    /// When a worker was last placed there, which keeps the host awake.
    /// Held while a placement takes the host and while an idle host is
    /// taken away, so the two never cross.
    used: std::sync::Mutex<Instant>,
}

impl Places {
    fn get(&self, host: &HostId) -> Option<Arc<Place>> {
        self.connected.read().unwrap().get(host).cloned()
    }

    /// The workers whose work could not be checkpointed when last tried.
    pub fn unsaved(&self) -> BTreeMap<quark_core::TaskId, crate::checkpoints::Unsaved> {
        self.unsaved.lock().unwrap().clone()
    }

    /// Every worker host, with its health and last sample.
    pub fn seen(&self) -> BTreeMap<HostId, HostSeen> {
        self.seen.read().unwrap().clone()
    }

    fn saw_host(&self, host: HostId, machine: String, health: Health) {
        self.seen.write().unwrap().insert(
            host,
            HostSeen {
                machine,
                health,
                since: time::OffsetDateTime::now_utc(),
                sample: None,
            },
        );
    }

    fn saw_health(&self, host: &HostId, health: &Health) {
        if let Some(h) = self.seen.write().unwrap().get_mut(host) {
            if std::mem::discriminant(&h.health) != std::mem::discriminant(health) {
                h.since = time::OffsetDateTime::now_utc();
            }
            h.health = health.clone();
        }
    }

    fn saw_sample(&self, sample: quark_core::telemetry::HostSample) {
        if let Some(h) = self.seen.write().unwrap().get_mut(&sample.host) {
            h.sample = Some(sample);
        }
    }

    /// Runs commands on `host` while it is connected (a sleeping host is
    /// not woken): what reads a worker's files there.
    pub fn exec(&self, host: &HostId) -> Option<Arc<dyn Exec>> {
        self.get(host).map(|p| p.exec.clone())
    }

    /// The session log a harness wrote for the worker in `cwd` on `host`,
    /// since `since`. `None` when the host is not connected or has none.
    pub async fn locate_log(
        &self,
        host: &HostId,
        format: quark_transcript::SessionFormat,
        cwd: &Path,
        since: Option<std::time::SystemTime>,
    ) -> quark_core::Result<Option<PathBuf>> {
        let Some(place) = self.get(host) else {
            return Ok(None);
        };
        Ok(
            crate::conversations::locate(place.exec.as_ref(), &place.relay, format, cwd, since)
                .await?
                .path,
        )
    }

    /// What Bob's database on `host` holds for `req`. `None` when the host
    /// is not connected, or its relay is too old to say.
    pub async fn read_bob(
        &self,
        host: &HostId,
        req: &quark_relay::bob::Request,
    ) -> quark_core::Result<Option<quark_relay::bob::Answer>> {
        match self.get(host) {
            Some(place) => place.read_bob(req).await,
            None => Ok(None),
        }
    }

    /// What OpenCode's database on `host` holds for `req`. `None` when the
    /// host is not connected, or its relay is too old to say.
    pub async fn read_opencode(
        &self,
        host: &HostId,
        req: &quark_relay::opencode::Request,
    ) -> quark_core::Result<Option<quark_relay::opencode::Answer>> {
        match self.get(host) {
            Some(place) => place.ask_relay("opencode", req).await,
            None => Ok(None),
        }
    }

    /// Up to `limit` bytes of `path` on `host` from byte `offset` (from the
    /// start when the file is now shorter), with the offset read from.
    /// `None` when the host is not connected.
    pub async fn read_log(
        &self,
        host: &HostId,
        path: &Path,
        offset: u64,
        limit: u64,
    ) -> quark_core::Result<Option<(u64, Vec<u8>)>> {
        let Some(place) = self.get(host) else {
            return Ok(None);
        };
        let path = path.to_string_lossy().into_owned();
        let out = place
            .exec
            .run(&Cmd::sh(
                READ_LOG,
                [path.clone(), offset.to_string(), limit.to_string()],
            ))
            .await?
            .check(&format!("reading {path}"))?;
        parse_read_from(&out.stdout)
            .map(Some)
            .ok_or_else(|| CoreError::Backend(format!("reading {path}: unexpected output")))
    }

    /// Add `host`, whose wake requests the returned receiver sees.
    fn expect(&self, host: HostId) -> (Arc<Demand>, tokio::sync::watch::Receiver<u64>) {
        let (wake, rx) = tokio::sync::watch::channel(0);
        let d = Arc::new(Demand {
            wake,
            up: tokio::sync::Notify::new(),
            used: std::sync::Mutex::new(Instant::now()),
        });
        self.demand.write().unwrap().insert(host, d.clone());
        (d, rx)
    }

    fn connect(&self, host: HostId, place: Arc<Place>, d: &Demand) {
        self.connected.write().unwrap().insert(host, place);
        d.up.notify_waiters();
    }

    fn disconnect(&self, host: &HostId) {
        self.connected.write().unwrap().remove(host);
    }

    /// Each connected host, and how to run commands there.
    pub(crate) fn execs(&self) -> Vec<(HostId, Arc<dyn Exec>)> {
        self.connected
            .read()
            .unwrap()
            .iter()
            .map(|(h, p)| (h.clone(), p.exec.clone()))
            .collect()
    }
}

/// Prints where reading `$1` from byte `$2` starts (`0` when the file is
/// now shorter), a newline, then the bytes from there. A missing file is
/// empty.
const READ_FROM: &str = r#"f=$1; o=$2; [ -f "$f" ] || { echo 0; exit 0; }; n=$(wc -c < "$f"); [ "$n" -lt "$o" ] && o=0; echo "$o"; tail -c +"$((o + 1))" "$f""#;

/// [`READ_FROM`] with at most `$3` bytes; a missing file fails.
const READ_LOG: &str = r#"f=$1; o=$2; n=$(wc -c < "$f") || exit 1; [ "$n" -lt "$o" ] && o=0; echo "$o"; tail -c +"$((o + 1))" "$f" | head -c "$3""#;

/// [`READ_FROM`] with the file's identity on a first line, then where
/// reading starts, then the bytes. A missing file is empty: a worker that
/// reports through its tools never writes one.
const READ_FROM_MARKED: &str = r#"f=$1; o=$2; [ -f "$f" ] || { echo missing; echo 0; exit 0; }; stat -c '%d:%i' "$f" 2>/dev/null || echo unknown; n=$(wc -c < "$f"); [ "$n" -lt "$o" ] && o=0; echo "$o"; tail -c +"$((o + 1))" "$f""#;

fn parse_read_from_marked(out: &[u8]) -> Option<(u64, Vec<u8>, Option<String>)> {
    let first = out.iter().position(|b| *b == b'\n')?;
    let identity = std::str::from_utf8(&out[..first]).ok()?.trim();
    let rest = &out[first + 1..];
    let nl = rest.iter().position(|b| *b == b'\n')?;
    let start = std::str::from_utf8(&rest[..nl]).ok()?.trim().parse().ok()?;
    Some((
        start,
        rest[nl + 1..].to_vec(),
        match identity {
            "missing" | "unknown" => None,
            other => Some(other.to_string()),
        },
    ))
}

fn parse_read_from(out: &[u8]) -> Option<(u64, Vec<u8>)> {
    let nl = out.iter().position(|b| *b == b'\n')?;
    let start = std::str::from_utf8(&out[..nl]).ok()?.trim().parse().ok()?;
    Some((start, out[nl + 1..].to_vec()))
}

#[async_trait::async_trait]
impl quark_supervisor::WorkerHosts for Places {
    fn wake(&self, host: &HostId) {
        let Some(d) = self.demand.read().unwrap().get(host).cloned() else {
            return;
        };
        let mut used = d.used.lock().unwrap();
        *used = Instant::now();
        if self.get(host).is_none() {
            d.wake.send_modify(|n| *n += 1);
        }
    }

    fn may_restart(&self, host: &HostId) -> bool {
        let Some(sample) = self
            .seen
            .read()
            .unwrap()
            .get(host)
            .and_then(|h| h.sample.clone())
        else {
            return true;
        };
        if sample.memory_pressure > RESTART_MEMORY {
            return false;
        }
        let mut restarts = self.restarts.lock().unwrap();
        let since = restarts.entry(host.clone()).or_insert((sample.ts, 0));
        if since.0 != sample.ts {
            *since = (sample.ts, 0);
        }
        since.1 += 1;
        since.1 <= RESTARTS_PER_SAMPLE
    }

    fn connected(&self, host: &HostId) -> Option<Arc<dyn quark_supervisor::HostPlace>> {
        self.get(host)
            .map(|p| p as Arc<dyn quark_supervisor::HostPlace>)
    }

    async fn ready(
        &self,
        host: &HostId,
    ) -> quark_core::Result<Arc<dyn quark_supervisor::HostPlace>> {
        let d = self
            .demand
            .read()
            .unwrap()
            .get(host)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(format!("worker host {host}")))?;
        {
            let mut used = d.used.lock().unwrap();
            *used = Instant::now();
            if let Some(p) = self.get(host) {
                return Ok(p);
            }
            d.wake.send_modify(|n| *n += 1);
        }
        tracing::info!(%host, "waiting for worker host to wake and connect");
        let wait = async {
            loop {
                let up = d.up.notified();
                tokio::pin!(up);
                up.as_mut().enable();
                if let Some(p) = self.get(host) {
                    return p;
                }
                up.await;
            }
        };
        match tokio::time::timeout(self.wait, wait).await {
            Ok(p) => Ok(p),
            Err(_) => Err(CoreError::Backend(format!(
                "worker host {host} did not connect within {}s",
                self.wait.as_secs_f32()
            ))),
        }
    }
}

/// One connected host.
pub struct Place {
    link: Arc<Link>,
    exec: Arc<dyn Exec>,
    /// The login's home there.
    home: PathBuf,
    relay: String,
    /// Where each Project's workers find its credentials.
    credentials: Arc<crate::credentials::Credentials>,
    /// Copies of its workers' conversations, off the host.
    conversations: crate::conversations::Conversations,
}

impl Place {
    /// See [`Places::read_bob`].
    async fn read_bob(
        &self,
        req: &quark_relay::bob::Request,
    ) -> quark_core::Result<Option<quark_relay::bob::Answer>> {
        self.ask_relay("bob", req).await
    }

    /// The answer of `quark-relay <command>` there to `req`. `None` when
    /// that relay is too old to know the command.
    async fn ask_relay<Q: serde::Serialize, A: serde::de::DeserializeOwned>(
        &self,
        command: &str,
        req: &Q,
    ) -> quark_core::Result<Option<A>> {
        let body = serde_json::to_vec(req).map_err(|e| CoreError::Invalid(e.to_string()))?;
        let out = self
            .exec
            .run(&Cmd::new([self.relay.as_str(), command]).stdin(body))
            .await?;
        if !out.success() && out.stderr_str().starts_with("usage: quark-relay") {
            return Ok(None);
        }
        let out = out.check(&format!("quark-relay {command}"))?;
        serde_json::from_slice(&out.stdout)
            .map(Some)
            .map_err(|e| CoreError::Backend(format!("quark-relay {command}: {e}")))
    }
}

#[async_trait::async_trait]
impl quark_supervisor::HostPlace for Place {
    /// `GH_TOKEN` for `gh`, from the Project's GitHub token (on a core, the
    /// org's installation token when it has none). (git reads the
    /// same token through the clone's helper, see [`CloneWorktrees`].)
    fn env(&self, project: &ProjectId) -> BTreeMap<String, String> {
        let mut env = match self.credentials.github_service(project.as_str()) {
            Some(service) => {
                BTreeMap::from([quark_supervisor::secrets::reference("GH_TOKEN", &service)])
            }
            None => BTreeMap::new(),
        };
        // A worker host has no git identity: commits carry the Project's
        // owner, else the core's App bot.
        env.extend(self.credentials.git_env(project.as_str()));
        // AWS credentials, through the relay to this core's API.
        if let Some(uri) =
            crate::cloud_credentials::host_uri(project.as_str(), self.link.listen_port())
        {
            env.insert(crate::cloud_credentials::FULL_URI_ENV.into(), uri);
        }
        env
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

    async fn read_from(&self, path: &Path, offset: u64) -> quark_core::Result<(u64, Vec<u8>)> {
        let path = path.to_string_lossy().into_owned();
        let out = self
            .exec
            .run(&Cmd::sh(READ_FROM, [path.clone(), offset.to_string()]))
            .await?
            .check(&format!("reading {path}"))?;
        parse_read_from(&out.stdout)
            .ok_or_else(|| CoreError::Backend(format!("reading {path}: unexpected output")))
    }

    async fn read_from_marked(
        &self,
        path: &Path,
        offset: u64,
    ) -> quark_core::Result<(u64, Vec<u8>, Option<String>)> {
        let path = path.to_string_lossy().into_owned();
        let out = self
            .exec
            .run(&Cmd::sh(
                READ_FROM_MARKED,
                [path.clone(), offset.to_string()],
            ))
            .await?
            .check(&format!("reading {path}"))?;
        parse_read_from_marked(&out.stdout)
            .ok_or_else(|| CoreError::Backend(format!("reading {path}: unexpected output")))
    }

    async fn file_mark(
        &self,
        path: &Path,
    ) -> quark_core::Result<Option<quark_core::worker::StatusMark>> {
        let path = path.to_string_lossy().into_owned();
        let out = self
            .exec
            .run(&Cmd::sh(
                "stat -c '%d:%i %s' \"$1\" 2>/dev/null",
                [path.clone()],
            ))
            .await?;
        if !out.success() {
            return Ok(None);
        }
        let stdout = out.stdout_str();
        let mut parts = stdout.split_whitespace();
        Ok(parts
            .next()
            .zip(parts.next().and_then(|s| s.parse().ok()))
            .map(|(identity, len)| quark_core::worker::StatusMark {
                identity: identity.into(),
                len,
                epoch: 0,
            }))
    }

    async fn remove(&self, path: &Path) -> quark_core::Result<()> {
        let path = path.to_string_lossy().into_owned();
        self.exec
            .run(&Cmd::new(["rm", "-f", "--", path.as_str()]))
            .await?
            .check(&format!("removing {path}"))?;
        Ok(())
    }

    /// Asks the host's relay to look in the harness's default session
    /// roots there (a worker host runs every account from the login's own
    /// config, see [`quark_supervisor::hosts::host_env`]).
    async fn has_conversation(
        &self,
        manifest: &quark_core::HarnessManifest,
        cwd: &Path,
        since: Option<std::time::SystemTime>,
    ) -> quark_core::Result<bool> {
        if quark_harness::engine_name(manifest) == "bob" {
            let req = quark_relay::bob::Request {
                cwd: cwd.to_path_buf(),
                since_ms: since.map(quark_relay::conversation::epoch_ms),
                ..Default::default()
            };
            return Ok(self.read_bob(&req).await?.is_some_and(|a| a.found));
        }
        let Some(format) = crate::native::manifest_format(manifest) else {
            return Ok(false);
        };
        Ok(
            crate::conversations::locate(self.exec.as_ref(), &self.relay, format, cwd, since)
                .await?
                .found,
        )
    }

    async fn restore_conversation(
        &self,
        manifest: &quark_core::HarnessManifest,
        cwd: &Path,
        since: Option<std::time::SystemTime>,
    ) -> quark_core::Result<bool> {
        let Some(format) = crate::native::manifest_format(manifest) else {
            return Ok(false);
        };
        self.conversations
            .restore(self.exec.as_ref(), &self.relay, format, cwd, since)
            .await
            .map_err(|e| CoreError::Backend(format!("{e:#}")))
    }

    /// Asks the host's relay whether its own OpenCode database holds
    /// `session`.
    async fn opencode_session_exists(
        &self,
        session: &str,
    ) -> quark_core::Result<Option<quark_harness::opencode::SessionState>> {
        ask_opencode_session(self.exec.as_ref(), &self.relay, session).await
    }

    async fn opencode_running_jobs(
        &self,
        session: &str,
        since_ms: i64,
    ) -> quark_core::Result<Option<quark_harness::opencode::BackgroundJobs>> {
        ask_opencode_jobs(self.exec.as_ref(), &self.relay, session, since_ms).await
    }

    /// Whether each OpenCode configuration variable is set in a session
    /// made exactly as a worker's: a throwaway tmux session on this
    /// host's socket, no `-e` of its own. The relay's environment is
    /// not asked — a tmux server keeps its own, from the client that
    /// started it, so the relay and a session can differ.
    async fn opencode_config_set(
        &self,
    ) -> quark_core::Result<Option<quark_harness::opencode::ConfigPresence>> {
        probe_opencode_config(self.exec.clone(), &self.home, TMUX_SOCKET).await
    }

    async fn opencode_server(
        &self,
        pid: u32,
        session: &str,
        gone_since_ms: Option<i64>,
        last_turn_ms: Option<i64>,
        mark_only: bool,
    ) -> quark_core::Result<Option<quark_supervisor::hosts::ServerAnswer>> {
        ask_opencode_server(
            self.exec.as_ref(),
            &self.relay,
            pid,
            session,
            gone_since_ms,
            last_turn_ms,
            mark_only,
        )
        .await
    }

    /// Asks the host's relay to settle `session` in its own OpenCode
    /// database. `None` when the relay is too old to know the
    /// request (the usage line, as [`ask_opencode_session`]).
    async fn opencode_settle(
        &self,
        session: &str,
        claim_deadline: Option<std::time::SystemTime>,
    ) -> quark_core::Result<Option<quark_supervisor::opencode_settle::SettleOutcome>> {
        ask_opencode_settle(self.exec.as_ref(), &self.relay, session, claim_deadline).await
    }

    async fn opencode_settle_cancel(
        &self,
        session: &str,
        within: std::time::Duration,
    ) -> quark_core::Result<Option<quark_supervisor::SettleCancel>> {
        ask_opencode_settle_cancel(self.exec.as_ref(), &self.relay, session, within).await
    }

    /// Asks the host's relay what `worktree` holds that is not pushed.
    async fn unpushed_commits(
        &self,
        worktree: &quark_core::worktree::Worktree,
    ) -> quark_core::Result<quark_supervisor::Unpushed> {
        match ask_worktree(
            self.exec.as_ref(),
            &self.relay,
            worktree,
            None,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await?
        {
            None => Ok(quark_supervisor::Unpushed::NotAsked),
            Some(answer) if answer.error.is_some() => Err(CoreError::Backend(format!(
                "quark-relay worktree: {}",
                answer.error.unwrap_or_default()
            ))),
            Some(answer) => Ok(match answer.unpushed_commits {
                Some(n) => quark_supervisor::Unpushed::Known(n),
                None => quark_supervisor::Unpushed::Unknown,
            }),
        }
    }

    /// Asks the host's relay what `worktree` holds past `head_sha`.
    async fn local_work(
        &self,
        worktree: &quark_core::worktree::Worktree,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> quark_core::Result<Option<quark_worktree::checks::LocalWork>> {
        let Some(answer) = ask_worktree(
            self.exec.as_ref(),
            &self.relay,
            worktree,
            Some(head_sha),
            query,
        )
        .await?
        else {
            return Ok(None);
        };
        if let Some(error) = answer.error {
            return Err(CoreError::Backend(format!("quark-relay worktree: {error}")));
        }
        Ok(answer.local_work)
    }

    async fn prepare(
        &self,
        manifest: &quark_core::HarnessManifest,
        folder: &Path,
        env: &BTreeMap<String, String>,
    ) -> quark_core::Result<Option<bool>> {
        if let Err(e) = crate::conversations::starting(self.exec.as_ref(), folder).await {
            tracing::warn!(folder = %folder.display(), error = %e, "the worker's conversation won't be copied off its host until it next starts");
        }
        let req = quark_relay::prepare::Request {
            manifest: manifest.clone(),
            folder: folder.to_path_buf(),
            env: env.clone(),
        };
        prepare_on_host(self.exec.as_ref(), self.relay.as_str(), &req).await
    }
}

/// Whether the host's OpenCode database holds `session`, asked of its
/// relay. `None` when the relay is too old to know the question
/// ([`Place::ask_relay`]); the relay's own "cannot tell" comes back as
/// [`quark_harness::opencode::SessionState::Unknown`].
async fn ask_opencode_session(
    exec: &dyn Exec,
    relay: &str,
    session: &str,
) -> quark_core::Result<Option<quark_harness::opencode::SessionState>> {
    let req = quark_relay::opencode_session::Request {
        session: session.to_string(),
    };
    let body = serde_json::to_vec(&req).map_err(|e| CoreError::Invalid(e.to_string()))?;
    let out = exec
        .run(&Cmd::new([relay, "opencode-session"]).stdin(body))
        .await?;
    if !out.success() && out.stderr_str().starts_with("usage: quark-relay") {
        return Ok(None);
    }
    let answer: quark_relay::opencode_session::Answer = serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("quark-relay opencode-session: {e}")))?;
    Ok(Some(answer.state))
}

/// Whether `session` has a background job still running on the host,
/// asked of its relay. `None` when the relay is too old to know the
/// question.
async fn ask_opencode_jobs(
    exec: &dyn Exec,
    relay: &str,
    session: &str,
    since_ms: i64,
) -> quark_core::Result<Option<quark_harness::opencode::BackgroundJobs>> {
    let req = quark_relay::opencode_jobs::Request {
        session: session.to_string(),
        since_ms,
    };
    let body = serde_json::to_vec(&req).map_err(|e| CoreError::Invalid(e.to_string()))?;
    let out = exec
        .run(
            &Cmd::new([relay, "opencode-jobs"])
                .stdin(body)
                .timeout(Duration::from_secs(10)),
        )
        .await?;
    if !out.success() && out.stderr_str().starts_with("usage: quark-relay") {
        return Ok(None);
    }
    let answer: quark_relay::opencode_jobs::Answer = serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("quark-relay opencode-jobs: {e}")))?;
    Ok(Some(answer.state))
}

/// Whether screen process `pid` still has its `serve --stdio` child
/// and whether `session` is claimed elsewhere, asked of the host's
/// relay. `None` when the relay is too old to know the question
/// (the usage line, as [`ask_opencode_session`]).
#[allow(clippy::too_many_arguments)]
async fn ask_opencode_server(
    exec: &dyn Exec,
    relay: &str,
    pid: u32,
    session: &str,
    gone_since_ms: Option<i64>,
    last_turn_ms: Option<i64>,
    mark_only: bool,
) -> quark_core::Result<Option<quark_supervisor::hosts::ServerAnswer>> {
    let req = quark_relay::opencode_server::Request {
        pid: Some(pid),
        session: Some(session.to_string()),
        gone_since_ms,
        last_turn_ms,
        mark_only,
    };
    let body = serde_json::to_vec(&req).map_err(|e| CoreError::Invalid(e.to_string()))?;
    let out = exec
        .run(
            &Cmd::new([relay, "opencode-server"])
                .stdin(body)
                .timeout(Duration::from_secs(10)),
        )
        .await?;
    if !out.success() && out.stderr_str().starts_with("usage: quark-relay") {
        return Ok(None);
    }
    let answer: quark_relay::opencode_server::Answer = serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("quark-relay opencode-server: {e}")))?;
    Ok(Some(quark_supervisor::hosts::ServerAnswer {
        state: answer.state,
        claimed: answer.claimed,
        claim_ms: answer.claim_ms,
        now_ms: answer.now_ms,
    }))
}

/// Settle `session` in the host's OpenCode database, asked of its
/// relay. `None` when the relay is too old to know the request.
async fn ask_opencode_settle(
    exec: &dyn Exec,
    relay: &str,
    session: &str,
    claim_deadline: Option<std::time::SystemTime>,
) -> quark_core::Result<Option<quark_supervisor::opencode_settle::SettleOutcome>> {
    let req = quark_relay::opencode_settle::Request {
        session: session.to_string(),
        claim_deadline_ms: claim_deadline.and_then(|d| {
            d.duration_since(std::time::SystemTime::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as i64)
        }),
    };
    let body = serde_json::to_vec(&req).map_err(|e| CoreError::Invalid(e.to_string()))?;
    let out = exec
        .run(
            &Cmd::new([relay, "opencode-settle"])
                .stdin(body)
                .timeout(quark_relay::opencode_settle::TIMEOUT + Duration::from_secs(15)),
        )
        .await?;
    if !out.success() && out.stderr_str().starts_with("usage: quark-relay") {
        return Ok(None);
    }
    let answer: quark_relay::opencode_settle::Answer = serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("quark-relay opencode-settle: {e}")))?;
    Ok(Some(answer.outcome))
}

/// Cancel a settle of `session` on the host, asked of its relay.
/// `None` when the relay is too old to know the request.
async fn ask_opencode_settle_cancel(
    exec: &dyn Exec,
    relay: &str,
    session: &str,
    within: std::time::Duration,
) -> quark_core::Result<Option<quark_supervisor::SettleCancel>> {
    let req = quark_relay::opencode_settle::CancelRequest {
        session: session.to_string(),
    };
    let body = serde_json::to_vec(&req).map_err(|e| CoreError::Invalid(e.to_string()))?;
    // The +15 s stays: the relay does not take `within` at all, it
    // waits its own CANCEL_WAIT for the settle's lock, then restores
    // a remembered original before answering. The bound must give
    // that restore and the answer round trip room after the asked
    // wait, or the exec kills the relay mid-restore and a clear
    // answer becomes a retry.
    let out = exec
        .run(
            &Cmd::new([relay, "opencode-settle-cancel"])
                .stdin(body)
                .timeout(
                    within.min(quark_relay::opencode_settle::CANCEL_WAIT) + Duration::from_secs(15),
                ),
        )
        .await?;
    if !out.success() && out.stderr_str().starts_with("usage: quark-relay") {
        return Ok(None);
    }
    let answer: quark_relay::opencode_settle::CancelAnswer = serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("quark-relay opencode-settle-cancel: {e}")))?;
    if let Some(error) = answer.error {
        return Err(CoreError::Backend(format!(
            "quark-relay opencode-settle-cancel: {error}"
        )));
    }
    Ok(Some(if !answer.clear {
        quark_supervisor::SettleCancel::NotClear
    } else if answer.start_fresh {
        quark_supervisor::SettleCancel::ClearStartFresh
    } else {
        quark_supervisor::SettleCancel::Clear
    }))
}

/// Whether each OpenCode configuration variable is set in a session
/// made exactly as a worker's, by running
/// [`quark_harness::opencode::config_probe_script`] in a throwaway
/// tmux session on the host's socket and reading only its yes/no
/// lines. `Ok(None)` when the session gave no clear answer (it never
/// exited, or said only part); `Err` when the session did not run
/// (the link ended). Either way the caller wires nothing, so a
/// variable the person set is never taken over.
async fn probe_opencode_config(
    exec: Arc<dyn Exec>,
    home: &Path,
    socket: &str,
) -> quark_core::Result<Option<quark_harness::opencode::ConfigPresence>> {
    probe_opencode_config_with_limit(exec, home, socket, Duration::from_secs(45)).await
}

async fn probe_opencode_config_with_limit(
    exec: Arc<dyn Exec>,
    home: &Path,
    socket: &str,
    limit: Duration,
) -> quark_core::Result<Option<quark_harness::opencode::ConfigPresence>> {
    // The session's name is made before the limit starts, so a
    // timeout can still find the session by its exact name.
    let name = format!("quark-probe-{}", uuid::Uuid::new_v4().simple());
    let known_id: Arc<Mutex<Option<quark_core::session::SessionId>>> = Arc::new(Mutex::new(None));
    // Bounded: the probe is a hint for one launch, never a reason to
    // hold it. Each relay call under it already has its own bound,
    // but the poll loop could stack them.
    match tokio::time::timeout(
        limit,
        probe_opencode_config_inner(exec.clone(), home, socket, name.clone(), known_id.clone()),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            // The limit ended the probe before its own kill ran:
            // end the session now, under its own short limit.
            let known = known_id.lock().unwrap().clone();
            kill_probe_session(exec, socket, &name, known).await;
            Err(quark_core::CoreError::Backend(
                "opencode config probe timed out".into(),
            ))
        }
    }
}

/// End the probe's session after a timeout: by the id recorded
/// when it was created, or by its exact unique name when the
/// timeout hit during `create`, before the id was returned.
/// Only that one session is ended, never others by a name prefix.
async fn kill_probe_session(
    exec: Arc<dyn Exec>,
    socket: &str,
    name: &str,
    known_id: Option<quark_core::session::SessionId>,
) {
    use quark_core::session::SessionBackend;
    let sessions = TmuxSessions::with_socket(exec, socket);
    let target = match known_id {
        Some(id) => Some(id),
        None => tokio::time::timeout(Duration::from_secs(10), sessions.list())
            .await
            .ok()
            .and_then(|r| r.ok())
            .and_then(|all| all.into_iter().find(|i| i.name == name).map(|i| i.id)),
    };
    if let Some(id) = target {
        let _ = tokio::time::timeout(Duration::from_secs(10), sessions.kill(&id)).await;
    }
}

async fn probe_opencode_config_inner(
    exec: Arc<dyn Exec>,
    home: &Path,
    socket: &str,
    name: String,
    known_id: Arc<Mutex<Option<quark_core::session::SessionId>>>,
) -> quark_core::Result<Option<quark_harness::opencode::ConfigPresence>> {
    use quark_core::session::{SessionBackend, SessionSpec, TermSize};
    let sessions = TmuxSessions::with_socket(exec, socket);
    let spec = SessionSpec {
        task: None,
        name: name.clone(),
        cwd: home.to_path_buf(),
        argv: vec![
            "sh".into(),
            "-c".into(),
            quark_harness::opencode::config_probe_script().into(),
        ],
        env: BTreeMap::new(),
        size: TermSize::default(),
        host: None,
    };
    let info = sessions.create(&spec).await?;
    *known_id.lock().unwrap() = Some(info.id.clone());
    let presence = read_probe(&sessions, &info.id).await;
    let _ = sessions.kill(&info.id).await;
    Ok(presence)
}

/// The probe pane's answer, polling its screen until the two lines
/// show. The script ends within milliseconds, so a screen read can
/// race the pane's exit: it may see nothing while the next `list`
/// already says ended, with both lines on the kept screen
/// (remain-on-exit). Once the pane has ended, read the screen one
/// last time before giving up, however the loop ended.
async fn read_probe(
    sessions: &TmuxSessions,
    id: &quark_core::session::SessionId,
) -> Option<quark_harness::opencode::ConfigPresence> {
    use quark_core::session::SessionBackend;
    let read = || async {
        sessions.snapshot(id).await.ok().and_then(|snap| {
            quark_harness::opencode::parse_config_probe(&String::from_utf8_lossy(&snap.bytes))
        })
    };
    for _ in 0..40 {
        if let Some(got) = read().await {
            return Some(got);
        }
        let ended = sessions
            .list()
            .await
            .ok()
            .is_some_and(|all| all.iter().any(|i| i.id == *id && !i.alive));
        if ended {
            return read().await;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    read().await
}

/// Longest to wait for a worktree check on a worker host. The relay
/// bounds each git call itself; this bounds the whole ask, so a lost
/// link or a stuck git is an error the caller holds on, not a hang.
const WORKTREE_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

/// Ask the host's relay what `worktree` holds. `None` when the relay is
/// too old to know the command ([`Place::ask_relay`]'s usage answer);
/// the relay's own failures come back as an `Err` from the run or as
/// an answer with `error` set, never as a made-up zero.
async fn ask_worktree(
    exec: &dyn Exec,
    relay: &str,
    worktree: &quark_core::worktree::Worktree,
    head_sha: Option<&str>,
    query: &quark_worktree::checks::LocalWorkQuery,
) -> quark_core::Result<Option<quark_relay::worktree::Answer>> {
    let req = quark_relay::worktree::Request {
        worktree: worktree.path.clone(),
        head_sha: head_sha.map(str::to_string),
        query: query.clone(),
    };
    let body = serde_json::to_vec(&req).map_err(|e| CoreError::Invalid(e.to_string()))?;
    let out = exec
        .run(
            &Cmd::new([relay, "worktree"])
                .stdin(body)
                .timeout(WORKTREE_CHECK_TIMEOUT),
        )
        .await?;
    if !out.success() && out.stderr_str().starts_with("usage: quark-relay") {
        return Ok(None);
    }
    let out = out.check("quark-relay worktree")?;
    serde_json::from_slice(&out.stdout)
        .map(Some)
        .map_err(|e| CoreError::Backend(format!("quark-relay worktree: {e}")))
}

/// Run `quark-relay prepare` on the host and read its answer. An
/// `exec.run` error means the relay never ran (the link dropped, the
/// command timed out, the relay could not be started): the host is
/// unreachable, and the launch is retried later like any other
/// unreachable host. A relay that ran and failed — a non-zero exit,
/// an unreadable answer, or an error in the answer — is a prepare
/// failure, so the launch is not retried on the next tick.
async fn prepare_on_host(
    exec: &dyn Exec,
    relay: &str,
    req: &quark_relay::prepare::Request,
) -> quark_core::Result<Option<bool>> {
    let body = serde_json::to_vec(req).map_err(|e| CoreError::Invalid(e.to_string()))?;
    let out = match exec.run(&Cmd::new([relay, "prepare"]).stdin(body)).await {
        Ok(out) => out.check("quark-relay prepare")?,
        Err(e) if matches!(e, CoreError::Invalid(_)) => return Err(e),
        Err(e) => {
            let why = match &e {
                CoreError::Backend(m) | CoreError::Unreachable(m) => m.clone(),
                _ => e.to_string(),
            };
            return Err(CoreError::Unreachable(format!(
                "could not run quark-relay prepare on the worker host: {why}"
            )));
        }
    };
    let answer: quark_relay::prepare::Answer = serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("quark-relay prepare: {e}")))?;
    if let Some(e) = answer.error {
        return Err(CoreError::Backend(e));
    }
    Ok(answer.hooks_reach_quark)
}

/// Every worker host's connection loop.
pub struct WorkerHosts {
    places: Places,
    tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl WorkerHosts {
    /// Register each host of `home`'s settings and keep it connected. No
    /// hosts file, no hosts.
    pub async fn start(home: &Path, wiring: Wiring) -> anyhow::Result<Self> {
        let (file, backends) = load(home)?;
        let file = with_cluster_hosts(
            file,
            std::env::var(CLUSTER_WORKER_HOSTS_ENV).ok().as_deref(),
            std::env::var(CLUSTER_WORKER_IDLE_ENV).ok().as_deref(),
        );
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
        let mut dial_ins = None;
        let ec2: Option<Arc<dyn Backend>> = if file
            .hosts
            .iter()
            .any(|h| h.backend.as_deref() == Some("ec2"))
        {
            let nodes = wiring
                .nodes
                .clone()
                .context("EC2 hosts need quarkd to run as a core (--role core)")?;
            let s = backends
                .ec2
                .clone()
                .context("EC2 hosts need `ec2:` settings in backends.yaml")?;
            let enrolments = Arc::new(crate::remote_nodes::Enrolments::open(home)?);
            let backend = Arc::new(Ec2::new(
                local.clone(),
                enrolments.clone(),
                ec2::Config {
                    cli: s.cli.unwrap_or_else(|| "aws".into()),
                    region: nodes.region.clone(),
                    launch_template: s.launch_template,
                    data_plane: nodes.data_plane.clone(),
                    core: nodes.address.clone(),
                    hibernate: s.hibernate,
                    family: s.family,
                    tags: s.tags,
                },
            ));
            let waiting = Arc::new(crate::remote_nodes::DialIns::default());
            let gate = Arc::new(crate::remote_nodes::Gate::new(
                nodes.issuer.clone(),
                &nodes.data_plane,
                enrolments,
                backend.clone(),
                waiting.clone(),
                upstream(wiring.upstream),
            ));
            let listener = tokio::net::TcpListener::bind(nodes.listen)
                .await
                .with_context(|| format!("binding the node listener {}", nodes.listen))?;
            tracing::info!(addr = %listener.local_addr()?, "node listener up");
            tasks.push(tokio::spawn(gate.serve(listener)));
            dial_ins = Some(waiting);
            Some(backend as Arc<dyn Backend>)
        } else {
            None
        };
        let mut cluster_machines = None;
        let cluster: Option<Arc<dyn Backend>> = if file
            .hosts
            .iter()
            .any(|h| h.backend.as_deref() == Some("cluster"))
        {
            if ec2.is_some() {
                bail!("a core's worker hosts are its EC2 nodes or its Quark Cluster's, not both");
            }
            let nodes = wiring
                .nodes
                .clone()
                .context("Quark Cluster worker hosts need quarkd to run as a core (--role core)")?;
            let api = nodes
                .cluster
                .clone()
                .context("Quark Cluster worker hosts need the core's Quark Cloud")?;
            let enrolments = Arc::new(crate::remote_nodes::Enrolments::open(home)?);
            let backend = Arc::new(crate::cluster_machines::ClusterMachines::new(
                api,
                enrolments.clone(),
                &nodes.data_plane,
            ));
            cluster_machines = Some(backend.clone());
            let waiting = Arc::new(crate::remote_nodes::DialIns::default());
            let gate = Arc::new(crate::remote_nodes::Gate::new(
                nodes.issuer.clone(),
                &nodes.data_plane,
                enrolments,
                backend.clone(),
                waiting.clone(),
                upstream(wiring.upstream),
            ));
            let listener = tokio::net::TcpListener::bind(nodes.listen)
                .await
                .with_context(|| format!("binding the node listener {}", nodes.listen))?;
            tracing::info!(addr = %listener.local_addr()?, "node listener up for the Quark Cluster's worker hosts");
            tasks.push(tokio::spawn(gate.serve(listener)));
            dial_ins = Some(waiting);
            Some(backend as Arc<dyn Backend>)
        } else {
            None
        };
        let adder = HostAdder {
            boxd,
            ec2,
            cluster,
            boxd_spec,
            dial_ins,
            wiring: wiring.clone(),
            local,
            home: home.to_path_buf(),
        };
        for h in file.hosts {
            tasks.push(adder.add(h).await?);
        }
        let tasks = Arc::new(std::sync::Mutex::new(tasks));
        // A Project with secrets at the edge runs its workers on worker hosts
        // of its own: the edge adds a secret per worker host, not per worker.
        if let Some(machines) = cluster_machines {
            let hosts = Arc::new(ClusterProjectHosts {
                adder,
                machines,
                idle_minutes: std::env::var(CLUSTER_WORKER_IDLE_ENV)
                    .ok()
                    .and_then(|m| m.trim().parse::<u32>().ok()),
                made: std::sync::Mutex::new(std::collections::HashSet::new()),
                tasks: tasks.clone(),
            });
            match wiring.credentials.store().projects_with_edge_secrets() {
                Ok(projects) => {
                    for p in projects {
                        crate::project_secrets::ProjectHosts::ensure(hosts.as_ref(), &p);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "could not read which Projects keep secrets at the edge")
                }
            }
            crate::project_secrets::set_hosts(hosts);
        }
        Ok(Self {
            places: wiring.places.clone(),
            tasks,
        })
    }

    pub fn stop(self) {
        for t in self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            t.abort();
        }
        for p in self.places.connected.read().unwrap().values() {
            p.link.close();
        }
    }
}

/// What adds a worker host: the backends and the core's wiring.
#[derive(Clone)]
struct HostAdder {
    boxd: Option<Arc<dyn Backend>>,
    ec2: Option<Arc<dyn Backend>>,
    cluster: Option<Arc<dyn Backend>>,
    boxd_spec: BoxdSettings,
    dial_ins: Option<Arc<crate::remote_nodes::DialIns>>,
    wiring: Wiring,
    local: Arc<dyn Exec>,
    home: PathBuf,
}

impl HostAdder {
    /// Register `h` and keep it connected.
    async fn add(&self, h: HostConfig) -> anyhow::Result<tokio::task::JoinHandle<()>> {
        let reach = h.reach()?;
        let backend = match &reach {
            Reach::Machine { backend, .. } if backend == "boxd" => self.boxd.clone(),
            Reach::Machine { backend, .. } if backend == "ec2" => self.ec2.clone(),
            Reach::Machine { backend, .. } if backend == "cluster" => self.cluster.clone(),
            Reach::Machine { backend, .. } => bail!("host {}: no backend {backend}", h.id),
            Reach::Ssh(_) => None,
        };
        let is_ec2 = matches!(&reach, Reach::Machine { backend, .. } if backend == "ec2" || backend == "cluster");
        let host_cpus = h.cpus;
        self.wiring.sessions.expect_host(h.id.clone());
        self.wiring.remotes.write().unwrap().insert(h.id.clone());
        self.wiring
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
                    cpus: if is_ec2 {
                        h.cpus
                    } else {
                        h.cpus.max(self.boxd_spec.vcpu.unwrap_or(0))
                    },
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
        let (demand, wake) = self.wiring.places.expect(h.id.clone());
        self.wiring.places.saw_host(
            h.id.clone(),
            h.machine.clone().or(h.ssh.clone()).unwrap_or_default(),
            Health::Unreachable {
                reason: "connecting".into(),
            },
        );
        let conn = Connection {
            idle_after: h.idle_after(&reach),
            demand,
            wake,
            relay: h.relay(&reach),
            reach,
            host: h,
            backend,
            vcpu: if is_ec2 {
                (host_cpus > 0).then_some(host_cpus)
            } else {
                self.boxd_spec.vcpu
            },
            snapshot: if is_ec2 {
                None
            } else {
                self.boxd_spec.snapshot.clone()
            },
            dial_ins: self.dial_ins.clone(),
            wiring: self.wiring.clone(),
            local: self.local.clone(),
            quark_home: self.home.clone(),
        };
        Ok(tokio::spawn(conn.run()))
    }
}

/// The name of the Quark Cluster worker host that runs `project`'s workers
/// alone: `p` and 10 hex digits of its id's hash, within a machine name's
/// 40 characters whatever the id.
pub fn project_machine(project: &str) -> String {
    use sha2::Digest;
    let h = sha2::Sha256::digest(project.as_bytes());
    let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
    format!("p{}", &hex[..10])
}

/// The worker host config for `project`'s own Quark Cluster worker host.
fn project_host(project: &str, idle_minutes: Option<u32>) -> HostConfig {
    let machine = project_machine(project);
    HostConfig {
        id: HostId::from(format!("project-host-{machine}")),
        backend: Some("cluster".into()),
        machine: Some(machine),
        ssh: None,
        relay: None,
        relay_port: RELAY_PORT,
        projects: vec![ProjectId::from(project.to_string())],
        max_workers: 0,
        cpus: 0,
        idle_minutes,
    }
}

/// Gives Projects worker hosts of their own on the Quark Cluster
/// ([`crate::project_secrets::ProjectHosts`]).
struct ClusterProjectHosts {
    adder: HostAdder,
    machines: Arc<crate::cluster_machines::ClusterMachines>,
    idle_minutes: Option<u32>,
    made: std::sync::Mutex<std::collections::HashSet<String>>,
    tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl crate::project_secrets::ProjectHosts for ClusterProjectHosts {
    fn ensure(&self, project: &str) {
        if !self
            .made
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(project.to_string())
        {
            return;
        }
        let h = project_host(project, self.idle_minutes);
        let machine = h.machine.clone().unwrap_or_default();
        self.machines.pin(&machine, project);
        tracing::info!(%project, host = %h.id, %machine, "the Project gets a worker host of its own for its secrets");
        let (adder, tasks, project) = (self.adder.clone(), self.tasks.clone(), project.to_string());
        tokio::spawn(async move {
            match adder.add(h).await {
                Ok(t) => tasks.lock().unwrap_or_else(|e| e.into_inner()).push(t),
                Err(e) => {
                    tracing::warn!(%project, error = %format!("{e:#}"), "could not add the Project's own worker host")
                }
            }
        });
    }
}

struct Connection {
    /// How long the host may go without a worker before its machine sleeps.
    idle_after: Option<Duration>,
    demand: Arc<Demand>,
    /// Wake requests seen so far.
    wake: tokio::sync::watch::Receiver<u64>,
    /// quarkd's home, where relay builds for worker hosts are kept.
    quark_home: PathBuf,
    host: HostConfig,
    reach: Reach,
    relay: String,
    backend: Option<Arc<dyn Backend>>,
    vcpu: Option<u32>,
    snapshot: Option<String>,
    /// Where dial-in machines' links wait, for a backend whose machines
    /// dial in.
    dial_ins: Option<Arc<crate::remote_nodes::DialIns>>,
    wiring: Wiring,
    local: Arc<dyn Exec>,
}

impl Connection {
    async fn run(self) {
        let id = self.host.id.clone();
        let mut wake = self.wake.clone();
        let mut failures = 0usize;
        let mut doctor = Doctor::default();
        // Why the host is not replaced, though that is what is left to try.
        let mut held: Option<String> = None;
        // Since when the host has been going to sleep: when this quarkd put it
        // to sleep, or first saw it going (after a restart, an upgrade's sleep).
        let mut sleeping_since: Option<Instant> = None;
        // A machine found asleep stays so until a worker is placed there.
        if self.idle_after.is_some() && self.machine_asleep().await {
            tracing::info!(host = %id, "worker host is asleep");
            self.health(Health::Asleep).await;
            let _ = wake.changed().await;
            tracing::info!(host = %id, "waking worker host for a worker");
        }
        loop {
            match self.connect().await {
                Ok((link, rt, home)) => {
                    failures = 0;
                    sleeping_since = None;
                    if doctor.next > Repair::Nap {
                        tracing::info!(host = %id, "worker host repaired");
                    }
                    doctor = Doctor::default();
                    held = None;
                    tracing::info!(host = %id, relay = link.version(), port = link.listen_port(), home = %home.display(), "worker host connected");
                    forget_host_wide_github_token(rt.as_ref()).await;
                    // Before anything reads its sessions: they may be as old as its files.
                    match crossed(rt.as_ref(), &self.quark_home, &id).await {
                        Ok(true) => {
                            tracing::warn!(host = %id, "worker host came back as it was earlier (it crashed); its sessions were ended, and each worker starts again from its last checkpoint")
                        }
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(host = %id, error = %format!("{e:#}"), "could not tell whether the worker host came back as it was earlier")
                        }
                    }
                    let tmux = Arc::new(TmuxSessions::with_socket(rt.clone(), TMUX_SOCKET));
                    self.wiring.sessions.set_host(id.clone(), tmux.clone());
                    self.wiring.worktrees.set_host(
                        id.clone(),
                        Arc::new(
                            CloneWorktrees::new(rt.clone(), self.local.clone())
                                .with_credentials(self.wiring.credentials.clone()),
                        ),
                    );
                    // A first sample before any placement, so admission knows the host's memory
                    // and doesn't fill a just-woken host by worker count alone.
                    self.sample_once(rt.as_ref()).await;
                    // The agent sidecar's settings, before a worker is placed here: its tmpfs
                    // lost them if the host cold-booted.
                    if let Some(s) = &self.wiring.agent_sidecar {
                        if let Err(e) = s.push(rt.as_ref()).await {
                            tracing::warn!(host = %id, error = %e, "could not write the agent sidecar's settings on the worker host");
                        }
                    }
                    self.health(Health::Healthy).await;
                    let conversations =
                        crate::conversations::Conversations::new(&self.quark_home, &id);
                    // Places last: the host is ready when a placement sees it.
                    self.wiring.places.connect(
                        id.clone(),
                        Arc::new(Place {
                            link: link.clone(),
                            exec: rt.clone(),
                            home,
                            relay: self.relay.clone(),
                            credentials: self.wiring.credentials.clone(),
                            conversations: conversations.clone(),
                        }),
                        &self.demand,
                    );
                    // Telemetry and health while the link is up, until the
                    // link ends or the host has been idle long enough.
                    // A worker host's files can be lost with it (a Quark Cluster's sandbox
                    // keeps them in memory until it sleeps), so each worker's work goes to its
                    // origin meanwhile. Apart from the samples: a slow push must not hold up
                    // what admission control goes by.
                    let checkpoints = crate::checkpoints::Checkpoints::default()
                        .with_conversations(conversations, self.relay.clone())
                        .with_saved_at(SavedAt::open(&self.quark_home, &id));
                    let idle = tokio::select! {
                        _ = link.closed() => false,
                        _ = self.watch(rt.as_ref(), &mut wake, &checkpoints) => true,
                        _ = checkpoints.keep(
                            rt.as_ref(),
                            &id,
                            || (self.wiring.worktrees_on)(&id),
                            &self.wiring.places.unsaved,
                        ) => false,
                    };
                    // A link that went silent is over but its carrier may
                    // still run; end it.
                    link.close();
                    self.wiring.places.disconnect(&id);
                    self.wiring.sessions.unset_host(&id);
                    self.wiring.worktrees.unset_host(&id);
                    if idle {
                        self.sleep().await;
                        sleeping_since = Some(Instant::now());
                        let _ = wake.changed().await;
                        tracing::info!(host = %id, "waking worker host for a worker");
                        continue;
                    }
                    tracing::warn!(host = %id, "worker host link ended; reconnecting");
                    self.health(Health::Unreachable {
                        reason: "the relay link ended".into(),
                    })
                    .await;
                }
                Err(e) => {
                    let reason = format!("{e:#}");
                    if waits_for_room(&reason) {
                        tracing::info!(host = %id, error = %reason, "worker host waits for a machine with room");
                        doctor = Doctor::default();
                        failures = 0;
                        self.health(Health::Unreachable {
                            reason:
                                "waiting for a machine with room; a new one takes a few minutes"
                                    .into(),
                        })
                        .await;
                        tokio::time::sleep(ROOM_RETRY).await;
                        continue;
                    }
                    tracing::warn!(host = %id, error = %reason, "worker host not connected");
                    let now = Instant::now();
                    let step = match self.going_to_sleep().await {
                        // Still going to sleep (a big host's snapshot takes minutes, such as the
                        // one an upgrade starts before this quarkd does): wait for it, counted
                        // from when this quarkd put it to sleep or first saw it going.
                        true => {
                            let since = *sleeping_since.get_or_insert(now);
                            match since.elapsed() >= SLEEP_MAX {
                                true => doctor.stuck_asleep(now),
                                false => {
                                    doctor.asleep(now);
                                    None
                                }
                            }
                        }
                        false => {
                            sleeping_since = None;
                            doctor.due(now, self.machine_runs().await)
                        }
                    };
                    let on_disk = match step {
                        Some(Repair::Revert) => {
                            self.machine_is(crate::cluster_machines::DISK).await
                        }
                        _ => false,
                    };
                    if step.is_some_and(|s| s.loses_work(on_disk)) {
                        held = self.held();
                        if held.is_some() {
                            doctor.hold();
                        }
                    }
                    match step.filter(|_| held.is_none()) {
                        Some(step) => {
                            let reason = self.repair(step).await.unwrap_or(reason);
                            self.health(Health::Unreachable { reason }).await;
                        }
                        None => {
                            let reason = held.clone().unwrap_or(reason);
                            self.health(Health::Unreachable { reason }).await
                        }
                    }
                    tokio::time::sleep(BACKOFF[failures.min(BACKOFF.len() - 1)]).await;
                    failures += 1;
                }
            }
        }
    }

    /// One sample of the host, recorded for admission control.
    async fn sample_once(&self, rt: &dyn Exec) {
        match sample(rt, &self.host.id).await {
            Ok((mut s, _, shares)) => {
                s.usage = usage_of(&(self.wiring.workers)(&self.host.id), &shares);
                self.wiring.places.saw_sample(s.clone());
                match quark_hosts::recorder::sample_event(&s) {
                    Ok(e) => {
                        if let Err(e) = self.wiring.log.append(e).await {
                            tracing::warn!(host = %self.host.id, error = %e, "could not record a worker host sample");
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "worker host sample"),
                }
            }
            Err(e) => tracing::warn!(host = %self.host.id, error = %e, "worker host sample failed"),
        }
    }

    /// Sample the host every [`SAMPLE_EVERY`] for admission control, and
    /// mark it degraded while its disk cannot be written (it can then take
    /// no clone or worker). Returns once the host has run no worker for
    /// `idle_after` (never without it), with placements already turned
    /// away from it and the wake requests made so far marked seen.
    async fn watch(
        &self,
        rt: &dyn Exec,
        wake: &mut tokio::sync::watch::Receiver<u64>,
        checkpoints: &crate::checkpoints::Checkpoints,
    ) {
        let mut degraded = false;
        let mut idle_since: Option<Instant> = None;
        loop {
            if let Some(after) = self.idle_after {
                if (self.wiring.busy)(&self.host.id) {
                    idle_since = None;
                } else {
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    let used = self.demand.used.lock().unwrap().elapsed();
                    if since.elapsed() >= after && used >= after {
                        wake.borrow_and_update();
                        self.wiring.places.disconnect(&self.host.id);
                        tracing::info!(host = %self.host.id, idle_secs = after.as_secs(), "worker host is idle");
                        // Its work goes to origin before it sleeps: a sleep that fails can
                        // end in a repair that starts the host afresh.
                        checkpoints
                            .save(
                                rt,
                                &self.host.id,
                                (self.wiring.worktrees_on)(&self.host.id),
                                &self.wiring.places.unsaved,
                            )
                            .await;
                        checkpoints.write_saved_at(
                            &self.host.id,
                            &(self.wiring.worktrees_on)(&self.host.id),
                        );
                        return;
                    }
                }
            }
            match sample(rt, &self.host.id).await {
                Ok((mut s, writable, shares)) => {
                    s.usage = usage_of(&(self.wiring.workers)(&self.host.id), &shares);
                    self.wiring.places.saw_sample(s.clone());
                    // Close to its memory limit: save everyone's work now, in case it is killed.
                    // Admission already sends it no more workers (quark-dispatch admission.rs).
                    if s.memory_pressure >= HIGH_MEMORY {
                        tracing::warn!(host = %self.host.id, used = s.memory_used_bytes, total = s.memory_total_bytes, "worker host is short of memory; checkpointing its workers");
                        checkpoints.hurry();
                    }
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

    /// Whether the host's backend machine is asleep or stopped now.
    async fn machine_asleep(&self) -> bool {
        let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) else {
            return false;
        };
        match b.get(machine).await {
            Ok(Some(m)) => matches!(m.state, MachineState::Sleeping | MachineState::Stopped),
            Ok(None) => false,
            Err(e) => {
                tracing::warn!(host = %self.host.id, error = %format!("{e:#}"), "could not read worker machine state");
                false
            }
        }
    }

    /// Why the host can't be replaced: work that may be nowhere else.
    fn held(&self) -> Option<String> {
        let on = (self.wiring.worktrees_on)(&self.host.id);
        let missing = SavedAt::open(&self.quark_home, &self.host.id).missing(&on);
        if missing.is_empty() {
            return None;
        }
        let tasks = missing
            .iter()
            .map(|t| t.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        tracing::error!(host = %self.host.id, tasks = %tasks, "worker host is still stuck; not reverting or replacing it, because it may have work that isn't on GitHub");
        Some(format!(
            "Quark could not repair this worker host, and keeps it because it may have work that \
             isn't on GitHub yet, of: {tasks}. It is replaced once those tasks are cleared"
        ))
    }

    /// Whether the host's backend says that its machine runs.
    async fn machine_runs(&self) -> bool {
        let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) else {
            return false;
        };
        matches!(b.get(machine).await, Ok(Some(m)) if m.state == MachineState::Running)
    }

    /// Whether the host's backend labels its machine `label`.
    async fn machine_is(&self, label: &str) -> bool {
        let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) else {
            return false;
        };
        matches!(b.get(machine).await, Ok(Some(m)) if m.labels.contains_key(label))
    }

    /// Whether the idle host's machine is to be made anew, on a disk
    /// ([`crate::cluster_machines::REPLACE`]), and nothing on it is only there:
    /// its workers' worktrees and conversations come back from their copies.
    async fn retires(&self) -> bool {
        let on = (self.wiring.worktrees_on)(&self.host.id);
        if !self.machine_is(crate::cluster_machines::REPLACE).await {
            return false;
        }
        let only_there = only_there(&self.quark_home, &self.host.id, &on);
        if !only_there.is_empty() {
            tracing::info!(host = %self.host.id, tasks = %only_there.join(", "), "idle worker machine kept without a disk: it may have the only copy of something");
        }
        only_there.is_empty()
    }

    /// Put the idle host's machine to sleep, or delete one that is to be made
    /// anew ([`Self::retires`]). It counts as asleep even when the backend
    /// refuses, so the next placement still wakes it, or makes it.
    async fn sleep(&self) {
        if let (Reach::Machine { machine, .. }, Some(w)) = (&self.reach, &self.dial_ins) {
            // The node redials as soon as its link closes; that link must
            // not be taken for a live one after the machine wakes.
            w.clear(machine);
        }
        if let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) {
            if self.retires().await {
                match b.destroy(machine).await {
                    Ok(()) => {
                        tracing::info!(host = %self.host.id, machine = %machine, "idle worker machine deleted; the next one keeps its files on a disk");
                        self.health(Health::Asleep).await;
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(host = %self.host.id, machine = %machine, error = %format!("{e:#}"), "could not delete the worker machine that is to be made anew; putting it to sleep")
                    }
                }
            }
            match b.hibernate(machine).await {
                Ok(()) => {
                    tracing::info!(host = %self.host.id, machine = %machine, "worker machine asleep")
                }
                Err(e) => {
                    tracing::warn!(host = %self.host.id, machine = %machine, error = %format!("{e:#}"), "could not put worker machine to sleep")
                }
            }
        }
        self.health(Health::Asleep).await;
    }

    fn kind(&self) -> RuntimeKind {
        match self.reach {
            Reach::Machine { .. } => RuntimeKind::Hosted,
            Reach::Ssh(_) => RuntimeKind::Ssh,
        }
    }

    async fn health(&self, health: Health) {
        self.wiring.places.saw_health(&self.host.id, &health);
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

    /// Whether the host's machine is going to sleep: stuck only once that
    /// takes longer than a sleep does ([`SLEEP_MAX`]).
    async fn going_to_sleep(&self) -> bool {
        let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) else {
            return false;
        };
        matches!(b.get(machine).await, Ok(Some(m))
            if m.labels.get(crate::cluster_machines::SUBSTRATE_STATE).map(String::as_str) == Some("suspending"))
    }

    /// One step of repairing a backend's machine that won't come up
    /// ([`Doctor`]). Returns what to tell people, `None` when this host has
    /// no machine to repair.
    async fn repair(&self, step: Repair) -> Option<String> {
        let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) else {
            return None;
        };
        let id = &self.host.id;
        match step {
            Repair::Nap => {
                tracing::warn!(host = %id, machine = %machine, "worker host runs but can't be reached; putting it to sleep and waking it, which keeps its work");
                if let Some(w) = &self.dial_ins {
                    w.clear(machine);
                }
                match b.hibernate(machine).await {
                    Ok(()) => Some("repairing it: putting it to sleep and waking it".into()),
                    Err(e) => {
                        tracing::warn!(host = %id, machine = %machine, error = %e, "could not put the worker host to sleep");
                        None
                    }
                }
            }
            Repair::Revert => {
                tracing::warn!(host = %id, machine = %machine, "worker host is stuck; reverting it to its last saved state");
                match b.revert(machine).await {
                    Ok(()) => Some("repairing it: restarting from its last saved state".into()),
                    Err(e) => {
                        tracing::warn!(host = %id, machine = %machine, error = %e, "could not revert the worker host");
                        None
                    }
                }
            }
            Repair::Replace => {
                // Its workers' worktrees come back from their checkpoints on origin when
                // they are taken again (CloneWorktrees), so a fresh machine loses at most
                // the minutes since the last one.
                tracing::warn!(host = %id, machine = %machine, "worker host is still stuck; replacing it with a fresh one");
                match b.destroy(machine).await {
                    Ok(()) => Some(
                        "repairing it: starting a fresh worker host; work comes back from its last checkpoint".into(),
                    ),
                    Err(e) => {
                        tracing::warn!(host = %id, machine = %machine, error = %e, "could not replace the worker host");
                        None
                    }
                }
            }
            Repair::Done => None,
            Repair::GiveUp => {
                tracing::error!(host = %id, machine = %machine, "worker host could not be repaired");
                Some("Quark could not repair this worker host; its workers wait for it".into())
            }
        }
    }

    /// Bring the machine up if it is a backend's, then start the relay.
    async fn start_relay(&self) -> anyhow::Result<Arc<Link>> {
        if let (Reach::Machine { machine, .. }, Some(b)) = (&self.reach, &self.backend) {
            self.ensure_machine(b.as_ref(), machine).await?;
            if b.capabilities().dials_in {
                let waiting = self
                    .dial_ins
                    .as_ref()
                    .context("this backend's machines dial in, but no node listener runs")?;
                // A Quark Cluster's worker host can't dial: its gateway joins
                // it to us when asked, which is now.
                let link = dialled_in(b.as_ref(), waiting, machine, READY_WAIT, LINK_AGAIN).await?;
                if link.listen_port() != self.host.relay_port {
                    // Workers' URLs carry the port; one that moves strands
                    // the workers already running.
                    link.close();
                    bail!(
                        "machine {machine}'s relay listens on {}, not the host's relay_port {}",
                        link.listen_port(),
                        self.host.relay_port
                    );
                }
                if link.version() != RELAY_VERSION {
                    // The node image carries its relay; a newer image
                    // brings a newer one.
                    tracing::info!(host = %self.host.id, have = link.version(), want = RELAY_VERSION, "node runs another relay version");
                }
                return Ok(link);
            }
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
                // Killed under it (out of memory, its node gone): waking brings it back on its
                // durable home, as a sleeping one would (a Quark Cluster reverts the crashed actor
                // first). Without this a crashed host stayed down, and its workers with it.
                MachineState::Failed => {
                    tracing::warn!(host = %self.host.id, machine = name, "worker machine failed; waking it again");
                    b.wake(name).await?;
                    Ok(())
                }
                other => bail!("machine {name} is {other:?}"),
            },
        }
    }
}

/// Ask for `machine`'s link until it is up, for `wait`. The gateway gives up on
/// one it can't join, for a machine that takes long to come up, say, and
/// doesn't tell: ask again `every` so often.
async fn dialled_in(
    b: &dyn Backend,
    waiting: &crate::remote_nodes::DialIns,
    machine: &str,
    wait: Duration,
    every: Duration,
) -> anyhow::Result<Arc<Link>> {
    let deadline = Instant::now() + wait;
    loop {
        b.link(machine)
            .await
            .with_context(|| format!("linking machine {machine}"))?;
        let left = deadline.saturating_duration_since(Instant::now());
        if let Some(link) = waiting.wait(machine, every.min(left)).await {
            return Ok(link);
        }
        if left <= every {
            bail!("machine {machine} did not dial in");
        }
        tracing::info!(
            machine,
            "worker host has not dialled in yet; asking for its link again"
        );
    }
}

/// Undo what earlier builds (quark#349) set up on every host: one GitHub
/// token for every Project, behind a global git credential helper. Each
/// Project's clones now carry their own helper ([`CloneWorktrees`]).
async fn forget_host_wide_github_token(rt: &dyn Exec) {
    let script = r#"key=credential.https://github.com.helper
case "$(git config --global --get "$key" 2>/dev/null)" in
  *'.quark/github-token'*) git config --global --unset "$key" || true ;;
esac
rm -f "$HOME/.quark/github-token""#;
    if let Err(e) = rt
        .run(&Cmd::sh(script, Vec::<String>::new()))
        .await
        .and_then(|o| o.check("removing the host-wide GitHub token"))
    {
        tracing::warn!(error = %e, "could not remove the host-wide GitHub token from a worker host");
    }
}

/// `$1` how often this quarkd has connected to the host, as far as it
/// knows; `$2` [`TMUX_SOCKET`]; `$3` [`quark_runtime::WENT_BACK`]; `$4`
/// [`crate::conversations::BEHIND`]. The host counts too, in a file that goes back with everything else on it, so a
/// count behind quarkd's means the host is as it was earlier. Then its
/// sessions, which may be older still than their files, are ended, and its
/// clones marked for their checkpoint and conversation. A host without
/// the file or any clone is a new one, with nothing to go back. Prints the new count and
/// `back`, `new` or `same`.
const CROSS: &str = r#"set -e
f="$HOME/.quark/.connections"
mkdir -p "$HOME/.quark"
have=$(cat "$f" 2>/dev/null || echo 0)
case "$have" in ''|*[!0-9]*) have=0 ;; esac
said=same
if [ "$have" -lt "$1" ]; then
  said=back
  if [ ! -e "$f" ] && ! ls -d "$HOME"/.quark/work/*/*/.git >/dev/null 2>&1; then said=new; fi
  tmux -L "$2" kill-server 2>/dev/null || true
  for g in "$HOME"/.quark/work/*/*/.git; do
    if [ -d "$g" ]; then : > "$g/$3"; : > "$g/$4"; fi
  done
  have=$1
fi
have=$((have + 1))
echo "$have" > "$f.new"
mv -f "$f.new" "$f"
echo "$have $said""#;

/// Whether worker host `id`, just connected, is back as it was at some
/// earlier time (a crashed Quark Cluster host returns as its last snapshot,
/// agents and all, however old). See [`CROSS`].
async fn crossed(rt: &dyn Exec, quark_home: &Path, id: &HostId) -> anyhow::Result<bool> {
    let dir = quark_home.join("worker-hosts");
    let file = dir.join(format!(
        "{}.connections",
        id.as_str().replace(['/', '\\'], "_")
    ));
    let known: u64 = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    let out = rt
        .run(
            &Cmd::sh(
                CROSS,
                [
                    known.to_string(),
                    TMUX_SOCKET.to_string(),
                    quark_runtime::WENT_BACK.to_string(),
                    crate::conversations::BEHIND.to_string(),
                ],
            )
            .timeout(Duration::from_secs(60)),
        )
        .await?
        .check("counting the connection")?;
    let text = out.stdout_str();
    let (count, said) = text
        .trim()
        .split_once(' ')
        .with_context(|| format!("counting the connection: {text:?}"))?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&file, count)?;
    Ok(said == "back")
}

/// What of the workers `on` host `id` may be on it alone, by task: work that
/// isn't on origin, a conversation without a whole copy here. IBM Bob's and
/// Antigravity's conversations aren't copied, so their hosts stay until those
/// tasks are cleared.
fn only_there(
    quark_home: &Path,
    id: &HostId,
    on: &[quark_supervisor::HostWorktree],
) -> Vec<String> {
    let conversations = crate::conversations::Conversations::new(quark_home, id);
    let saved = SavedAt::open(quark_home, id);
    let unsaved = saved.missing(on);
    on.iter()
        .filter_map(|w| {
            let what = if unsaved.contains(&w.task) {
                "work"
            } else if !conversations.complete(
                &w.path,
                // Not known to have ended a turn, on a host where nobody works: a copy made with
                // the last save, or after it, has it all.
                w.rested_at.or_else(|| saved.of(&w.task)),
            ) {
                "conversation"
            } else {
                return None;
            };
            Some(format!("{} ({what})", w.task))
        })
        .collect()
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

/// Share of its memory in use past which a worker host's workers are checkpointed at once: before
/// `quark-relay accept` starts to end their commands (its `memory.rs`), as a sample is a minute apart.
const HIGH_MEMORY: f64 = 0.7;

/// Share of its memory in use past which workers lost with a host wait to be
/// started there again, as admission control's own limit for new ones.
const RESTART_MEMORY: f64 = 0.75;
/// How many of them start between two samples of the host, so each sample
/// shows what the ones before it use.
const RESTARTS_PER_SAMPLE: u32 = 2;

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
echo "$cpus $l1 $mt $ma $df $w"
ps -e -o pid=,ppid=,pcpu=,rss= > "$HOME/.quark/.ps" 2>/dev/null
tmux -L quark list-panes -a -F '#{session_name} #{pane_pid}' 2>/dev/null | while read -r s p; do
  awk -v root="$p" -v s="$s" '{pid[NR]=$1; pp[NR]=$2; c[NR]=$3; r[NR]=$4}
    END {t[root]=1; more=1
      while (more) { more=0; for (i=1;i<=NR;i++) if (!(pid[i] in t) && (pp[i] in t)) { t[pid[i]]=1; more=1 } }
      for (i=1;i<=NR;i++) if (pid[i] in t) { C+=c[i]; R+=r[i] }
      print "task", s, C+0, R+0}' "$HOME/.quark/.ps"
done
rm -f "$HOME/.quark/.ps""#;

async fn sample(
    rt: &dyn Exec,
    host: &HostId,
) -> anyhow::Result<(quark_core::telemetry::HostSample, bool, Vec<TaskShare>)> {
    let out = rt
        .run(&Cmd::sh(SAMPLE_SCRIPT, Vec::<String>::new()).timeout(Duration::from_secs(20)))
        .await?
        .check("sampling the host")?;
    let text = out.stdout_str();
    let (s, writable) = parse_sample(&text, host)?;
    let cpus = text
        .split_whitespace()
        .next()
        .and_then(|c| c.parse::<f64>().ok())
        .unwrap_or(1.0)
        .max(1.0);
    Ok((s, writable, parse_shares(&text, cpus)))
}

/// One tmux session's share of a worker host: its name (the engine task
/// id), the share of the host's CPU its processes use, and their memory.
#[derive(Debug, Clone, PartialEq)]
struct TaskShare {
    session: String,
    cpu: f64,
    memory_bytes: u64,
}

/// The `task <session> <pcpu> <rss KB>` lines of a sample. `pcpu` is ps's
/// percent of one CPU, so it is divided by the host's `cpus`.
fn parse_shares(out: &str, cpus: f64) -> Vec<TaskShare> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let ["task", session, pcpu, rss] = f.as_slice() else {
                return None;
            };
            Some(TaskShare {
                session: session.to_string(),
                cpu: (pcpu.parse::<f64>().ok()? / 100.0 / cpus).clamp(0.0, 1.0),
                memory_bytes: rss.parse::<u64>().ok()? * 1024,
            })
        })
        .collect()
}

/// Each worker's share of its host, for the workers `on_host` lists as
/// `(project, task)`. A worker with no session yet still counts, at zero.
fn usage_of(
    on_host: &[(quark_core::ProjectId, quark_core::TaskId)],
    shares: &[TaskShare],
) -> Vec<quark_core::telemetry::Usage> {
    on_host
        .iter()
        .map(|(project, task)| {
            let share = shares.iter().find(|s| s.session == task.as_str());
            quark_core::telemetry::Usage {
                project: project.clone(),
                task: Some(task.clone()),
                cpu: share.map_or(0.0, |s| s.cpu),
                memory_bytes: share.map_or(0, |s| s.memory_bytes),
                disk_bytes: 0,
            }
        })
        .collect()
}

fn parse_sample(
    out: &str,
    host: &HostId,
) -> anyhow::Result<(quark_core::telemetry::HostSample, bool)> {
    let line = out.lines().next().unwrap_or_default();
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
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_project_with_edge_secrets_gets_a_worker_host_of_its_own() {
        let h = project_host("prj_01a0fe6f61ca72a5803eeb6b29a2b60a", Some(15));
        let machine = h.machine.clone().unwrap();
        assert_eq!(machine.len(), 11);
        assert!(machine.starts_with('p') && machine[1..].bytes().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            project_machine("prj_01a0fe6f61ca72a5803eeb6b29a2b60a"),
            machine,
            "stable"
        );
        assert_ne!(project_machine("prj_other"), machine);
        assert_eq!(h.backend.as_deref(), Some("cluster"));
        assert_eq!(
            h.projects,
            vec![ProjectId::from(
                "prj_01a0fe6f61ca72a5803eeb6b29a2b60a".to_string()
            )]
        );
        assert_eq!(h.id.as_str(), format!("project-host-{machine}"));
        // The shared hosts' machines are w<n>: never the same name.
        assert!(!machine.starts_with('w'));
    }

    #[test]
    fn a_host_that_runs_but_cannot_be_reached_sleeps_and_wakes_before_it_loses_anything() {
        let t0 = Instant::now();
        let mut d = Doctor::default();
        assert_eq!(d.due(t0, true), None);
        assert_eq!(d.due(t0 + REPAIR_AFTER, true), Some(Repair::Nap));
        // Its sleep takes a while, and doesn't count.
        let awake = t0 + REPAIR_AFTER * 3;
        d.asleep(awake);
        assert_eq!(d.due(awake + REPAIR_AFTER / 2, true), None);
        assert_eq!(d.due(awake + REPAIR_AFTER, true), Some(Repair::Revert));
    }

    #[tokio::test]
    async fn a_machine_that_did_not_dial_in_is_asked_again() {
        #[derive(Default)]
        struct Asked(std::sync::atomic::AtomicUsize);
        #[async_trait::async_trait]
        impl Backend for Asked {
            fn name(&self) -> &'static str {
                "asked"
            }
            fn capabilities(&self) -> quark_backends::Capabilities {
                unreachable!()
            }
            async fn link(&self, _: &str) -> quark_core::Result<()> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
            async fn create(&self, _: &MachineSpec) -> quark_core::Result<quark_backends::Machine> {
                unreachable!()
            }
            async fn get(&self, _: &str) -> quark_core::Result<Option<quark_backends::Machine>> {
                unreachable!()
            }
            async fn list(&self) -> quark_core::Result<Vec<quark_backends::Machine>> {
                unreachable!()
            }
            async fn wake(&self, _: &str) -> quark_core::Result<()> {
                unreachable!()
            }
            async fn hibernate(&self, _: &str) -> quark_core::Result<()> {
                unreachable!()
            }
            async fn destroy(&self, _: &str) -> quark_core::Result<()> {
                unreachable!()
            }
            async fn carrier(
                &self,
                _: &str,
                _: &[String],
            ) -> quark_core::Result<quark_runtime::Cmd> {
                unreachable!()
            }
        }
        let b = Asked::default();
        let ms = Duration::from_millis;
        let got = dialled_in(
            &b,
            &crate::remote_nodes::DialIns::default(),
            "w1",
            ms(50),
            ms(10),
        )
        .await;
        assert!(format!("{:#}", got.err().unwrap()).contains("did not dial in"));
        assert!(b.0.load(std::sync::atomic::Ordering::Relaxed) >= 3);
    }

    #[test]
    fn only_the_steps_that_lose_work_are_held_for_it() {
        assert!(Repair::Revert.loses_work(false) && Repair::Replace.loses_work(false));
        assert!(!Repair::Nap.loses_work(false) && !Repair::GiveUp.loses_work(false));
        assert!(!Repair::Revert.loses_work(true), "a disk doesn't go back");
        assert!(Repair::Replace.loses_work(true), "but goes with its host");

        // A held revert is not skipped to: once released, a fresh host is next.
        let t0 = Instant::now();
        let mut d = Doctor::default();
        assert_eq!(d.due(t0, false), None);
        assert_eq!(d.due(t0 + REPAIR_AFTER, false), Some(Repair::Revert));
        d.hold();
        assert_eq!(d.due(t0 + REPAIR_AFTER * 2, false), Some(Repair::Replace));
    }

    #[test]
    fn a_host_that_stays_down_is_reverted_then_replaced_then_reported() {
        let t0 = Instant::now();
        let mut d = Doctor::default();
        assert_eq!(d.due(t0, false), None);
        assert_eq!(d.due(t0 + REPAIR_AFTER / 2, false), None);
        assert_eq!(d.due(t0 + REPAIR_AFTER, false), Some(Repair::Revert));
        assert_eq!(
            d.due(t0 + REPAIR_AFTER + Duration::from_secs(60), false),
            None
        );
        assert_eq!(d.due(t0 + REPAIR_AFTER * 2, false), Some(Repair::Replace));
        assert_eq!(d.due(t0 + REPAIR_AFTER * 3, false), Some(Repair::GiveUp));
        assert_eq!(d.due(t0 + REPAIR_AFTER * 10, false), None);

        // Kept for its work: asked again every so often, never skipped.
        let mut d = Doctor::default();
        assert_eq!(d.stuck_asleep(t0), Some(Repair::Replace));
        d.hold();
        assert_eq!(d.stuck_asleep(t0 + REPAIR_AFTER / 2), None);
        assert_eq!(d.stuck_asleep(t0 + REPAIR_AFTER), Some(Repair::Replace));
        d.hold();
        assert_eq!(d.due(t0 + REPAIR_AFTER * 2, false), Some(Repair::Replace));

        // Stuck going to sleep: a fresh host at once, then the rest as before.
        let mut d = Doctor::default();
        assert_eq!(d.stuck_asleep(t0), Some(Repair::Replace));
        assert_eq!(d.stuck_asleep(t0 + Duration::from_secs(60)), None);
        assert_eq!(d.stuck_asleep(t0 + REPAIR_AFTER * 3), Some(Repair::GiveUp));
    }

    #[test]
    fn a_host_is_made_anew_only_when_nothing_is_only_there() {
        let tmp = tempfile::tempdir().unwrap();
        let id = HostId::from("m1");
        let safe =
            |on: &[quark_supervisor::HostWorktree]| only_there(tmp.path(), &id, on).is_empty();
        assert!(safe(&[]), "no worker has files there");
        let mut on = [quark_supervisor::HostWorktree {
            task: "t1".into(),
            path: "/home/dev/.quark/work/p/t".into(),
            rested_at: Some(std::time::UNIX_EPOCH + Duration::from_millis(500)),
            harness: "claude".into(),
            taken_at: None,
        }];
        assert_eq!(only_there(tmp.path(), &id, &on), ["t1 (work)"]);
        let dir = tmp.path().join("worker-hosts");
        std::fs::create_dir_all(dir.join("conversations/m1")).unwrap();
        std::fs::write(dir.join("m1.saved.json"), r#"{"t1":1000}"#).unwrap();
        assert_eq!(only_there(tmp.path(), &id, &on), ["t1 (conversation)"]);
        let copy = |ext| dir.join(format!("conversations/m1/+home+dev+.quark+work+p+t.{ext}"));
        std::fs::write(copy("tar.gz"), "").unwrap();
        let about = |at: u64| {
            let json = serde_json::json!({"log": "/l", "state": "1", "format": "claude", "saved_at_ms": at});
            std::fs::write(copy("json"), json.to_string()).unwrap();
        };
        about(400);
        assert!(!safe(&on), "its last turn isn't in the copy");
        about(600);
        assert!(safe(&on));
        // When its last turn ended isn't known: the copy is of the last save, at 1000.
        on[0].rested_at = None;
        assert!(!safe(&on));
        about(1000);
        assert!(safe(&on));
    }

    #[tokio::test]
    async fn a_host_back_as_it_was_earlier_is_noticed_and_its_clones_marked() {
        let tmp = tempfile::tempdir().unwrap();
        let (core, there) = (tmp.path().join("core"), tmp.path().join("there"));
        let git = there.join(".quark/work/p/t/.git");
        std::fs::create_dir_all(&git).unwrap();
        let rt = At(there.clone());
        let id = HostId::from("m1");
        let count = there.join(".quark/.connections");
        assert!(!crossed(&rt, &core, &id).await.unwrap(), "first seen");
        let snapshot = std::fs::read(&count).unwrap();
        assert!(!crossed(&rt, &core, &id).await.unwrap(), "a lost link");
        assert!(!git.join(quark_runtime::WENT_BACK).exists());

        std::fs::write(&count, snapshot).unwrap();
        assert!(crossed(&rt, &core, &id).await.unwrap(), "its snapshot");
        assert!(git.join(quark_runtime::WENT_BACK).exists());
        assert!(git.join(crate::conversations::BEHIND).exists());
        assert!(!crossed(&rt, &core, &id).await.unwrap(), "only once");

        // Back as it was before it was ever counted.
        std::fs::remove_file(&count).unwrap();
        assert!(crossed(&rt, &core, &id).await.unwrap());
        // A new machine under the same name: nothing on it went back.
        std::fs::remove_dir_all(there.join(".quark")).unwrap();
        assert!(!crossed(&rt, &core, &id).await.unwrap(), "a new host");
        let on_it = std::fs::read_to_string(&count).unwrap();
        let known = std::fs::read_to_string(core.join("worker-hosts/m1.connections")).unwrap();
        assert_eq!(on_it.trim(), known, "counted on from what was known");
        // The core itself went back: the host is fine.
        std::fs::write(core.join("worker-hosts/m1.connections"), "1").unwrap();
        assert!(!crossed(&rt, &core, &id).await.unwrap());
    }

    #[test]
    fn workers_lost_with_their_host_start_again_a_few_at_a_time() {
        use quark_supervisor::WorkerHosts as _;
        let places = Places::default();
        let id = HostId::from("m1");
        assert!(places.may_restart(&id), "nothing known of it");
        places.saw_host(id.clone(), "w1".into(), Health::Healthy);
        let t0 = time::OffsetDateTime::now_utc();
        let saw = |after: i64, memory_pressure| {
            places.saw_sample(quark_core::telemetry::HostSample {
                host: id.clone(),
                ts: t0 + time::Duration::seconds(after),
                cpu: 0.1,
                memory_used_bytes: 1,
                memory_total_bytes: 2,
                memory_pressure,
                disk_free_bytes: 1,
                quark_disk: Default::default(),
                usage: Vec::new(),
            })
        };
        saw(0, 0.2);
        let started = |n| (0..n).filter(|_| places.may_restart(&id)).count();
        assert_eq!(started(8), RESTARTS_PER_SAMPLE as usize);
        saw(60, 0.5);
        assert_eq!(started(8), RESTARTS_PER_SAMPLE as usize);
        saw(120, 0.8);
        assert_eq!(started(8), 0);
    }

    /// This machine with another home.
    pub(crate) struct At(pub PathBuf);

    #[async_trait::async_trait]
    impl quark_core::Runtime for At {
        fn host(&self) -> &HostId {
            unreachable!()
        }

        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Ssh
        }

        async fn health(&self) -> quark_core::Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait::async_trait]
    impl Exec for At {
        async fn run(&self, cmd: &Cmd) -> quark_core::Result<quark_runtime::Output> {
            let mut cmd = cmd.clone();
            cmd.argv.splice(
                0..0,
                ["env".to_string(), format!("HOME={}", self.0.display())],
            );
            // Never this machine's own `quark` tmux server.
            cmd.argv
                .insert(2, format!("TMUX_TMPDIR={}", self.0.display()));
            LocalRuntime::new("here".into()).run(&cmd).await
        }
    }

    /// An `Exec` that answers `prepare` with one scripted outcome.
    struct ScriptedExec(quark_core::Result<quark_runtime::Output>);

    #[async_trait::async_trait]
    impl quark_core::Runtime for ScriptedExec {
        fn host(&self) -> &HostId {
            static H: std::sync::OnceLock<HostId> = std::sync::OnceLock::new();
            H.get_or_init(|| HostId::from("m1"))
        }

        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Ssh
        }

        async fn health(&self) -> quark_core::Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait::async_trait]
    impl Exec for ScriptedExec {
        async fn run(&self, _: &Cmd) -> quark_core::Result<quark_runtime::Output> {
            self.0.clone()
        }
    }

    fn prepare_request() -> quark_relay::prepare::Request {
        let manifest = quark_harness::parse(
            r#"
schema = 1
id = "fake"
name = "Fake"
[detect]
bins = ["sh"]
[launch]
argv = ["sh"]
[turn_signals]
busy = "none"
turn_end = "none"
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
        )
        .unwrap();
        quark_relay::prepare::Request {
            manifest,
            folder: PathBuf::from("/work"),
            env: Default::default(),
        }
    }

    fn answer(stdout: &str) -> quark_core::Result<quark_runtime::Output> {
        Ok(quark_runtime::Output {
            code: Some(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    #[tokio::test]
    async fn prepare_maps_a_dropped_link_to_unreachable() {
        // `exec.run` reports ssh exit 255 (a failed connection) as an
        // error: the relay never ran, so the host is unreachable.
        let exec = ScriptedExec(Err(CoreError::Backend(
            "ssh to m1 failed; the outcome is unknown: connection timed out".into(),
        )));
        let err = prepare_on_host(&exec, "/relay", &prepare_request())
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Unreachable(_)), "{err}");
        assert!(
            err.to_string()
                .contains("could not run quark-relay prepare"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn prepare_keeps_a_relay_that_ran_as_a_prepare_failure() {
        // A non-zero exit from the relay itself: it ran.
        let exec = ScriptedExec(Ok(quark_runtime::Output {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"relay exploded".to_vec(),
        }));
        let err = prepare_on_host(&exec, "/relay", &prepare_request())
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Backend(_)), "{err}");
        // An error in the answer: the relay ran and reported a problem.
        let exec = ScriptedExec(answer(r#"{"error":"no such folder"}"#));
        let err = prepare_on_host(&exec, "/relay", &prepare_request())
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Backend(_)), "{err}");
        assert!(err.to_string().contains("no such folder"), "{err}");
        // An unreadable answer is a prepare failure too.
        let exec = ScriptedExec(answer("not json"));
        assert!(matches!(
            prepare_on_host(&exec, "/relay", &prepare_request())
                .await
                .unwrap_err(),
            CoreError::Backend(_)
        ));
        // A good answer carries its hooks verdict.
        let exec = ScriptedExec(answer(r#"{"hooks_reach_quark":true}"#));
        assert_eq!(
            prepare_on_host(&exec, "/relay", &prepare_request())
                .await
                .unwrap(),
            Some(true)
        );
    }

    #[tokio::test]
    async fn opencode_session_asks_the_relay_and_keeps_unknown_apart() {
        use quark_harness::opencode::SessionState;
        let got = ask_opencode_session(
            &ScriptedExec(answer(r#"{"state":"present"}"#)),
            "/relay",
            "ses_1",
        )
        .await
        .unwrap();
        assert_eq!(got, Some(SessionState::Present));
        let got = ask_opencode_session(
            &ScriptedExec(answer(r#"{"state":"absent"}"#)),
            "/relay",
            "ses_1",
        )
        .await
        .unwrap();
        assert_eq!(got, Some(SessionState::Absent));
        // The relay could not tell: still an answer, not an older relay.
        let got = ask_opencode_session(
            &ScriptedExec(answer(r#"{"state":"unknown","error":"locked"}"#)),
            "/relay",
            "ses_1",
        )
        .await
        .unwrap();
        assert_eq!(got, Some(SessionState::Unknown));
        // An older relay prints its usage and exits non-zero.
        let old = ScriptedExec(Ok(quark_runtime::Output {
            code: Some(2),
            stdout: Vec::new(),
            stderr: b"usage: quark-relay serve | ...".to_vec(),
        }));
        assert_eq!(
            ask_opencode_session(&old, "/relay", "ses_1").await.unwrap(),
            None
        );
        // A link lost mid-check is an error, not a "no".
        let lost = ScriptedExec(Err(CoreError::Backend(
            "the relay link ended before the command finished".into(),
        )));
        assert!(ask_opencode_session(&lost, "/relay", "ses_1")
            .await
            .is_err());
    }

    #[tokio::test]
    async fn opencode_server_asks_the_relay_and_keeps_an_older_relay_apart() {
        use quark_harness::opencode::{Claimed, ServerState};
        let got = ask_opencode_server(
            &ScriptedExec(answer(
                r#"{"state":"gone","claimed":"live","claim_ms":42,"now_ms":99}"#,
            )),
            "/relay",
            42,
            "ses_1",
            Some(1),
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            got,
            Some(quark_supervisor::hosts::ServerAnswer {
                state: ServerState::Gone,
                claimed: Claimed::Live,
                claim_ms: Some(42),
                now_ms: Some(99),
            })
        );
        // An older relay prints its usage and exits non-zero: `None`,
        // "cannot tell", never gone.
        let old = ScriptedExec(Ok(quark_runtime::Output {
            code: Some(2),
            stdout: Vec::new(),
            stderr: b"usage: quark-relay serve | ...".to_vec(),
        }));
        assert_eq!(
            ask_opencode_server(&old, "/relay", 42, "ses_1", None, None, false)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn opencode_settle_asks_the_relay_and_keeps_an_older_relay_apart() {
        use quark_supervisor::opencode_settle::SettleOutcome;
        let deadline = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2);
        let got = ask_opencode_settle(
            &ScriptedExec(answer(r#"{"outcome":"Settled"}"#)),
            "/relay",
            "ses_1",
            Some(deadline),
        )
        .await
        .unwrap();
        assert_eq!(got, Some(SettleOutcome::Settled));
        let got = ask_opencode_settle(
            &ScriptedExec(answer(r#"{"outcome":"Failed","error":"timed out"}"#)),
            "/relay",
            "ses_1",
            None,
        )
        .await
        .unwrap();
        assert_eq!(got, Some(SettleOutcome::Failed));
        // An older relay prints its usage and exits non-zero: `None`,
        // so the caller skips it instead of retrying for good.
        let old = ScriptedExec(Ok(quark_runtime::Output {
            code: Some(2),
            stdout: Vec::new(),
            stderr: b"usage: quark-relay serve | ...".to_vec(),
        }));
        assert_eq!(
            ask_opencode_settle(&old, "/relay", "ses_1", None)
                .await
                .unwrap(),
            None
        );
        // A link lost mid-settle is an error, retried by the caller.
        let lost = ScriptedExec(Err(CoreError::Backend(
            "the relay link ended before the command finished".into(),
        )));
        assert!(ask_opencode_settle(&lost, "/relay", "ses_1", None)
            .await
            .is_err());
    }

    /// A place whose settle ends only after a second cancel, the
    /// first answering clear because the settle had not started.
    struct SlowPlace(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl quark_supervisor::HostPlace for SlowPlace {
        fn state_dir(&self) -> PathBuf {
            PathBuf::from("/tmp")
        }
        fn worker_urls(&self) -> quark_supervisor::WorkerUrls {
            quark_supervisor::WorkerUrls {
                base: "http://127.0.0.1:1".into(),
            }
        }
        async fn write_private(&self, _p: &Path, _b: &[u8]) -> quark_core::Result<()> {
            Ok(())
        }
        async fn read_from(&self, _p: &Path, _o: u64) -> quark_core::Result<(u64, Vec<u8>)> {
            Ok((0, vec![]))
        }
        async fn remove(&self, _p: &Path) -> quark_core::Result<()> {
            Ok(())
        }
        async fn prepare(
            &self,
            _m: &quark_core::HarnessManifest,
            _f: &Path,
            _e: &BTreeMap<String, String>,
        ) -> quark_core::Result<Option<bool>> {
            Ok(None)
        }
        async fn opencode_settle(
            &self,
            _session: &str,
            _deadline: Option<std::time::SystemTime>,
        ) -> quark_core::Result<Option<quark_supervisor::opencode_settle::SettleOutcome>> {
            while self.0.load(std::sync::atomic::Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(Some(
                quark_supervisor::opencode_settle::SettleOutcome::Settled,
            ))
        }
        async fn opencode_settle_cancel(
            &self,
            _session: &str,
            _within: std::time::Duration,
        ) -> quark_core::Result<Option<quark_supervisor::SettleCancel>> {
            // Every cancel answers clear too soon (the settle has
            // not started yet); the settle only ends after the
            // second one, so the old break-on-clear code would
            // return and run the settle in full.
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Some(quark_supervisor::SettleCancel::Clear))
        }
    }

    #[tokio::test]
    async fn a_cancel_sent_before_the_settle_started_is_sent_again() {
        let cancels = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let place: std::sync::Arc<dyn quark_supervisor::HostPlace> =
            std::sync::Arc::new(SlowPlace(cancels.clone()));
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let settle = {
            let cancel = cancel.clone();
            tokio::spawn(
                async move { host_settle_with_cancel(place, "ses_1", None, &cancel).await },
            )
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let got = tokio::time::timeout(Duration::from_secs(10), settle)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            got,
            Some(quark_supervisor::opencode_settle::SettleOutcome::Settled)
        );
        assert!(cancels.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    }

    #[tokio::test]
    async fn opencode_settle_cancel_keeps_an_older_relay_apart() {
        let got = ask_opencode_settle_cancel(
            &ScriptedExec(answer(r#"{"cancelled":true,"clear":true}"#)),
            "/relay",
            "ses_1",
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert_eq!(got, Some(quark_supervisor::SettleCancel::Clear));
        let got = ask_opencode_settle_cancel(
            &ScriptedExec(answer(
                r#"{"cancelled":true,"clear":false,"error":"the settle did not stop in time"}"#,
            )),
            "/relay",
            "ses_1",
            Duration::from_secs(30),
        )
        .await;
        assert!(got.is_err(), "an uncleared settle is an error, not a clear");
        let old = ScriptedExec(Ok(quark_runtime::Output {
            code: Some(2),
            stdout: Vec::new(),
            stderr: b"usage: quark-relay serve | ...".to_vec(),
        }));
        assert_eq!(
            ask_opencode_settle_cancel(&old, "/relay", "ses_1", Duration::from_secs(30))
                .await
                .unwrap(),
            None
        );
    }

    /// This machine, in `home`, with `vars` in every command's
    /// environment: what a carrier's environment is on a worker host.
    struct HostEnv(pub PathBuf, pub Vec<(&'static str, &'static str)>);

    #[async_trait::async_trait]
    impl quark_core::Runtime for HostEnv {
        fn host(&self) -> &HostId {
            unreachable!()
        }
        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Ssh
        }
        async fn health(&self) -> quark_core::Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait::async_trait]
    impl Exec for HostEnv {
        async fn run(&self, cmd: &Cmd) -> quark_core::Result<quark_runtime::Output> {
            let mut cmd = cmd.clone();
            cmd.env.insert("HOME".into(), self.0.display().to_string());
            cmd.env
                .insert("TMUX_TMPDIR".into(), self.0.display().to_string());
            for (k, v) in &self.1 {
                cmd.env.insert(k.to_string(), v.to_string());
            }
            LocalRuntime::new("here".into()).run(&cmd).await
        }
    }

    /// A tmux whose first screen read is empty, whose list then says
    /// the pane has ended, and whose next screen read has both probe
    /// lines: the script printed and exited between the two reads.
    struct RacyTmux(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl quark_core::Runtime for RacyTmux {
        fn host(&self) -> &HostId {
            unreachable!()
        }
        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Ssh
        }
        async fn health(&self) -> quark_core::Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait::async_trait]
    impl Exec for RacyTmux {
        async fn run(&self, cmd: &Cmd) -> quark_core::Result<quark_runtime::Output> {
            let out = if cmd.argv.iter().any(|a| a == "capture-pane") {
                let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let screen = if n == 0 {
                    String::new()
                } else {
                    "content=1\nfile=0\n".into()
                };
                format!("0 0 0\n{screen}")
            } else if cmd.argv.iter().any(|a| a == "list-sessions") {
                "quark-probe-test|1|0\n".into()
            } else {
                String::new()
            };
            Ok(quark_runtime::Output {
                code: Some(0),
                stdout: out.into_bytes(),
                stderr: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn read_probe_reads_the_screen_once_more_after_the_pane_ends() {
        use quark_core::session::SessionId;
        let sessions = TmuxSessions::with_socket(
            Arc::new(RacyTmux(std::sync::atomic::AtomicUsize::new(0))) as Arc<dyn Exec>,
            "quark-probe-test",
        );
        let got = read_probe(&sessions, &SessionId("quark-probe-test".into())).await;
        assert_eq!(
            got,
            Some(quark_harness::opencode::ConfigPresence {
                content: true,
                file: false
            })
        );
    }

    #[tokio::test]
    async fn opencode_config_probe_reports_what_a_session_inherits() {
        use quark_harness::opencode::ConfigPresence;
        for (vars, want) in [
            (
                vec![],
                ConfigPresence {
                    content: false,
                    file: false,
                },
            ),
            (
                vec![("OPENCODE_CONFIG_CONTENT", "SECRET")],
                ConfigPresence {
                    content: true,
                    file: false,
                },
            ),
            (
                vec![("OPENCODE_CONFIG", "/home/u/oc.json")],
                ConfigPresence {
                    content: false,
                    file: true,
                },
            ),
            (
                vec![
                    ("OPENCODE_CONFIG_CONTENT", "SECRET"),
                    ("OPENCODE_CONFIG", "/home/u/oc.json"),
                ],
                ConfigPresence {
                    content: true,
                    file: true,
                },
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let socket = format!("quark-probe-test-{}", uuid::Uuid::new_v4().simple());
            let exec: Arc<dyn Exec> = Arc::new(HostEnv(dir.path().to_path_buf(), vars));
            let got = probe_opencode_config(exec, dir.path(), &socket)
                .await
                .unwrap();
            assert_eq!(got, Some(want));
            // The probe session is gone, and the secret value appears
            // in no answer: presence only.
            let sessions = std::process::Command::new("tmux")
                .args([
                    "-L",
                    &socket,
                    "-f",
                    "/dev/null",
                    "list-sessions",
                    "-F",
                    "#{session_name}",
                ])
                .env("TMUX_TMPDIR", dir.path())
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            assert!(!sessions.contains("quark-probe-"), "{sessions}");
            let _ = std::process::Command::new("tmux")
                .args(["-L", &socket, "kill-server"])
                .env("TMUX_TMPDIR", dir.path())
                .output();
        }
        // A tmux server keeps the environment of the client that
        // started it, so a later probe reports that, not the relay's
        // newer environment — which is what a worker pane would get
        // too. That is why the probe runs in a session, not here.
        let dir = tempfile::tempdir().unwrap();
        let socket = format!("quark-probe-test-{}", uuid::Uuid::new_v4().simple());
        let first: Arc<dyn Exec> = Arc::new(HostEnv(
            dir.path().to_path_buf(),
            vec![("OPENCODE_CONFIG_CONTENT", "SECRET")],
        ));
        assert_eq!(
            probe_opencode_config(first, dir.path(), &socket)
                .await
                .unwrap(),
            Some(ConfigPresence {
                content: true,
                file: false
            })
        );
        let second: Arc<dyn Exec> = Arc::new(HostEnv(dir.path().to_path_buf(), vec![]));
        assert_eq!(
            probe_opencode_config(second, dir.path(), &socket)
                .await
                .unwrap(),
            Some(ConfigPresence {
                content: true,
                file: false
            })
        );
        let _ = std::process::Command::new("tmux")
            .args(["-L", &socket, "kill-server"])
            .env("TMUX_TMPDIR", dir.path())
            .output();
        // A session that never runs (the link ended) is an error, not
        // a "neither set".
        let lost: Arc<dyn Exec> = Arc::new(ScriptedExec(Err(CoreError::Backend(
            "the relay link ended".into(),
        ))));
        assert!(probe_opencode_config(lost, Path::new("/"), "quark")
            .await
            .is_err());
    }

    /// Hangs after a named command has run, so the probe's limit
    /// ends before its own kill: `capture-pane` for a hang after
    /// `create`, `new-session` for a hang during it.
    struct HangingProbe {
        inner: Arc<dyn Exec>,
        hang_on: &'static str,
    }

    #[async_trait::async_trait]
    impl quark_core::Runtime for HangingProbe {
        fn host(&self) -> &HostId {
            unreachable!()
        }
        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Ssh
        }
        async fn health(&self) -> quark_core::Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait::async_trait]
    impl Exec for HangingProbe {
        async fn run(&self, cmd: &Cmd) -> quark_core::Result<quark_runtime::Output> {
            let out = self.inner.run(cmd).await?;
            if cmd.argv.iter().any(|a| a == self.hang_on) {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
            Ok(out)
        }
    }

    fn probe_sessions(socket: &str, dir: &Path) -> String {
        std::process::Command::new("tmux")
            .args([
                "-L",
                socket,
                "-f",
                "/dev/null",
                "list-sessions",
                "-F",
                "#{session_name}",
            ])
            .env("TMUX_TMPDIR", dir)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn a_probe_timing_out_after_create_leaves_no_session() {
        let dir = tempfile::tempdir().unwrap();
        let socket = format!("quark-probe-test-{}", uuid::Uuid::new_v4().simple());
        let inner: Arc<dyn Exec> = Arc::new(HostEnv(dir.path().to_path_buf(), vec![]));
        let exec: Arc<dyn Exec> = Arc::new(HangingProbe {
            inner,
            hang_on: "capture-pane",
        });
        assert!(probe_opencode_config_with_limit(
            exec,
            dir.path(),
            &socket,
            std::time::Duration::from_millis(300)
        )
        .await
        .is_err());
        assert!(!probe_sessions(&socket, dir.path()).contains("quark-probe-"));
        let _ = std::process::Command::new("tmux")
            .args(["-L", &socket, "kill-server"])
            .env("TMUX_TMPDIR", dir.path())
            .output();
    }

    #[tokio::test]
    async fn a_probe_timing_out_during_create_leaves_no_session() {
        let dir = tempfile::tempdir().unwrap();
        let socket = format!("quark-probe-test-{}", uuid::Uuid::new_v4().simple());
        let inner: Arc<dyn Exec> = Arc::new(HostEnv(dir.path().to_path_buf(), vec![]));
        let exec: Arc<dyn Exec> = Arc::new(HangingProbe {
            inner,
            hang_on: "new-session",
        });
        assert!(probe_opencode_config_with_limit(
            exec,
            dir.path(),
            &socket,
            std::time::Duration::from_millis(300)
        )
        .await
        .is_err());
        assert!(!probe_sessions(&socket, dir.path()).contains("quark-probe-"));
        let _ = std::process::Command::new("tmux")
            .args(["-L", &socket, "kill-server"])
            .env("TMUX_TMPDIR", dir.path())
            .output();
    }

    #[tokio::test]
    async fn worktree_asks_the_relay_and_keeps_not_asked_apart() {
        use quark_core::{worktree::Holder, TaskId};
        let wt = quark_core::worktree::Worktree {
            id: "wt-1".into(),
            path: PathBuf::from("/work/wt-1"),
            repo: PathBuf::from("/work"),
            branch: "quark/t1".into(),
            holder: Holder::Task {
                task: TaskId::from("t1"),
            },
        };
        let got = ask_worktree(
            &ScriptedExec(answer(
                r#"{"unpushed_commits":2,"local_work":{"commits":["wip"],"uncommitted":false,"unknown":false}}"#,
            )),
            "/relay",
            &wt,
            Some(&"a".repeat(40)),
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(got.unpushed_commits, Some(2));
        assert_eq!(got.local_work.unwrap().commits, vec!["wip".to_string()]);
        // An older relay prints its usage and exits non-zero: not asked.
        let old = ScriptedExec(Ok(quark_runtime::Output {
            code: Some(2),
            stdout: Vec::new(),
            stderr: b"usage: quark-relay serve | ...".to_vec(),
        }));
        assert_eq!(
            ask_worktree(
                &old,
                "/relay",
                &wt,
                None,
                &quark_worktree::checks::LocalWorkQuery::default()
            )
            .await
            .unwrap(),
            None
        );
        // A link lost mid-check is an error, not a made-up zero.
        let lost = ScriptedExec(Err(CoreError::Backend(
            "the relay link ended before the command finished".into(),
        )));
        assert!(ask_worktree(
            &lost,
            "/relay",
            &wt,
            None,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .is_err());
        // The relay's own error answer is an error too.
        let bad = ScriptedExec(answer(r#"{"error":"not a linked worktree"}"#));
        let got = ask_worktree(
            &bad,
            "/relay",
            &wt,
            None,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(got.error.is_some() && got.unpushed_commits.is_none());
    }

    #[test]
    fn a_host_without_a_machine_waits_for_room() {
        for reason in [
            r#"gateway answered 503: {"code":"no_room","message":"no machine has room for the worker host yet; ask again"}"#,
            "resume actor: rpc error: code = ResourceExhausted desc = no worker has room for the actor",
        ] {
            assert!(waits_for_room(reason), "{reason}");
        }
        assert!(!waits_for_room("machine w1 did not dial in"));
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn a_quark_cluster_core_gets_the_worker_hosts_its_gateway_says() {
        let none = with_cluster_hosts(HostsFile::default(), None, None);
        assert!(none.hosts.is_empty());
        let two = with_cluster_hosts(HostsFile::default(), Some("2"), Some("5"));
        assert_eq!(two.hosts.len(), 2);
        let h = &two.hosts[1];
        assert_eq!(h.id.as_str(), "worker-host-2");
        assert_eq!(
            h.reach().unwrap(),
            Reach::Machine {
                backend: "cluster".into(),
                machine: "w2".into()
            }
        );
        assert_eq!(
            h.idle_after(&h.reach().unwrap()),
            Some(Duration::from_secs(300))
        );
        // At most eight, and junk is none.
        assert_eq!(
            with_cluster_hosts(HostsFile::default(), Some("99"), None)
                .hosts
                .len(),
            8
        );
        assert!(with_cluster_hosts(HostsFile::default(), Some("x"), None)
            .hosts
            .is_empty());
        // A hosts file that names its own leaves them be.
        let own = with_cluster_hosts(two.clone(), Some("3"), None);
        assert_eq!(own.hosts.len(), 2);
        // The relay is where the Cluster's image puts it: without it no
        // worker's harness is prepared (trust, first-run answers) on its host.
        let h = &two.hosts[0];
        assert_eq!(h.relay(&h.reach().unwrap()), CLUSTER_RELAY);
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
        // Backend machines sleep after the default idle time; SSH hosts never.
        let idle = |i: usize| h.hosts[i].idle_after(&h.hosts[i].reach().unwrap());
        assert_eq!(
            idle(0),
            Some(Duration::from_secs(u64::from(IDLE_MINUTES) * 60))
        );
        assert_eq!(idle(1), None);
        let mut never = h.hosts[0].clone();
        never.idle_minutes = Some(0);
        assert_eq!(never.idle_after(&never.reach().unwrap()), None);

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

    #[tokio::test]
    async fn status_files_read_from_an_offset_on_the_host() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("status");
        let exec = LocalRuntime::new(crate::host());
        let read = |offset: u64| {
            let cmd = Cmd::sh(
                READ_FROM,
                [f.to_string_lossy().into_owned(), offset.to_string()],
            );
            let exec = &exec;
            async move { parse_read_from(&exec.run(&cmd).await.unwrap().stdout).unwrap() }
        };
        assert_eq!(read(0).await, (0, Vec::new()));
        std::fs::write(&f, "working: a\ndone: b\n").unwrap();
        assert_eq!(read(0).await, (0, b"working: a\ndone: b\n".to_vec()));
        assert_eq!(read(11).await, (11, b"done: b\n".to_vec()));
        assert_eq!(read(19).await, (19, Vec::new()));
        // Shorter than the offset: replaced, read from the start.
        std::fs::write(&f, "x\n").unwrap();
        assert_eq!(read(19).await, (0, b"x\n".to_vec()));
    }

    #[tokio::test]
    async fn status_files_read_marked_with_the_file_identity() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("status");
        let exec = LocalRuntime::new(crate::host());
        let read = |offset: u64| {
            let cmd = Cmd::sh(
                READ_FROM_MARKED,
                [f.to_string_lossy().into_owned(), offset.to_string()],
            );
            let exec = &exec;
            async move {
                let out = exec.run(&cmd).await.unwrap().check("reading").unwrap();
                parse_read_from_marked(&out.stdout).unwrap()
            }
        };
        assert_eq!(read(0).await, (0, Vec::new(), None));
        std::fs::write(&f, "working: a\ndone: b\n").unwrap();
        let (start, bytes, identity) = read(11).await;
        assert_eq!((start, bytes), (11, b"done: b\n".to_vec()));
        assert!(identity.is_some());
        // A missing file names no identity.
        assert_eq!(read(0).await.2, identity);
    }

    #[tokio::test]
    async fn placing_on_a_host_that_is_not_connected_asks_it_to_wake() {
        use quark_supervisor::WorkerHosts as _;
        let places = Places {
            wait: Duration::from_millis(50),
            ..Places::default()
        };
        let err = places.ready(&HostId::from("nope")).await.err().unwrap();
        assert!(matches!(err, CoreError::NotFound(_)), "{err}");

        let (_, mut wake) = places.expect(HostId::from("nyc-1"));
        let err = places.ready(&HostId::from("nyc-1")).await.err().unwrap();
        // Nothing connected it, so the wait ran out, but the wake was asked.
        assert!(err.to_string().contains("did not connect"), "{err}");
        assert!(wake.has_changed().unwrap());
        assert_eq!(*wake.borrow_and_update(), 1);
        // A message for a worker there asks too, without waiting.
        places.wake(&HostId::from("nyc-1"));
        assert_eq!(*wake.borrow_and_update(), 2);
        places.wake(&HostId::from("nope"));
    }

    #[test]
    fn a_worker_hosts_sample_carries_each_workers_share() {
        let out = "4 1.0 8000000 6000000 50000000 1\ntask t1 150.0 204800\ntask other 10 1024\n";
        let shares = parse_shares(out, 4.0);
        assert_eq!(shares.len(), 2);
        assert!((shares[0].cpu - 0.375).abs() < 1e-9);
        assert_eq!(shares[0].memory_bytes, 204800 * 1024);
        let on = [
            (
                quark_core::ProjectId::new("p"),
                quark_core::TaskId::from("t1"),
            ),
            (
                quark_core::ProjectId::new("p"),
                quark_core::TaskId::from("t2"),
            ),
        ];
        let u = usage_of(&on, &shares);
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].memory_bytes, 204800 * 1024);
        assert_eq!(u[1].cpu, 0.0);
        assert!(parse_sample(out, &HostId::from("h")).unwrap().1);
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
