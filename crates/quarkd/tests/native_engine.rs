//! The native engine through the adapter seam, with no firstmate: a real
//! supervisor on real pseudo-terminals and git worktrees, a shell script
//! standing in for the agent.

#[path = "../../quark-supervisor/tests/common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::{eventually, received, Env};
use quark_core::fake::MemoryHosts;
use quark_core::host::{Capacity, Health, Host, HostRegistry, Platform, RuntimeKind};
use quark_core::{ProjectId, TaskId};
use quark_dispatch::classify::{Answer, Classification};
use quark_dispatch::{FixedQuota, Given, ProviderFamilies, Settings};
use quark_harness::ManifestRegistry;
use quark_sessions::pty::PtySupervisor;
use quark_systems::{
    AgentConfig, CreateProject, DeliveryPolicy, DispatchStatus, EventType, ProjectStatus,
    SwitchKind, SwitchState, TaskKind, TaskState, TerminalChunkKind, TerminalOutput,
    TranscriptEntry, TranscriptRole,
};
use quark_transcript::SessionRoots;
use quarkd::accounts::{Accounts, StubQuota};
use quarkd::chat::RecordingInput;
use quarkd::engine::native::NativeEngine;
use quarkd::engine::native_dispatch_engine::{DispatchParts, NativeDispatch};
use quarkd::engine::native_project::{ProjectSetup, WINDOW_PREFIX};
use quarkd::engine::{
    EngineAdapter, EngineError, NewTask, ReviewRequest, ReviewStage, ReviewerChoice, SourceRepo,
    StartOutcome, TaskControl, WorkspacePlan, WorkspaceRef,
};
use quarkd::harness::HarnessRegistry;
use quarkd::projector::Projector;
use quarkd::provision::Layout;
use quarkd::recovery::CoordinatorRecovery;
use quarkd::sessions::{pty, Sessions};
use quarkd::store::{Store, TranscriptSource};
use quarkd::switch::Switches;

/// Every worktree has a conversation, so a worker parks and resumes.
struct Logged;

impl quark_supervisor::Conversations for Logged {
    fn exists(
        &self,
        _: &quark_core::harness::HarnessManifest,
        _: &std::path::Path,
        _: &std::collections::BTreeMap<String, String>,
        _: Option<std::time::SystemTime>,
    ) -> bool {
        true
    }
}

/// Wait until `text` is on the worker's screen and a pass has
/// taken note of the changed screen, so the quiet clock is
/// settled before the caller sets it back. Waiting only for
/// the message file races the terminal: output that lands on
/// the screen after the backdate restarts the clock on the
/// next pass.
///
/// This promises only the FIRST delivery: if `text` was already
/// on the screen from an earlier message, it returns at once
/// without waiting for a new one. Callers that deliver the
/// same text again (a second fleet-check nudge in one session)
/// must use [`on_screen_nth`] instead.
async fn on_screen(sup: &Arc<quark_supervisor::Supervisor>, p: &ProjectId, t: &TaskId, text: &str) {
    eventually("on screen", async || {
        sup.screen(p, t)
            .await
            .map(|screen| screen.contains(text))
            .unwrap_or(false)
    })
    .await;
    sup.tick().await.unwrap();
}

/// Wait until the `expected`-th delivery of a fleet-check
/// message has been received, and a copy of its text is on the
/// screen, then a pass has taken note of the changed screen.
/// The count comes from what the worker received, so it only
/// reaches `expected` for the new delivery — but the text on
/// the screen can still be the earlier copy: this does not
/// promise the new delivery has landed on the screen. Callers
/// are safe because they set the clock back afterwards and
/// then call `check_at` without a pass, or use `parks_after`.
async fn on_screen_nth(
    sup: &Arc<quark_supervisor::Supervisor>,
    p: &ProjectId,
    t: &TaskId,
    env: &Env,
    task: &str,
    generation: &str,
    expected: usize,
) {
    eventually("on screen (nth)", async || {
        received(env, task, generation)
            .iter()
            .filter(|l| l.contains("fleet check"))
            .count()
            >= expected
            && sup
                .screen(p, t)
                .await
                .map(|screen| screen.contains("Quark's fleet check:"))
                .unwrap_or(false)
    })
    .await;
    sup.tick().await.unwrap();
}

/// Answer the steers of `generation` with `message` through the
/// recorder, then take a pass. A delivery's mark is taken after
/// typing, so a status-file line the fast fake agent writes
/// before the mark is held: the fleet will not take it for a
/// reaction to the message until a later line arrives. A report
/// through another transport is such a line, and answers the
/// steer by sequence alone. Tests that then park (or assert a
/// closed round) settle the steer this way instead of trusting
/// the agent's one line.
async fn answer_with(
    sup: &Arc<quark_supervisor::Supervisor>,
    t: &TaskId,
    generation: &quark_supervisor::Generation,
    message: quark_core::WorkerMessage,
) {
    use quark_core::WorkerProtocol;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: generation.id.clone(),
            via: quark_core::worker::Transport::Hook,
            message,
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
}

/// Set the quiet clock back and take one pass, reporting
/// whether the worker is parked. Parking waits call this on
/// every pass instead of setting the clock back once: a late
/// screen change (the rest of a nudge, the echo of its Enter
/// key) that lands between passes restarts the clock on that
/// pass, and only a fresh backdate lets the next pass park.
async fn parks_after(
    sup: &Arc<quark_supervisor::Supervisor>,
    p: &ProjectId,
    t: &TaskId,
    ago: std::time::Duration,
) -> bool {
    sup.backdate_watch_activity(p, t, ago);
    sup.tick().await.unwrap();
    sup.task(p, t).unwrap().1.parked_since().is_some()
}

fn ws(env: &Env) -> WorkspaceRef {
    WorkspaceRef {
        project_id: "p".into(),
        root: env.dir.path().to_path_buf(),
    }
}

async fn state(engine: &NativeEngine, ws: &WorkspaceRef, task: &str) -> TaskState {
    engine.supervisor().tick().await.unwrap();
    engine
        .snapshot(ws)
        .await
        .unwrap()
        .tasks
        .into_iter()
        .find(|t| t.id == task)
        .map_or(TaskState::Unknown, |t| t.state)
}

#[tokio::test]
async fn reads_steers_answers_and_controls_natively() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);

    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.clone().unwrap();
    let snap = engine.snapshot(&ws).await.unwrap();
    let t = &snap.tasks[0];
    assert_eq!((t.id.as_str(), t.state), ("t1", TaskState::Running));
    assert_eq!(t.title, "task t1");
    assert_eq!(t.harness.as_deref(), Some("fake"));
    assert_eq!(t.worktree, w.worktree.as_ref().map(|w| w.path.clone()));
    assert_eq!(
        engine.spawn(&ws, "t1").await.unwrap().unwrap().generation,
        g.id
    );
    let brief = engine.brief(&ws, "t1").await.unwrap().unwrap();
    assert_eq!(brief.text, Some(w.assignment.brief.clone()));
    assert!(brief.launch.is_some(), "the generation's launch brief");

    // A question becomes a hold with the worker's wording.
    engine
        .send_message(&ws, "t1", "ask now", None)
        .await
        .unwrap();
    eventually("a decision", async || {
        state(&engine, &ws, "t1").await == TaskState::NeedsDecision
    })
    .await;
    let holds = engine.holds(&ws).await.unwrap();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].id, "t1:k1");
    let tail = engine.status_tail(&ws, "t1", 0).await.unwrap();
    let last = tail.entries.last().unwrap();
    assert_eq!(last.kind, "needs-decision");
    assert_eq!(last.decision_key.as_deref(), Some("k1"));
    assert_eq!(holds[0].question, last.note);
    // A tail resumes after what it returned.
    let again = engine
        .status_tail(&ws, "t1", tail.next_offset)
        .await
        .unwrap();
    assert!(again.entries.is_empty());

    engine
        .answer(&ws, "t1:k1", "left", "matt", None)
        .await
        .unwrap();
    assert!(engine.holds(&ws).await.unwrap().is_empty());
    eventually("the answer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Answer to [k1]: left")
    })
    .await;

    // Relaunch replaces the worker in the same worktree.
    engine
        .control(
            &ws,
            "t1",
            &TaskControl::Relaunch {
                harness: None,
                model: None,
                effort: None,
                note: "Carry on.".into(),
                account_env: Vec::new(),
                start_id: None,
            },
        )
        .await
        .unwrap();
    let g2 = engine.spawn(&ws, "t1").await.unwrap().unwrap();
    assert_ne!(g2.generation, g.id);

    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(
        t.pull_request_url.as_deref(),
        Some("https://github.com/o/r/pull/7")
    );

    engine
        .control(&ws, "t1", &TaskControl::Cancel)
        .await
        .unwrap();
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(t.state, TaskState::Cancelled);
    assert!(t.worktree.is_some(), "cancel keeps the worktree");
}

#[tokio::test]
async fn a_relaunch_hands_an_unanswered_message_to_the_new_worker() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    engine
        .send_message(&ws, "t1", "fix the empty cart", None)
        .await
        .unwrap();
    eventually("the message to reach the first worker", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("fix the empty cart"))
    })
    .await;

    engine
        .control(
            &ws,
            "t1",
            &TaskControl::Relaunch {
                harness: None,
                model: None,
                effort: None,
                note: "Carry on.".into(),
                account_env: Vec::new(),
                start_id: None,
            },
        )
        .await
        .unwrap();
    let g2 = engine.spawn(&ws, "t1").await.unwrap().unwrap();
    assert_ne!(g2.generation, g.id);
    eventually("the hand-over to reach the new worker", async || {
        let lines = received(&env, "t1", &g2.generation);
        lines.iter().any(|l| l.contains("fix the empty cart"))
            && lines.iter().any(|l| l.contains("Check the state first"))
    })
    .await;
    // Delivered to the new generation, still unanswered until it reports.
    let messages = engine.messages(&ws, "t1").await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].status,
        quark_systems::TaskMessageStatus::Delivered
    );
    // A report from the new worker answers the handed-over message.
    engine
        .send_message(&ws, "t1", "finish", None)
        .await
        .unwrap();
    eventually("the new worker to answer", async || {
        sup.tick().await.unwrap();
        engine.messages(&ws, "t1").await.is_ok_and(|m| {
            m.iter()
                .all(|x| x.status == quark_systems::TaskMessageStatus::Answered)
        })
    })
    .await;
}

/// A worker that asked, then reported itself blocked, still has its
/// question answered: the hold closes and is not asked again.
#[tokio::test]
async fn an_answer_after_the_worker_blocked_closes_the_hold() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    engine
        .send_message(&ws, "t1", "ask now", None)
        .await
        .unwrap();
    eventually("a decision", async || {
        state(&engine, &ws, "t1").await == TaskState::NeedsDecision
    })
    .await;
    engine.send_message(&ws, "t1", "block", None).await.unwrap();
    eventually("blocked", async || {
        state(&engine, &ws, "t1").await == TaskState::Blocked
    })
    .await;
    assert_eq!(engine.holds(&ws).await.unwrap().len(), 1);

    engine
        .answer(&ws, "t1:k1", "left", "matt", None)
        .await
        .unwrap();
    assert!(engine.holds(&ws).await.unwrap().is_empty());
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Blocked);
    assert!(engine
        .answer(&ws, "t1:k1", "again", "matt", None)
        .await
        .is_err());
    eventually("the answer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Answer to [k1]: left")
    })
    .await;
}

#[tokio::test]
async fn unknown_tasks_and_unserved_operations_are_refused() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup);
    let ws = ws(&env);
    assert!(engine.snapshot(&ws).await.unwrap().tasks.is_empty());
    assert!(engine.send_message(&ws, "nope", "hi", None).await.is_err());
    assert!(engine.answer(&ws, "nope:k", "x", "m", None).await.is_err());
    assert!(engine
        .answer(&ws, "no-colon", "x", "m", None)
        .await
        .is_err());
    assert!(engine
        .merge_pull_request(&ws, "t", "https://github.com/o/r/pull/1", None)
        .await
        .is_err());
    // Built without dispatch, it starts nothing.
    let task = NewTask {
        title: "t".into(),
        brief: "b".into(),
        repo: None,
        agent: None,
        rule: None,
        skill: None,
    };
    assert!(engine.start_task(&ws, &task).await.is_err());
    assert!(engine
        .resolve_description(&ws, "b")
        .await
        .unwrap()
        .is_none());
    // Without Project setup, creating a Project is refused.
    let source = SourceRepo {
        name: "repo".into(),
        url: env.repo.display().to_string(),
    };
    assert!(engine
        .add_source(&ws.root, &source, DeliveryPolicy::Gated)
        .await
        .is_err());
    assert!(engine
        .coordinator_terminals(&ws.root)
        .await
        .unwrap()
        .is_empty());
}

const RULES: &str = r#"{"classifier":{"provider":"system1"},
  "rules":[{"when":"anything","use":{"harness":"fake","effort":"low","pricing":"budget"}}],
  "default":{"harness":"fake"}}"#;

fn one_worker_host() -> Host {
    Host {
        id: "h".into(),
        name: "h".into(),
        runtime: RuntimeKind::Local,
        platform: Platform {
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        capacity: Capacity {
            cpus: 4,
            memory_bytes: 8 << 30,
            disk_bytes: 0,
            max_workers: 1,
        },
        health: Health::Healthy,
        projects: Vec::new(),
        tasks: Vec::new(),
    }
}

#[tokio::test]
async fn starts_tasks_through_native_dispatch() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let hosts = Arc::new(MemoryHosts::default());
    hosts.register(one_worker_host()).await.unwrap();
    let answer = Classification::Answered {
        answer: Answer {
            choice: "rule_1".into(),
            confidence: 0.9,
            probabilities: Default::default(),
            model: Some("jev-1".into()),
            latency_ms: None,
            input_tokens: None,
            output_tokens: None,
        },
    };
    let dispatch = NativeDispatch::open(
        DispatchParts {
            log: env.log(),
            host: "h".into(),
            hosts,
            classifier: Arc::new(Given(answer)),
            quota: Arc::new(FixedQuota(Some(Default::default()))),
            families: ProviderFamilies::builtin(),
            settings: Settings::default(),
            pool: None,
            hold: None,
            pressure: None,
        },
        sup.clone(),
    )
    .await
    .unwrap();
    let engine = NativeEngine::new(env.log(), sup.clone()).with_dispatch(dispatch.clone());
    // The Project workspace, with its one repo under repos/.
    let root = env.dir.path().join("ws");
    std::fs::create_dir_all(root.join("repos")).unwrap();
    std::os::unix::fs::symlink(&env.repo, root.join("repos/app")).unwrap();
    let ws = WorkspaceRef {
        project_id: "p".into(),
        root: root.clone(),
    };

    // The rules land in the workspace; rules that do not parse are refused.
    assert!(matches!(
        engine.set_crew_dispatch(&ws, "{").await,
        Err(EngineError::Invalid(_))
    ));
    engine.set_crew_dispatch(&ws, RULES).await.unwrap();
    assert!(root.join("config/crew-dispatch.json").is_file());
    let described = engine
        .resolve_description(&ws, "Rename a variable.")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(described.status, DispatchStatus::Clear);
    assert_eq!(described.profile.unwrap().harness, "fake");

    // The rules pick the agent and the worker starts in its own worktree.
    let fix = NewTask {
        title: "Fix the parser".into(),
        brief: "It drops trailing commas.".into(),
        repo: None,
        agent: None,
        rule: None,
        skill: None,
    };
    let s = engine.start_task(&ws, &fix).await.unwrap();
    assert_eq!(s.task_id, "fix-the-parser");
    assert!(
        matches!(&s.outcome, StartOutcome::Started { harness, effort, .. }
            if harness == "fake" && effort.as_deref() == Some("low")),
        "{s:?}"
    );
    let (_, w) = sup.task(&"p".into(), &"fix-the-parser".into()).unwrap();
    let wt = w.worktree.clone().unwrap();
    assert_ne!(wt.path, env.repo);
    assert_eq!(wt.branch, "quark/fix-the-parser");
    let r = engine
        .resolve_dispatch(&ws, "fix-the-parser", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.status, DispatchStatus::Clear);
    assert_eq!(r.rule.unwrap().id, "rule_1");
    assert_eq!(r.classifier_model.as_deref(), Some("jev-1"));
    assert_eq!(r.profile.unwrap().harness, "fake");

    // The host takes one worker: the next task waits for it, and shows as
    // queued.
    let s2 = engine.start_task(&ws, &fix).await.unwrap();
    assert_eq!(s2.task_id, "fix-the-parser-2");
    let StartOutcome::Waiting { reason } = &s2.outcome else {
        panic!("{s2:?}");
    };
    assert!(reason.contains("is full"), "{reason}");
    let snap = engine.snapshot(&ws).await.unwrap();
    let queued = snap
        .tasks
        .iter()
        .find(|t| t.id == "fix-the-parser-2")
        .unwrap();
    assert_eq!(queued.state, TaskState::Queued);
    assert_eq!(queued.title, "Fix the parser");

    // Only a skill Quark ships.
    let unknown = NewTask {
        skill: Some("fly".into()),
        ..fix.clone()
    };
    let refused = engine.start_task(&ws, &unknown).await.unwrap_err();
    assert!(refused.to_string().contains("create-verification"));

    // A pool with no accounts escalates; the coordinator's pick goes on.
    let pooled = NewTask {
        title: "Write docs".into(),
        brief: "Document the parser.".into(),
        repo: Some("app".into()),
        agent: Some(AgentConfig {
            harness: "fake".into(),
            model: None,
            effort: None,
            pool: Some("team".into()),
        }),
        rule: None,
        skill: None,
    };
    let s3 = engine.start_task(&ws, &pooled).await.unwrap();
    assert!(
        matches!(&s3.outcome, StartOutcome::Escalated { reason } if reason.contains("team")),
        "{s3:?}"
    );
    let pick = AgentConfig {
        harness: "fake".into(),
        model: None,
        effort: Some("high".into()),
        pool: None,
    };
    let s3 = engine
        .choose_profile(&ws, "write-docs", &pick)
        .await
        .unwrap();
    assert!(
        matches!(&s3.outcome, StartOutcome::Waiting { .. }),
        "{s3:?}"
    );
    let r = engine
        .resolve_dispatch(&ws, "write-docs", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.status, DispatchStatus::NotConsulted);
    assert!(engine.choose_profile(&ws, "nope", &pick).await.is_err());

    // Paused, a free host takes nothing, and the waiting tasks say why.
    use quark_systems::QueueControls;
    let paused = QueueControls {
        paused: true,
        max_workers: None,
        ..QueueControls::default()
    };
    assert!(engine.set_queue(None, paused).await.unwrap());
    let q = engine.queue(Some("p")).await.unwrap().unwrap();
    assert!(q.paused && q.projects.is_empty());
    assert_eq!((q.backlog.len(), q.backlog[71].waiting), (72, 2));

    // When the first task ends, the oldest waiting one takes the host.
    engine
        .control(&ws, "fix-the-parser", &TaskControl::Cancel)
        .await
        .unwrap();
    dispatch.place().await.unwrap();
    assert!(sup.task(&"p".into(), &"fix-the-parser-2".into()).is_none());
    let snap = engine.snapshot(&ws).await.unwrap();
    let waits = snap.tasks.iter().find(|t| t.id == "fix-the-parser-2");
    assert_eq!(
        waits.unwrap().state_note.as_deref(),
        Some("Dispatch is paused")
    );
    // A machine limit survives a pause and a resume that do not
    // mention it, and an explicit null clears it.
    assert!(engine
        .set_queue(
            None,
            QueueControls {
                machine_max_workers: Some(Some(2)),
                ..QueueControls::default()
            },
        )
        .await
        .unwrap());
    assert_eq!(
        engine
            .queue(None)
            .await
            .unwrap()
            .unwrap()
            .machine_max_workers,
        Some(2)
    );
    assert!(engine
        .set_queue(
            None,
            QueueControls {
                paused: true,
                ..QueueControls::default()
            },
        )
        .await
        .unwrap());
    assert_eq!(
        engine
            .queue(None)
            .await
            .unwrap()
            .unwrap()
            .machine_max_workers,
        Some(2)
    );
    assert!(engine
        .set_queue(
            None,
            QueueControls {
                machine_max_workers: Some(None),
                ..QueueControls::default()
            },
        )
        .await
        .unwrap());
    assert_eq!(
        engine
            .queue(None)
            .await
            .unwrap()
            .unwrap()
            .machine_max_workers,
        None
    );

    let resumed = QueueControls::default();
    assert!(engine.set_queue(None, resumed).await.unwrap());
    assert!(sup.task(&"p".into(), &"fix-the-parser-2".into()).is_some());
    assert!(sup.task(&"p".into(), &"write-docs".into()).is_none());
    assert!(engine
        .start_task(
            &ws,
            &NewTask {
                repo: Some("other".into()),
                ..fix
            }
        )
        .await
        .is_err());
}

