//! `quarkd`: the Quark local control plane.
//!
//! Serves the `/v1` REST API and typed event stream on localhost, projects
//! engine state into SQLite, and reaches engine workspaces only through a
//! [`engine::EngineAdapter`].

pub mod account_change;
pub mod accounts;
pub mod activity;
pub mod agent_policies;
pub mod agent_sidecar;
pub mod ai_spans;
pub mod api;
pub mod artifacts;
pub mod audit_signin;
pub mod backup;
pub mod beads;
pub mod chat;
pub mod checkpoints;
pub mod classifier;
pub mod clear;
pub mod clone_sync;
pub mod cloud_credentials;
pub mod cluster_machines;
pub mod comment_threads;
pub mod compaction;
pub mod compat;
pub mod config;
pub mod connections_cli;
pub mod conversations;
pub mod coordinator_agy;
pub mod coordinator_commands;
pub mod coordinator_hands;
pub mod coordinator_http;
pub mod coordinator_issues;
pub mod coordinator_prompt;
pub mod credentials;
pub mod crew_dispatch;
pub mod cross_links;
pub mod diagnose;
pub mod dispatch;
pub mod dispatch_defaults;
pub mod dispatch_test;
pub mod engine;
pub mod failover;
pub mod firstmate;
pub mod fleet_check;
pub mod fleet_report;
pub mod forge;
pub mod gates;
pub mod generation_recorder;
pub mod group_brief;
pub mod guard;
pub mod harness;
pub mod home_format;
pub mod host_sources;
pub mod hosted_auth;
pub mod hosts;
pub mod housekeeping;
pub mod internal;
pub mod issue_drafts;
pub mod issues;
pub mod link_prompt;
pub mod login_identity;
pub mod memory;
pub mod memory_book;
pub mod memory_curator;
pub mod memory_embed;
pub mod memory_guard;
pub mod memory_map;
pub mod metrics;
pub mod native;
pub mod native_coordinator;
pub mod native_dispatch;
pub mod native_triggers;
pub mod native_worktrees;
pub mod nudge;
pub mod org_agents;
pub mod orphan_secrets;
pub mod outbox;
pub mod overview;
pub mod own_push;
pub mod pairing;
pub mod pairing_cli;
pub mod person;
pub mod person_agents;
pub mod pr_center;
pub mod pr_conflicts;
pub mod pr_discovery;
pub mod product_events;
pub mod project_export;
pub mod project_import;
pub mod project_repo;
pub mod project_secrets;
pub mod project_sources;
pub(crate) mod project_transfer;
pub mod projector;
pub mod provision;
pub mod push;
pub mod recovery;
pub mod remote_core;
pub mod remote_nodes;
pub mod review_loop;
pub mod runtime;
pub mod sandbox;
pub mod secrets;
pub mod sessions;
pub mod settings;
pub mod setup;
pub mod shells;
pub mod side_chats;
pub mod spend;
mod split_brief;
pub mod split_plan;
pub mod startup_notice;
pub mod state_copy;
pub mod status;
pub mod store;
pub mod switch;
pub mod system_health;
pub mod task_brief;
pub mod task_cost;
#[cfg(test)]
pub(crate) mod test_logs;
pub mod transcripts;
mod transfer_brief;
pub mod triage;
pub mod update;
pub mod update_install;
pub mod usage;
pub mod worker_files;
pub mod worker_hosts;
pub mod worktree;

use std::path::PathBuf;
use std::sync::Arc;

use crate::engine::EngineAdapter;
use anyhow::Context;
use tokio::net::TcpListener;

use crate::api::AppState;
use crate::config::{Config, EngineKind};
use crate::projector::Projector;
use crate::sessions::Sessions;
use crate::store::Store;

/// This machine until host identity lands with the host registry.
pub const LOCAL_HOST: &str = "local";

/// The host this daemon records events as.
pub fn host() -> quark_core::HostId {
    quark_core::HostId::from(LOCAL_HOST)
}

/// Current UTC time as RFC 3339.
pub fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formatting never fails for UTC")
}

/// Records on the store whether a call without a person is the
/// declared person, from the config's gates (see
/// [`Config::local_calls_are_declared`]).
pub fn record_local_calls_are_declared(store: &Store, instance_id: &str, config: &Config) {
    store.set_local_calls_are_declared(instance_id, config.local_calls_are_declared());
}

