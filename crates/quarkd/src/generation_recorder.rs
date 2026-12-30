//! Records worker generations from the supervisor's event log.
//!
//! `SupervisorEvent::Launched` (kind `supervisor.launched`) is the
//! one place every worker generation passes through — spawn,
//! relaunch, wake and recovery alike. This tail writes one
//! `agent_generations` row per launch, looked up by the opaque
//! `start_id` the launch carried (recorded by the caller before
//! the launch), or from the task's own attribution for a spawn,
//! Quark for a recovery, and not known otherwise. No personal
//! data goes to the log: only the random id is in it.
//!
//! The tail remembers how far it has read (the
//! `agent_generation_cursor` row), writing the position after a
//! launch and every 1000 events, so a restart resumes where it
//! left off: a launch during a restart is recorded once, and
//! launches before the cursor was first set get no row — they
//! are "not known", not back-filled with today's owner.
//! Launches at or before the log's head when this process
//! first started are catch-up: they fill nothing from today.
//! Held launches and recorded starts are cleaned up on a
//! timer, apart from the event count. A failed record is
//! retried with a growing wait and the position does not
//! move past it; a launch for a Project that is not in the
//! store is skipped with a log line. The stream is
//! re-subscribed with a wait when it fails or ends.

use std::sync::Arc;
use std::time::Duration;

use quark_core::{EventLog, Seq};
use quark_supervisor::SupervisorEvent;

use crate::store::Store;

/// Tails the event log and records a generation per worker launch.
/// Runs for the life of the daemon.
pub fn spawn(store: Arc<Store>, log: Arc<dyn EventLog>) -> tokio::task::JoinHandle<()> {
    spawn_with_cleanup_interval(store, log, Duration::from_secs(3600))
}