#[tokio::test]
async fn a_reviewer_reads_the_pull_requests_branch_and_leaves_nothing_behind() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let hosts = Arc::new(MemoryHosts::default());
    hosts
        .register(Host {
            capacity: Capacity {
                max_workers: 4,
                ..one_worker_host().capacity
            },
            ..one_worker_host()
        })
        .await
        .unwrap();
    let dispatch = NativeDispatch::open(
        DispatchParts {
            log: env.log(),
            host: "h".into(),
            hosts,
            classifier: Arc::new(Given(Classification::Failed {
                reason: "never asked".into(),
            })),
            quota: Arc::new(FixedQuota(Some(Default::default()))),
            families: ProviderFamilies::builtin(),
            settings: Settings::default(),
            pool: None,
            hold: None,
            pressure: None,
        },
        sup.clone(),
    )
    .await
    .unwrap();
    let engine = NativeEngine::new(env.log(), sup.clone()).with_dispatch(dispatch);
    let ws = ws(&env);
    // The first agent that is not the author's has no account in its pool.
    engine
        .set_crew_dispatch(
            &ws,
            r#"{"rules":[],"default":[{"harness":"fake"},{"harness":"esc","pool":"none"},{"harness":"plain"}]}"#,
        )
        .await
        .unwrap();
    let p = ProjectId::from("p");
    sup.spawn(env.request("ship")).await.unwrap();
    common::git(&env.repo, &["branch", "feature"]);
    common::git(&env.repo, &["checkout", "-q", "feature"]);
    common::git(
        &env.repo,
        &["commit", "-q", "--allow-empty", "-m", "change"],
    );
    let head = sha(&env.repo, "feature");
    common::git(&env.repo, &["checkout", "-q", "main"]);

    let request = ReviewRequest {
        title: "Review PR #1".into(),
        brief: "Read the change.".into(),
        branch: "feature".into(),
        reviewer: ReviewerChoice::Any { cross_model: true },
    };
    let id = engine.start_review(&ws, "ship", &request).await.unwrap();
    assert_eq!(id, "review.ship.1");
    let (_, w) = sup.task(&p, &id.as_str().into()).unwrap();
    assert_eq!(w.assignment.harness, "plain");
    assert_eq!(sha(&w.worktree.unwrap().path, "HEAD"), head);
    let task =
        |snap: quarkd::engine::FleetSnapshot| snap.tasks.into_iter().find(|t| t.id == id).unwrap();
    let snap = engine.snapshot(&ws).await.unwrap();
    assert_eq!(task(snap).kind, Some(TaskKind::Review));
    assert!(matches!(
        engine.review(&ws, &id).await.unwrap(),
        ReviewStage::Running { harness: Some(h), .. } if h == "plain"
    ));

    // It names a pull request in passing, then reports.
    let status = w.current.unwrap().dir.join("status");
    let report = r#"{"tool":"review","summary":"One bug.","findings":[{"severity":"blocking","path":"a","line":2,"message":"Off by one."}]}"#;
    std::fs::write(
        &status,
        format!("working: reading https://github.com/o/r/pull/7\n{report}\n"),
    )
    .unwrap();
    let mut done = None;
    for _ in 0..100 {
        sup.tick().await.unwrap();
        if let ReviewStage::Done { review, .. } = engine.review(&ws, &id).await.unwrap() {
            done = Some(review);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let review = done.expect("a review");
    assert_eq!(review.findings[0].line, Some(2));
    engine.end_review(&ws, &id).await.unwrap();
    let t = task(engine.snapshot(&ws).await.unwrap());
    assert_eq!((t.state.is_finished(), t.pull_request_url), (true, None));
    assert!(t.terminal.is_none());

    // The next review ends one still running.
    let second = engine.start_review(&ws, "ship", &request).await.unwrap();
    let third = engine.start_review(&ws, "ship", &request).await.unwrap();
    assert_eq!(
        (second.as_str(), third.as_str()),
        ("review.ship.2", "review.ship.3")
    );
    assert!(matches!(
        engine.review(&ws, &second).await.unwrap(),
        ReviewStage::Failed(_)
    ));
    engine.end_review(&ws, &third).await.unwrap();
    assert!(engine.end_review(&ws, "ship").await.is_err());
    assert_eq!(state(&engine, &ws, "ship").await, TaskState::Running);
}

fn sha(dir: &std::path::Path, rev: &str) -> String {
    common::git(dir, &["rev-parse", rev]).trim().to_string()
}

/// A pull request no task owns (the coordinator opened it itself) merges
/// through the guarded merge from the workspace's checkout of its repo, and
/// the merge is recorded with no task, which wakes the coordinator.
#[tokio::test]
async fn a_pull_request_no_task_owns_merges_from_the_workspace_checkout() {
    use quark_verify::health::CheckRun;
    use quark_verify::{FakeForge, PullHead, PullState};

    let env = Env::new();
    let origin = env.dir.path().join("origin.git");
    common::git(
        env.dir.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    common::git(
        &env.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    common::git(&env.repo, &["checkout", "-q", "-b", "docs"]);
    std::fs::write(env.repo.join("NOTES"), "n\n").unwrap();
    common::git(&env.repo, &["add", "."]);
    common::git(&env.repo, &["commit", "-qm", "notes"]);
    common::git(&env.repo, &["push", "-q", "origin", "docs"]);
    common::git(&env.repo, &["checkout", "-q", "main"]);
    // The workspace's checkout of repo `r`.
    std::fs::create_dir_all(env.dir.path().join("repos")).unwrap();
    std::os::unix::fs::symlink(&env.repo, env.dir.path().join("repos/r")).unwrap();

    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let forge = Arc::new(FakeForge::new());
    let engine = NativeEngine::with_forge(env.log(), sup.clone(), forge.clone());
    let ws = ws(&env);
    let (main, head) = (sha(&env.repo, "main"), sha(&env.repo, "docs"));
    let green = || vec![CheckRun::new(1, "ci", "completed", Some("success"))];
    forge.set_tip("o/r", "main", &main);
    forge.set_checks(&main, green(), vec![]);
    forge.set_checks(&head, green(), vec![]);
    forge.set_behind(&main, &head, 0);
    forge.set_pull(
        "o/r",
        9,
        PullHead {
            sha: head.clone(),
            branch: "docs".into(),
            base: "main".into(),
            state: PullState::Open,
        },
    );

    engine
        .merge_untasked_pull_request(&ws, "https://github.com/o/r/pull/9", None)
        .await
        .unwrap();
    assert_eq!(forge.merges().len(), 1);
    let merged: Vec<_> = env
        .log()
        .read(quark_core::Seq::ZERO, 1000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.as_str() == quark_verify::kinds::MERGED)
        .collect();
    assert_eq!(merged.len(), 1);
    assert!(merged[0].task.is_none());
}

/// A task in review whose pull requests were all closed unmerged fails,
/// which wakes its coordinator; a finished task is left as it is.
#[tokio::test]
async fn a_task_whose_pull_requests_all_closed_fails() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    sup.spawn(env.request("t1")).await.unwrap();
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    let urls = vec!["https://github.com/o/r/pull/7".to_string()];
    engine.pull_requests_closed(&ws, "t1", &urls).await.unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Failed);
    // Again: a no-op.
    engine.pull_requests_closed(&ws, "t1", &urls).await.unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Failed);
}

/// A stray pull request that does not exist holds a task in review until
/// the merge of its real one is reported (quark#687); then the task is done.
#[tokio::test]
async fn a_stray_pull_request_does_not_keep_a_merged_task_open() {
    use quark_verify::{FakeForge, PullHead, PullState};

    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let forge = Arc::new(FakeForge::new());
    let engine = NativeEngine::with_forge(env.log(), sup.clone(), forge.clone());
    let ws = ws(&env);
    sup.spawn(env.request("t1")).await.unwrap();
    let stray = "https://github.com/o/r/pull/226";
    let (p, t) = (ProjectId::from(ws.project_id.as_str()), TaskId::from("t1"));
    assert!(sup.record_pull_request(&p, &t, stray).await.unwrap());
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    forge.set_pull(
        "o/r",
        7,
        PullHead {
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            branch: "quark/t1".into(),
            base: "main".into(),
            state: PullState::Merged,
        },
    );
    let url = "https://github.com/o/r/pull/7";
    // The stray cannot be read: it may exist, so the task waits.
    engine.pull_request_merged(&ws, "t1", url).await.unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::InReview);
    forge.set_no_pull("o/r", 226);
    engine.pull_request_merged(&ws, "t1", url).await.unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Done);
}

/// A cancelled task's pull request is not stranded: a person can still
/// merge it, and the merge lands the task (quark: "task ... is cancelled,
/// so its pull request is not merged").
#[tokio::test]
async fn a_cancelled_tasks_pull_request_still_merges_and_lands_it() {
    use quark_verify::health::CheckRun;
    use quark_verify::{FakeForge, PullHead, PullState};

    let env = Env::new();
    let origin = env.dir.path().join("origin.git");
    common::git(
        env.dir.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    common::git(
        &env.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let forge = Arc::new(FakeForge::new());
    let engine = NativeEngine::with_forge(env.log(), sup.clone(), forge.clone());
    let ws = ws(&env);

    sup.spawn(env.request("t1")).await.unwrap();
    engine
        .send_message(&ws, "t1", "commit", None)
        .await
        .unwrap();
    eventually("a commit", async || {
        sha(&env.repo, "quark/t1") != sha(&env.repo, "main")
    })
    .await;
    common::git(&env.repo, &["push", "-q", "origin", "quark/t1"]);
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    engine
        .control(&ws, "t1", &TaskControl::Cancel)
        .await
        .unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Cancelled);

    let url = "https://github.com/o/r/pull/7";
    let (main, head) = (sha(&env.repo, "main"), sha(&env.repo, "quark/t1"));
    let green = || vec![CheckRun::new(1, "ci", "completed", Some("success"))];
    forge.set_tip("o/r", "main", &main);
    forge.set_checks(&main, green(), vec![]);
    forge.set_checks(&head, green(), vec![]);
    forge.set_behind(&main, &head, 0);
    forge.set_pull(
        "o/r",
        7,
        PullHead {
            sha: head.clone(),
            branch: "quark/t1".into(),
            base: "main".into(),
            state: PullState::Open,
        },
    );

    engine
        .merge_pull_request(&ws, "t1", url, None)
        .await
        .unwrap();
    assert_eq!(forge.merges().len(), 1);
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Done);
}