/// Opens the store, builds the engine adapter, starts the projector and
/// serves the API until shutdown.
pub async fn serve(config: Config, engine: EngineKind) -> anyhow::Result<()> {
    if !config.listen.ip().is_loopback() {
        anyhow::bail!(
            "refusing to listen on non-loopback address {}; Local mode serves localhost only",
            config.listen
        );
    }
    let hosted = config.is_hosted();
    let capabilities = config.capabilities();
    // A hosted core (a Quark Cluster in a Kubernetes actor) serves its
    // token-gated API and the web app on the hosted listener.
    if config.remote.is_some() && hosted && config.hosted_listen.is_none() {
        anyhow::bail!("a hosted core needs --hosted-listen");
    }
    // Before anything is opened in the home: a rollback's restore, then an
    // older home is brought forward, a newer one refused.
    if let Some(b) = backup::restore_pending(&config.home)? {
        tracing::warn!(backup = %b.display(), "restored the home from a backup for a rollback");
    }
    let migrated = home_format::migrate(&config.home)?;
    if migrated.from != Some(migrated.to) {
        tracing::info!(
            from = ?migrated.from,
            to = migrated.to,
            retired = migrated.retired.len(),
            linked = migrated.linked.len(),
            "Quark home at format {}",
            migrated.to
        );
    }
    // Select storage before any component reads secrets.
    let secret_store = if let Some(r) = &config.remote {
        r.check()?;
        match &r.secrets_key_file {
            Some(key_file) => {
                let key =
                    secrets::FileSecrets::read_key(key_file).map_err(|e| anyhow::anyhow!(e))?;
                std::fs::create_dir_all(config.home.join("remote"))?;
                secrets::DefaultStore::File(Arc::new(
                    secrets::FileSecrets::new(config.home.join("remote/secrets.sealed"), &key)
                        .map_err(|e| anyhow::anyhow!(e))?,
                ))
            }
            None => secrets::DefaultStore::Aws(secrets::SecretsManager::new(
                &r.region,
                &r.data_plane,
                r.kms_key.clone(),
            )),
        }
    } else {
        match (capabilities.secrets, capabilities.secrets_off) {
            (quark_systems::SecretsKind::Local, _) => {
                let local = Arc::new(secrets::local::LocalSecrets::new(
                    &config.home,
                    secrets::keyring::Keyring::default(),
                ));
                tokio::spawn({
                    let local = local.clone();
                    async move { local.clear_old_copies().await }
                });
                secrets::DefaultStore::Local(local)
            }
            (quark_systems::SecretsKind::Keychain, _) => {
                secrets::DefaultStore::Keychain(secrets::Keychain::default())
            }
            (_, why) => secrets::DefaultStore::Disabled(
                why.unwrap_or(quark_systems::SecretsOff::Unsupported),
            ),
        }
    };
    secrets::set_default_store(secret_store.clone()).map_err(|e| anyhow::anyhow!(e))?;
    native_worktrees::use_home(&config.home);
    std::fs::create_dir_all(config.home.join("logs"))
        .with_context(|| format!("creating {}", config.home.display()))?;
    // Worker files, logs and databases are readable by the user only.
    // Best effort: an unusual file system that refuses mode changes
    // keeps quarkd going (the new worker directories are hardened at
    // launch, and the secrets store enforces its own modes).
    tighten_home(&config.home);
    let instance_id = config::load_or_create_instance_id(&config.home)
        .with_context(|| format!("loading instance_id in {}", config.home.display()))?;
    let db_path = config.db_path();
    let store =
        Arc::new(Store::open(&db_path).with_context(|| format!("opening {}", db_path.display()))?);
    record_local_calls_are_declared(&store, &instance_id, &config);
    // Owner rows written before issuers were kept stand for this
    // Quark's own Quark Cloud: fill their issuer from the configured
    // control plane, and remember it for the empty-issuer rule.
    if let Some(remote) = &config.remote {
        store.fill_empty_issuers(&remote.control_plane);
    }
    // Again now that the store has created its database files.
    tighten_home(&config.home);
    // Telemetry: off unless the person chose a level (docs/configuration/telemetry.md).
    match quark_telemetry::init(
        &config.home,
        quark_telemetry::Config::from_env("quarkd", quark_build::VERSION),
        store.telemetry_level().unwrap_or_default(),
    ) {
        Ok(t) => t.capture(quark_telemetry::events::daemon_started()),
        Err(e) => tracing::warn!(error = %e, "telemetry unavailable"),
    }
    // Projects' custom secrets go into their workers' environment, and
    // their values out of every screen and transcript from the start. The
    // Keychain is left until a launch reads it: reading every item at start
    // could ask the person to allow each one.
    project_secrets::serve(store.clone());
    // Done before any terminal is attached, so a running worker's first
    // recovered screen is already masked.
    if !matches!(secret_store, secrets::DefaultStore::Keychain(_)) {
        project_secrets::remember_values(&store, &secret_store).await;
    }
    let credentials = Arc::new(credentials::Credentials::new(
        store.clone(),
        Arc::new(secret_store),
    ));
    // Move legacy Keychain items to their owners before they are used.
    if config.remote.is_none() && capabilities.keychain && cfg!(target_os = "macos") {
        let projects: Vec<String> = store
            .list_projects()
            .map(|ps| ps.into_iter().map(|p| p.id).collect())
            .unwrap_or_default();
        credentials
            .migrate_host_globals(&store::default_account_id("claude-code"), &projects)
            .await;
    }
    // The library index comes back from each Project repo's `library/`.
    tokio::spawn(artifacts::reindex_all(store.clone()));
    // Library pages load from their own loopback origin (disabled in hosted mode, Q10).
    if capabilities.sandbox {
        sandbox::start(store.clone()).await;
    }
    let sessions = Sessions::detect(config.tmux.as_deref(), config.run_dir(), store.clone());
    let native_engine = engine == EngineKind::Native;
    // The engine opens its windows on the shared server, so it must be up
    // before the first engine write.
    if native_engine {
        if let Err(e) = sessions.ensure_server().await {
            tracing::warn!(error = %e, "terminal sessions unavailable");
        }
    }
    let events_path = config.events_path();
    let events = quark_eventlog::SqliteEventLog::open(&events_path)
        .with_context(|| format!("opening {}", events_path.display()))?;
    // The native engine is the native supervisor: it must run.
    let native = if native_engine {
        Some(
            native::NativeSupervision::start(&config, Arc::new(events.clone()), store.clone())
                .await
                .context("starting the native engine's supervisor")?,
        )
    } else {
        None
    };
    // Workers of the native supervisor run in `quark-ptyd`; their terminals
    // come from there. Before any clone of the sessions.
    let sessions = match &native {
        Some(n) => sessions.with_pty(n.supervisor.sessions().clone(), store.clone()),
        None => sessions,
    };
    let layout = provision::Layout::new(&config.home).with_user_memory(config.user_memory.clone());
    // A hosted quarkd's sandbox is killed when it runs out of memory.
    let memory = hosted.then(memory_guard::MemoryGuard::system);
    // Native dispatch (slice 5) starts the native engine's tasks.
    let dispatch = match &native {
        Some(n) => {
            let mut parts = engine::native_dispatch_engine::DispatchParts::for_daemon(
                &config,
                Arc::new(events.clone()),
            );
            if config.remote.is_some() {
                // A core's workers run on its nodes, never beside its coordinators.
                parts.hosts = Arc::new(engine::native_dispatch_engine::WorkerHostsOnly {
                    inner: parts.hosts.clone(),
                    this: host(),
                });
            }
            parts.pool = native_worktrees::shared().map(|pool| {
                Arc::new(native_worktrees::IdlePrune::new(
                    pool,
                    store.clone(),
                    host(),
                )) as Arc<dyn quark_dispatch::IdlePool>
            });
            parts.hold = memory
                .clone()
                .map(|m| Arc::new(move || m.hold_reason()) as quark_dispatch::Hold);
            let d =
                engine::native_dispatch_engine::NativeDispatch::open(parts, n.supervisor.clone())
                    .await
                    .context("starting native dispatch")?;
            // Restarts of finished tasks respect the same per-Project
            // worker limit dispatch enforces on new tasks.
            n.supervisor.with_worker_limit(d.clone());
            Some(d)
        }
        None => None,
    };
    // As a data plane's core: its key and registration, before worker hosts
    // (its EC2 nodes take tokens it signs).
    let core = match config.remote.clone() {
        Some(r) => {
            let http = reqwest::Client::builder()
                .user_agent(concat!("quarkd/", env!("CARGO_PKG_VERSION")))
                .timeout(std::time::Duration::from_secs(20))
                .build()?;
            let core =
                remote_core::Core::start(r, &config.home, &secrets::default_store(), http.clone())
                    .await
                    .context("starting as a data-plane core")?;
            Some((Arc::new(core), http))
        }
        None => None,
    };
    // A core's Projects' agents get AWS credentials for the account each
    // chose: known before recovery or dispatch starts any agent.
    let cloud = match &core {
        Some((c, _)) => match cloud_credentials::prepare(&config.home, store.clone(), c.clone()) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "no AWS credentials for Projects' workers");
                None
            }
        },
        None => None,
    };
    // A Quark Cluster's agent sidecar: its settings in every actor, and the
    // variables every agent starts with. Asked for before worker hosts
    // connect and coordinators are recovered, so agents started after a cold
    // boot have them.
    let agent_sidecar = match (&config.remote, &core) {
        (Some(r), Some((c, _))) => {
            let s = Arc::new(agent_sidecar::AgentSidecar::new(
                c.clone(),
                &r.data_plane,
                std::path::PathBuf::from(agent_sidecar::DIR),
                agent_sidecar::deployment_env(),
            ));
            s.first().await;
            Some(s)
        }
        _ => None,
    };
    // Workers may also run on the hosts in `<home>/hosts.yaml`.
    let worker_hosts = match (&native, &dispatch) {
        (Some(n), Some(d)) => {
            let wiring = worker_hosts::Wiring {
                sessions: n.sessions.clone(),
                worktrees: n.worktrees.clone(),
                registry: Arc::new(quark_hosts::EventHosts::new(
                    Arc::new(events.clone()),
                    host(),
                )),
                remotes: d.worker_hosts(),
                upstream: config.listen,
                places: n.places.clone(),
                log: Arc::new(events.clone()),
                credentials: credentials.clone(),
                busy: {
                    let s = n.supervisor.clone();
                    Arc::new(move |h: &quark_core::HostId| s.busy_on(h))
                },
                workers: {
                    let s = n.supervisor.clone();
                    Arc::new(move |h: &quark_core::HostId| s.workers_on(h))
                },
                worktrees_on: {
                    let s = n.supervisor.clone();
                    Arc::new(move |h: &quark_core::HostId| s.worktrees_on(h))
                },
                nodes: match (&config.remote, &core) {
                    (Some(r), Some((c, _))) => Some(worker_hosts::NodeWiring {
                        cluster: Some(c.clone() as Arc<dyn cluster_machines::ClusterApi>),
                        issuer: c.issuer().clone(),
                        data_plane: r.data_plane.clone(),
                        region: r.region.clone(),
                        listen: r.node_listen,
                        address: r.node_address.clone(),
                    }),
                    _ => None,
                },
                agent_sidecar: agent_sidecar.clone(),
            };
            match worker_hosts::WorkerHosts::start(&config.home, wiring).await {
                Ok(w) => Some(w),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "worker hosts not started");
                    None
                }
            }
        }
        _ => None,
    };
    // Coordinators' and side chats' view of the Projects' memories.
    let project_memory = Arc::new(
        beads::WorkerMemory::new(
            std::env::var_os("QUARK_BD").map(Into::into),
            layout.home.clone(),
        )
        .with_store(store.clone()),
    );
    let engine: Arc<dyn EngineAdapter> = match (&native, &dispatch) {
        (Some(n), Some(d)) => Arc::new(
            engine::native::NativeEngine::new(Arc::new(events.clone()), n.supervisor.clone())
                .with_rebased_recorder(Arc::new(StoreRebasedRecorder(store.clone())))
                .with_dispatch(d.clone())
                .with_project_setup(Arc::new(
                    engine::native_project::ProjectSetup::new(
                        sessions.clone(),
                        layout.clone(),
                        format!("http://{}", config.listen),
                    )
                    .with_memory(project_memory.clone()),
                )),
        ),
        _ => config::build_engine(engine)?,
    };
    let forge: Arc<dyn forge::Forge> = Arc::new(forge::GhForge::default());
    let pr_center = pr_center::PrCenter::new(store.clone(), engine.clone(), forge.clone());
    let pr_task = tokio::spawn(pr_center.run(config.pr_refresh_interval));
    let housekeeping_task = tokio::spawn(
        housekeeping::Housekeeping::new(store.clone())
            .with_events(events.clone())
            .run(housekeeping::INTERVAL),
    );
    // The clones Projects work from follow their remote's default branch.
    let clone_sync_task = native_engine.then(|| {
        tokio::spawn(
            clone_sync::CloneSync::new(store.clone(), layout.command_workspace())
                .run(clone_sync::INTERVAL),
        )
    });
    let harnesses = Arc::new(harness::HarnessRegistry::load(
        &config.home.join("harnesses"),
    ));
    let quota_readers = accounts::LocalReaders {
        readers: native_dispatch::account_readings(&config),
    };
    let accounts = accounts::Accounts::new(
        store.clone(),
        harnesses.clone(),
        Arc::new(quota_readers),
        engine.account_envs(),
    )
    .with_credentials(credentials.clone())
    .with_home(&config.home);
    let accounts = Arc::new(if config.remote.is_some() {
        accounts.on_core()
    } else {
        accounts
    });
    let quota_task = tokio::spawn(accounts.clone().run(config.quota_refresh_interval));
    let removals_task = tokio::spawn(
        accounts
            .clone()
            .run_removals(std::time::Duration::from_secs(10)),
    );
    let pressure_hold_fn: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>> =
        dispatch.as_ref().map(|d| {
            let d = d.clone();
            Arc::new(move || d.pressure_hold()) as Arc<dyn Fn() -> Option<String> + Send + Sync>
        });
    let dispatch_task = dispatch.map(|d| {
        d.set_accounts(Arc::new(engine::native_dispatch_engine::StoreAccounts(
            accounts.clone(),
        )));
        d.run(engine::native_dispatch_engine::TICK)
    });
    let failover = failover::Failover::new(
        store.clone(),
        engine.clone(),
        accounts.clone(),
        harnesses.clone(),
    );
    let projector = Projector::new(store.clone(), engine.clone())
        .with_sessions(sessions.clone())
        .with_command(layout.command_workspace())
        .with_user_config(layout.user_config())
        .with_dispatch_defaults(dispatch_defaults::Source {
            home: layout.home.clone(),
            harnesses: harnesses.clone(),
            accounts: accounts.clone(),
        })
        .with_failover(Arc::new(failover));
    let projector = match &native {
        Some(n) => projector
            .with_places(n.places.clone())
            .with_worker_files(n.files.clone()),
        None => projector,
    };
    let log: Arc<dyn quark_core::EventLog> = Arc::new(events.clone());
    // Host telemetry feeds the Hosts view and admission control.
    let host_view = host_sources::EngineView::new(
        store.clone(),
        engine.clone(),
        sessions.clone(),
        layout.command_workspace(),
    );
    // Admission control places the native engine's workers on registered,
    // sampled hosts.
    let (telemetry, pools_task) = if host_sources::enabled() || native_engine {
        let workloads = host_sources::EngineWorkloads(host_view.clone());
        let telemetry =
            match native_dispatch::HostTelemetry::start(&config, log.clone(), workloads).await {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "host telemetry not started");
                    None
                }
            };
        let pools = host_sources::PoolReporter::new(
            host_view,
            log.clone(),
            host(),
            native_worktrees::pool(log.clone(), host()).await,
        );
        (telemetry, Some(tokio::spawn(pools.run())))
    } else {
        (None, None)
    };
    // Idle worktree slots do not pile up (the old ~/.treehouse pools drain).
    let sweep_task =
        native_engine.then(|| tokio::spawn(native_worktrees::sweep_loop(log.clone(), host())));
    let projector_task = tokio::spawn(projector.run(config.refresh_interval));
    // Coordinators come back after the tmux server is lost or a reboot.
    let recovery_task = native_engine.then(|| {
        let recovery = recovery::CoordinatorRecovery::new(
            store.clone(),
            engine.clone(),
            accounts.clone(),
            sessions.clone(),
            layout.command_workspace(),
            layout.home.clone(),
        );
        // A Project created under firstmate has no native coordinator
        // record; the start that upgrades a home made before 0.1 gives it one.
        let recovery = if migrated.adopt_legacy_projects {
            recovery.adopting(engine::native_project::WINDOW_PREFIX)
        } else {
            recovery
        };
        tokio::spawn(recovery.run(recovery::INTERVAL))
    });
    let usage_task = tokio::spawn(
        usage::UsageIngest::new(
            store.clone(),
            events.clone(),
            host(),
            quark_transcript::SessionRoots::from_env(),
        )
        .run(config.refresh_interval),
    );
    // Channels, triggers and the away policy act on their own.
    let (triggers, triggers_task) = match native_triggers::Triggers::open(
        store.clone(),
        Arc::new(events.clone()),
        engine.clone(),
        &layout.home.join("channels"),
    )
    .await
    {
        Ok(t) => (
            Some(t.engine()),
            Some(tokio::spawn(t.run(config.refresh_interval))),
        ),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "slice 7 engine not started");
            (None, None)
        }
    };
    let review_loop_task = native.as_ref().map(|n| {
        let rounds = review_loop::ReviewLoop::new(store.clone(), engine.clone(), forge.clone())
            .with_log(Arc::new(events.clone()), n.supervisor.config().host.clone())
            .with_files(n.files.clone())
            .with_triggers(triggers.clone());
        tokio::spawn(rounds.run())
    });
    let chat_input: Arc<dyn chat::CoordinatorInput> = Arc::new(
        chat::SessionsInput::new(sessions.clone(), quark_transcript::SessionRoots::from_env())
            .with_bob(store.clone(), transcripts::default_bob_db()),
    );
    // Coordinators change agents through durable switches.
    let switch_task = native_engine.then(|| {
        let switches = switch::Switches::new(
            store.clone(),
            engine.clone(),
            accounts.clone(),
            sessions.clone(),
            chat_input.clone(),
            layout.command_workspace(),
            layout.home.clone(),
        );
        tokio::spawn(switches.run(switch::INTERVAL))
    });
    let beads = Arc::new(
        beads::Beads::new(
            std::env::var_os("QUARK_BD").map(Into::into),
            format!("http://{}", config.listen),
        )
        .with_auto_setup(),
    );
    // Issues waiting on another Project's are freed when it closes.
    let cross_links_task = tokio::spawn(cross_links::run(
        issues::Issues::new(beads.clone(), store.clone(), layout.home.clone())
            .with_credentials(accounts.credentials().clone()),
        store.clone(),
        triggers.clone(),
        cross_links::INTERVAL,
    ));
    // Side chats with the coordinators, each its own harness session.
    let side_chats = Arc::new(
        side_chats::SideChats::new(
            store.clone(),
            layout.home.clone(),
            Arc::new(side_chats::CliAsker),
        )
        .with_harnesses(harnesses.clone(), accounts.clone())
        .with_beads(beads.clone())
        .with_inbox(triggers.clone()),
    );
    side_chats.recover();
    let compactor = Arc::new(compaction::Compactor::from_env(
        quark_transcript::SessionRoots::from_env(),
    ));
    // The native engine's coordinator wakes and acts.
    let (coordinator_routes, coordinator_task, native_turns) = if native_engine {
        let wiring = native_coordinator::Wiring {
            brain: Arc::new(
                coordinator_hands::InputBrain::new(store.clone(), chat_input.clone())
                    .with_memory(project_memory.clone())
                    .with_compactor(compactor.clone()),
            ),
            hands: Arc::new(
                coordinator_hands::EngineHands::new(store.clone(), engine.clone())
                    .with_channels(triggers.clone())
                    .with_memory(project_memory.clone())
                    .with_side_chats(side_chats.clone())
                    .with_health(system_health::Probe {
                        store: store.clone(),
                        accounts: accounts.clone(),
                        engine: Some(engine.clone()),
                        events: events.clone(),
                        harnesses: harnesses.clone(),
                        home: layout.home.clone(),
                        hosted,
                        memory: memory.clone(),
                        github_connect_url: config.github_connect_url(),
                        places: native.as_ref().map(|n| n.places.clone()),
                        pressure_hold: pressure_hold_fn.clone(),
                    })
                    .with_issues(
                        issues::Issues::new(beads.clone(), store.clone(), layout.home.clone())
                            .with_credentials(accounts.credentials().clone()),
                    ),
            ),
            base_url: format!("http://{}", config.listen),
        };
        match native_coordinator::NativeCoordinator::open(
            store.clone(),
            Arc::new(events.clone()),
            layout.clone(),
            quark_transcript::SessionRoots::from_env(),
            wiring,
        )
        .await
        {
            Ok(c) => {
                let c = c.with_sessions(sessions.clone());
                let turns = c.coordinator();
                let routes = coordinator_http::router_wrapping_up(
                    c.coordinator(),
                    c.tokens(),
                    store.clone(),
                    quark_transcript::SessionRoots::from_env(),
                    coordinator_http::WrapUp {
                        chat: chat_input.clone(),
                        events: events.clone(),
                        compactor: compactor.clone(),
                    },
                )
                .merge(coordinator_http::memory_router(
                    c.tokens(),
                    project_memory.clone(),
                    Arc::new(events.clone()),
                ));
                (
                    Some(routes),
                    Some(tokio::spawn(c.run(config.refresh_interval))),
                    Some(turns),
                )
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "slice 6 coordinator not started");
                (None, None, None)
            }
        }
    } else {
        (None, None, None)
    };

    // A timed sweep for stuck workers: nudge them, then wake the coordinator.
    let fleet_check_task = native.as_ref().and_then(|n| {
        let every = fleet_check::interval_from_env()?;
        let check = fleet_check::FleetCheck::new(n.supervisor.clone(), native_turns.clone());
        Some(tokio::spawn(check.run(every)))
    });
    // Pull requests workers opened but never named, found by branch.
    let pr_discovery_task = native.as_ref().and_then(|n| {
        let every = pr_discovery::interval_from_env()?;
        let d = pr_discovery::PrDiscovery::new(n.supervisor.clone(), forge.clone());
        Some(tokio::spawn(d.run(every)))
    });

    beads.watch_all(store.clone(), layout.home.clone());
    tokio::spawn({
        let (beads, store, home) = (beads.clone(), store.clone(), layout.home.clone());
        async move { beads.setup_missing(store, home).await }
    });
    // Off in builds without an update signing key (dev builds and tests).
    let updater = update::Updater::for_home(&layout.home);
    updater.set_listen(config.listen);
    tokio::spawn(updater.run());

    // Prompts a coordinator's harness draws on its screen and waits on.
    let prompts_task = tokio::spawn(coordinator_prompt::run(
        store.clone(),
        sessions.clone(),
        Arc::new(quark_harness::ManifestRegistry::load(&config.home.join("harnesses")).0),
        coordinator_prompt::INTERVAL,
    ));
    // Messages queued while a coordinator works go in once it is quiet.
    let outbox_task = tokio::spawn(outbox::run(
        store.clone(),
        chat_input.clone(),
        outbox::INTERVAL,
    ));
    // A runtime of Quark Cloud's sends through it.
    let own_push = if config.remote.is_some() {
        None
    } else {
        config.push_key.load().unwrap_or_else(|e| {
            tracing::error!(error = %format!("{e:#}"), "no notifications on iPhone and iPad");
            None
        })
    };
    let state = AppState {
        store,
        engine,
        harnesses,
        accounts,
        sessions: sessions.clone(),
        layout,
        chat: chat_input,
        forge,
        events,
        triggers,
        compaction: compactor,
        beads,
        coordinator: native_turns,
        side_chats: Some(side_chats),
        pushes: own_push.is_some(),
    };
    // Drawer shells run in quark-ptyd beside the workers, so only with the
    // native engine; a core serves none (`api::core_router`).
    // A hosted core keeps them: its people have no other shell, and the
    // route policy makes them admin-only.
    let shells = shells::Shells::new(match (&native, &config.remote) {
        (Some(n), None) => Some(n.supervisor.sessions().clone()),
        (Some(n), Some(_)) if hosted => Some(n.supervisor.sessions().clone()),
        _ => None,
    });
    let mut capabilities = capabilities;
    capabilities.shells = capabilities.shells && shells.available();
    // Unless something else checks the hosted listener's callers, they are
    // devices that paired with a code.
    let pairing = config
        .hosted_listen
        .filter(|_| capabilities.pairing)
        .map(|at| {
            Arc::new(pairing::Pairing::new(
                state.store.clone(),
                at,
                config.hosted_address.clone(),
            ))
        });
    let runtime = Arc::new(runtime::DaemonRuntime {
        pairing: pairing.clone(),
        instance_id,
        hosted,
        memory,
        capabilities,
        github_connect_url: config.github_connect_url(),
        activity: Arc::new(runtime::ActivityTracker::new()),
        supervisor: native.as_ref().map(|n| n.supervisor.clone()),
        shells,
        places: native.as_ref().map(|n| n.places.clone()),
        pressure_hold: pressure_hold_fn,
    });
    // Audit refusals whose hour has ended are written even when no
    // further attempt comes; last-seen times flush on the same tick.
    let audit_flush_task = tokio::spawn(async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            audit_signin::flush_all_registered();
        }
    });
    crate::generation_recorder::spawn(state.store.clone(), log.clone());
    let decision_beads_task = api::spawn_decision_beads(state.clone());
    let task_issues_task = api::spawn_task_issues(state.clone());
    let issue_poller_task = api::spawn_issue_poller(state.clone());
    let memory_triage_task = api::spawn_memory_triage(state.clone());
    let memory_curator_task = api::spawn_memory_curator(state.clone());
    let mut remote_tasks = Vec::new();
    if let Some(push) = own_push {
        let own = own_push::Own {
            store: state.store.clone(),
            push: Arc::new(push),
        };
        remote_tasks.push(push::spawn(state.clone(), Arc::new(own)));
    }
    // A hosted core's token-gated app, served on the hosted listener below.
    let mut hosted_core_app = None;
    if let (Some(r), Some((core, http))) = (config.remote.clone(), core.clone()) {
        let auth = Arc::new(remote_core::Auth::with_store(
            &r,
            http,
            Some(state.store.clone()),
        ));
        if let Err(e) = auth.refresh().await {
            tracing::warn!(error = %format!("{e:#}"), "control plane keys not fetched yet; will retry on first token");
        }
        let public = if hosted {
            remote_core::hosted_core_router(
                api::router_with_runtime(state.clone(), runtime.clone(), &[]),
                config.web_dir.clone(),
                auth,
                core.info.clone(),
            )
        } else {
            remote_core::public_router(
                api::core_router(state.clone(), runtime.clone(), &[]),
                auth,
                core.info.clone(),
            )
        };
        remote_tasks.push(core.clone().spawn_heartbeats(
            state.store.clone(),
            native.as_ref().map(|n| n.places.clone()),
        ));
        // Quark Cloud checks Projects' custom secrets and passes those at the
        // edge on to the Quark Cluster.
        project_secrets::set_cloud(core.clone());
        // Clean up secrets of Projects deleted before deletion
        // removed their secrets. Runs a minute after start, and
        // only here, where a Quark Cloud is configured.
        if let Some(t) = orphan_secrets::spawn(state.clone(), project_secrets::cloud()) {
            remote_tasks.push(t);
        }
        if let Some(c) = &cloud {
            match cloud_credentials::serve(c.clone()).await {
                Ok(t) => remote_tasks.push(t),
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "no AWS credentials for Projects' workers")
                }
            }
        }
        remote_tasks.push(
            core.clone()
                .spawn_github(Arc::new(secrets::default_store())),
        );
        remote_tasks.push(push::spawn(state.clone(), core.clone()));
        remote_tasks.push(core.clone().spawn_org_agents(
            state.accounts.clone(),
            quark_harness::consents::path(&state.layout.home),
        ));
        if let Some(s) = &agent_sidecar {
            remote_tasks.push(s.clone().spawn(native.as_ref().map(|n| n.places.clone())));
        }
        if hosted {
            hosted_core_app = Some(public);
        } else {
            let home = config.home.clone();
            remote_tasks.push(tokio::spawn(async move {
                if let Err(e) = remote_core::serve_public(r.public_listen, public, async move {
                    shutdown_signal(home).await
                })
                .await
                {
                    tracing::error!(error = %format!("{e:#}"), "core API stopped");
                }
            }));
        }
    }
    let build_loopback_api = if config.remote.is_some() {
        api::core_router
    } else {
        api::router_with_runtime
    };
    let mut loopback_app =
        build_loopback_api(state.clone(), runtime.clone(), &config.allow_origins);
    if let Some(n) = &native {
        loopback_app = loopback_app.nest(native::WORKER_PREFIX, n.worker_router());
    }
    // Workers on worker hosts reach this API through their relay, not the
    // credentials port on this machine's loopback.
    if let Some(c) = &cloud {
        loopback_app = loopback_app.nest(cloud_credentials::PREFIX, c.clone().router());
    }
    if let Some(routes) = coordinator_routes {
        loopback_app = loopback_app.nest(coordinator_http::PREFIX, routes);
    }
    loopback_app = loopback_app.nest(
        internal::PREFIX,
        internal::router(state.clone(), runtime.clone()),
    );
    let loopback_app = guard::apply_loopback_guard(loopback_app, config.allow_origins.clone());
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("binding {}", config.listen))?;
    tracing::info!(addr = %listener.local_addr()?, db = %db_path.display(), "quarkd listening");
    // Bind the hosted listener too, before deciding what the previous
    // run ended as: a second quarkd that fails to bind (port in use,
    // a refused setting) must leave the running one's marker, clean
    // and stop-result files and notice untouched.
    let hosted_listener = match config.hosted_listen {
        Some(hosted_addr) => Some(
            TcpListener::bind(hosted_addr)
                .await
                .with_context(|| format!("binding hosted listener {hosted_addr}"))?,
        ),
        None => None,
    };
    if let Some(l) = &hosted_listener {
        tracing::info!(
            addr = %l.local_addr()?,
            web_dir = ?config.web_dir,
            "quarkd hosted listener ready"
        );
    }
    startup_notice::begin(&config.home, env!("CARGO_PKG_VERSION"));

    if let Some(hosted_listener) = hosted_listener {
        let activity = runtime.activity.clone();
        let hosted_app = match hosted_core_app {
            Some(app) => app,
            None => config.hosted_auth.apply(
                guard::hosted_router(
                    api::router_with_runtime(state.clone(), runtime, &[]),
                    config.web_dir.clone(),
                ),
                pairing,
                Some(state.store.clone()),
            ),
        };
        let hosted_app = guard::count_writes(hosted_app, activity);
        let (tx, mut rx_loopback) = tokio::sync::watch::channel(false);
        let mut rx_hosted = tx.subscribe();
        let sig = tokio::spawn({
            let home = config.home.clone();
            async move {
                shutdown_signal(home).await;
                let _ = tx.send(true);
            }
        });
        let (r1, r2) = tokio::join!(
            axum::serve(listener, loopback_app).with_graceful_shutdown(async move {
                let _ = rx_loopback.changed().await;
            }),
            axum::serve(hosted_listener, hosted_app).with_graceful_shutdown(async move {
                let _ = rx_hosted.changed().await;
            }),
        );
        sig.abort();
        r1?;
        r2?;
    } else {
        axum::serve(listener, loopback_app)
            .with_graceful_shutdown(shutdown_signal(config.home.clone()))
            .await?;
    }
    for t in remote_tasks {
        t.abort();
    }
    projector_task.abort();
    outbox_task.abort();
    prompts_task.abort();
    if let Some(t) = recovery_task {
        t.abort();
    }
    if let Some(t) = switch_task {
        t.abort();
    }
    usage_task.abort();
    audit_flush_task.abort();
    decision_beads_task.abort();
    task_issues_task.abort();
    issue_poller_task.abort();
    memory_triage_task.abort();
    memory_curator_task.abort();
    if let Some(t) = triggers_task {
        t.abort();
    }
    if let Some(t) = coordinator_task {
        t.abort();
    }
    if let Some(t) = fleet_check_task {
        t.abort();
    }
    if let Some(t) = pr_discovery_task {
        t.abort();
    }
    pr_task.abort();
    if let Some(t) = review_loop_task {
        t.abort();
    }
    housekeeping_task.abort();
    if let Some(t) = sweep_task {
        t.abort();
    }
    if let Some(t) = clone_sync_task {
        t.abort();
    }
    quota_task.abort();
    removals_task.abort();
    cross_links_task.abort();
    if let Some(t) = dispatch_task {
        t.abort();
    }
    if let Some(n) = native {
        n.stop();
    }
    if let Some(w) = worker_hosts {
        w.stop();
    }
    if let Some(t) = telemetry {
        t.stop();
    }
    if let Some(t) = pools_task {
        t.abort();
    }
    // The tmux server keeps running; the next start reattaches.
    sessions.detach_all();
    Ok(())
}

