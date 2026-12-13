//! This host in the native event log's host registry, sampled on a timer
//! for the Hosts view and admission control ([`HostTelemetry`]), and the
//! provider families native dispatch reads quota for ([`families`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use quark_core::host::{Capacity, Health, Host, HostRegistry, Platform, RuntimeKind};
use quark_core::EventLog;
use quark_dispatch::local::{
    AgyUsage, AlibabaUsage, BobUsage, ClaudeUsage, CodexUsage, CopilotUsage, CursorUsage,
    GeminiUsage, GrokUsage, Harness, KeyedUsage, KimiUsage, KiroUsage, LocalReading, LoginsUsage,
    MuseUsage,
};
use quark_dispatch::{LocalQuota, ProviderFamilies};
use quark_hosts::{EventHosts, HostSampler, Probe, SamplerConfig, SystemProbe, Workloads};

use crate::config::Config;

/// Most workers admission control will place on this host; unset or `0`
/// for no cap.
pub const MAX_WORKERS_ENV: &str = "QUARK_MAX_WORKERS";
/// `off`: this host runs coordinators but no workers, as a Quark Cluster's
/// core whose worker hosts do the work (`workspace-pairing` sets it).
pub const LOCAL_WORKERS_ENV: &str = "QUARK_LOCAL_WORKERS";
/// The only Project a host that runs no workers takes: no Project has this
/// id, so admission places nothing there.
pub const NO_PROJECT: &str = "none";
/// How often this host is sampled.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(60);
/// How often directory sizes are walked again.
pub const DISK_EVERY: Duration = Duration::from_secs(300);

/// Each harness's quota provider family: the built-in manifests and those
/// in `<home>/harnesses`.
pub fn families(config: &Config) -> ProviderFamilies {
    let (custom, _) = quark_harness::load_dir(&config.home.join("harnesses"));
    ProviderFamilies::from_manifests(
        quark_harness::builtin()
            .iter()
            .map(|m| m.as_ref())
            .chain(custom.iter()),
    )
}

/// Native dispatch's quota evidence: quarkd's own readers for Claude Code,
/// Codex, IBM Bob and Kiro CLI. Bob's and Kiro's settings live in
/// `<home>/quota` (`docs/engine/dispatch.md`).
pub fn quota(config: &Config) -> LocalQuota {
    local_readings(config)
        .into_iter()
        .fold(LocalQuota::new(), LocalQuota::with_reading)
}

/// quarkd's own quota readers, one per provider.
pub fn local_readings(config: &Config) -> Vec<Arc<dyn LocalReading>> {
    let user_home = std::env::var_os("HOME").map(PathBuf::from);
    let readers: Vec<Arc<dyn LocalReading>> = vec![
        Arc::new(ClaudeUsage::from_env()),
        Arc::new(CodexUsage::from_env()),
        Arc::new(bob_usage(&config.home, user_home.as_deref())),
        Arc::new(kiro_usage(&config.home)),
        Arc::new(GrokUsage::from_env()),
        Arc::new(KimiUsage::from_env()),
        Arc::new(CursorUsage::from_env()),
        Arc::new(AgyUsage::default()),
        Arc::new(MuseUsage::from_env()),
        Arc::new(GeminiUsage::from_env()),
        Arc::new(CopilotUsage::from_env()),
        Arc::new(AlibabaUsage::default()),
    ];
    readers
        .into_iter()
        .chain(
            quark_dispatch::local::keyed::Api::ALL
                .iter()
                .map(|api| Arc::new(KeyedUsage::from_env(*api)) as Arc<dyn LocalReading>),
        )
        .collect()
}

/// The readers Accounts uses: dispatch's, plus Pi's and OpenCode's, whose
/// readings hold one provider per login and so are not dispatch rows.
pub fn account_readings(config: &Config) -> Vec<Arc<dyn LocalReading>> {
    let mut v = local_readings(config);
    v.push(Arc::new(LoginsUsage::from_env(Harness::Pi)));
    v.push(Arc::new(LoginsUsage::from_env(Harness::OpenCode)));
    v
}

/// Kiro CLI's reader for a Quark home, signing the default login in with
/// the API key kept for it in the Keychain when there is one.
pub fn bob_usage(home: &std::path::Path, user_home: Option<&std::path::Path>) -> BobUsage {
    BobUsage::for_home(home, user_home).with_secrets(
        Arc::new(crate::secrets::default_store()),
        crate::accounts::key_service(&crate::store::default_account_id(
            quark_dispatch::local::bob::PROVIDER,
        )),
    )
}

pub fn kiro_usage(home: &std::path::Path) -> KiroUsage {
    KiroUsage::for_home(home).with_secrets(
        Arc::new(crate::secrets::default_store()),
        crate::accounts::key_service(&crate::store::default_account_id(
            quark_dispatch::local::kiro::PROVIDER,
        )),
    )
}

/// This host in the registry, sampled on a timer.
pub struct HostTelemetry {
    task: tokio::task::JoinHandle<()>,
}

impl HostTelemetry {
    /// Registers this host and samples it, attributing usage with
    /// `workloads`.
    pub async fn start(
        config: &Config,
        log: Arc<dyn EventLog>,
        workloads: impl Workloads + 'static,
    ) -> anyhow::Result<Self> {
        let host = crate::host();
        let home = config.home.clone();
        let (probe, memory) = tokio::task::spawn_blocking(move || {
            let probe = SystemProbe::new();
            let memory = probe.read(&home).map(|r| r.memory_total_bytes).unwrap_or(0);
            (probe, memory)
        })
        .await?;
        let max_workers = std::env::var(MAX_WORKERS_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let registry = EventHosts::new(log.clone(), host.clone());
        registry
            .register(Host {
                id: host.clone(),
                name: hostname(),
                runtime: RuntimeKind::Local,
                platform: Platform {
                    os: std::env::consts::OS.into(),
                    arch: std::env::consts::ARCH.into(),
                },
                capacity: Capacity {
                    cpus: std::thread::available_parallelism().map_or(0, |n| n.get() as u32),
                    memory_bytes: memory,
                    disk_bytes: 0,
                    max_workers,
                },
                health: Health::Healthy,
                projects: if std::env::var(LOCAL_WORKERS_ENV).is_ok_and(|v| v == "off") {
                    vec![quark_core::ProjectId::from(NO_PROJECT)]
                } else {
                    Vec::new()
                },
                tasks: Vec::new(),
            })
            .await?;
        let mut sc = SamplerConfig::new(host, config.home.clone());
        // Sizing task worktrees walks every file in them.
        sc.disk_every = DISK_EVERY;
        sc.quark.logs = vec![config.home.join("logs")];
        let events = config.events_path();
        sc.quark.event_log = ["", "-wal", "-shm"]
            .iter()
            .map(|s| PathBuf::from(format!("{}{s}", events.display())))
            .collect();
        let sampler = HostSampler::new(sc, probe, workloads);
        let task = tokio::spawn(async move {
            quark_hosts::recorder::run(&sampler, log.as_ref(), SAMPLE_EVERY, std::future::pending())
                .await
        });
        Ok(Self { task })
    }

    pub fn stop(self) {
        self.task.abort();
    }
}

fn hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_string())
                .filter(|h| !h.is_empty())
        })
        .unwrap_or_else(|| "this machine".into())
}