#[tokio::test]
async fn merges_through_the_gates_and_the_guard_then_lands_the_task() {
    use quark_systems::GateState;
    use quark_verify::health::CheckRun;
    use quark_verify::{FakeForge, PullHead, PullState};

    let env = Env::new();
    let origin = env.dir.path().join("origin.git");
    common::git(
        env.dir.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    common::git(
        &env.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let forge = Arc::new(FakeForge::new());
    let engine = NativeEngine::with_forge(env.log(), sup.clone(), forge.clone());
    let ws = ws(&env);

    // Gates are quark.gates.v1, keyed by the repo's directory name.
    assert!(engine.set_gates(&ws, r#"{"schema":"x"}"#).await.is_err());
    let gates = r#"{"schema":"quark.gates.v1","repos":{"repo":{"checks":[{"name":"test","run":"test -f file.txt"}]}}}"#;
    engine.set_gates(&ws, gates).await.unwrap();
    assert!(engine.gate_evidence(&ws, "t1").await.unwrap().is_none());

    // The worker commits, pushes its branch and opens pull request 7.
    sup.spawn(env.request("t1")).await.unwrap();
    engine
        .send_message(&ws, "t1", "commit", None)
        .await
        .unwrap();
    eventually("a commit", async || {
        sha(&env.repo, "quark/t1") != sha(&env.repo, "main")
    })
    .await;
    common::git(&env.repo, &["push", "-q", "origin", "quark/t1"]);
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    let url = "https://github.com/o/r/pull/7";
    let (main, head) = (sha(&env.repo, "main"), sha(&env.repo, "quark/t1"));
    let green = || vec![CheckRun::new(1, "ci", "completed", Some("success"))];
    forge.set_tip("o/r", "main", &main);
    forge.set_checks(&main, green(), vec![]);
    forge.set_behind(&main, &head, 0);
    forge.set_pull(
        "o/r",
        7,
        PullHead {
            sha: head.clone(),
            branch: "quark/t1".into(),
            base: "main".into(),
            state: PullState::Open,
        },
    );

    // Only the pull request the task opened.
    let other = engine
        .merge_pull_request(&ws, "t1", "https://github.com/o/r/pull/8", None)
        .await;
    assert!(other.is_err());

    // A round of the review loop runs the gates on the head and nothing else.
    let round = |sha: &str| quarkd::engine::HeadToVerify {
        url: url.into(),
        repo: "o/r".into(),
        sha: sha.into(),
        branch: "quark/t1".into(),
        base: "main".into(),
    };
    let e = engine.verify_head(&ws, "t1", &round(&head)).await.unwrap();
    let e = e.expect("the repo declares gates");
    assert_eq!(
        (e.state, e.head_sha.as_deref()),
        (GateState::Passed, Some(head.as_str()))
    );
    assert_eq!(
        engine.gate_evidence(&ws, "t1").await.unwrap(),
        Some(e.clone())
    );
    let log = &e.gates[0].cases[0].artifacts[0].id;
    assert!(log.starts_with("round/logs/"), "{log}");
    assert!(engine.gate_artifact(&ws, "t1", log).unwrap().is_file());
    assert!(engine
        .verify_head(&ws, "t1", &round(&"0".repeat(40)))
        .await
        .is_err());
    assert!(forge.merges().is_empty());
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::InReview);

    // Its checks are still running: refused, but the gates ran and passed.
    forge.set_checks(
        &head,
        vec![CheckRun::new(1, "ci", "in_progress", None)],
        vec![],
    );
    let refused = engine.merge_pull_request(&ws, "t1", url, None).await;
    let message = refused.unwrap_err().to_string();
    assert!(message.contains("still running"), "{message}");
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::InReview);
    let e = engine.gate_evidence(&ws, "t1").await.unwrap().unwrap();
    assert_eq!(
        (e.state, e.head_sha.as_deref()),
        (GateState::Passed, Some(head.as_str()))
    );
    let artifact = e.gates[0].cases[0].artifacts[0].id.clone();
    assert!(engine
        .gate_artifact(&ws, "t1", &artifact)
        .unwrap()
        .is_file());
    assert!(engine.gate_artifact(&ws, "t1", "../evidence.json").is_err());
    assert!(engine.gate_artifact(&ws, "t1", "logs/other.log").is_err());

    // Green: it merges exactly the verified head and the task lands.
    forge.set_checks(&head, green(), vec![]);
    engine
        .merge_pull_request(&ws, "t1", url, None)
        .await
        .unwrap();
    let merged = vec![(
        "o/r".to_string(),
        7,
        head.clone(),
        quark_verify::MergeMethod::Squash,
    )];
    assert_eq!(forge.merges(), merged);
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Done);
    // Merging again is a no-op.
    engine
        .merge_pull_request(&ws, "t1", url, None)
        .await
        .unwrap();
    assert_eq!(forge.merges(), merged);

    engine
        .set_standing_approval(&ws, &["repo".to_string()], true)
        .await
        .unwrap();
    let approvals = engine.verify().standing_approvals(&ws).await.unwrap();
    assert_eq!(approvals.len(), 1);
    assert!(approvals[0].on);
}

/// Bead quark-m7v: main moved past a green pull request under standing
/// approval. The guarded merge rebases it, pushes the new head and refuses
/// for now; the PR center's own passes then merge that head once its checks
/// pass, with no person or coordinator asking again.
#[tokio::test]
async fn standing_approval_merges_a_rebased_head_once_its_checks_pass() {
    use quark_systems::{
        Check, CheckStatus, Mergeability, PullRequestState, ReviewDecision, UpdateProject,
    };
    use quark_verify::health::CheckRun;
    use quark_verify::{FakeForge, PullHead, PullState};
    use quarkd::forge::{ForgePr, StubForge};
    use quarkd::pr_center::PrCenter;

    let env = Env::new();
    let origin = env.dir.path().join("origin.git");
    common::git(
        env.dir.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    common::git(
        &env.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    // The guarded merge's forge, and the PR center's.
    let forge = Arc::new(FakeForge::new());
    let seen = Arc::new(StubForge::new());
    let engine = Arc::new(NativeEngine::with_forge(
        env.log(),
        sup.clone(),
        forge.clone(),
    ));

    // A Project with standing approval, its workspace the engine's.
    let store = Arc::new(Store::open_in_memory().unwrap());
    let project = store
        .create_project(CreateProject {
            name: "App".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_project_status(
            &project.id,
            ProjectStatus::Ready,
            None,
            Some(env.dir.path().to_str().unwrap()),
            None,
        )
        .unwrap();
    store
        .update_project(
            &project.id,
            UpdateProject {
                standing_approval: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let ws = WorkspaceRef {
        project_id: project.id.clone(),
        root: env.dir.path().to_path_buf(),
    };

    // The worker commits, pushes its branch and opens pull request 7.
    sup.spawn(quark_supervisor::SpawnRequest {
        project: ProjectId::new(project.id.clone()),
        ..env.request("t1")
    })
    .await
    .unwrap();
    engine
        .send_message(&ws, "t1", "commit", None)
        .await
        .unwrap();
    eventually("a commit", async || {
        sha(&env.repo, "quark/t1") != sha(&env.repo, "main")
    })
    .await;
    common::git(&env.repo, &["push", "-q", "origin", "quark/t1"]);
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    store
        .apply_snapshot(&project.id, &engine.snapshot(&ws).await.unwrap())
        .unwrap();
    let url = "https://github.com/o/r/pull/7";
    let old = sha(&env.repo, "quark/t1");

    // Main moves on, as it does when another pull request merges first.
    std::fs::write(env.repo.join("other.txt"), "x\n").unwrap();
    common::git(&env.repo, &["add", "other.txt"]);
    common::git(&env.repo, &["commit", "-qm", "other"]);
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    let main = sha(&env.repo, "main");
    let green = || vec![CheckRun::new(1, "ci", "completed", Some("success"))];
    let pull = |head: &str| PullHead {
        sha: head.into(),
        branch: "quark/t1".into(),
        base: "main".into(),
        state: PullState::Open,
    };
    forge.set_tip("o/r", "main", &main);
    forge.set_checks(&main, green(), vec![]);
    forge.set_checks(&old, green(), vec![]);
    forge.set_behind(&main, &old, 1);
    forge.set_pull("o/r", 7, pull(&old));
    let shown = |head: &str, check: CheckStatus| ForgePr {
        title: "task t1".into(),
        body: String::new(),
        comments: None,
        reactions: None,
        thread_resolved: None,
        default_branch: None,
        author: None,
        state: PullRequestState::Open,
        head_ref: Some("quark/t1".into()),
        base_ref: Some("main".into()),
        head_sha: Some(head.into()),
        mergeable: Mergeability::Mergeable,
        review_decision: ReviewDecision::None,
        additions: None,
        deletions: None,
        changed_files: None,
        opened_at: None,
        updated_at: None,
        merged_at: None,
        closed_at: None,
        checks: vec![Check {
            name: "ci".into(),
            status: check,
            conclusion: None,
            details_url: None,
            started_at: None,
            completed_at: None,
        }],
        reviews: vec![],
    };
    seen.set(url, shown(&old, CheckStatus::Success));

    // The PR center as the daemon runs it; each `refresh` is one timer pass.
    let center = PrCenter::new(store.clone(), engine.clone(), seen.clone());

    // Pass 1: green and mergeable, so it is tried. The head lacks main's
    // tip: it is rebased, pushed, and refused until its checks have run.
    center.refresh().await;
    let rebased = sha(&origin, "quark/t1");
    assert_ne!(rebased, old, "the rebased head was pushed");
    assert_eq!(
        common::git(&origin, &["merge-base", &main, &rebased]).trim(),
        main
    );
    assert!(forge.merges().is_empty());
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::InReview);

    // Pass 2: the forge shows the rebased head with its checks running.
    // Nothing is tried, and nothing has to remember to come back.
    forge.set_pull("o/r", 7, pull(&rebased));
    forge.set_checks(
        &rebased,
        vec![CheckRun::new(2, "ci", "in_progress", None)],
        vec![],
    );
    forge.set_behind(&main, &rebased, 0);
    seen.set(url, shown(&rebased, CheckStatus::Pending));
    let reads = forge.reads();
    center.refresh().await;
    assert_eq!(forge.reads(), reads, "no merge was tried");
    assert!(forge.merges().is_empty());

    // Pass 3: its checks passed. The same timer merges exactly that head
    // and the task lands.
    forge.set_checks(&rebased, green(), vec![]);
    seen.set(url, shown(&rebased, CheckStatus::Success));
    center.refresh().await;
    assert_eq!(
        forge.merges(),
        vec![(
            "o/r".to_string(),
            7,
            rebased,
            quark_verify::MergeMethod::Squash
        )]
    );
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Done);
}

#[tokio::test]
async fn a_merge_made_on_the_forge_lands_the_task_and_is_recorded() {
    use quark_core::Seq;
    use quark_verify::{FakeForge, PullHead, PullState};

    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let forge = Arc::new(FakeForge::new());
    let log = env.log();
    let engine = NativeEngine::with_forge(log.clone(), sup.clone(), forge.clone());
    let ws = ws(&env);
    sup.spawn(env.request("t1")).await.unwrap();
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    let url = "https://github.com/o/r/pull/7";
    let pull = |state| PullHead {
        sha: "abc".into(),
        branch: "quark/t1".into(),
        base: "main".into(),
        state,
    };
    let merges = async || {
        log.read(Seq::ZERO, 10_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind.as_str() == quark_verify::kinds::MERGED)
            .collect::<Vec<_>>()
    };

    // Not merged on the forge yet, or another pull request: nothing.
    forge.set_pull("o/r", 7, pull(PullState::Open));
    engine.pull_request_merged(&ws, "t1", url).await.unwrap();
    engine
        .pull_request_merged(&ws, "t1", "https://github.com/o/r/pull/8")
        .await
        .unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::InReview);
    assert!(merges().await.is_empty());

    // Someone merged it on GitHub: the task lands and the coordinator's
    // merge event is recorded, once.
    forge.set_pull("o/r", 7, pull(PullState::Merged));
    engine.pull_request_merged(&ws, "t1", url).await.unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Done);
    engine.pull_request_merged(&ws, "t1", url).await.unwrap();
    engine
        .merge_pull_request(&ws, "t1", url, None)
        .await
        .unwrap();
    let recorded = merges().await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].payload["pull_request"], url);
    assert_eq!(recorded[0].payload["outside"], true);
    assert!(forge.merges().is_empty());

    // A task the engine does not have is left alone.
    engine.pull_request_merged(&ws, "gone", url).await.unwrap();
}

#[tokio::test]
async fn a_red_main_becomes_a_hold_that_merge_anyway_overrides() {
    use quark_verify::health::CheckRun;
    use quark_verify::{FakeForge, PullHead, PullState};

    let env = Env::new();
    let origin = env.dir.path().join("origin.git");
    common::git(
        env.dir.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    common::git(
        &env.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let forge = Arc::new(FakeForge::new());
    let engine = NativeEngine::with_forge(env.log(), sup.clone(), forge.clone());
    let ws = ws(&env);

    sup.spawn(env.request("t1")).await.unwrap();
    engine
        .send_message(&ws, "t1", "commit", None)
        .await
        .unwrap();
    eventually("a commit", async || {
        sha(&env.repo, "quark/t1") != sha(&env.repo, "main")
    })
    .await;
    common::git(&env.repo, &["push", "-q", "origin", "quark/t1"]);
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    let url = "https://github.com/o/r/pull/7";
    let (main, head) = (sha(&env.repo, "main"), sha(&env.repo, "quark/t1"));
    forge.set_tip("o/r", "main", &main);
    forge.set_checks(
        &main,
        vec![CheckRun::new(1, "ci", "completed", Some("failure"))],
        vec![],
    );
    // Its own checks are absent: not red, but it does not fix main.
    forge.set_checks(&head, vec![], vec![]);
    forge.set_behind(&main, &head, 0);
    forge.set_pull(
        "o/r",
        7,
        PullHead {
            sha: head.clone(),
            branch: "quark/t1".into(),
            base: "main".into(),
            state: PullState::Open,
        },
    );

    let refused = engine.merge_pull_request(&ws, "t1", url, None).await;
    assert!(refused.unwrap_err().to_string().contains("main is red"));
    let holds = engine.holds(&ws).await.unwrap();
    let hold = holds
        .iter()
        .find(|h| h.id.starts_with("red-main:"))
        .expect("a red-main hold");
    assert!(hold.question.contains("Main is red"), "{}", hold.question);
    assert!(hold.task_id.is_none());

    // Only "merge anyway" overrides.
    assert!(engine
        .answer(&ws, &hold.id, "wait", "matt", None)
        .await
        .is_err());
    engine
        .answer(&ws, &hold.id, "Merge anyway", "matt", None)
        .await
        .unwrap();
    assert!(!engine
        .holds(&ws)
        .await
        .unwrap()
        .iter()
        .any(|h| h.id.starts_with("red-main:")));
    engine
        .merge_pull_request(&ws, "t1", url, None)
        .await
        .unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Done);
}

#[tokio::test]
async fn a_new_failure_after_an_override_files_a_new_hold_on_retry() {
    use quark_verify::health::CheckRun;
    use quark_verify::{FakeForge, PullHead, PullState, RefusalCause};

    let env = Env::new();
    let origin = env.dir.path().join("origin.git");
    common::git(
        env.dir.path(),
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    common::git(
        &env.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let forge = Arc::new(FakeForge::new());
    let engine = NativeEngine::with_forge(env.log(), sup.clone(), forge.clone());
    let ws = ws(&env);

    sup.spawn(env.request("t1")).await.unwrap();
    engine
        .send_message(&ws, "t1", "commit", None)
        .await
        .unwrap();
    eventually("a commit", async || {
        sha(&env.repo, "quark/t1") != sha(&env.repo, "main")
    })
    .await;
    common::git(&env.repo, &["push", "-q", "origin", "quark/t1"]);
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    let url = "https://github.com/o/r/pull/7";
    let (main, head) = (sha(&env.repo, "main"), sha(&env.repo, "quark/t1"));
    forge.set_tip("o/r", "main", &main);
    forge.set_checks(
        &main,
        vec![CheckRun::new(1, "ci", "completed", Some("failure"))],
        vec![],
    );
    forge.set_checks(&head, vec![], vec![]);
    forge.set_behind(&main, &head, 0);
    forge.set_pull(
        "o/r",
        7,
        PullHead {
            sha: head.clone(),
            branch: "quark/t1".into(),
            base: "main".into(),
            state: PullState::Open,
        },
    );
    let refused = engine.merge_pull_request(&ws, "t1", url, None).await;
    assert!(refused.unwrap_err().to_string().contains("main is red"));
    let first = engine
        .holds(&ws)
        .await
        .unwrap()
        .into_iter()
        .find(|h| h.id.starts_with("red-main:"))
        .expect("a red-main hold");
    engine
        .answer(&ws, &first.id, "Merge anyway", "matt", None)
        .await
        .unwrap();
    assert!(!engine
        .holds(&ws)
        .await
        .unwrap()
        .iter()
        .any(|h| h.id.starts_with("red-main:")));

    // A new failure appears on a newer main. Only the retry path
    // (holds) runs: it must file and list a new hold by itself.
    // Commit on main without checking it out (quark/t1 is checked
    // out in the worker's worktree): a tree commit on main's parent.
    let new_main = common::git(
        &env.repo,
        &[
            "commit-tree",
            "-p",
            &main,
            "-m",
            "fix",
            &format!("{main}^{{tree}}"),
        ],
    )
    .trim()
    .to_string();
    common::git(&env.repo, &["update-ref", "refs/heads/main", &new_main]);
    common::git(&env.repo, &["push", "-q", "origin", "main"]);
    forge.set_parent(&new_main, Some(&main));
    forge.set_checks(
        &new_main,
        vec![CheckRun::new(2, "lint", "completed", Some("failure"))],
        vec![],
    );
    forge.set_tip("o/r", "main", &new_main);
    forge.set_behind(&new_main, &head, 0);
    // The retry path asks only how the base stands; that read files
    // the new decision, and the hold then shows it.
    assert!(!engine.base_clear("p", "o/r", "main").await.unwrap());
    let second = engine
        .holds(&ws)
        .await
        .unwrap()
        .into_iter()
        .find(|h| h.id.starts_with("red-main:"))
        .expect("a new red-main hold");
    assert_ne!(second.id, first.id);
    engine
        .answer(&ws, &second.id, "Merge anyway", "matt", None)
        .await
        .unwrap();
    // The head is behind the new main, so it is rebased and waits;
    // the rebased head then merges.
    let rebased = match engine.merge_pull_request(&ws, "t1", url, None).await {
        Err(EngineError::MergeRefused {
            cause: RefusalCause::RebasedWaiting(head),
            ..
        }) => head,
        other => panic!("expected a rebase wait, got {other:?}"),
    };
    forge.set_pull(
        "o/r",
        7,
        PullHead {
            sha: rebased.clone(),
            branch: "quark/t1".into(),
            base: "main".into(),
            state: PullState::Open,
        },
    );
    forge.set_checks(
        &rebased,
        vec![CheckRun::new(3, "ci", "completed", Some("success"))],
        vec![],
    );
    forge.set_behind(&new_main, &rebased, 0);
    engine
        .merge_pull_request(&ws, "t1", url, None)
        .await
        .unwrap();
    assert_eq!(state(&engine, &ws, "t1").await, TaskState::Done);
}

fn tmux_installed() -> bool {
    std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Claude Code replaced by a script that logs each start, then waits.
fn fake_claude(dir: &Path) -> Arc<ManifestRegistry> {
    let script = dir.join("fake-claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"start $*\" | head -c 200 >> '{}'\necho >> '{0}'\nexec sleep 600\n",
            dir.join("starts").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut m = (**ManifestRegistry::builtin().get("claude-code").unwrap()).clone();
    m.launch.argv = vec![script.display().to_string()];
    Arc::new(ManifestRegistry::with([m]))
}

async fn starts(dir: &Path, want: usize) -> Vec<String> {
    for _ in 0..100 {
        let text = std::fs::read_to_string(dir.join("starts")).unwrap_or_default();
        let lines: Vec<String> = text
            .lines()
            .filter(|l| l.starts_with("start"))
            .map(str::to_string)
            .collect();
        if lines.len() >= want {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the coordinator did not start {want} times");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creates_a_project_and_recovers_its_coordinator_with_no_firstmate() {
    if !tmux_installed() {
        eprintln!("tmux is not installed; skipping");
        return;
    }
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let dir = env.dir.path();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new("tmux", dir.join("run"), store.clone()).unwrap();
    let server = sessions.server().unwrap().clone();
    let layout = Layout::new(dir.join("home"));
    let setup = ProjectSetup::new(sessions.clone(), layout.clone(), "http://127.0.0.1:1")
        .with_agent_home(dir.join("agent-home"))
        .with_manifests(fake_claude(dir))
        .with_roots(SessionRoots {
            claude: vec![dir.join("claude")],
            ..Default::default()
        });
    let engine = Arc::new(NativeEngine::new(env.log(), sup).with_project_setup(Arc::new(setup)));
    let agent = AgentConfig {
        harness: "claude-code".into(),
        model: None,
        effort: None,
        pool: None,
    };
    let project = store
        .create_project(CreateProject {
            name: "p".into(),
            agent_config: Some(agent.clone()),
            ..Default::default()
        })
        .unwrap();
    let command = layout.command_workspace();
    let source = SourceRepo {
        name: "repo".into(),
        url: env.repo.display().to_string(),
    };

    // Provisioning's steps, through the adapter.
    engine
        .add_source(&command, &source, DeliveryPolicy::Gated)
        .await
        .unwrap();
    let plan = WorkspacePlan {
        project_id: project.id.clone(),
        name: "p".into(),
        goal: None,
        sources: vec![source],
        root: layout.workspace(&project.id),
        user_memory: None,
    };
    let root = engine.seed_workspace(&command, &plan).await.unwrap();
    assert!(root.join("repos/repo/README").is_file());
    let ws = WorkspaceRef {
        project_id: project.id.clone(),
        root: root.clone(),
    };
    engine
        .start_coordinator(&command, &ws, &agent, &[], false)
        .await
        .unwrap();
    assert_eq!(starts(dir, 1).await.len(), 1);
    // Claude Code would otherwise open on its trust question.
    let state: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("agent-home/.claude.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        state["projects"][root.to_string_lossy().as_ref()]["hasTrustDialogAccepted"],
        true
    );
    let target = format!("quark:coordinator-{}", project.id);
    assert_eq!(
        engine.coordinator_terminals(&command).await.unwrap(),
        HashMap::from([(project.id.clone(), target.clone())])
    );
    store
        .set_project_status(
            &project.id,
            ProjectStatus::Ready,
            None,
            Some(&root.display().to_string()),
            None,
        )
        .unwrap();

    // Recovery leaves a running coordinator alone, and starts a lost one
    // again: fresh, since it never logged a conversation to resume.
    let accounts = Arc::new(Accounts::new(
        store.clone(),
        Arc::new(HarnessRegistry::builtin()),
        Arc::new(StubQuota::new()),
        engine.account_envs(),
    ));
    let recovery = CoordinatorRecovery::new(
        store.clone(),
        engine.clone(),
        accounts,
        sessions.clone(),
        command.clone(),
        layout.home.clone(),
    );
    recovery.pass().await;
    assert_eq!(starts(dir, 1).await.len(), 1);
    server.kill().await;
    recovery.pass().await;
    let all = starts(dir, 2).await;
    assert!(!all[1].contains("--continue"), "{}", all[1]);
    assert!(server
        .list_panes()
        .await
        .unwrap()
        .iter()
        .any(|p| p.target == target));

    // A ready Project with no coordinator record (one firstmate created) is
    // left alone by plain recovery, and gets a coordinator when adopting.
    let other = store
        .create_project(CreateProject {
            name: "q".into(),
            agent_config: Some(agent.clone()),
            ..Default::default()
        })
        .unwrap();
    let other_root = layout.workspace(&other.id);
    std::fs::create_dir_all(&other_root).unwrap();
    store
        .set_project_status(
            &other.id,
            ProjectStatus::Ready,
            None,
            Some(&other_root.display().to_string()),
            None,
        )
        .unwrap();
    recovery.pass().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(starts(dir, 2).await.len(), 2);
    let adopting = CoordinatorRecovery::new(
        store.clone(),
        engine.clone(),
        Arc::new(Accounts::new(
            store.clone(),
            Arc::new(HarnessRegistry::builtin()),
            Arc::new(StubQuota::new()),
            engine.account_envs(),
        )),
        sessions.clone(),
        command.clone(),
        layout.home.clone(),
    )
    .adopting(WINDOW_PREFIX);
    adopting.pass().await;
    assert_eq!(starts(dir, 3).await.len(), 3);
    let other_target = format!("quark:coordinator-{}", other.id);
    assert_eq!(
        engine
            .coordinator_terminals(&command)
            .await
            .unwrap()
            .get(&other.id),
        Some(&other_target)
    );
    adopting.pass().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(starts(dir, 3).await.len(), 3);

    sessions.detach_all();
    server.kill().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn switches_a_coordinators_agent_resumed_and_by_handoff() {
    if !tmux_installed() {
        eprintln!("tmux is not installed; skipping");
        return;
    }
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let dir = env.dir.path();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new("tmux", dir.join("run"), store.clone()).unwrap();
    let server = sessions.server().unwrap().clone();
    let layout = Layout::new(dir.join("home"));
    let setup = ProjectSetup::new(sessions.clone(), layout.clone(), "http://127.0.0.1:1")
        .with_agent_home(dir.join("agent-home"))
        .with_manifests(fake_claude(dir))
        .with_roots(SessionRoots {
            claude: vec![dir.join("claude")],
            ..Default::default()
        });
    let engine = Arc::new(NativeEngine::new(env.log(), sup).with_project_setup(Arc::new(setup)));
    let agent = |model: &str| AgentConfig {
        harness: "claude-code".into(),
        model: Some(model.into()),
        effort: None,
        pool: None,
    };
    let project = store
        .create_project(CreateProject {
            name: "p".into(),
            agent_config: Some(agent("sonnet")),
            ..Default::default()
        })
        .unwrap();
    let command = layout.command_workspace();
    let root = layout.workspace(&project.id);
    std::fs::create_dir_all(&root).unwrap();
    let ws = WorkspaceRef {
        project_id: project.id.clone(),
        root: root.clone(),
    };
    engine
        .start_coordinator(&command, &ws, &agent("sonnet"), &[], false)
        .await
        .unwrap();
    assert_eq!(starts(dir, 1).await.len(), 1);
    store
        .set_project_status(
            &project.id,
            ProjectStatus::Ready,
            None,
            Some(&root.display().to_string()),
            None,
        )
        .unwrap();
    let chat = Arc::new(RecordingInput::new());
    let switches = Switches::new(
        store.clone(),
        engine.clone(),
        Arc::new(Accounts::new(
            store.clone(),
            Arc::new(HarnessRegistry::builtin()),
            Arc::new(StubQuota::new()),
            engine.account_envs(),
        )),
        sessions.clone(),
        chat.clone(),
        command.clone(),
        layout.home.clone(),
    )
    .with_timeouts(Duration::from_secs(300), Duration::ZERO);

    // Same harness: one pass closes the old window and starts the new
    // model. It has no conversation to resume, so it starts fresh with a
    // handoff file.
    let s = store
        .start_switch(&project.id, &agent("opus"), SwitchKind::Resume, None)
        .unwrap();
    switches.pass().await;
    let all = starts(dir, 2).await;
    assert!(all[1].contains("opus"), "{}", all[1]);
    let done = store.latest_switch(&project.id).unwrap().unwrap();
    assert_eq!(
        (done.id.as_str(), done.state),
        (s.id.as_str(), SwitchState::Done)
    );
    assert_eq!(
        store.get_project(&project.id).unwrap().agent_config,
        Some(agent("opus"))
    );
    let sent = chat.sent();
    assert!(
        sent.last().unwrap().1.contains("same conversation"),
        "{sent:?}"
    );
    let handoff = root.join(".quark/handoff.md");
    assert!(handoff.is_file());

    // A handoff: the running coordinator is asked to wrap up first, and the
    // switch waits for its turn to end.
    let s = store
        .start_switch(&project.id, &agent("haiku"), SwitchKind::Handoff, None)
        .unwrap();
    switches.pass().await;
    assert_eq!(
        store.latest_switch(&project.id).unwrap().unwrap().state,
        SwitchState::WrappingUp
    );
    assert!(chat.sent().last().unwrap().1.contains("Handoff brief:"));
    assert_eq!(
        store.switching_projects().unwrap(),
        vec![project.id.clone()]
    );
    switches.pass().await;
    assert_eq!(starts(dir, 2).await.len(), 2);
    let said = TranscriptEntry {
        role: TranscriptRole::Assistant,
        text: "Handoff brief: fixing the login bug for Matt.".into(),
        tool_name: None,
        tool_call_id: None,
        is_error: false,
        truncated: false,
        ts: None,
        tool: None,
        turn_end: false,
        compaction: None,
    };
    store
        .apply_transcript(
            &project.id,
            &TranscriptSource::Coordinator {
                project_id: project.id.clone(),
            },
            "/log",
            1,
            &[said],
        )
        .unwrap();
    store.switch_turn_ended(&project.id).unwrap();
    switches.pass().await;
    let all = starts(dir, 3).await;
    assert!(all[2].contains("haiku"), "{}", all[2]);
    let done = store.latest_switch(&project.id).unwrap().unwrap();
    assert_eq!(
        (done.id.as_str(), done.state),
        (s.id.as_str(), SwitchState::Done)
    );
    assert_eq!(
        done.brief.as_deref(),
        Some("Handoff brief: fixing the login bug for Matt.")
    );
    let text = std::fs::read_to_string(&handoff).unwrap();
    assert!(text.contains("fixing the login bug"), "{text}");
    let prompt = std::fs::read_to_string(root.join(".quark/coordinator.md")).unwrap();
    assert!(prompt.contains("fixing the login bug"));
    // The prompt a change is judged by leaves the handoff out, or the
    // coordinator would look stale and be restarted after every launch.
    let launched = std::fs::read_to_string(root.join(".quark/coordinator.launched.md")).unwrap();
    assert!(prompt.starts_with(launched.trim_end()));
    assert!(!launched.contains("fixing the login bug"));
    assert!(chat.sent().last().unwrap().1.contains("Read the handoff"));
    assert!(store.switching_projects().unwrap().is_empty());

    sessions.detach_all();
    server.kill().await;
}

/// Lines the fake agent of the generation in `dir` has read.
fn lines_read(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("received"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Waits for a snapshot of `terminal` recorded after `after`; returns its
/// sequence number and bytes.
async fn terminal_snapshot(store: &Store, terminal: &str, after: i64) -> (i64, Vec<u8>) {
    use base64::Engine as _;
    let mut found = None;
    eventually("a terminal snapshot", async || {
        found = store
            .events_after(after, 100_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == EventType::WorkerOutput)
            .find_map(|e| {
                let out: TerminalOutput = serde_json::from_value(e.payload).ok()?;
                (out.terminal_id == terminal && out.kind == TerminalChunkKind::Snapshot).then(
                    || {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(&out.data_b64)
                            .unwrap();
                        (e.seq, bytes)
                    },
                )
            });
        found.is_some()
    })
    .await;
    found.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workers_have_terminals_that_follow_relaunches() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let store = Arc::new(Store::open_in_memory().unwrap());
    let project = store
        .create_project(CreateProject {
            name: "p".into(),
            workspace_path: Some(env.dir.path().display().to_string()),
            ..Default::default()
        })
        .unwrap();
    let ws = WorkspaceRef {
        project_id: project.id.clone(),
        root: env.dir.path().to_path_buf(),
    };
    let engine = Arc::new(NativeEngine::new(env.log(), sup.clone()));
    // As the daemon wires it: no tmux, terminals from the supervisor's
    // session backend.
    let sessions =
        Sessions::disabled("no tmux in this test").with_pty(sup.sessions().clone(), store.clone());
    let projector = Projector::new(store.clone(), engine.clone()).with_sessions(sessions.clone());

    let mut req = env.request("t1");
    req.project = ProjectId::from(project.id.as_str());
    let w = sup.spawn(req).await.unwrap();
    let g = w.current.unwrap();
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(t.terminal, Some(pty::target(&g.session)));

    // The task's terminal is the worker's session, under the task's id.
    projector.refresh(&ws).await;
    let id = store.task_ids_by_engine(&project.id).unwrap()["t1"].clone();
    let (seq, screen) = terminal_snapshot(&store, &id, 0).await;
    assert!(String::from_utf8_lossy(&screen).contains("fake agent ready"));
    let listed = sessions.list(&project.id);
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].id.as_str(), listed[0].task_id.as_deref()),
        (id.as_str(), Some(id.as_str()))
    );
    sessions.input(&id, b"typed-in\r", None).await.unwrap();
    eventually("typed input", async || {
        lines_read(&g.dir).iter().any(|l| l == "typed-in")
    })
    .await;
    let resized = sessions.resize(&id, 120, 40).await.unwrap();
    assert_eq!((resized.cols, resized.rows), (120, 40));

    // A relaunch starts a new session, and the terminal switches to it.
    engine
        .control(
            &ws,
            "t1",
            &TaskControl::Relaunch {
                harness: None,
                model: None,
                effort: None,
                note: "Carry on.".into(),
                account_env: Vec::new(),
                start_id: None,
            },
        )
        .await
        .unwrap();
    let g2 = sup
        .task(&ProjectId::from(project.id.as_str()), &"t1".into())
        .unwrap()
        .1
        .current
        .unwrap();
    assert_ne!(g2.session, g.session);
    projector.refresh(&ws).await;
    terminal_snapshot(&store, &id, seq).await;
    sessions.input(&id, b"second-typed\r", None).await.unwrap();
    eventually("input to the new generation", async || {
        lines_read(&g2.dir).iter().any(|l| l == "second-typed")
    })
    .await;

    // A cancelled worker has no terminal.
    engine
        .control(&ws, "t1", &TaskControl::Cancel)
        .await
        .unwrap();
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(t.terminal, None);
    projector.refresh(&ws).await;
    assert!(sessions.list(&project.id).is_empty());
    sessions.detach_all();
}

#[tokio::test]
async fn reports_unhealthy_workers_and_unanswered_steers() {
    use quark_systems::TaskMessageStatus;
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    engine
        .send_message(&ws, "t1", "still there?", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "still there?")
    })
    .await;
    let messages = engine.messages(&ws, "t1").await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].status, TaskMessageStatus::Delivered);
    assert!(messages[0].delivered_at.is_some());
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert!(t.unanswered_since.is_some());

    assert!(engine
        .worker_unhealthy(&ws, "t1", "sign in again", None)
        .await
        .unwrap());
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(t.state, TaskState::Blocked);
    assert_eq!(t.unhealthy.as_deref(), Some("sign in again"));
    assert_eq!(t.state_note.as_deref(), Some("sign in again"));

    assert!(engine.worker_healthy(&ws, "t1").await.unwrap());
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(t.state, TaskState::Running);
    assert_eq!(t.unhealthy, None);

    assert!(matches!(
        engine.messages(&ws, "nope").await,
        Err(EngineError::TaskNotFound(_))
    ));
}

#[tokio::test]
async fn a_hung_in_review_worker_is_nudged_then_the_coordinator_is_woken() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    let busy = || {
        let sup = sup.clone();
        let t = t.clone();
        let g = g.clone();
        async move {
            sup.recorder()
                .receive(quark_core::worker::WorkerEnvelope {
                    task: t,
                    generation: g.id,
                    via: Transport::Hook,
                    message: WorkerMessage::Signal {
                        signal: "busy".into(),
                    },
                    file: None,
                })
                .await
                .unwrap();
            sup.tick().await.unwrap();
        }
    };
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    on_screen(&sup, &p, &t, "fix the review comment").await;
    busy().await;

    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    // Hung: quiet past stale_after, nudged once.
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    eventually("the nudge", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("fleet check"))
    })
    .await;
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    // The nudge is a new delivered steer with no busy, but the earlier
    // one is still read and unanswered: the worker still counts.
    assert_eq!(sup.quiet_workers().len(), 1);
    // Still hung: quiet again past stale_after, the coordinator wakes.
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    // The same standstill, however long: no second wake.
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(3 * 60 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(200 * 60))
        .await
        .is_empty());
}