async fn shutdown_signal(home: PathBuf) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
    tracing::info!("shutting down");
    startup_notice::mark_clean(&home);
}

/// The process-wide telemetry client for tests, at `usage`, recording into a
/// home kept for the whole test run (tests share the one global client).
#[cfg(test)]
pub(crate) fn test_telemetry() -> quark_telemetry::Telemetry {
    static HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let home = HOME.get_or_init(|| tempfile::tempdir().unwrap().keep());
    quark_telemetry::init(
        home,
        quark_telemetry::Config {
            key: None,
            host: quark_telemetry::DEFAULT_HOST.into(),
            ceiling: None,
            lib: "quarkd".into(),
            version: "test".into(),
        },
        quark_systems::TelemetryLevel::Usage,
    )
    .unwrap()
}

/// Set `home`, its `workers` and `logs` trees, and database files in it
/// to 0700, removing group and other access only. Files keep the owner's
/// run bit (`mode & 0700`), so a runnable script stays runnable; a
/// symlink is never followed or changed -- it may point outside the
/// home, or back to an ancestor. Existing installs are tightened on
/// every start.
#[cfg(unix)]
fn tighten_home(home: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    // Resolve the home itself once: a person may keep `~/.quark` on
    // another disk through a link, and that real folder still needs
    // tightening. Links *inside* the resolved home are still never
    // followed or changed.
    let Ok(home) = std::fs::canonicalize(home) else {
        return;
    };
    let _ = std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700));
    for sub in ["workers", "logs"] {
        let root = home.join(sub);
        if !root.is_dir() {
            continue;
        }
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            // A link pushed by mistake must not be followed here either.
            if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    // Never follow or change a link: it may point outside
                    // the home, or back to an ancestor.
                    if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
                        continue;
                    }
                    let path = entry.path();
                    if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                        stack.push(path);
                    } else {
                        tighten_file(&path);
                    }
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(home) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
                continue;
            }
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_file())
                && path
                    .extension()
                    .is_some_and(|e| e == "db" || e == "db-wal" || e == "db-shm")
            {
                tighten_file(&path);
            }
        }
    }
}