pub fn spawn_with_cleanup_interval(
    store: Arc<Store>,
    log: Arc<dyn EventLog>,
    cleanup_interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // The log's head at this process's first start, taken
        // once: launches at or before it are catch-up (this
        // process did not see them live), so they fill nothing
        // from today. Re-subscribes reuse it.
        let mut catchup_head: Option<u64> = None;
        loop {
            if catchup_head.is_none() {
                match log.head().await {
                    Ok(head) => catchup_head = Some(head.0),
                    Err(e) => {
                        tracing::warn!(error = %e, "generation recorder could not read the log head; retrying");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                }
            }
            if let Err(e) = run(
                store.clone(),
                log.clone(),
                catchup_head.unwrap(),
                cleanup_interval,
            )
            .await
            {
                tracing::warn!(error = %e, "generation recorder stopped; retrying");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    })
}

async fn run(
    store: Arc<Store>,
    log: Arc<dyn EventLog>,
    catchup_head: u64,
    cleanup_interval: Duration,
) -> Result<(), String> {
    let after = initial_cursor(&store, &log).await?;
    let mut sub = log.subscribe(after).await.map_err(|e| e.to_string())?;
    let mut since_cursor = 0u64;
    let mut cleanup = tokio::time::interval(cleanup_interval);
    cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    cleanup.tick().await;
    loop {
        tokio::select! {
            _ = cleanup.tick() => {
                if let Err(e) = blocking(&store, |s| s.expire_pending_agent_generations()).await {
                    tracing::warn!(error = %e, "generation recorder clean-up failed");
                }
                continue;
            }
            ev = sub.next() => {
                let Some(ev) = ev else { break };
                let Ok(ev) = ev else { continue };
                let seq = ev.seq;
                since_cursor += 1;
                if ev.kind.0 == "supervisor.launched" {
                    if let Ok(SupervisorEvent::Launched {
                        generation,
                        cause,
                        start_id,
                        harness,
                        model,
                        ..
                    }) = ev.decode::<SupervisorEvent>()
                    {
                        if let Some(task) = ev.task {
                            let project = ev.project.to_string();
                            let started_at = ev
                                .ts
                                .format(&time::format_description::well_known::Rfc3339)
                                .map_err(|e| e.to_string())?;
                            let cause = match cause {
                                quark_supervisor::Cause::Spawn => quark_systems::GenerationCause::Spawn,
                                quark_supervisor::Cause::Relaunch => {
                                    quark_systems::GenerationCause::Relaunch
                                }
                                quark_supervisor::Cause::Recover => {
                                    quark_systems::GenerationCause::Recover
                                }
                                quark_supervisor::Cause::Wake => {
                                    quark_systems::GenerationCause::Wake
                                }
                            };
                            record_launch(
                                &store,
                                &project,
                                &task.to_string(),
                                generation,
                                cause,
                                start_id,
                                &started_at,
                                harness,
                                model,
                                seq.0 <= catchup_head,
                            )
                            .await;
                        }
                    }
                    advance(&store, seq).await;
                    since_cursor = 0;
                } else if since_cursor >= 1000 {
                    advance(&store, seq).await;
                    since_cursor = 0;
                }
            }
        }
    }
    Ok(())
}

/// Records one launch, retrying with a growing wait. A launch
/// for a Project that is not in the store is skipped with a
/// log line.
#[allow(clippy::too_many_arguments)]
async fn record_launch(
    store: &Arc<Store>,
    project: &str,
    engine_id: &str,
    generation: String,
    cause: quark_systems::GenerationCause,
    start_id: Option<String>,
    started_at: &str,
    harness: String,
    model: Option<String>,
    catchup: bool,
) {
    let (warn_project, warn_engine, warn_generation) =
        (project.to_owned(), engine_id.to_owned(), generation.clone());
    let mut wait = Duration::from_millis(100);
    loop {
        let still_there = blocking(store, {
            let project = project.to_owned();
            move |s| s.get_project(&project).map(|_| ())
        })
        .await;
        match still_there {
            Ok(()) => {}
            Err(crate::store::StoreError::NotFound) => {
                tracing::warn!(%project, %engine_id, %generation, "skipping a generation for a Project not in the store");
                return;
            }
            Err(_) => {
                tokio::time::sleep(wait).await;
                wait = (wait * 4).min(Duration::from_secs(30));
                continue;
            }
        }
        let store = store.clone();
        let (project, engine_id, generation, started_at, start_id) = (
            project.to_owned(),
            engine_id.to_owned(),
            generation.clone(),
            started_at.to_owned(),
            start_id.clone(),
        );
        let (harness, model) = (harness.clone(), model.clone());
        let outcome = blocking(&store, move |s| {
            s.record_worker_generation(
                &project,
                &engine_id,
                &generation,
                cause,
                start_id.as_deref(),
                &started_at,
                Some(&harness),
                model.as_deref(),
                catchup,
            )
        })
        .await;
        if outcome.is_ok() {
            return;
        }
        tracing::warn!(
            %warn_project,
            %warn_engine,
            %warn_generation,
            ?cause,
            "recording a worker generation failed; retrying"
        );
        tokio::time::sleep(wait).await;
        wait = (wait * 4).min(Duration::from_secs(30));
    }
}

/// Where to start reading: the stored cursor, or — the first run
/// after the update — the log's head, so only launches from now
/// on get a row. Stale held launches are cleaned up on every
/// start, before reading.
async fn initial_cursor(store: &Arc<Store>, log: &Arc<dyn EventLog>) -> Result<Seq, String> {
    // Stale held launches are cleaned up on every start, not
    // only the first.
    let _ = blocking(store, |s| s.expire_pending_agent_generations()).await;
    let cursor = blocking(store, |s| s.generation_cursor())
        .await
        .map_err(|e| e.to_string())?;
    if let Some(seq) = cursor {
        return Ok(Seq(seq));
    }
    let head = log.head().await.map_err(|e| e.to_string())?;
    let head_seq = head.0;
    blocking(store, move |s| {
        s.expire_pending_agent_generations()?;
        s.set_generation_cursor(head_seq)
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(head)
}

async fn advance(store: &Arc<Store>, seq: Seq) {
    let seq = seq.0;
    let _ = blocking(store, move |s| s.set_generation_cursor(seq)).await;
}

async fn blocking<T, F>(store: &Arc<Store>, f: F) -> Result<T, crate::store::StoreError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> Result<T, crate::store::StoreError> + Send + 'static,
{
    let store = store.clone();
    tokio::task::spawn_blocking(move || f(&store))
        .await
        .map_err(|e| crate::store::StoreError::Invalid(e.to_string()))?
}

/// Records a start by Quark itself (a short ref naming why) for
/// a launch about to happen, returning its id. `None` when the
/// record failed: the launch proceeds and reads as not known.
pub async fn note_quark_start(
    store: Arc<Store>,
    project_id: String,
    engine_id: String,
    r#ref: &'static str,
    cause: quark_systems::GenerationCause,
) -> Option<String> {
    match blocking(&store, move |s| {
        s.record_generation_start_by_actor(
            &project_id,
            &engine_id,
            cause,
            crate::store::attribution::GenerationActor::Quark(r#ref),
        )
    })
    .await
    {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(error = %e, "recording a Quark generation start failed");
            None
        }
    }
}

/// Records a coordinator generation, retrying a failed write
/// with a growing wait and telling in the log if it still
/// fails. Never fails the start that already happened.
#[allow(clippy::too_many_arguments)]
pub async fn record_coordinator(
    store: Arc<Store>,
    project_id: String,
    cause: quark_systems::GenerationCause,
    start_id: Option<String>,
    first_start: bool,
    quark_starter: bool,
    harness: Option<String>,
    model: Option<String>,
) {
    let mut wait = Duration::from_millis(100);
    for _ in 0..3 {
        let store = store.clone();
        let pid = project_id.clone();
        let start_id = start_id.clone();
        let (harness, model) = (harness.clone(), model.clone());
        let outcome = blocking(&store, move |s| {
            s.record_coordinator_generation(
                &pid,
                cause,
                start_id.as_deref(),
                first_start,
                quark_starter,
                harness.as_deref(),
                model.as_deref(),
            )
        })
        .await;
        if outcome.is_ok() {
            return;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 4).min(Duration::from_secs(30));
    }
    tracing::warn!(
        %project_id,
        ?cause,
        "recording a coordinator generation failed after retries"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_core::{HostId, NewEvent, ProjectId, TaskId};
    use quark_eventlog::SqliteEventLog;
    use quark_supervisor::{Cause, SupervisorEvent};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    fn launched_event_for(project: &str, generation: &str) -> NewEvent {
        let ev = SupervisorEvent::Launched {
            generation: generation.into(),
            session: quark_core::session::SessionId("s1".into()),
            backend: "tmux".into(),
            cause: Cause::Spawn,
            dir: PathBuf::from("/tmp"),
            harness: "claude".into(),
            model: None,
            effort: None,
            agent_session: None,
            token_hash: None,
            process_only: None,
            process_only_setting: None,
            process_only_fallback: None,
            start_id: None,
        };
        NewEvent::typed(
            HostId::from("local"),
            ProjectId::new(project),
            Some(TaskId::from("eng_1")),
            ev.kind().as_str(),
            &ev,
        )
        .unwrap()
    }

    async fn until(mut f: impl FnMut() -> bool) {
        for _ in 0..100 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out");
    }

    #[tokio::test]
    async fn first_run_skips_old_launches_and_a_later_launch_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let log: Arc<dyn EventLog> =
            Arc::new(SqliteEventLog::open(dir.path().join("events.db")).unwrap());
        let s = Store::open_in_memory().unwrap();
        let project = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        // A launch recorded before the recorder ever ran: no row.
        log.append(launched_event_for(&project.id, "old"))
            .await
            .unwrap();
        s.record_task_start(
            &project.id,
            "eng_1",
            crate::store::attribution::StarterInput::Coordinator,
            &crate::store::attribution::AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_1".into(),
            title: "Do it".into(),
            kind: None,
            state: quark_systems::TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            terminal: None,
            worktree: None,
            worktree_at: None,
            agent_session: None,
            session_ended: false,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(
            &project.id,
            &crate::engine::FleetSnapshot { tasks: vec![task] },
        )
        .unwrap();
        let store = Arc::new(s);
        spawn(store.clone(), log.clone());
        until(|| store.generation_cursor().unwrap() == Some(1)).await;
        assert!(store
            .list_agent_generations(&project.id, 10, None, None)
            .unwrap()
            .is_empty());
        // A launch after the first run is recorded.
        log.append(launched_event_for(&project.id, "new"))
            .await
            .unwrap();
        until(|| {
            store
                .list_agent_generations(&project.id, 10, None, None)
                .unwrap()
                .len()
                == 1
        })
        .await;
        let gens = store
            .list_agent_generations(&project.id, 10, None, None)
            .unwrap();
        assert_eq!(gens[0].generation, "new");
    }

    #[tokio::test]
    async fn a_launch_while_the_recorder_is_stopped_is_written_once_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let log: Arc<dyn EventLog> =
            Arc::new(SqliteEventLog::open(dir.path().join("events.db")).unwrap());
        let s = Store::open_in_memory().unwrap();
        let project = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        s.record_task_start(
            &project.id,
            "eng_1",
            crate::store::attribution::StarterInput::Coordinator,
            &crate::store::attribution::AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_1".into(),
            title: "Do it".into(),
            kind: None,
            state: quark_systems::TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            terminal: None,
            worktree: None,
            worktree_at: None,
            agent_session: None,
            session_ended: false,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(
            &project.id,
            &crate::engine::FleetSnapshot { tasks: vec![task] },
        )
        .unwrap();
        let person = crate::person::Person::from_oidc(
            "https://id.example".into(),
            "usr_secret".into(),
            Some("Ada".into()),
            None,
        )
        .unwrap();
        let start_id = s
            .record_generation_start_by_person(
                &project.id,
                "eng_1",
                quark_systems::GenerationCause::Relaunch,
                Some(&person),
                true,
            )
            .unwrap();
        let ev = SupervisorEvent::Launched {
            generation: "g1".into(),
            session: quark_core::session::SessionId("s1".into()),
            backend: "tmux".into(),
            cause: Cause::Relaunch,
            dir: PathBuf::from("/tmp"),
            harness: "claude".into(),
            model: None,
            effort: None,
            agent_session: None,
            token_hash: None,
            process_only: None,
            process_only_setting: None,
            process_only_fallback: None,
            start_id: Some(start_id.clone()),
        };
        let seq = log
            .append(
                NewEvent::typed(
                    HostId::from("local"),
                    ProjectId::new(&project.id),
                    Some(TaskId::from("eng_1")),
                    ev.kind().as_str(),
                    &ev,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let store = Arc::new(s);
        // The recorder had already run before it stopped.
        store.set_generation_cursor(0).unwrap();
        let first = spawn(store.clone(), log.clone());
        until(|| {
            store
                .list_agent_generations(&project.id, 10, None, None)
                .unwrap()
                .len()
                == 1
        })
        .await;
        let gens = store
            .list_agent_generations(&project.id, 10, None, None)
            .unwrap();
        assert_eq!(
            gens[0]
                .started_by
                .clone()
                .unwrap()
                .person
                .unwrap()
                .name
                .as_deref(),
            Some("Ada")
        );
        for event in log.read(quark_core::Seq::ZERO, 100).await.unwrap() {
            let payload = serde_json::to_string(&event.payload).unwrap();
            assert!(!payload.contains("Ada"), "{payload}");
            assert!(!payload.contains("usr_secret"), "{payload}");
            assert!(!payload.contains("https://id.example"), "{payload}");
            assert!(payload.contains(&start_id), "{payload}");
        }
        // Stop the first recorder, then a later launch arrives.
        first.abort();
        let ev2 = SupervisorEvent::Launched {
            generation: "g2".into(),
            session: quark_core::session::SessionId("s2".into()),
            backend: "tmux".into(),
            cause: Cause::Spawn,
            dir: PathBuf::from("/tmp"),
            harness: "claude".into(),
            model: None,
            effort: None,
            agent_session: None,
            token_hash: None,
            process_only: None,
            process_only_setting: None,
            process_only_fallback: None,
            start_id: None,
        };
        log.append(
            NewEvent::typed(
                HostId::from("local"),
                ProjectId::new(&project.id),
                Some(TaskId::from("eng_1")),
                ev2.kind().as_str(),
                &ev2,
            )
            .unwrap(),
        )
        .await
        .unwrap();
        // Restart resuming from before the first launch: the
        // first launch still has one row, the later one is
        // written once.
        store.set_generation_cursor(seq.0 - 1).unwrap();
        let _second = spawn(store.clone(), log.clone());
        until(|| {
            store
                .list_agent_generations(&project.id, 10, None, None)
                .unwrap()
                .len()
                == 2
        })
        .await;
        let gens = store
            .list_agent_generations(&project.id, 10, None, None)
            .unwrap();
        assert_eq!(gens.iter().filter(|g| g.generation == "g1").count(), 1);
        assert_eq!(gens.iter().filter(|g| g.generation == "g2").count(), 1);
    }

    #[tokio::test]
    async fn a_launch_seen_before_the_recorder_started_fills_nothing_from_today() {
        let dir = tempfile::tempdir().unwrap();
        let log: Arc<dyn EventLog> =
            Arc::new(SqliteEventLog::open(dir.path().join("events.db")).unwrap());
        let s = Store::open_in_memory().unwrap();
        let project = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        let ada = crate::person::Person::from_oidc(
            "https://id.example".into(),
            "usr_ada".into(),
            Some("Ada".into()),
            None,
        )
        .unwrap();
        let owner =
            crate::store::ProjectOwner::without_github("https://id.example", "usr_ada", "Ada");
        s.set_project_owner_by(&project.id, &owner, Some(&ada))
            .unwrap();
        s.record_task_start(
            &project.id,
            "eng_1",
            crate::store::attribution::StarterInput::Coordinator,
            &crate::store::attribution::AccountableInput::NotKnown,
            None,
        )
        .unwrap();
        let task = crate::engine::EngineTask {
            id: "eng_1".into(),
            title: "Do it".into(),
            kind: None,
            state: quark_systems::TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            terminal: None,
            worktree: None,
            worktree_at: None,
            agent_session: None,
            session_ended: false,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(
            &project.id,
            &crate::engine::FleetSnapshot { tasks: vec![task] },
        )
        .unwrap();
        // The launch is in the log before this process starts,
        // but the cursor resumes from before it.
        log.append(launched_event_for(&project.id, "old"))
            .await
            .unwrap();
        let store = Arc::new(s);
        store.set_generation_cursor(0).unwrap();
        let _handle = spawn(store.clone(), log.clone());
        until(|| {
            store
                .list_agent_generations(&project.id, 10, None, None)
                .unwrap()
                .len()
                == 1
        })
        .await;
        let gens = store
            .list_agent_generations(&project.id, 10, None, None)
            .unwrap();
        assert_eq!(
            gens[0].accountable.as_ref().map(|a| a.source),
            Some(quark_systems::AccountableSource::NotKnown)
        );
    }

    #[tokio::test]
    async fn the_timer_cleans_up_held_launches_between_events() {
        let dir = tempfile::tempdir().unwrap();
        let log: Arc<dyn EventLog> =
            Arc::new(SqliteEventLog::open(dir.path().join("events.db")).unwrap());
        let s = Store::open_in_memory().unwrap();
        let project = s
            .create_project(quark_systems::CreateProject {
                name: "p".into(),
                ..Default::default()
            })
            .unwrap();
        // A task row without a start: a launch for it is held.
        let task = crate::engine::EngineTask {
            id: "eng_held".into(),
            title: "Do it".into(),
            kind: None,
            state: quark_systems::TaskState::Running,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: None,
            pull_request_urls: Vec::new(),
            terminal: None,
            worktree: None,
            worktree_at: None,
            agent_session: None,
            session_ended: false,
            host: None,
            unhealthy: None,
            unanswered_since: None,
            steer_working_since: None,
            parked_at: None,
            process_only: quark_systems::ProcessOnly::unknown(),
            started_at: None,
            no_sign_of_life_since: None,
            warnings: Vec::new(),
        };
        s.apply_snapshot(
            &project.id,
            &crate::engine::FleetSnapshot { tasks: vec![task] },
        )
        .unwrap();
        let store = Arc::new(s);
        let _handle =
            spawn_with_cleanup_interval(store.clone(), log.clone(), Duration::from_millis(50));
        until(|| store.generation_cursor().unwrap() == Some(0)).await;
        // Hold a launch stamped in the past, after the recorder
        // started; only the timer (not the event count) can
        // resolve it.
        store
            .record_worker_generation(
                &project.id,
                "eng_held",
                "held1",
                quark_systems::GenerationCause::Spawn,
                None,
                "2026-01-01T00:00:00Z",
                Some("claude"),
                None,
                false,
            )
            .unwrap();
        // A live launch for the same task arrives in between.
        // It is held too, but it is less than a day old, so
        // the timer leaves it held; only the stale one is
        // resolved.
        let ev = SupervisorEvent::Launched {
            generation: "live".into(),
            session: quark_core::session::SessionId("s1".into()),
            backend: "tmux".into(),
            cause: Cause::Spawn,
            dir: PathBuf::from("/tmp"),
            harness: "claude".into(),
            model: None,
            effort: None,
            agent_session: None,
            token_hash: None,
            process_only: None,
            process_only_setting: None,
            process_only_fallback: None,
            start_id: None,
        };
        log.append(
            NewEvent::typed(
                HostId::from("local"),
                ProjectId::new(&project.id),
                Some(TaskId::from("eng_held")),
                ev.kind().as_str(),
                &ev,
            )
            .unwrap(),
        )
        .await
        .unwrap();
        until(|| {
            store
                .list_agent_generations(&project.id, 10, None, None)
                .unwrap()
                .len()
                == 1
        })
        .await;
        let gens = store
            .list_agent_generations(&project.id, 10, None, None)
            .unwrap();
        assert_eq!(gens[0].generation, "held1");
        // The live launch is still held: no row for it yet.
        assert_eq!(gens.len(), 1);
    }
}