#[tokio::test]
async fn a_nudge_is_remembered_through_intermediate_sweeps() {
    // Fault 1 guard: sweeps between the nudge and the wake list
    // the worker under `stale_after`; dropping it from `decide`
    // there would forget the nudge and nudge again.
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    // A `working` report after the done, then the turn ends:
    // stopped in the middle of a new round, with no steer read
    // after the done, so neither a read round nor the
    // read_round_nudged rescue can wake it after a forget.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "fixing".into(),
                key: None,
            },
            file: None,
        })
        .await
        .unwrap();
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.stopped_mid());
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(&check.check_at(t0).await[..], [Act::Nudge(_)]));
    on_screen(&sup, &p, &t, "Quark\'s fleet check:").await;
    // Intermediate sweeps, 5 and 10 minutes idle: nothing.
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(5 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(5 * 60))
        .await
        .is_empty());
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(10 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(10 * 60))
        .await
        .is_empty());
    // 16 minutes idle at +20: exactly one wake. +25: nothing.
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(20 * 60)).await[..],
        [Act::Wake { .. }]
    ));
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(25 * 60))
        .await
        .is_empty());
}

#[tokio::test]
async fn a_wake_is_not_repeated_after_a_fleet_check_restart() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let coordinator = Arc::new(
        quark_coordinator::Coordinator::open(
            env.log(),
            quark_core::HostId::from("h"),
            quark_coordinator::Config::default(),
            Arc::new(quark_coordinator::NoBrain),
            Arc::new(quark_coordinator::NoHands),
        )
        .await
        .unwrap(),
    );
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), Some(coordinator));
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(&check.check_at(t0).await[..], [Act::Nudge(_)]));
    assert!(sup.no_sign_of_life(&p, &t).is_some());
    on_screen(&sup, &p, &t, "Quark\'s fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(20 * 60)).await[..],
        [Act::Wake { .. }]
    ));
    // A restart: a fresh check seeded from the log does not wake
    // (or nudge) about the same standstill again.
    let restarted = FleetCheck::new(sup.clone(), None);
    restarted.seed().await;
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(restarted
        .check_at(t0 + Duration::from_secs(25 * 60))
        .await
        .is_empty());
    // A sign of life ends the standstill and clears the field.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "back at it".into(),
                key: None,
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(restarted
        .check_at(t0 + Duration::from_secs(30 * 60))
        .await
        .is_empty());
    assert_eq!(sup.no_sign_of_life(&p, &t), None);
}