/// Remove group and other access from `path` (a regular file only),
/// keeping the owner's bits -- including the run bit.
#[cfg(unix)]
fn tighten_file(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if m.file_type().is_file() {
            let _ = std::fs::set_permissions(
                path,
                std::fs::Permissions::from_mode(m.permissions().mode() & 0o700),
            );
        }
    }
}

#[cfg(not(unix))]
fn tighten_home(_home: &std::path::Path) {}

#[cfg(all(test, unix))]
mod tighten_home_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn tightening_skips_symlinks_outside_the_home() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let script = outside.path().join("run.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let workers = home.path().join("workers");
        std::fs::create_dir_all(&workers).unwrap();
        std::os::unix::fs::symlink(outside.path(), workers.join("escape")).unwrap();
        let real = workers.join("gen");
        std::fs::create_dir_all(&real).unwrap();
        let brief = real.join("brief.md");
        std::fs::write(&brief, "hi").unwrap();
        tighten_home(home.path());
        assert_eq!(
            std::fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o755,
            "a link into the home must not change the target"
        );
        assert_eq!(
            std::fs::metadata(&brief).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn tightening_follows_the_home_link_once_to_its_real_folder() {
        let real = tempfile::tempdir().unwrap();
        let link = tempfile::tempdir().unwrap();
        let workers = real.path().join("workers");
        std::fs::create_dir_all(&workers).unwrap();
        let brief = workers.join("brief.md");
        std::fs::write(&brief, "hi").unwrap();
        std::fs::set_permissions(&brief, std::fs::Permissions::from_mode(0o644)).unwrap();
        let via_link = link.path().join(".quark");
        std::os::unix::fs::symlink(real.path(), &via_link).unwrap();
        tighten_home(&via_link);
        assert_eq!(
            std::fs::metadata(&brief).unwrap().permissions().mode() & 0o777,
            0o600,
            "the real folder behind the home link is tightened"
        );
        assert_eq!(
            std::fs::metadata(real.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn tightening_keeps_the_owner_run_bit_and_ends_on_a_link_loop() {
        let home = tempfile::tempdir().unwrap();
        let workers = home.path().join("workers");
        let gen = workers.join("gen");
        std::fs::create_dir_all(&gen).unwrap();
        let run = gen.join("run.sh");
        std::fs::write(&run, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A loop back to an ancestor: following it would never end.
        std::os::unix::fs::symlink(&workers, gen.join("loop")).unwrap();
        tighten_home(home.path());
        assert_eq!(
            std::fs::metadata(&run).unwrap().permissions().mode() & 0o777,
            0o700,
            "a runnable file keeps its run bit and loses group/other"
        );
    }
}

/// Records a rebase Quark pushed, in the store, before the push.
struct StoreRebasedRecorder(Arc<Store>);

#[async_trait::async_trait]
impl quark_verify::RebasedRecorder for StoreRebasedRecorder {
    async fn record(
        &self,
        pull_request: &str,
        from_sha: &str,
        to_sha: &str,
    ) -> quark_core::Result<()> {
        let store = self.0.clone();
        let (url, from, to) = (
            pull_request.to_string(),
            from_sha.to_string(),
            to_sha.to_string(),
        );
        tokio::task::spawn_blocking(move || store.record_pr_rebase(&url, &from, &to))
            .await
            .map_err(|e| quark_core::CoreError::Backend(e.to_string()))?
            .map_err(|e| quark_core::CoreError::Backend(e.to_string()))
    }
}
