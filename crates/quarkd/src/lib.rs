//! `quarkd`: the Quark local control plane.
//!
//! Serves the `/v1` REST API and typed event stream on localhost, projects
//! engine state into SQLite, and reaches engine workspaces only through a
//! [`engine::EngineAdapter`].

pub mod account_change;
pub mod accounts;
pub mod activity;
pub mod api;
pub mod artifacts;
pub mod backup;
pub mod beads;
pub mod chat;
pub mod classifier;
pub mod clear;
pub mod clone_sync;
pub mod comment_threads;
pub mod compaction;
pub mod compat;
pub mod config;
pub mod coordinator_agy;
pub mod coordinator_commands;
pub mod coordinator_hands;
pub mod coordinator_http;
pub mod coordinator_prompt;
pub mod credentials;
pub mod crew_dispatch;
pub mod diagnose;
pub mod dispatch;
pub mod dispatch_defaults;
pub mod dispatch_test;
pub mod engine;
pub mod failover;
pub mod firstmate;
pub mod fleet_check;
pub mod forge;
pub mod gates;
pub mod harness;
pub mod home_format;
pub mod host_sources;
pub mod hosts;
pub mod housekeeping;
pub mod memory;
pub mod metrics;
pub mod native;
pub mod native_coordinator;
pub mod native_dispatch;
pub mod native_triggers;
pub mod native_worktrees;
pub mod nudge;
pub mod outbox;
pub mod overview;
pub mod pr_center;
pub mod pr_conflicts;
pub mod project_repo;
pub mod project_sources;
pub mod projector;
pub mod provision;
pub mod recovery;
pub mod remote_core;
pub mod remote_nodes;
pub mod sandbox;
pub mod secrets;
pub mod sessions;
pub mod settings;
pub mod setup;
pub mod side_chats;
pub mod spend;
pub mod status;
pub mod store;
pub mod switch;
pub mod task_brief;
pub mod transcripts;
pub mod triage;
pub mod update;
pub mod update_install;
pub mod usage;
pub mod worker_hosts;
pub mod worktree;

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

/// Opens the store, builds the engine adapter, starts the projector and
/// serves the API until shutdown.
pub async fn serve(config: Config, engine: EngineKind) -> anyhow::Result<()> {
    if !config.listen.ip().is_loopback() {
        anyhow::bail!(
            "refusing to listen on non-loopback address {}; Local mode serves localhost only",
            config.listen
        );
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
    // A core keeps secrets in its data plane's Secrets Manager path; chosen
    // before anything reads one.
    if let Some(r) = &config.remote {
        r.check()?;
        secrets::use_secrets_manager(secrets::SecretsManager::new(
            &r.region,
            &r.data_plane,
            r.kms_key.clone(),
        ))
        .map_err(|e| anyhow::anyhow!(e))?;
    }
    native_worktrees::use_home(&config.home);
    std::fs::create_dir_all(config.home.join("logs"))
        .with_context(|| format!("creating {}", config.home.display()))?;
    let db_path = config.db_path();
    let store =
        Arc::new(Store::open(&db_path).with_context(|| format!("opening {}", db_path.display()))?);
    // Account and Project credentials, kept in the Keychain. The one-for-
    // every-host items earlier builds read move to their owners first.
    let credentials = Arc::new(credentials::Credentials::new(
        store.clone(),
        Arc::new(crate::secrets::default_store()),
    ));
    if cfg!(target_os = "macos") {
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
    // Library pages load from their own loopback origin.
    sandbox::start(store.clone()).await;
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
            let d =
                engine::native_dispatch_engine::NativeDispatch::open(parts, n.supervisor.clone())
                    .await
                    .context("starting native dispatch")?;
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
                nodes: match (&config.remote, &core) {
                    (Some(r), Some((c, _))) => Some(worker_hosts::NodeWiring {
                        issuer: c.issuer().clone(),
                        data_plane: r.data_plane.clone(),
                        region: r.region.clone(),
                        listen: r.node_listen,
                        address: r.node_address.clone(),
                    }),
                    _ => None,
                },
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
    let engine: Arc<dyn EngineAdapter> = match (&native, &dispatch) {
        (Some(n), Some(d)) => Arc::new(
            engine::native::NativeEngine::new(Arc::new(events.clone()), n.supervisor.clone())
                .with_dispatch(d.clone())
                .with_project_setup(Arc::new(engine::native_project::ProjectSetup::new(
                    sessions.clone(),
                    layout.clone(),
                    format!("http://{}", config.listen),
                ))),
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
    .with_credentials(credentials.clone());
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
                    .with_compactor(compactor.clone()),
            ),
            hands: Arc::new(
                coordinator_hands::EngineHands::new(store.clone(), engine.clone())
                    .with_channels(triggers.clone())
                    .with_side_chats(side_chats.clone()),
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
                    Arc::new(beads::WorkerMemory::new(
                        std::env::var_os("QUARK_BD").map(Into::into),
                        layout.home.clone(),
                    )),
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
    };
    let decision_beads_task = api::spawn_decision_beads(state.clone());
    let task_issues_task = api::spawn_task_issues(state.clone());
    let memory_triage_task = api::spawn_memory_triage(state.clone());
    let mut remote_tasks = Vec::new();
    if let (Some(r), Some((core, http))) = (config.remote.clone(), core.clone()) {
        let auth = Arc::new(remote_core::Auth::new(&r, http));
        if let Err(e) = auth.refresh().await {
            tracing::warn!(error = %format!("{e:#}"), "control plane keys not fetched yet; will retry on first token");
        }
        let public =
            remote_core::public_router(api::router(state.clone()), auth, core.info.clone());
        remote_tasks.push(core.clone().spawn_heartbeats());
        remote_tasks.push(
            core.clone()
                .spawn_github(Arc::new(secrets::default_store())),
        );
        remote_tasks.push(tokio::spawn(async move {
            if let Err(e) =
                remote_core::serve_public(r.public_listen, public, shutdown_signal()).await
            {
                tracing::error!(error = %format!("{e:#}"), "core API stopped");
            }
        }));
    }
    let mut app = api::router(state);
    if let Some(n) = &native {
        app = app.nest(native::WORKER_PREFIX, n.worker_router());
    }
    if let Some(routes) = coordinator_routes {
        app = app.nest(coordinator_http::PREFIX, routes);
    }
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("binding {}", config.listen))?;
    tracing::info!(addr = %listener.local_addr()?, db = %db_path.display(), "quarkd listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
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
    decision_beads_task.abort();
    task_issues_task.abort();
    memory_triage_task.abort();
    if let Some(t) = triggers_task {
        t.abort();
    }
    if let Some(t) = coordinator_task {
        t.abort();
    }
    if let Some(t) = fleet_check_task {
        t.abort();
    }
    pr_task.abort();
    housekeeping_task.abort();
    if let Some(t) = sweep_task {
        t.abort();
    }
    if let Some(t) = clone_sync_task {
        t.abort();
    }
    quota_task.abort();
    removals_task.abort();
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

async fn shutdown_signal() {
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
}