#[tokio::test]
async fn a_seeded_wake_is_remembered_through_intermediate_sweeps() {
    // Fault 1 guard for a seeded wake: sweeps at 5 and 10
    // minutes idle must keep the seeded silence, so the 16
    // minute and 3 hour sweeps still tell nothing.
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    on_screen(&sup, &p, &t, "fix the review comment").await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let coordinator = Arc::new(
        quark_coordinator::Coordinator::open(
            env.log(),
            quark_core::HostId::from("h"),
            quark_coordinator::Config::default(),
            Arc::new(quark_coordinator::NoBrain),
            Arc::new(quark_coordinator::NoHands),
        )
        .await
        .unwrap(),
    );
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), Some(coordinator));
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(&check.check_at(t0).await[..], [Act::Nudge(_)]));
    on_screen(&sup, &p, &t, "Quark\'s fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(20 * 60)).await[..],
        [Act::Wake { .. }]
    ));
    // A restart: a fresh check seeded from the log.
    let restarted = FleetCheck::new(sup.clone(), None);
    restarted.seed().await;
    for (at, idle) in [(25, 5), (30, 10), (35, 16), (200, 3 * 60)] {
        sup.tick().await.unwrap();
        sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(idle * 60));
        assert!(
            restarted
                .check_at(t0 + Duration::from_secs(at * 60))
                .await
                .is_empty(),
            "at {at} minutes"
        );
    }
}

#[tokio::test]
async fn after_a_restart_the_no_sign_of_life_time_is_the_log_time() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::FleetCheck;
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(pty.clone(), config.clone())
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    on_screen(&sup, &p, &t, "fix the review comment").await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    // Restart: the first look at the rebuilt watch must not
    // count as a sign of life.
    drop(sup);
    let sup = Arc::new(
        env.supervisor_with(pty, config)
            .await
            .with_conversations(Arc::new(Logged)),
    );
    assert_eq!(sup.recover().await.unwrap(), 0);
    sup.tick().await.unwrap();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    // The first look after the restart set no screen-change time;
    // the field must show the log's last sign of life.
    let expected = sup
        .quiet_workers()
        .into_iter()
        .find(|q| q.task == t)
        .expect("a quiet worker");
    assert_eq!(expected.last_screen_change, None);
    let log_time = expected
        .last_sign_of_life
        .expect("the busy signal in the log");
    let _ = check.check_at(t0).await;
    assert_eq!(sup.no_sign_of_life(&p, &t), Some(log_time));
}

#[tokio::test]
async fn a_long_foreground_command_in_running_does_not_wake_before_the_limit() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    config.background_limit = std::time::Duration::from_secs(2 * 60 * 60);
    config.background_cache = std::time::Duration::ZERO;
    let db = env.dir.path().join("opencode.db");
    config.opencode_db = Some(db.clone());
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let session = g.agent_session.clone().unwrap();
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(
        "CREATE TABLE job (notification_id TEXT PRIMARY KEY, id TEXT, session_id TEXT, \
         child_session_id TEXT, kind TEXT, title TEXT, status TEXT, output TEXT, \
         error TEXT, recovery TEXT, time_created INTEGER, time_updated INTEGER); \
         CREATE TABLE session_part (message_id TEXT NOT NULL, session_id TEXT NOT NULL, \
         ordinal INTEGER NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL, \
         PRIMARY KEY (message_id, ordinal));",
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_part VALUES ('m1', ?1, 0, ?2, \
         '{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"running\"}}')",
        rusqlite::params![session, now_ms],
    )
    .unwrap();
    drop(con);
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    // Past stale_after, below the limit: a provably running
    // foreground command raises nothing, and sets no field.
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(16 * 60))
        .await
        .is_empty());
    assert_eq!(sup.no_sign_of_life(&p, &t), None);
    // Past the limit: one wake, the field appears, and not again.
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(2 * 60 * 60 + 5 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(125 * 60)).await[..],
        [Act::Wake { .. }]
    ));
    assert!(sup.no_sign_of_life(&p, &t).is_some());
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(3 * 60 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(200 * 60))
        .await
        .is_empty());
}

#[tokio::test]
async fn a_second_standstill_after_a_sign_of_life_wakes_again() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(&check.check_at(t0).await[..], [Act::Nudge(_)]));
    on_screen(&sup, &p, &t, "Quark\'s fleet check:").await;
    eventually("the nudge", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("fleet check"))
    })
    .await;
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(20 * 60)).await[..],
        [Act::Wake { .. }]
    ));
    // A sign of life, then quiet again: a new standstill, woken again.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(30 * 60)).await[..],
        [Act::Wake { .. }]
    ));
}

#[tokio::test]
async fn an_old_wake_followed_by_a_report_does_not_silence_a_new_standstill() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    let coordinator = Arc::new(
        quark_coordinator::Coordinator::open(
            env.log(),
            quark_core::HostId::from("h"),
            quark_coordinator::Config::default(),
            Arc::new(quark_coordinator::NoBrain),
            Arc::new(quark_coordinator::NoHands),
        )
        .await
        .unwrap(),
    );
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), Some(coordinator));
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(&check.check_at(t0).await[..], [Act::Nudge(_)]));
    on_screen(&sup, &p, &t, "Quark\'s fleet check:").await;
    eventually("the nudge", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("fleet check"))
    })
    .await;
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(20 * 60)).await[..],
        [Act::Wake { .. }]
    ));
    // The worker reports: the old wake no longer covers it.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "back at it".into(),
                key: None,
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let restarted = FleetCheck::new(sup.clone(), None);
    restarted.seed().await;
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    // Not silenced: the new standstill is nudged, then woken.
    assert!(matches!(
        &restarted.check_at(t0 + Duration::from_secs(25 * 60)).await[..],
        [Act::Nudge(_)]
    ));
    eventually("the nudge", async || {
        received(&env, "t1", &g.id)
            .iter()
            .filter(|l| l.contains("fleet check"))
            .count()
            >= 2
    })
    .await;
    // Second nudge in this session: the first copy is still on
    // the screen, so wait on the delivery count, not the text.
    on_screen_nth(&sup, &p, &t, &env, "t1", &g.id, 2).await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(matches!(
        &restarted.check_at(t0 + Duration::from_secs(45 * 60)).await[..],
        [Act::Wake { .. }]
    ));
}

async fn oc_foreground_supervisor(
    env: &Env,
    park_after: Option<std::time::Duration>,
) -> (
    Arc<quark_supervisor::Supervisor>,
    ProjectId,
    TaskId,
    quark_supervisor::Generation,
) {
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = park_after;
    config.background_limit = std::time::Duration::from_secs(2 * 60 * 60);
    config.background_cache = std::time::Duration::ZERO;
    let db = env.dir.path().join("opencode.db");
    config.opencode_db = Some(db.clone());
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let session = g.agent_session.clone().unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(
        "CREATE TABLE job (notification_id TEXT PRIMARY KEY, id TEXT, session_id TEXT, \
         child_session_id TEXT, kind TEXT, title TEXT, status TEXT, output TEXT, \
         error TEXT, recovery TEXT, time_created INTEGER, time_updated INTEGER); \
         CREATE TABLE session_part (message_id TEXT NOT NULL, session_id TEXT NOT NULL, \
         ordinal INTEGER NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL, \
         PRIMARY KEY (message_id, ordinal));",
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_part VALUES ('m1', ?1, 0, ?2, \
         '{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"running\"}}')",
        rusqlite::params![session, now_ms],
    )
    .unwrap();
    drop(con);
    (sup, p, t, g)
}

#[tokio::test]
async fn a_running_foreground_command_in_review_does_not_wake_before_the_limit() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let (sup, p, t, g) = oc_foreground_supervisor(&env, None).await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    on_screen(&sup, &p, &t, "fix the review comment").await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(16 * 60))
        .await
        .is_empty());
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(2 * 60 * 60 + 5 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(125 * 60)).await[..],
        [Act::Wake { .. }]
    ));
}

#[tokio::test]
async fn a_running_command_on_a_decision_does_not_wake_before_the_limit() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let (sup, p, t, g) = oc_foreground_supervisor(&env, None).await;
    // A background job row (not a foreground part: the turn has
    // ended, so the job table is the signal).
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let con = rusqlite::Connection::open(env.dir.path().join("opencode.db")).unwrap();
    con.execute(
        "INSERT INTO job VALUES ('n1', 'j', ?1, NULL, 'shell', 'sleep 90', 'running', NULL, NULL, NULL, ?2, ?2)",
        rusqlite::params![g.agent_session.clone().unwrap(), now_ms],
    )
    .unwrap();
    drop(con);
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Ask {
                question: "which one?".into(),
                key: "dec1".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::NeedsDecision);
    // Read a steer, then end the turn without reporting: stopped
    // on a read message, quiet in NeedsDecision.
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "resume the review")
    })
    .await;
    on_screen(&sup, &p, &t, "resume the review").await;
    for signal in ["busy", "turn_end"] {
        sup.recorder()
            .receive(quark_core::worker::WorkerEnvelope {
                task: t.clone(),
                generation: g.id.clone(),
                via: Transport::Hook,
                message: WorkerMessage::Signal {
                    signal: signal.into(),
                },
                file: None,
            })
            .await
            .unwrap();
        sup.tick().await.unwrap();
    }
    assert!(sup.task(&p, &t).unwrap().1.stopped_read());
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert!(check
        .check_at(t0 + Duration::from_secs(16 * 60))
        .await
        .is_empty());
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(2 * 60 * 60 + 5 * 60));
    assert!(matches!(
        &check.check_at(t0 + Duration::from_secs(125 * 60)).await[..],
        [Act::Wake { .. }]
    ));
}

#[tokio::test]
async fn parking_off_a_changing_screen_is_not_quiet_in_needs_decision() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Ask {
                question: "which one?".into(),
                key: "dec1".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::NeedsDecision);
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "resume the review")
    })
    .await;
    for signal in ["busy", "turn_end"] {
        sup.recorder()
            .receive(quark_core::worker::WorkerEnvelope {
                task: t.clone(),
                generation: g.id.clone(),
                via: Transport::Hook,
                message: WorkerMessage::Signal {
                    signal: signal.into(),
                },
                file: None,
            })
            .await
            .unwrap();
        sup.tick().await.unwrap();
    }
    assert!(sup.task(&p, &t).unwrap().1.stopped_read());
    // Still screen: quiet.
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert_eq!(sup.quiet_workers().len(), 1);
    // A changing screen is not quiet, parking off or on: the
    // agent echoes the steer, the pass refreshes the watch.
    sup.steer(&p, &t, "still waiting?", None).await.unwrap();
    eventually("the screen changed", async || {
        sup.tick().await.unwrap();
        sup.quiet_workers().is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_nudged_in_review_worker_that_carries_on_is_not_reported() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::FleetCheck;
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    on_screen(&sup, &p, &t, "fix the review comment").await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert_eq!(check.check_at(t0).await.len(), 1, "nudged once");
    // Carries on: a report answers the steer and ends the turn.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "back at it".into(),
                key: None,
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    // Carrying on: the report just now is activity, so the
    // worker is not quiet for `stale_after` and nothing is
    // reported. (An in-turn worker that then sits quiet is
    // covered by `fleet_check_nudges_then_wakes_an_in_turn_working_worker`.)
    assert!(check
        .check_at(t0 + Duration::from_secs(5 * 60))
        .await
        .is_empty());
}

#[tokio::test]
async fn a_nudged_in_review_worker_that_carries_on_with_a_late_screen() {
    // The terminal holds the steer until released. The screen
    // wait before backdating is what makes the nudge land.
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::FleetCheck;
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let delayed: Arc<DelayedSessions> = Arc::new(DelayedSessions {
        inner: PtySupervisor::new(),
        holding: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        hold: Arc::new(std::sync::Mutex::new(None)),
    });
    let sup = Arc::new(
        env.supervisor_with(
            delayed.clone() as Arc<dyn quark_core::SessionBackend>,
            config,
        )
        .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    delayed.hold();
    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    // The held screen does not show the typed steer yet.
    assert!(!sup
        .screen(&p, &t)
        .await
        .unwrap()
        .contains("fix the review comment"));
    delayed.release();
    // The released screen does; the helper waits for it and a
    // pass before the clock is set back.
    assert!(sup
        .screen(&p, &t)
        .await
        .unwrap()
        .contains("fix the review comment"));
    on_screen(&sup, &p, &t, "fix the review comment").await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    assert_eq!(check.check_at(t0).await.len(), 1, "nudged once");
}

/// The whole stopped-mid chain through a real supervisor and a real
/// fleet check, restarting quarkd between the nudge and the wake and
/// again between the wake and the parking: stopped, nudged, turn
/// ended again without a report, coordinator woken, parked with the
/// stopped-mid note.
#[tokio::test]
async fn a_stopped_mid_worker_is_nudged_woken_and_parked_across_restarts() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    config.background_limit = std::time::Duration::from_secs(2 * 60 * 60);
    config.background_cache = std::time::Duration::ZERO;
    let sup = Arc::new(
        env.supervisor_with(pty.clone(), config.clone())
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    let turn_end = |sup: &Arc<quark_supervisor::Supervisor>| {
        let sup = sup.clone();
        let t = t.clone();
        let g = g.clone();
        async move {
            sup.recorder()
                .receive(quark_core::worker::WorkerEnvelope {
                    task: t,
                    generation: g.id,
                    via: Transport::Hook,
                    message: WorkerMessage::Signal {
                        signal: "turn_end".into(),
                    },
                    file: None,
                })
                .await
                .unwrap();
        }
    };
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id).contains(&"resume the review".to_string())
    })
    .await;
    on_screen(&sup, &p, &t, "resume the review").await;
    turn_end(&sup).await;
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.stopped_mid());
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    // Restart between nudge and wake: the watch is rebuilt, the
    // fleet check's memory is fresh, but the round survives.
    drop(sup);
    drop(check);
    let sup = Arc::new(
        env.supervisor_with(pty.clone(), config.clone())
            .await
            .with_conversations(Arc::new(Logged)),
    );
    assert_eq!(sup.recover().await.unwrap(), 0);
    sup.tick().await.unwrap();
    turn_end(&sup).await;
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.stopped_mid());
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    // Fresh fleet-check memory after the restart: one more nudge,
    // then the wake on the next pass.
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    // Second nudge in this session: the first copy is still on
    // the screen, so wait on the delivery count, not the text.
    on_screen_nth(&sup, &p, &t, &env, "t1", &g.id, 2).await;
    turn_end(&sup).await;
    sup.tick().await.unwrap();
    // The tick above recorded the nudge on screen; wait a fresh
    // stale_after before the wake is due.
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(40 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    assert_eq!(
        sup.task(&p, &t).unwrap().1.mid_round_woken.as_deref(),
        Some(g.id.as_str())
    );
    // Restart between wake and parking: the gate is in the log.
    drop(sup);
    drop(check);
    let sup = Arc::new(
        env.supervisor_with(pty.clone(), config)
            .await
            .with_conversations(Arc::new(Logged)),
    );
    assert_eq!(sup.recover().await.unwrap(), 0);
    sup.tick().await.unwrap();
    // Past park_after and past the background limit (parking
    // waits for the limit when the command state is unknown).
    // Re-backdate before each pass, as in the other parking
    // waits: a late screen from the second nudge must cost
    // one pass, not the assertion.
    eventually("parked", async || {
        parks_after(
            &sup,
            &p,
            &t,
            std::time::Duration::from_secs(2 * 60 * 60 + 16 * 60),
        )
        .await
    })
    .await;
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    let parked = sup.task(&p, &t).unwrap().1.parked.clone().unwrap();
    assert!(parked.stopped_mid, "parked for stopping, not waiting");
}

/// A waiting worker after `done` with a command still running:
/// through a real fleet check, the coordinator is told once past
/// the limit, a second check tells nothing more, and only then is
/// it parked, with the command recorded.
#[tokio::test]
async fn a_waiting_worker_with_a_running_command_is_told_about_then_parked() {
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    config.background_limit = std::time::Duration::from_secs(2 * 60 * 60);
    config.background_cache = std::time::Duration::ZERO;
    let db = env.dir.path().join("opencode.db");
    config.opencode_db = Some(db.clone());
    struct Present;
    impl quark_supervisor::Conversations for Present {
        fn exists(
            &self,
            _: &quark_core::harness::HarnessManifest,
            _: &std::path::Path,
            _: &std::collections::BTreeMap<String, String>,
            _: Option<std::time::SystemTime>,
        ) -> bool {
            true
        }
        fn session_state(
            &self,
            _: &quark_core::harness::HarnessManifest,
            _: &str,
        ) -> quark_harness::opencode::SessionState {
            quark_harness::opencode::SessionState::Present
        }
    }
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_conversations(Arc::new(Present)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let session = g.agent_session.clone().unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    answer_with(
        &sup,
        &t,
        &g,
        quark_core::WorkerMessage::Done {
            summary: "done".into(),
            pull_request: None,
            more_pull_requests: Vec::new(),
        },
    )
    .await;
    // A waiting worker with no open round: the Done above
    // answered the steer, so nothing is left to do.
    assert!(!sup.task(&p, &t).unwrap().1.round_open());
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch("DROP TABLE IF EXISTS job; CREATE TABLE job (notification_id TEXT PRIMARY KEY, id TEXT, session_id TEXT, child_session_id TEXT, kind TEXT, title TEXT, status TEXT, output TEXT, error TEXT, recovery TEXT, time_created INTEGER, time_updated INTEGER);").unwrap();
    con.execute(
        "INSERT INTO job VALUES ('n1', 'j', ?1, NULL, 'shell', 'sleep 90', 'running', NULL, NULL, NULL, ?2, ?2)",
        rusqlite::params![session, now_ms],
    )
    .unwrap();
    drop(con);
    // Settle the last typed text on the screen and a pass on it
    // before the clock is set back: a late screen change would
    // restart the clock on the tick below, before the wake.
    on_screen(&sup, &p, &t, "ship it").await;
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(2 * 60 * 60 + 5 * 60));
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    let acts = check.check_at(t0 + Duration::from_secs(125 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    assert_eq!(
        sup.task(&p, &t).unwrap().1.mid_round_woken.as_deref(),
        Some(g.id.as_str())
    );
    // Told once: a second check tells nothing more.
    assert!(check
        .check_at(t0 + Duration::from_secs(130 * 60))
        .await
        .is_empty());
    // Past the limit plus another park_after: parking may go.
    // Re-backdate before each pass: a late screen costs one
    // pass, not the test.
    eventually("parked", async || {
        parks_after(
            &sup,
            &p,
            &t,
            std::time::Duration::from_secs(2 * 60 * 60 + 20 * 60),
        )
        .await
    })
    .await;
    let parked = sup.task(&p, &t).unwrap().1.parked.clone().unwrap();
    assert!(!parked.stopped_mid);
    assert_eq!(parked.background_command.as_deref(), Some("sleep 90"));
}

/// The whole read-round chain through a real supervisor and a real
/// fleet check: message read, turn ended without a report, one
/// nudge, coordinator woken, parked with `stopped_mid`, and not
/// started again by itself. The round stays open after the park.
#[tokio::test]
async fn a_read_round_worker_is_nudged_woken_and_parked_stopped_mid() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    config.background_limit = std::time::Duration::ZERO;
    config.background_cache = std::time::Duration::ZERO;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    let signal = |sup: &Arc<quark_supervisor::Supervisor>, signal: &str| {
        let sup = sup.clone();
        let t = t.clone();
        let g = g.clone();
        let signal = signal.to_string();
        async move {
            sup.recorder()
                .receive(quark_core::worker::WorkerEnvelope {
                    task: t,
                    generation: g.id,
                    via: Transport::Hook,
                    message: WorkerMessage::Signal { signal },
                    file: None,
                })
                .await
                .unwrap();
        }
    };
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the comment", None).await.unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the comment")
    })
    .await;
    on_screen(&sup, &p, &t, "fix the comment").await;
    signal(&sup, "busy").await;
    signal(&sup, "turn_end").await;
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.read_unanswered_round());
    assert!(!sup.task(&p, &t).unwrap().1.stopped_mid());
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    // The nudge about this message is recorded: no second nudge.
    signal(&sup, "busy").await;
    signal(&sup, "turn_end").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    eventually("parked", async || {
        parks_after(&sup, &p, &t, std::time::Duration::from_secs(16 * 60)).await
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(
        w.current.clone().unwrap().id,
        g.id,
        "not started again by itself"
    );
    assert!(w.parked.clone().unwrap().stopped_mid);
    assert!(w.round_open(), "round still open after the told park");
}

/// A stopped-mid worker's round is still unfinished while it is
/// parked, so the merge hold stays until the next `done` — tested
/// through the native engine on real events, not the stub.
#[tokio::test]
async fn a_parked_stopped_mid_worker_still_holds_the_merge_until_done() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::engine::EngineAdapter;
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    config.background_limit = std::time::Duration::ZERO;
    config.background_cache = std::time::Duration::ZERO;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id).contains(&"resume the review".to_string())
    })
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(engine.worker_working_after_done(&ws, "t1").await.unwrap());
    // Parked: still held, and still answerable.
    sup.record_mid_round_woken(&p, &t, &g.id).await.unwrap();
    eventually("parked", async || {
        parks_after(&sup, &p, &t, std::time::Duration::from_secs(16 * 60)).await
    })
    .await;
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    assert!(engine.worker_working_after_done(&ws, "t1").await.unwrap());
    assert!(engine.worker_can_answer(&ws, "t1").await.unwrap());
    // Woken by a message (new generation, round kept): held.
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    eventually("woken", async || {
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    assert!(engine.worker_working_after_done(&ws, "t1").await.unwrap());
    // The next done frees it.
    let new_gen = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: new_gen.id,
            via: Transport::Hook,
            message: WorkerMessage::Done {
                summary: "done again".into(),
                pull_request: None,
                more_pull_requests: Vec::new(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(!engine.worker_working_after_done(&ws, "t1").await.unwrap());
}

/// A relaunch goes on with the same task, worktree and pull request,
/// so a round in progress survives it: `done`, `working`, relaunch,
/// and the merge is still held until a `done` from the new worker.
#[tokio::test]
async fn a_relaunch_keeps_the_merge_held_until_the_new_worker_reports_done() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::engine::EngineAdapter;
    let env = Env::new();
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), env.config())
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id).contains(&"resume the review".to_string())
    })
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(engine.worker_working_after_done(&ws, "t1").await.unwrap());
    sup.relaunch(&p, &t, quark_supervisor::Relaunch::default())
        .await
        .unwrap();
    eventually("relaunched", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|c| c.id != g.id)
    })
    .await;
    assert!(
        engine.worker_working_after_done(&ws, "t1").await.unwrap(),
        "a relaunch must not forget the round"
    );
    let new_gen = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: new_gen.id,
            via: Transport::Hook,
            message: WorkerMessage::Done {
                summary: "done again".into(),
                pull_request: None,
                more_pull_requests: Vec::new(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(!engine.worker_working_after_done(&ws, "t1").await.unwrap());
}

/// A relaunch hands an unanswered steer to the new worker (fresh
/// delivery, read/answered reset) while the round survives: a
/// `working` from the new worker still holds the merge until its
/// `done`.
#[tokio::test]
async fn a_relaunch_hands_over_the_steer_and_keeps_the_round_until_done() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quark_systems::TaskMessageStatus;
    use quarkd::engine::EngineAdapter;
    let env = Env::new();
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), env.config())
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "look at the cart again", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id).contains(&"look at the cart again".to_string())
    })
    .await;
    sup.relaunch(&p, &t, quark_supervisor::Relaunch::default())
        .await
        .unwrap();
    eventually("relaunched", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|c| c.id != g.id)
    })
    .await;
    // Handed over: delivered to the new generation, unanswered.
    let messages = engine.messages(&ws, "t1").await.unwrap();
    let resume = messages
        .iter()
        .find(|m| m.text == "look at the cart again")
        .unwrap();
    assert_eq!(resume.status, TaskMessageStatus::Delivered);
    let new_gen = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: new_gen.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Report {
                pull_requests: Vec::new(),
                state: "working".into(),
                note: "fixing".into(),
                key: None,
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    // The report answers the handed-over steer, but the round
    // (working after the done) still holds the merge.
    let messages = engine.messages(&ws, "t1").await.unwrap();
    let resume = messages
        .iter()
        .find(|m| m.text == "look at the cart again")
        .unwrap();
    assert_eq!(resume.status, TaskMessageStatus::Answered);
    assert!(engine.worker_working_after_done(&ws, "t1").await.unwrap());
    // The new worker's done ends the round and frees the merge.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: new_gen.id,
            via: Transport::Hook,
            message: WorkerMessage::Done {
                summary: "done again".into(),
                pull_request: None,
                more_pull_requests: Vec::new(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(!engine.worker_working_after_done(&ws, "t1").await.unwrap());
}

/// Once the task is cancelled, a stopped-mid worker cannot answer,
/// so the round no longer holds a merge by itself (the merge hold
/// puts it in `unanswerable`, as for unanswered messages).
#[tokio::test]
async fn a_cancelled_stopped_mid_worker_cannot_answer() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::engine::EngineAdapter;
    use quarkd::engine::TaskControl;
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id).contains(&"resume the review".to_string())
    })
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(engine.worker_working_after_done(&ws, "t1").await.unwrap());
    assert!(engine.worker_can_answer(&ws, "t1").await.unwrap());
    engine
        .control(&ws, "t1", &TaskControl::Cancel)
        .await
        .unwrap();
    assert!(!engine.worker_can_answer(&ws, "t1").await.unwrap());
}

#[tokio::test]
async fn an_in_review_worker_on_a_steer_says_it_is_working_on_a_new_message() {
    use quark_core::worker::{Transport, WorkerEnvelope};
    use quark_core::WorkerProtocol;
    use quark_systems::TaskMessageStatus;
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;

    engine
        .send_message(&ws, "t1", "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    // Delivered, but the worker has not reacted: still in review and
    // flagged unanswered, as before.
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(t.state, TaskState::InReview);
    assert!(t.unanswered_since.is_some());
    assert_eq!(t.steer_working_since, None);

    let signal = |name: &'static str| {
        let sup = sup.clone();
        let g = g.clone();
        async move {
            sup.recorder()
                .receive(WorkerEnvelope {
                    task: TaskId::from("t1"),
                    generation: g.id.clone(),
                    via: Transport::Hook,
                    message: quark_core::WorkerMessage::Signal {
                        signal: name.into(),
                    },
                    file: None,
                })
                .await
                .unwrap();
            sup.tick().await.unwrap();
        }
    };
    signal("busy").await;
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    // The state stays InReview; the note says the worker is working.
    assert_eq!(t.state, TaskState::InReview);
    assert_eq!(t.state_note.as_deref(), Some("Working on a new message."));
    assert!(t.steer_working_since.is_some());
    assert_eq!(t.unanswered_since, None);
    let messages = engine.messages(&ws, "t1").await.unwrap();
    assert_eq!(messages.last().unwrap().status, TaskMessageStatus::Read);

    signal("turn_end").await;
    let t = engine.snapshot(&ws).await.unwrap().tasks.remove(0);
    assert_eq!(t.state, TaskState::InReview);
    assert_eq!(t.steer_working_since, None);
    assert_eq!(t.unanswered_since, None);
    let messages = engine.messages(&ws, "t1").await.unwrap();
    assert_eq!(messages.last().unwrap().status, TaskMessageStatus::Answered);
}

/// Naming a pull request after a steer is read, not answered: the
/// unanswered steer still holds a merge (and starts no round), until
/// the worker reports done.
#[tokio::test]
async fn naming_a_pull_request_after_a_steer_still_holds_the_merge() {
    use quark_core::worker::{Transport, WorkerEnvelope};
    use quark_core::WorkerProtocol;
    use quark_systems::TaskMessageStatus;
    use quarkd::engine::EngineAdapter;
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    engine
        .send_message(&ws, "t1", "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    // The worker names its pull request while still working on it.
    sup.recorder()
        .receive(WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: quark_core::WorkerMessage::PullRequest {
                pull_requests: vec!["https://github.com/o/r/pull/7".into()],
                note: "https://github.com/o/r/pull/7".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let messages = engine.messages(&ws, "t1").await.unwrap();
    assert_eq!(messages.last().unwrap().status, TaskMessageStatus::Read);
    // No round was started, but the steer is unanswered, so the
    // merge hold on unanswered messages still stands.
    assert!(!engine.worker_working_after_done(&ws, "t1").await.unwrap());
    assert!(engine.worker_can_answer(&ws, "t1").await.unwrap());
    // Reporting done answers the steer and frees the merge.
    sup.recorder()
        .receive(WorkerEnvelope {
            task: TaskId::from("t1"),
            generation: g.id,
            via: Transport::Hook,
            message: quark_core::WorkerMessage::Done {
                summary: "fixed".into(),
                pull_request: Some("https://github.com/o/r/pull/7".into()),
                more_pull_requests: Vec::new(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let messages = engine.messages(&ws, "t1").await.unwrap();
    assert_eq!(messages.last().unwrap().status, TaskMessageStatus::Answered);
    assert!(!engine.worker_working_after_done(&ws, "t1").await.unwrap());
}

/// A number in a message is looked up on the forge (quark#687): one from the
/// task's own work is recorded, one it only refers to is not, and a `done`
/// that opens with one is taken at its word if it exists.
#[tokio::test]
async fn a_pull_request_given_by_number_is_looked_up() {
    use quarkd::forge::{ForgePr, StubForge};
    use quarkd::pr_discovery::PrLookup;

    let env = Env::new();
    let origin = "https://github.com/o/r";
    common::git(&env.repo, &["remote", "add", "origin", origin]);
    let url = |n: u32| format!("{origin}/pull/{n}");
    let forge = Arc::new(StubForge::new());
    let pr = |n: u32, branch: &str, sha: &str| {
        let pr = ForgePr {
            title: String::new(),
            body: String::new(),
            author: None,
            state: quark_systems::PullRequestState::Open,
            head_ref: Some(branch.into()),
            base_ref: Some("main".into()),
            head_sha: Some(sha.into()),
            mergeable: quark_systems::Mergeability::Mergeable,
            review_decision: quark_systems::ReviewDecision::None,
            additions: None,
            deletions: None,
            changed_files: None,
            opened_at: None,
            updated_at: None,
            merged_at: None,
            closed_at: None,
            checks: vec![],
            reviews: vec![],
            comments: None,
            reactions: None,
            thread_resolved: None,
            default_branch: None,
        };
        forge.set(&url(n), pr);
    };
    let sup = Arc::new(
        env.supervisor(Arc::new(PtySupervisor::new()))
            .await
            .with_pull_request_lookup(Arc::new(PrLookup::new(forge.clone()))),
    );
    // Reports `lines` as `task`'s worker and returns the task.
    let report = async |task: &str, lines: &str| {
        let (p, t) = (ProjectId::from("p"), TaskId::from(task));
        if sup.task(&p, &t).is_none() {
            sup.spawn(env.request(task)).await.unwrap();
        }
        let g = sup.task(&p, &t).unwrap().1.current.unwrap();
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(g.dir.join("status"))
            .unwrap();
        writeln!(f, "{lines}").unwrap();
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0
    };

    // Its own, by branch, mid-task; 226 exists but is other work, and 45 is
    // an issue.
    pr(100, "quark/t1", "a1");
    pr(226, "someone/tooling", "b1");
    forge.set_missing(&url(45), true);
    let r = report("t1", "working: opened PR #100 for #45, built on PR #226").await;
    assert_eq!(r.state, TaskState::Running);
    assert_eq!(r.pull_requests, [url(100)]);
    let r = report("t1", "blocked: PR #226 must land first").await;
    assert_eq!(r.pull_requests, [url(100)]);

    // `done: PR100` exists: the task goes to review on it, whoever's it is.
    let r = report("t2", "done: PR226").await;
    assert_eq!(r.state, TaskState::InReview);
    assert_eq!(r.pull_requests, [url(226)]);

    // Pushed under another name: its head is a commit made here.
    let (p, t3) = (ProjectId::from("p"), TaskId::from("t3"));
    sup.spawn(env.request("t3")).await.unwrap();
    let wt = sup.task(&p, &t3).unwrap().1.worktree.unwrap().path;
    std::fs::write(wt.join("file.txt"), "x").unwrap();
    common::git(&wt, &["add", "."]);
    common::git(&wt, &["commit", "-qm", "x"]);
    let sha = common::git(&wt, &["rev-parse", "HEAD"]);
    pr(103, "feature/x", sha.trim());
    let r = report("t3", "done: all green, see PR #103").await;
    assert_eq!(r.pull_requests, [url(103)]);

    // No such pull request: found by its branch instead.
    forge.set_missing(&url(999), true);
    forge.set_branch_pull_requests(origin, "quark/t4", &[&url(104)]);
    let r = report("t4", "done: PR #999").await;
    assert_eq!(r.state, TaskState::InReview);
    assert_eq!(r.pull_requests, [url(104)]);

    // Nothing holds up: done, with no stray entry.
    let r = report("t5", "done: pinned in PR #226 and PR #999").await;
    assert_eq!(r.state, TaskState::Done);
    assert!(r.pull_requests.is_empty());

    // The forge does not answer: a stated result is kept, not a mention.
    let r = report("t6", "done: PR #500").await;
    assert_eq!(r.pull_requests, [url(500)]);
    let r = report("t7", "done: follows PR #500").await;
    assert_eq!(r.state, TaskState::Done);

    // The done tool's field, given a number.
    let r = report(
        "t8",
        r##"{"tool":"done","summary":"shipped","pull_request":"#226"}"##,
    )
    .await;
    assert_eq!(r.pull_requests, [url(226)]);
}

#[tokio::test]
async fn a_worker_can_answer_only_while_it_can_still_work() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let project = ProjectId::from("p");
    let task = TaskId::from("t1");

    sup.spawn(env.request("t1")).await.unwrap();
    engine
        .send_message(&ws, "t1", "fix the essential thing", None)
        .await
        .unwrap();
    assert!(engine.worker_can_answer(&ws, "t1").await.unwrap());
    assert_eq!(engine.messages(&ws, "t1").await.unwrap().len(), 1);

    // Finished: the steer stays listed, but nothing can answer it.
    sup.complete(&project, &task).await.unwrap();
    eventually("finished", async || {
        !engine.worker_can_answer(&ws, "t1").await.unwrap()
    })
    .await;
    assert_eq!(engine.messages(&ws, "t1").await.unwrap().len(), 1);

    // A replacement can answer again.
    sup.relaunch(&project, &task, quark_supervisor::Relaunch::default())
        .await
        .unwrap();
    eventually("relaunched", async || {
        engine.worker_can_answer(&ws, "t1").await.unwrap()
    })
    .await;

    // Failed: same as finished. (The exited-but-awaiting-recovery
    // window is covered by `can_answer`'s unit test: recovery runs
    // inside one tick, and a crash within the fast-exit window fails
    // outright.)
    sup.fail(&project, &task, "boom").await.unwrap();
    eventually("failed", async || {
        !engine.worker_can_answer(&ws, "t1").await.unwrap()
    })
    .await;
}

/// The queue limits over HTTP with real JSON bodies: an absent field
/// keeps the stored limit, `null` clears it — for the machine limit
/// and for a Project's `max_workers`.
#[tokio::test]
async fn queue_limits_over_http_keep_absent_and_clear_on_null() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use quarkd::api::{self, AppState};
    use quarkd::store::Store;
    use tower::ServiceExt;

    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let hosts = Arc::new(MemoryHosts::default());
    hosts.register(one_worker_host()).await.unwrap();
    let dispatch = NativeDispatch::open(
        DispatchParts {
            log: env.log(),
            host: "h".into(),
            hosts,
            classifier: Arc::new(Given(Classification::Failed {
                reason: "never asked".into(),
            })),
            quota: Arc::new(FixedQuota(Some(Default::default()))),
            families: ProviderFamilies::builtin(),
            settings: Settings::default(),
            pool: None,
            hold: None,
            pressure: None,
        },
        sup.clone(),
    )
    .await
    .unwrap();
    let engine: Arc<dyn quarkd::engine::EngineAdapter> =
        Arc::new(NativeEngine::new(env.log(), sup.clone()).with_dispatch(dispatch));
    let store = Arc::new(Store::open_in_memory().unwrap());
    let project = store
        .create_project(quark_systems::CreateProject {
            name: "Quark".into(),
            ..Default::default()
        })
        .unwrap();
    let home = tempfile::tempdir().unwrap();
    let app = api::router(AppState {
        store: store.clone(),
        engine: engine.clone(),
        harnesses: Arc::new(HarnessRegistry::new(
            quarkd::harness::builtin(),
            Default::default(),
        )),
        accounts: Arc::new(Accounts::new(
            store.clone(),
            Arc::new(HarnessRegistry::new(
                quarkd::harness::builtin(),
                Default::default(),
            )),
            Arc::new(StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(home.path()),
        chat: Arc::new(RecordingInput::new()),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    });
    async fn put(app: &axum::Router, uri: String, body: serde_json::Value) -> serde_json::Value {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
    }

    // Machine limit: set, keep on an absent field, clear on null.
    let q = put(
        &app,
        "/v1/dispatch/queue".into(),
        serde_json::json!({"paused": false, "machine_max_workers": 2}),
    )
    .await;
    assert_eq!(q["machine_max_workers"], 2);
    let q = put(
        &app,
        "/v1/dispatch/queue".into(),
        serde_json::json!({"paused": true}),
    )
    .await;
    assert_eq!(q["machine_max_workers"], 2);
    let q = put(
        &app,
        "/v1/dispatch/queue".into(),
        serde_json::json!({"paused": true, "machine_max_workers": null}),
    )
    .await;
    assert!(q["machine_max_workers"].is_null());

    // Project limit: same through its endpoint.
    let uri = format!("/v1/projects/{}/dispatch/queue", project.id);
    let q = put(
        &app,
        uri.clone(),
        serde_json::json!({"paused": false, "max_workers": 2}),
    )
    .await;
    assert_eq!(q["projects"][0]["max_workers"], 2);
    let q = put(&app, uri.clone(), serde_json::json!({"paused": true})).await;
    assert_eq!(q["projects"][0]["max_workers"], 2);
    let q = put(
        &app,
        uri,
        serde_json::json!({"paused": true, "max_workers": null}),
    )
    .await;
    assert!(q["projects"][0]["max_workers"].is_null());
}

#[tokio::test]
async fn fleet_check_nudges_then_wakes_an_in_turn_working_worker() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review work", None)
        .await
        .unwrap();
    eventually("working after done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.working_after_done()
    })
    .await;
    answer_with(
        &sup,
        &t,
        &g,
        quark_core::WorkerMessage::Report {
            pull_requests: Vec::new(),
            state: "working".into(),
            note: "back at it".into(),
            key: None,
        },
    )
    .await;
    // In a turn, last word `working`: quiet once stale, nudged
    // once, then the coordinator is woken.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
}

#[tokio::test]
async fn fleet_check_nudges_then_wakes_a_worker_with_an_unread_steer() {
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "fix the comment", None).await.unwrap();
    eventually("the steer delivered", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the comment")
    })
    .await;
    // Delivered and never read: quiet from the delivery, nudged
    // once, then the coordinator is woken.
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
}

#[tokio::test]
async fn fleet_check_leaves_an_in_review_worker_with_nothing_to_do_alone() {
    use quarkd::fleet_check::FleetCheck;
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = None;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.tick().await.unwrap();
    assert!(check.check_at(t0).await.is_empty());
}

#[tokio::test]
async fn an_in_turn_working_worker_is_not_parked_before_the_fleet_check_wakes_the_coordinator() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    // The fake harness cannot say whether a background command
    // runs, so parking waits for the background limit: zero here.
    config.background_limit = std::time::Duration::ZERO;
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review work", None)
        .await
        .unwrap();
    eventually("working after done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.working_after_done()
    })
    .await;
    answer_with(
        &sup,
        &t,
        &g,
        quark_core::WorkerMessage::Report {
            pull_requests: Vec::new(),
            state: "working".into(),
            note: "back at it".into(),
            key: None,
        },
    )
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    // Quiet past park_after, but nobody was told: not parked.
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    // Now that the coordinator was woken, parking goes ahead,
    // stopped-mid, once: and it is not woken again by itself.
    eventually("parked stopped-mid", async || {
        parks_after(&sup, &p, &t, std::time::Duration::from_secs(16 * 60)).await
            && sup
                .task(&p, &t)
                .unwrap()
                .1
                .parked
                .as_ref()
                .is_some_and(|parked| parked.stopped_mid)
    })
    .await;
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, g.id);
    assert!(w.parked_since().is_some());
}

#[tokio::test]
async fn an_unanswered_automatic_message_does_not_hold_the_merge() {
    use quarkd::engine::EngineAdapter;
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let engine = NativeEngine::new(env.log(), sup.clone());
    let ws = ws(&env);
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    engine
        .send_message(&ws, "t1", "ship it", None)
        .await
        .unwrap();
    eventually("review", async || {
        state(&engine, &ws, "t1").await == TaskState::InReview
    })
    .await;
    // Quark's own automatic message, unanswered: no round is
    // started by it, so it does not hold the merge as a round
    // (merge_holds excludes automatic messages on its own).
    engine
        .send_message(
            &ws,
            "t1",
            "Your pull request https://github.com/o/r/pull/7 has merge conflicts",
            None,
        )
        .await
        .unwrap();
    eventually("the automatic message delivered", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("has merge conflicts"))
    })
    .await;
    assert!(!engine.worker_working_after_done(&ws, "t1").await.unwrap());
    assert!(engine.worker_can_answer(&ws, "t1").await.unwrap());
}

#[tokio::test]
async fn an_in_turn_working_worker_is_not_parked_before_the_fleet_check_wakes_the_coordinator_with_a_late_screen(
) {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    // The fake harness cannot say whether a background command
    // runs, so parking waits for the background limit: zero here.
    config.background_limit = std::time::Duration::ZERO;
    let delayed: Arc<DelayedSessions> = Arc::new(DelayedSessions {
        inner: PtySupervisor::new(),
        holding: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        hold: Arc::new(std::sync::Mutex::new(None)),
    });
    let sup = Arc::new(
        env.supervisor_with(
            delayed.clone() as Arc<dyn quark_core::SessionBackend>,
            config,
        )
        .await
        .with_conversations(Arc::new(Logged)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review work", None)
        .await
        .unwrap();
    eventually("working after done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.working_after_done()
    })
    .await;
    answer_with(
        &sup,
        &t,
        &g,
        quark_core::WorkerMessage::Report {
            pull_requests: Vec::new(),
            state: "working".into(),
            note: "back at it".into(),
            key: None,
        },
    )
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    delayed.hold();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    // Quiet past park_after, but nobody was told: not parked.
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    sup.tick().await.unwrap();
    delayed.release();
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    // Now that the coordinator was woken, parking goes ahead,
    // stopped-mid, once: and it is not woken again by itself.
    eventually("parked stopped-mid", async || {
        parks_after(&sup, &p, &t, std::time::Duration::from_secs(16 * 60)).await
            && sup
                .task(&p, &t)
                .unwrap()
                .1
                .parked
                .as_ref()
                .is_some_and(|parked| parked.stopped_mid)
    })
    .await;
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, g.id);
    assert!(w.parked_since().is_some());
}

/// A changed screen released only inside the parking phase:
/// the clock is set back and the coordinator woken while the
/// terminal still shows the old screen, then the nudge lands
/// on the first parking pass. The pass that sees it restarts
/// the quiet clock; the wait must set the clock back again
/// and park on the next pass.
#[tokio::test]
async fn a_screen_released_inside_the_parking_phase_still_parks() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    config.background_limit = std::time::Duration::ZERO;
    let delayed: Arc<DelayedSessions> = Arc::new(DelayedSessions {
        inner: PtySupervisor::new(),
        holding: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        hold: Arc::new(std::sync::Mutex::new(None)),
    });
    let sup = Arc::new(
        env.supervisor_with(
            delayed.clone() as Arc<dyn quark_core::SessionBackend>,
            config,
        )
        .await
        .with_conversations(Arc::new(Logged)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review work", None)
        .await
        .unwrap();
    eventually("working after done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.working_after_done()
    })
    .await;
    answer_with(
        &sup,
        &t,
        &g,
        quark_core::WorkerMessage::Report {
            pull_requests: Vec::new(),
            state: "working".into(),
            note: "back at it".into(),
            key: None,
        },
    )
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    // Hold the screen before the nudge: snapshots keep showing
    // the pre-nudge screen until the parking phase releases it.
    delayed.hold();
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    // Quiet past park_after, but nobody was told: not parked.
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    // Wake without releasing the screen: check_at takes no pass.
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    // Parking phase: release the changed screen after the clock
    // was set back, on the first pass.
    let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
    eventually("parked stopped-mid", async || {
        if !released.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // Release after the clock was set back, on the first
            // pass: this pass sees the new screen and restarts
            // the clock, so the next pass must set it back again.
            sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
            delayed.release();
        }
        parks_after(&sup, &p, &t, std::time::Duration::from_secs(16 * 60)).await
            && sup
                .task(&p, &t)
                .unwrap()
                .1
                .parked
                .as_ref()
                .is_some_and(|parked| parked.stopped_mid)
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, g.id);
    assert!(w.parked_since().is_some());
}

#[tokio::test]
async fn fleet_check_nudges_wakes_and_parks_a_resumed_worker_with_a_read_unanswered_steer() {
    use quark_core::session::SessionBackend;
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    use quarkd::fleet_check::{Act, FleetCheck};
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_secs(15 * 60);
    config.park_after = Some(std::time::Duration::from_secs(15 * 60));
    config.background_limit = std::time::Duration::ZERO;
    let pty = Arc::new(PtySupervisor::new());
    let sup = Arc::new(
        env.supervisor_with(pty.clone(), config)
            .await
            .with_conversations(Arc::new(Logged)),
    );
    let (p, t) = (ProjectId::from("p"), TaskId::from("t1"));
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review work", None)
        .await
        .unwrap();
    eventually("working after done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.working_after_done()
    })
    .await;
    answer_with(
        &sup,
        &t,
        &first,
        quark_core::WorkerMessage::Report {
            pull_requests: Vec::new(),
            state: "working".into(),
            note: "back at it".into(),
            key: None,
        },
    )
    .await;
    sup.steer(&p, &t, "fix the comment", None).await.unwrap();
    eventually("the steer delivered", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &first.id)
            .iter()
            .any(|l| l == "fix the comment")
    })
    .await;
    // Read, then lost: the resume keeps the steer (already read)
    // and the round stays open when its turn ends with no report.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: first.id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "busy".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    pty.kill(&first.session).await.unwrap();
    let new_id = Arc::new(std::sync::Mutex::new(String::new()));
    eventually("a new generation", async || {
        sup.tick().await.unwrap();
        match sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .map(|g| g.id.clone())
        {
            Some(id) if id != first.id => {
                *new_id.lock().unwrap() = id;
                true
            }
            _ => false,
        }
    })
    .await;
    let new_id = new_id.lock().unwrap().clone();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.unwrap().cause,
        quark_supervisor::Cause::Recover
    );
    // Wait for the recovery launch to finish (it removes the
    // watch at the end) before the turn ends.
    eventually("the recovery brief", async || {
        received(&env, "t1", &new_id)
            .iter()
            .any(|l| l.contains("Your previous session ended"))
    })
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: new_id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.round_open());
    let t0 = std::time::Instant::now();
    let check = FleetCheck::new(sup.clone(), None);
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Nudge(_)), "{acts:?}");
    on_screen(&sup, &p, &t, "Quark's fleet check:").await;
    sup.tick().await.unwrap();
    sup.backdate_watch_activity(&p, &t, std::time::Duration::from_secs(16 * 60));
    let acts = check.check_at(t0 + Duration::from_secs(20 * 60)).await;
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(matches!(&acts[0], Act::Wake { .. }), "{acts:?}");
    eventually("parked stopped-mid", async || {
        parks_after(&sup, &p, &t, std::time::Duration::from_secs(16 * 60)).await
            && sup
                .task(&p, &t)
                .unwrap()
                .1
                .parked
                .as_ref()
                .is_some_and(|parked| parked.stopped_mid)
    })
    .await;
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, new_id);
}

#[tokio::test]
async fn cancelling_a_queued_task_never_starts_it() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let hosts = Arc::new(MemoryHosts::default());
    hosts.register(one_worker_host()).await.unwrap();
    let answer = Classification::Answered {
        answer: Answer {
            choice: "rule_1".into(),
            confidence: 0.9,
            probabilities: Default::default(),
            model: Some("jev-1".into()),
            latency_ms: None,
            input_tokens: None,
            output_tokens: None,
        },
    };
    let dispatch = NativeDispatch::open(
        DispatchParts {
            log: env.log(),
            host: "h".into(),
            hosts: hosts.clone(),
            classifier: Arc::new(Given(answer.clone())),
            quota: Arc::new(FixedQuota(Some(Default::default()))),
            families: ProviderFamilies::builtin(),
            settings: Settings::default(),
            pool: None,
            hold: None,
            pressure: None,
        },
        sup.clone(),
    )
    .await
    .unwrap();
    let engine = NativeEngine::new(env.log(), sup.clone()).with_dispatch(dispatch.clone());
    let root = env.dir.path().join("ws");
    std::fs::create_dir_all(root.join("repos")).unwrap();
    std::os::unix::fs::symlink(&env.repo, root.join("repos/app")).unwrap();
    let ws = WorkspaceRef {
        project_id: "p".into(),
        root: root.clone(),
    };
    engine.set_crew_dispatch(&ws, RULES).await.unwrap();
    let task = NewTask {
        title: "Fix the parser".into(),
        brief: "It drops trailing commas.".into(),
        repo: None,
        agent: None,
        rule: None,
        skill: None,
    };
    assert!(matches!(
        engine.start_task(&ws, &task).await.unwrap().outcome,
        StartOutcome::Started { .. }
    ));
    let s2 = engine.start_task(&ws, &task).await.unwrap();
    assert_eq!(s2.task_id, "fix-the-parser-2");
    assert!(matches!(s2.outcome, StartOutcome::Waiting { .. }));

    // Steering or relaunching a queued task says it has no worker yet.
    let err = engine
        .send_message(&ws, "fix-the-parser-2", "hurry", None)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Queued(m) if m.contains("waiting in the queue") && m.contains("cancel it and start it again")),
        "{err}"
    );
    let err = engine
        .control(
            &ws,
            "fix-the-parser-2",
            &TaskControl::Relaunch {
                harness: None,
                model: None,
                effort: None,
                note: String::new(),
                account_env: Vec::new(),
                start_id: None,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Queued(m) if m.contains("waiting in the queue")),
        "{err}"
    );
    // A really unknown task stays not found.
    assert!(matches!(
        engine.send_message(&ws, "nope", "hi", None).await,
        Err(EngineError::TaskNotFound(_))
    ));

    // Its linked issue is claimed while it waits.
    let store = Store::open_in_memory().unwrap();
    let board = store
        .create_project(quark_systems::CreateProject {
            name: "Quark".into(),
            goal: None,
            workspace_path: Some(ws.root.display().to_string()),
            repos: vec![],
            agent_config: None,
            dispatch_preset: None,
            delivery: None,
        })
        .unwrap()
        .id;
    store
        .apply_snapshot(&board, &engine.snapshot(&ws).await.unwrap())
        .unwrap();
    store
        .link_task_issue(&board, "fix-the-parser-2", "qk-1")
        .unwrap();
    store
        .set_task_issue_state(&board, "fix-the-parser-2", "claimed")
        .unwrap();
    // Cancel takes it back: it shows as cancelled and never starts.
    engine
        .control(&ws, "fix-the-parser-2", &TaskControl::Cancel)
        .await
        .unwrap();
    let snap = engine.snapshot(&ws).await.unwrap();
    let cancelled = snap
        .tasks
        .iter()
        .find(|t| t.id == "fix-the-parser-2")
        .unwrap();
    assert_eq!(cancelled.state, TaskState::Cancelled);
    assert!(sup.task(&"p".into(), &"fix-the-parser-2".into()).is_none());
    // The stored row follows, which is what the issue loop reads to
    // open the issue again.
    store.apply_snapshot(&board, &snap).unwrap();
    let link = store.open_task_issues(&board).unwrap().remove(0);
    assert_eq!(link.task_state, Some(TaskState::Cancelled));
    assert_eq!(link.state, "claimed");
    // With the task cancelled, the issue loop's step for this link
    // opens the issue again (see api::task_issues::step tests).
    // Cancelling again is still fine.
    engine
        .control(&ws, "fix-the-parser-2", &TaskControl::Cancel)
        .await
        .unwrap();
    dispatch.place().await.unwrap();
    assert!(sup.task(&"p".into(), &"fix-the-parser-2".into()).is_none());

    // A task waiting for its agent to be chosen cancels the same way.
    let pooled = NewTask {
        title: "Write docs".into(),
        brief: "Document the parser.".into(),
        repo: Some("app".into()),
        agent: Some(AgentConfig {
            harness: "fake".into(),
            model: None,
            effort: None,
            pool: Some("team".into()),
        }),
        rule: None,
        skill: None,
    };
    assert!(matches!(
        engine.start_task(&ws, &pooled).await.unwrap().outcome,
        StartOutcome::Escalated { .. }
    ));
    engine
        .control(&ws, "write-docs", &TaskControl::Cancel)
        .await
        .unwrap();
    let snap = engine.snapshot(&ws).await.unwrap();
    assert_eq!(
        snap.tasks
            .iter()
            .find(|t| t.id == "write-docs")
            .unwrap()
            .state,
        TaskState::Cancelled
    );
    assert!(sup.task(&"p".into(), &"write-docs".into()).is_none());

    // After a restart of dispatch on the same log they stay cancelled.
    let hosts2 = Arc::new(MemoryHosts::default());
    hosts2.register(one_worker_host()).await.unwrap();
    let dispatch2 = NativeDispatch::open(
        DispatchParts {
            log: env.log(),
            host: "h".into(),
            hosts: hosts2,
            classifier: Arc::new(Given(answer)),
            quota: Arc::new(FixedQuota(Some(Default::default()))),
            families: ProviderFamilies::builtin(),
            settings: Settings::default(),
            pool: None,
            hold: None,
            pressure: None,
        },
        sup.clone(),
    )
    .await
    .unwrap();
    let engine2 = NativeEngine::new(env.log(), sup.clone()).with_dispatch(dispatch2);
    let snap = engine2.snapshot(&ws).await.unwrap();
    for id in ["fix-the-parser-2", "write-docs"] {
        assert_eq!(
            snap.tasks.iter().find(|t| t.id == id).unwrap().state,
            TaskState::Cancelled,
            "{id}"
        );
    }
    // The running task is untouched.
    assert_eq!(
        snap.tasks
            .iter()
            .find(|t| t.id == "fix-the-parser")
            .unwrap()
            .state,
        TaskState::Running
    );
}

/// A session backend whose snapshots hold the previous screen
/// until the test releases it by hand, so terminal output lands
/// late at an exact point: the pass sees the old screen with
/// the clock set back, and the change arrives between passes.
struct DelayedSessions {
    inner: PtySupervisor,
    holding: Arc<std::sync::atomic::AtomicBool>,
    hold: Arc<std::sync::Mutex<Option<quark_core::session::Snapshot>>>,
}

impl DelayedSessions {
    fn hold(&self) {
        self.holding
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn release(&self) {
        self.holding
            .store(false, std::sync::atomic::Ordering::SeqCst);
        *self.hold.lock().unwrap() = None;
    }
}

#[async_trait::async_trait]
impl quark_core::SessionBackend for DelayedSessions {
    fn name(&self) -> &'static str {
        "pty"
    }

    async fn create(
        &self,
        spec: &quark_core::session::SessionSpec,
    ) -> quark_core::Result<quark_core::session::SessionInfo> {
        self.inner.create(spec).await
    }

    async fn attach(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<Box<dyn quark_core::session::OutputStream>> {
        self.inner.attach(id).await
    }

    async fn input(
        &self,
        id: &quark_core::session::SessionId,
        bytes: &[u8],
    ) -> quark_core::Result<()> {
        self.inner.input(id, bytes).await
    }

    async fn resize(
        &self,
        id: &quark_core::session::SessionId,
        size: quark_core::session::TermSize,
    ) -> quark_core::Result<()> {
        self.inner.resize(id, size).await
    }

    async fn snapshot(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<quark_core::session::Snapshot> {
        if self.holding.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(snap) = self.hold.lock().unwrap().clone() {
                return Ok(snap);
            }
            let fresh = self.inner.snapshot(id).await?;
            *self.hold.lock().unwrap() = Some(fresh.clone());
            return Ok(fresh);
        }
        self.inner.snapshot(id).await
    }

    async fn kill(&self, id: &quark_core::session::SessionId) -> quark_core::Result<()> {
        self.inner.kill(id).await
    }

    async fn list(&self) -> quark_core::Result<Vec<quark_core::session::SessionInfo>> {
        self.inner.list().await
    }
}

/// A session backend that holds one task's session creation until the
/// test releases it, so a cancel can be raced against its spawn.
struct GatedSessions {
    inner: PtySupervisor,
    held_task: TaskId,
    released: Arc<std::sync::Mutex<bool>>,
}

#[async_trait::async_trait]
impl quark_core::SessionBackend for GatedSessions {
    fn name(&self) -> &'static str {
        "pty"
    }

    async fn create(
        &self,
        spec: &quark_core::session::SessionSpec,
    ) -> quark_core::Result<quark_core::session::SessionInfo> {
        if spec.task.as_ref() == Some(&self.held_task) {
            while !*self.released.lock().unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        self.inner.create(spec).await
    }

    async fn attach(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<Box<dyn quark_core::session::OutputStream>> {
        self.inner.attach(id).await
    }

    async fn input(
        &self,
        id: &quark_core::session::SessionId,
        bytes: &[u8],
    ) -> quark_core::Result<()> {
        self.inner.input(id, bytes).await
    }

    async fn resize(
        &self,
        id: &quark_core::session::SessionId,
        size: quark_core::session::TermSize,
    ) -> quark_core::Result<()> {
        self.inner.resize(id, size).await
    }

    async fn snapshot(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<quark_core::session::Snapshot> {
        self.inner.snapshot(id).await
    }

    async fn kill(&self, id: &quark_core::session::SessionId) -> quark_core::Result<()> {
        self.inner.kill(id).await
    }

    async fn list(&self) -> quark_core::Result<Vec<quark_core::session::SessionInfo>> {
        self.inner.list().await
    }
}

#[tokio::test]
async fn cancelling_at_the_moment_of_a_start_cancels_the_started_worker() {
    let env = Env::new();
    let gate: Arc<GatedSessions> = Arc::new(GatedSessions {
        inner: PtySupervisor::new(),
        held_task: "fix-the-parser-2".into(),
        released: Arc::new(std::sync::Mutex::new(false)),
    });
    let sup = Arc::new(
        env.supervisor(gate.clone() as Arc<dyn quark_core::SessionBackend>)
            .await,
    );
    let hosts = Arc::new(MemoryHosts::default());
    hosts.register(one_worker_host()).await.unwrap();
    let answer = Classification::Answered {
        answer: Answer {
            choice: "rule_1".into(),
            confidence: 0.9,
            probabilities: Default::default(),
            model: Some("jev-1".into()),
            latency_ms: None,
            input_tokens: None,
            output_tokens: None,
        },
    };
    let dispatch = NativeDispatch::open(
        DispatchParts {
            log: env.log(),
            host: "h".into(),
            hosts,
            classifier: Arc::new(Given(answer)),
            quota: Arc::new(FixedQuota(Some(Default::default()))),
            families: ProviderFamilies::builtin(),
            settings: Settings::default(),
            pool: None,
            hold: None,
            pressure: None,
        },
        sup.clone(),
    )
    .await
    .unwrap();
    let engine =
        Arc::new(NativeEngine::new(env.log(), sup.clone()).with_dispatch(dispatch.clone()));
    let root = env.dir.path().join("ws");
    std::fs::create_dir_all(root.join("repos")).unwrap();
    std::os::unix::fs::symlink(&env.repo, root.join("repos/app")).unwrap();
    let ws = WorkspaceRef {
        project_id: "p".into(),
        root: root.clone(),
    };
    engine.set_crew_dispatch(&ws, RULES).await.unwrap();
    let task = NewTask {
        title: "Fix the parser".into(),
        brief: "It drops trailing commas.".into(),
        repo: None,
        agent: None,
        rule: None,
        skill: None,
    };
    assert!(matches!(
        engine.start_task(&ws, &task).await.unwrap().outcome,
        StartOutcome::Started { .. }
    ));
    assert_eq!(
        engine.start_task(&ws, &task).await.unwrap().task_id,
        "fix-the-parser-2"
    );
    // Free the only slot; the next placement starts the queued task,
    // but its session is held by the gate.
    engine
        .control(&ws, "fix-the-parser", &TaskControl::Cancel)
        .await
        .unwrap();
    let placing = {
        let dispatch = dispatch.clone();
        tokio::spawn(async move { dispatch.place().await })
    };
    // The spawn records the task before creating its session, and
    // holds the dispatcher's lock until it finishes.
    eventually("the second task is spawning", async || {
        sup.task(&"p".into(), &"fix-the-parser-2".into()).is_some()
    })
    .await;
    let cancelling = {
        let engine = engine.clone();
        let ws = ws.clone();
        tokio::spawn(async move {
            engine
                .control(&ws, "fix-the-parser-2", &TaskControl::Cancel)
                .await
        })
    };
    // The cancel waits on the dispatcher's lock while the spawn runs.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(!cancelling.is_finished());
    *gate.released.lock().unwrap() = true;
    placing.await.unwrap().unwrap();
    cancelling.await.unwrap().unwrap();
    let (record, worker) = sup.task(&"p".into(), &"fix-the-parser-2".into()).unwrap();
    assert_eq!(record.state, TaskState::Cancelled);
    assert!(
        worker.current.as_ref().is_some_and(|g| g.exited.is_some()),
        "the started worker's session was stopped"
    );
}

#[tokio::test]
async fn a_queued_task_cancelled_before_any_row_shows_once_as_cancelled() {
    let env = Env::new();
    let sup = Arc::new(env.supervisor(Arc::new(PtySupervisor::new())).await);
    let hosts = Arc::new(MemoryHosts::default());
    hosts.register(one_worker_host()).await.unwrap();
    let answer = Classification::Answered {
        answer: Answer {
            choice: "rule_1".into(),
            confidence: 0.9,
            probabilities: Default::default(),
            model: Some("jev-1".into()),
            latency_ms: None,
            input_tokens: None,
            output_tokens: None,
        },
    };
    let dispatch = NativeDispatch::open(
        DispatchParts {
            log: env.log(),
            host: "h".into(),
            hosts,
            classifier: Arc::new(Given(answer)),
            quota: Arc::new(FixedQuota(Some(Default::default()))),
            families: ProviderFamilies::builtin(),
            settings: Settings::default(),
            pool: None,
            hold: None,
            pressure: None,
        },
        sup.clone(),
    )
    .await
    .unwrap();
    let engine =
        Arc::new(NativeEngine::new(env.log(), sup.clone()).with_dispatch(dispatch.clone()));
    let root = env.dir.path().join("ws");
    std::fs::create_dir_all(root.join("repos")).unwrap();
    std::os::unix::fs::symlink(&env.repo, root.join("repos/app")).unwrap();
    let ws = WorkspaceRef {
        project_id: "p".into(),
        root: root.clone(),
    };
    engine.set_crew_dispatch(&ws, RULES).await.unwrap();
    let task = NewTask {
        title: "Fix the parser".into(),
        brief: "It drops trailing commas.".into(),
        repo: None,
        agent: None,
        rule: None,
        skill: None,
    };
    assert!(matches!(
        engine.start_task(&ws, &task).await.unwrap().outcome,
        StartOutcome::Started { .. }
    ));
    assert_eq!(
        engine.start_task(&ws, &task).await.unwrap().task_id,
        "fix-the-parser-2"
    );

    // The store has never seen the queued task: no row yet.
    let store = Store::open_in_memory().unwrap();
    let board = store
        .create_project(quark_systems::CreateProject {
            name: "Quark".into(),
            goal: None,
            workspace_path: Some(ws.root.display().to_string()),
            repos: vec![],
            agent_config: None,
            dispatch_preset: None,
            delivery: None,
        })
        .unwrap()
        .id;
    engine
        .control(&ws, "fix-the-parser-2", &TaskControl::Cancel)
        .await
        .unwrap();
    let snap = engine.snapshot(&ws).await.unwrap();
    let seen: Vec<_> = snap
        .tasks
        .iter()
        .filter(|t| t.id == "fix-the-parser-2")
        .collect();
    assert_eq!(
        seen.len(),
        1,
        "the snapshot lists it once: {:?}",
        snap.tasks
    );
    assert_eq!(seen[0].state, TaskState::Cancelled);
    // The store takes the snapshot: one row, cancelled.
    store.apply_snapshot(&board, &snap).unwrap();
    let id = store
        .task_ids_by_engine(&board)
        .unwrap()
        .get("fix-the-parser-2")
        .unwrap()
        .clone();
    assert_eq!(store.get_task(&id).unwrap().state, TaskState::Cancelled);

    // Snapshots taken while a cancel runs never hold an id twice.
    // Fixed rounds, no sleeps: each round starts a task that waits,
    // cancels it in the background, and snapshots until the cancel
    // has landed.
    for round in 0..20 {
        let title = format!("Race {round}");
        let waiting = NewTask {
            title: title.clone(),
            brief: "Race against the cancel.".into(),
            repo: None,
            agent: None,
            rule: None,
            skill: None,
        };
        let id = engine.start_task(&ws, &waiting).await.unwrap().task_id;
        let cancelling = {
            let engine = engine.clone();
            let ws = ws.clone();
            let id = id.clone();
            tokio::spawn(async move { engine.control(&ws, &id, &TaskControl::Cancel).await })
        };
        for _ in 0..10 {
            let snap = engine.snapshot(&ws).await.unwrap();
            let mut ids: Vec<&str> = snap.tasks.iter().map(|t| t.id.as_str()).collect();
            ids.sort_unstable();
            assert!(
                ids.windows(2).all(|w| w[0] != w[1]),
                "round {round}: snapshot holds an id twice: {ids:?}"
            );
        }
        cancelling.await.unwrap().unwrap();
    }
}
