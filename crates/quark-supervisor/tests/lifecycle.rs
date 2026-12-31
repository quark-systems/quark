//! The supervisor against real pseudo-terminals, real git worktrees and the
//! SQLite event log, with a shell script standing in for the agent.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::Duration;

use common::{eventually, git, received, write_script, Env};
use quark_core::session::{SessionBackend, SessionSpec};
use quark_core::worker::{Transport, WorkerMessage};
use quark_core::worktree::ReturnOutcome;
use quark_core::{CoreError, NewEvent, ProjectId, Seq, TaskEvent, TaskId, WorkerProtocol};
use quark_sessions::pty::PtySupervisor;
use quark_supervisor::{
    Cause, Conversations, Nudge, Relaunch, SpawnRequest, SteerStatus, Supervisor, SupervisorEvent,
};
use quark_systems::TaskState;
use quark_worker::WorkerIdentity;

fn ids(task: &str) -> (ProjectId, TaskId) {
    (ProjectId::from("p"), TaskId::from(task))
}

/// Tick until the task's current generation is no longer `before`:
/// recovery and wakes now run as background jobs, so a pass only
/// starts them. Polling ticks never starts a second job for the task.
async fn new_generation(sup: &Supervisor, p: &ProjectId, t: &TaskId, before: &str) {
    eventually("a new generation", async || {
        sup.tick().await.unwrap();
        sup.task(p, t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.id != before)
    })
    .await;
}

/// Tick until the task is no longer parked.
async fn unparked(sup: &Supervisor, p: &ProjectId, t: &TaskId) {
    eventually("unparked", async || {
        sup.tick().await.unwrap();
        sup.task(p, t).unwrap().1.parked_since().is_none()
    })
    .await;
}

#[tokio::test]
async fn spawn_steer_decide_and_ship() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");

    let w = sup.spawn(env.request("t1")).await.unwrap();
    let wt = w.worktree.clone().unwrap();
    assert_ne!(wt.path, env.repo);
    assert!(wt.path.join(".git").is_file(), "a linked worktree");
    assert_eq!(
        git(&wt.path, &["branch", "--show-current"]).trim(),
        "quark/t1"
    );
    let g = w.current.clone().unwrap();
    assert_eq!(g.cause, Cause::Spawn);
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    sup.steer(&p, &t, "ask now", None).await.unwrap();
    eventually("a decision", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    assert!(sup.task(&p, &t).unwrap().0.open_decisions.contains("k1"));
    // The worker reported after the steer reached it: answered.
    let ask = sup.task(&p, &t).unwrap().1.steers[0].clone();
    assert_eq!(ask.text, "ask now");
    assert_eq!(ask.status(), SteerStatus::Answered);
    assert!(ask.delivered_at.is_some() && ask.answered_at >= ask.delivered_at);

    sup.answer(&p, &t, "k1", "left", "user", None)
        .await
        .unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
    eventually("the answer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Answer to [k1]: left")
    })
    .await;

    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(
        record.pull_request.as_deref(),
        Some("https://github.com/o/r/pull/7")
    );
    assert!(worker.undelivered().next().is_none());
    // Nothing above ended the session or started another.
    assert_eq!(worker.current.unwrap().id, g.id);
}

#[tokio::test]
async fn workers_start_with_the_deployments_variables_once_it_has_some() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let config = env.config();
    let deployment = config.deployment_env.clone();
    let sup = env.supervisor_with(pty.clone(), config).await;
    let says = async |task: &str, want: &str| {
        let (p, t) = ids(task);
        let g = sup.spawn(env.request(task)).await.unwrap().current.unwrap();
        eventually("the brief", async || {
            received(&env, task, &g.id)
                .iter()
                .any(|l| l == "Fix the parser.")
        })
        .await;
        sup.steer(&p, &t, "printenv").await.unwrap();
        eventually(want, async || {
            received(&env, task, &g.id).iter().any(|l| l == want)
        })
        .await;
    };
    // None set: a worker starts as it always has.
    says("t1", "SIDECAR_URL=").await;
    // Set while the supervisor runs: the next launch has them.
    deployment.set(std::collections::BTreeMap::from([(
        "SIDECAR_URL".to_string(),
        "http://127.0.0.1:4141".to_string(),
    )]));
    says("t2", "SIDECAR_URL=http://127.0.0.1:4141").await;
}

#[tokio::test]
async fn steer_now_interrupts_the_turn_then_sends_the_message() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "esc".into();
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    sup.steer_now(&p, &t, "stop and rebase", None)
        .await
        .unwrap();
    eventually("the message", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "stop and rebase")
    })
    .await;
    let lines = received(&env, "t1", &g.id);
    let at = lines.iter().position(|l| l == "stop and rebase").unwrap();
    assert_eq!(lines[at - 1], "<interrupt>", "{lines:?}");
    let (_, worker) = sup.task(&p, &t).unwrap();
    assert!(worker.undelivered().next().is_none());
    assert_eq!(worker.current.unwrap().id, g.id, "the worker keeps running");
}

#[tokio::test]
async fn daemon_crash_adopts_the_running_worker() {
    let env = Env::new();
    // The PTY supervisor stands in for quark-ptyd: it outlives the daemon.
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let g = {
        let sup = env.supervisor(pty.clone()).await;
        let w = sup.spawn(env.request("t1")).await.unwrap();
        w.current.unwrap()
    };

    let sup = env.supervisor(pty.clone()).await;
    assert_eq!(sup.recover().await.unwrap(), 0);
    let tick = sup.tick().await.unwrap();
    assert_eq!(tick.recovered, 0);
    assert_eq!(tick.exited, 0);
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert_eq!(worker.current.unwrap().id, g.id);

    sup.steer(&p, &t, "still there?", None).await.unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "still there?")
    })
    .await;
}

#[tokio::test]
async fn lost_sessions_are_relaunched_with_waiting_messages() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let old = {
        let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
        sup.spawn(env.request("t1")).await.unwrap().current.unwrap()
    };
    // The session server went away with the daemon (tmux loss, reboot).
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    // A message sent before the supervisor notices: recorded, not lost.
    sup.steer(&p, &t, "remember the schema", None)
        .await
        .unwrap();
    sup.recover().await.unwrap();
    // Recovery runs as a background job: wait for a pass to notice
    // the exit (and start the job) rather than asserting on one tick.
    let mut exited = 0;
    for _ in 0..50 {
        exited = sup.tick().await.unwrap().exited;
        if exited == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(exited, 1);
    new_generation(&sup, &p, &t, &old.id).await;

    let (record, worker) = sup.task(&p, &t).unwrap();
    let new = worker.current.clone().unwrap();
    assert_ne!(new.id, old.id);
    assert_eq!(new.cause, Cause::Recover);
    assert_eq!(record.state, TaskState::Running);
    // `Started` follows `Launched` in the same launch, but a pass
    // can see the new current generation before it is recorded.
    eventually("record generation follows", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .0
            .generation
            .as_deref()
            .is_some_and(|g| g == new.id)
    })
    .await;
    assert_eq!(worker.recoveries, 1);
    eventually("message delivered in the new brief", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.undelivered().next().is_none()
    })
    .await;
    eventually("the relaunched brief", async || {
        let got = received(&env, "t1", &new.id);
        got.iter()
            .any(|l| l.starts_with("Your previous session ended"))
            && got.iter().any(|l| l == "- remember the schema")
            && got.iter().any(|l| l == "Fix the parser.")
    })
    .await;

    // A message from the replaced worker is recorded but refused.
    let err = sup
        .recorder()
        .receive(quark_worker::WorkerIdentity::new("t1", &old.id).envelope(
            quark_core::worker::Transport::Mcp,
            quark_core::worker::WorkerMessage::Learned { fact: "x".into() },
        ))
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Refused(_)), "{err}");
}

/// Finds a conversation in every worktree.
struct Logged;

impl Conversations for Logged {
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

#[tokio::test]
async fn lost_sessions_resume_their_conversation() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let first = {
        let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
        sup.spawn(env.request("t1")).await.unwrap().current.unwrap()
    };
    eventually("the first worker", async || {
        received(&env, "t1", &first.id).contains(&"args: ".to_string())
    })
    .await;
    // The session server went away (a reboot); the harness has logged the
    // worker's conversation in its worktree.
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_conversations(Arc::new(Logged));
    sup.steer(&p, &t, "remember the schema", None)
        .await
        .unwrap();
    sup.recover().await.unwrap();
    new_generation(&sup, &p, &t, &first.id).await;

    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    eventually("the resumed worker", async || {
        let got = received(&env, "t1", &new.id);
        got.contains(&"args: --continue".to_string())
            && got.iter().any(|l| {
                l.starts_with("Your previous session ended. This is the same conversation, resumed")
            })
            && got.iter().any(|l| l == "- remember the schema")
    })
    .await;
    // The conversation has the brief already.
    assert!(!received(&env, "t1", &new.id).contains(&"Fix the parser.".to_string()));
}

/// A worker that dies with one message read and one never read: a
/// resumed recovery gets only the unread one, a fresh recovery gets
/// both, in order. The first supervisor is dropped, as in
/// `lost_sessions_resume_their_conversation`, so recovery relaunches
/// the worker without a steer that would kill the new one too.
async fn died_with_read_and_unread(env: &Env) -> (ProjectId, TaskId) {
    let (p, t) = ids("t1");
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "read me", None).await.unwrap();
    eventually("the first message", async || {
        received(env, "t1", &first.id).contains(&"read me".to_string())
    })
    .await;
    // The worker starts a turn on it: read, but not answered.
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
    let w = sup.task(&p, &t).unwrap().1;
    let read = w.steers.iter().find(|s| s.text == "read me").unwrap();
    assert_eq!(read.status(), SteerStatus::Read);
    // Delivered, but no turn starts on it.
    sup.steer(&p, &t, "never read me", None).await.unwrap();
    eventually("the second message", async || {
        received(env, "t1", &first.id).contains(&"never read me".to_string())
    })
    .await;
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    let unread = w.steers.iter().find(|s| s.text == "never read me").unwrap();
    assert_eq!(unread.status(), SteerStatus::Delivered);
    (p, t)
}

#[tokio::test]
async fn recovery_resuming_hands_over_only_the_unread_message() {
    let env = Env::new();
    let (p, t) = died_with_read_and_unread(&env).await;
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_conversations(Arc::new(Logged));
    sup.recover().await.unwrap();
    // Recovery runs as a background job: wait for its pass to report it.
    let mut recovered = 0;
    for _ in 0..50 {
        recovered = sup.tick().await.unwrap().recovered;
        if recovered == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(recovered, 1);
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    eventually("the resumed worker", async || {
        let got = received(&env, "t1", &new.id);
        got.contains(&"args: --continue".to_string())
            && got.contains(&"- never read me".to_string())
    })
    .await;
    let got = received(&env, "t1", &new.id);
    assert!(
        !got.contains(&"- read me".to_string()),
        "a resumed session already has it: {got:?}"
    );
}

#[tokio::test]
async fn recovery_fresh_hands_over_read_and_unread_in_order() {
    let env = Env::new();
    let (p, t) = died_with_read_and_unread(&env).await;
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    sup.recover().await.unwrap();
    // Recovery runs as a background job: wait for its pass to report it.
    let mut recovered = 0;
    for _ in 0..50 {
        recovered = sup.tick().await.unwrap().recovered;
        if recovered == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(recovered, 1);
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    eventually("the fresh worker", async || {
        let got = received(&env, "t1", &new.id);
        got.contains(&"- read me".to_string()) && got.contains(&"- never read me".to_string())
    })
    .await;
    let got = received(&env, "t1", &new.id);
    assert!(
        got.iter().position(|l| l == "- read me").unwrap()
            < got.iter().position(|l| l == "- never read me").unwrap(),
        "oldest first: {got:?}"
    );
    assert!(got.contains(&"Fix the parser.".to_string()));
}

/// A replacement worker that reports `done` as soon as it starts must
/// answer a handed-over message and stay answered: the delivery is
/// recorded before the brief is typed, so the early report cannot be
/// undone by a delivery recorded after it. A concurrent tick polls the
/// status file while `type_brief` waits for the agent to be ready.
#[tokio::test]
async fn a_replacement_that_reports_done_at_once_stays_answered() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = Arc::new(env.supervisor(pty.clone()).await);
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    eventually("the message to reach the first worker", async || {
        received(&env, "t1", &first.id).contains(&"fix it".to_string())
    })
    .await;

    // The replacement prints its idle pattern and reports done at
    // once, before its brief is typed.
    let mut env = env;
    paste_agent(
        &mut env,
        r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "ready for work"
echo "done: finished" >> "$QUARK_STATUS_FILE"
while IFS= read -r line; do
  clean=$(printf '%s' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g')
  printf '%s\n' "$clean" >> "$dir/received"
done
"#,
        "none",
    );
    let mut config = env.config();
    config.ready_settle = std::time::Duration::from_secs(2);
    let sup = Arc::new(env.supervisor_with(pty.clone(), config).await);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let poller = {
        let sup = sup.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = sup.tick().await;
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
    };
    let result = sup.relaunch(&p, &t, Relaunch::default()).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = poller.await;
    result.unwrap();
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    let steer = w.steers.iter().find(|s| s.text == "fix it").unwrap();
    assert_eq!(
        steer.delivered_to.as_deref(),
        Some(w.current.as_ref().unwrap().id.as_str())
    );
    assert_eq!(steer.status(), SteerStatus::Answered);
}

/// The ids a harness's database still holds, shared so a test can drop one
/// (a deleted session) between recoveries. `unknown` makes the check
/// "cannot tell" (a locked database) until cleared.
struct ById {
    known: Arc<std::sync::Mutex<Vec<String>>>,
    unknown: Arc<std::sync::Mutex<bool>>,
}

impl ById {
    fn new() -> Self {
        Self {
            known: Arc::new(std::sync::Mutex::new(Vec::new())),
            unknown: Arc::new(std::sync::Mutex::new(false)),
        }
    }
    fn keep(&self, id: &str) {
        self.known.lock().unwrap().push(id.to_string());
    }
    fn cannot_tell(&self, yes: bool) {
        *self.unknown.lock().unwrap() = yes;
    }
    fn shared(&self) -> ById {
        ById {
            known: self.known.clone(),
            unknown: self.unknown.clone(),
        }
    }
}

impl Conversations for ById {
    fn exists(
        &self,
        _: &quark_core::harness::HarnessManifest,
        _: &std::path::Path,
        _: &std::collections::BTreeMap<String, String>,
        _: Option<std::time::SystemTime>,
    ) -> bool {
        false
    }
    fn session_state(
        &self,
        _: &quark_core::harness::HarnessManifest,
        session: &str,
    ) -> quark_harness::opencode::SessionState {
        use quark_harness::opencode::SessionState;
        if *self.unknown.lock().unwrap() {
            SessionState::Unknown
        } else if self.known.lock().unwrap().iter().any(|x| x == session) {
            SessionState::Present
        } else {
            SessionState::Absent
        }
    }
}

fn ses_request(env: &Env, task: &str) -> quark_supervisor::SpawnRequest {
    let mut req = env.request(task);
    req.assignment.harness = "ses".into();
    req.assignment.model = Some("genesis/glimmer".into());
    req.assignment.effort = None;
    req
}

/// A worker that resumes by an id Quark chose keeps that id, and its model,
/// generation after generation; the note is sent once, as a new message.
#[tokio::test]
async fn resume_by_session_id_carries_the_id_twice() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let first = {
        let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
        sup.spawn(ses_request(&env, "t1"))
            .await
            .unwrap()
            .current
            .unwrap()
    };
    let id = first.agent_session.clone().expect("a session id");
    assert!(id.starts_with("ses_"));
    assert_eq!(first.model.as_deref(), Some("genesis/glimmer"));

    let known = ById::new();
    known.keep(&id);
    for _ in 0..2 {
        let sup = env
            .supervisor(Arc::new(PtySupervisor::new()))
            .await
            .with_conversations(Arc::new(known.shared()));
        sup.recover().await.unwrap();
        new_generation(&sup, &p, &t, &first.id).await;
        let new = sup.task(&p, &t).unwrap().1.current.unwrap();
        assert_eq!(new.cause, Cause::Recover);
        assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
        assert_eq!(new.model.as_deref(), Some("genesis/glimmer"));
        eventually("the resumed worker", async || {
            received(&env, "t1", &new.id).iter().any(|l| {
                l.starts_with(&format!(
                    "args: --model genesis/glimmer --session {id} --prompt=Your previous session ended. This is the same conversation, resumed"
                ))
            })
        })
        .await;
        let got = received(&env, "t1", &new.id);
        assert!(!got.contains(&"Fix the parser.".to_string()), "{got:?}");
        assert!(
            !got.iter().any(|l| l.contains("--continue")),
            "never --continue: {got:?}"
        );
        assert_eq!(
            got.iter()
                .filter(|l| l.contains("same conversation, resumed"))
                .count(),
            1,
            "the note arrives once: {got:?}"
        );
    }
}

fn g_agent_session(w: &quark_supervisor::Worker) -> Option<&str> {
    w.current.as_ref()?.agent_session.as_deref()
}

/// A worker whose own OpenCode server is gone (its screen still
/// alive) is ended and recovered on the same session id; when the
/// session is claimed by another server, recovery waits and the
/// coordinator is told once, until the mark clears.
#[tokio::test]
async fn a_dead_opencode_server_is_recovered_and_a_live_elsewhere_session_is_held() {
    use quark_harness::opencode::ServerState;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};
    let env = Env::new();
    let (p, t) = ids("t1");
    let db = env.dir.path().join("opencode.db");
    let probe = StdArc::new(StdMutex::new(ServerState::Present));
    let probe_calls = StdArc::new(std::sync::atomic::AtomicUsize::new(0));
    let known = ById::new();
    async fn make_sup(
        env: &Env,
        known: &ById,
        probe: &StdArc<StdMutex<ServerState>>,
        probe_calls: &StdArc<std::sync::atomic::AtomicUsize>,
        db: &std::path::Path,
    ) -> Supervisor {
        let mut config = env.config();
        config.opencode_db = Some(db.to_path_buf());
        config.server_check_every = std::time::Duration::ZERO;
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_conversations(StdArc::new(known.shared()))
            .with_server_probe({
                let probe = probe.clone();
                let probe_calls = probe_calls.clone();
                StdArc::new(move |_| {
                    probe_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    *probe.lock().unwrap()
                })
            })
    }
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    let sup = make_sup(&env, &known, &probe, &probe_calls, &db).await;
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    known.keep(&id);
    let started_ms = first
        .started_at
        .expect("started")
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // The session in the database, claimed by this worker's server.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
        )
        .unwrap();
        con.execute(
            "INSERT INTO session_v2 VALUES (?1, '/w', ?2, NULL)",
            rusqlite::params![id, started_ms + 1000],
        )
        .unwrap();
        drop(con);
    }
    // One Present check records the baseline claim.
    sup.tick().await.unwrap();
    // The server is gone twice: only this screen is ended, the exit
    // is recorded, and recovery resumes the same session.
    *probe.lock().unwrap() = ServerState::Gone;
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    // The exit is recorded and recovery runs as a background job.
    eventually("recovered after a dead server", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    let new = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    assert_ne!(new.id, first.id);
    assert_eq!(new.cause, Cause::Recover);
    assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
    assert!(sup.task(&p, &t).unwrap().1.health().is_none());
    // The new generation's server is seen present once, then the
    // session is claimed by another server and this server dies.
    // Recovery may still hold the task's lock, and a pass leaves
    // out a task whose lock is taken: a `Present` pass skipped
    // that way notes nothing, and later `Gone` passes then do
    // not count. Wait until a pass actually asks the probe for
    // the new generation before moving on to `Gone`.
    *probe.lock().unwrap() = ServerState::Present;
    let present_before = probe_calls.load(std::sync::atomic::Ordering::SeqCst);
    eventually("present noted for the new generation", async || {
        sup.tick().await.unwrap();
        probe_calls.load(std::sync::atomic::Ordering::SeqCst) > present_before
    })
    .await;
    {
        // A claim after the first Gone check can only be another
        // server's: this worker's own claims all predate its death.
        let foreign = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
            + 60_000;
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_busy = ?2, time_suspended = ?2 WHERE id = ?1",
            rusqlite::params![id, foreign],
        )
        .unwrap();
        drop(con);
    }
    *probe.lock().unwrap() = ServerState::Gone;
    // Two Gone checks end this screen; recovery then holds.
    // Wait for the exit to be recorded instead of counting passes.
    eventually("the exit recorded", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w.current.as_ref().unwrap().exited.is_some());
    assert_eq!(
        w.health().map(|u| u.reason.as_str()),
        Some(quark_supervisor::Supervisor::LIVE_REASON)
    );
    // A restart of quarkd forgets nothing: still held, told once.
    let sup2 = make_sup(&env, &known, &probe, &probe_calls, &db).await;
    sup2.tick().await.unwrap();
    let w = sup2.task(&p, &t).unwrap().1;
    assert!(w.current.as_ref().unwrap().exited.is_some());
    assert_eq!(
        w.health().map(|u| u.reason.as_str()),
        Some(quark_supervisor::Supervisor::LIVE_REASON)
    );
    // A message sent while held is not lost: it reaches the
    // resumed worker after the hold ends.
    sup2.steer(&p, &t, "check the hold", None).await.unwrap();
    // The other server's run ends (mark clears): recovered, healthy.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_suspended = NULL WHERE id = ?1",
            rusqlite::params![id],
        )
        .unwrap();
        drop(con);
    }
    eventually("recovered after the mark clears", async || {
        sup2.tick().await.unwrap();
        let w = sup2.task(&p, &t).unwrap().1;
        w.current.as_ref().is_some_and(|g| g.exited.is_none())
            && g_agent_session(&w) == Some(id.as_str())
            && w.health().is_none()
    })
    .await;
    let w = sup2.task(&p, &t).unwrap().1;
    assert_eq!(
        w.current.as_ref().unwrap().agent_session.as_deref(),
        Some(id.as_str())
    );
    assert!(w.current.as_ref().unwrap().exited.is_none());
    assert!(w.health().is_none());
    eventually("the held message", async || {
        sup2.tick().await.unwrap();
        received(&env, "t1", &w.current.as_ref().unwrap().id)
            .iter()
            .any(|l| l.contains("check the hold"))
    })
    .await;
}

/// Death in the middle of a second turn, after quarkd restarted:
/// the steer read proves the generation ran, the claim predates
/// the first Gone, and recovery happens without a hold.
#[tokio::test]
async fn a_dead_server_after_a_restart_is_recovered_without_a_hold() {
    use quark_harness::opencode::ServerState;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};
    let env = Env::new();
    let (p, t) = ids("t1");
    let db = env.dir.path().join("opencode.db");
    let probe = StdArc::new(StdMutex::new(ServerState::Present));
    let known = ById::new();
    async fn make_sup(
        env: &Env,
        known: &ById,
        probe: &StdArc<StdMutex<ServerState>>,
        db: &std::path::Path,
    ) -> Supervisor {
        let mut config = env.config();
        config.opencode_db = Some(db.to_path_buf());
        config.server_check_every = std::time::Duration::ZERO;
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_conversations(StdArc::new(known.shared()))
            .with_server_probe({
                let probe = probe.clone();
                StdArc::new(move |_| *probe.lock().unwrap())
            })
    }
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    let sup = make_sup(&env, &known, &probe, &db).await;
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    known.keep(&id);
    // Second turn: a steer the worker reads (the fake agent reports
    // `working`), so the generation is proven to have run.
    sup.steer(&p, &t, "resume now", None).await.unwrap();
    eventually("the steer read", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .any(|s| s.read_at.is_some())
    })
    .await;
    // The session's claim is this worker's own second turn.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
        )
        .unwrap();
        // Stamp the claim with the generation's own last turn, not the
        // wall clock: a claim more than CLAIM_BUSY_TOLERANCE_MS after
        // the last turn reads as "cannot tell", so writing it later
        // than the turn (however slow this setup runs) would hold the
        // session instead of recovering it.
        let worker = sup.task(&p, &t).unwrap().1;
        let last_turn = worker
            .current
            .as_ref()
            .and_then(|g| g.last_turn_at)
            .or_else(|| worker.steers.iter().filter_map(|s| s.read_at).max())
            .expect("the steer was read");
        let now = last_turn
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        con.execute(
            "INSERT INTO session_v2 VALUES (?1, '/w', ?2, ?2)",
            rusqlite::params![id, now],
        )
        .unwrap();
        drop(con);
    }
    *probe.lock().unwrap() = ServerState::Gone;
    // quarkd restarts: a fresh supervisor, no watch, no baseline.
    let sup2 = make_sup(&env, &known, &probe, &db).await;
    sup2.tick().await.unwrap();
    sup2.tick().await.unwrap();
    sup2.tick().await.unwrap();
    eventually("recovered after a restart", async || {
        sup2.tick().await.unwrap();
        let w = sup2.task(&p, &t).unwrap().1;
        w.current
            .as_ref()
            .is_some_and(|g| g.id != first.id && g.exited.is_none())
    })
    .await;
    let w = sup2.task(&p, &t).unwrap().1;
    assert_eq!(
        w.current.as_ref().unwrap().agent_session.as_deref(),
        Some(id.as_str())
    );
    assert!(w.current.as_ref().unwrap().exited.is_none());
    assert!(w.health().is_none());
}

/// A worker host whose server answer goes Present, then Gone
/// twice, is ended and recovered with the real interval
/// semantics: the background ask counts, and recovery asks the
/// relay afresh.
#[tokio::test]
async fn a_host_server_gone_twice_is_ended_and_recovered() {
    use quark_harness::opencode::{Claimed, ServerState};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct FakePlace {
        dir: std::path::PathBuf,
        calls: Arc<AtomicUsize>,
        gone_after: usize,
    }
    #[async_trait::async_trait]
    impl quark_supervisor::HostPlace for FakePlace {
        fn state_dir(&self) -> std::path::PathBuf {
            self.dir.clone()
        }
        fn worker_urls(&self) -> quark_supervisor::WorkerUrls {
            quark_supervisor::WorkerUrls {
                base: "http://127.0.0.1:1".into(),
            }
        }
        async fn write_private(
            &self,
            path: &std::path::Path,
            bytes: &[u8],
        ) -> quark_core::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, bytes).unwrap();
            Ok(())
        }
        async fn read_from(
            &self,
            path: &std::path::Path,
            offset: u64,
        ) -> quark_core::Result<(u64, Vec<u8>)> {
            let bytes = std::fs::read(path).unwrap_or_default();
            let start = offset.min(bytes.len() as u64);
            Ok((start, bytes[start as usize..].to_vec()))
        }
        async fn remove(&self, path: &std::path::Path) -> quark_core::Result<()> {
            let _ = std::fs::remove_file(path);
            Ok(())
        }
        async fn prepare(
            &self,
            _m: &quark_core::HarnessManifest,
            _f: &std::path::Path,
            _e: &std::collections::BTreeMap<String, String>,
        ) -> quark_core::Result<Option<bool>> {
            Ok(Some(true))
        }
        async fn opencode_server(
            &self,
            _pid: u32,
            _session: &str,
            _gone: Option<i64>,
            _busy: Option<i64>,
            _mark_only: bool,
        ) -> quark_core::Result<Option<quark_supervisor::hosts::ServerAnswer>> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(Some(quark_supervisor::hosts::ServerAnswer {
                state: if n < self.gone_after {
                    ServerState::Present
                } else {
                    ServerState::Gone
                },
                claimed: Claimed::NotLive,
                claim_ms: None,
                now_ms: Some(
                    std::time::SystemTime::now()
                        .duration_since(std::time::SystemTime::UNIX_EPOCH)
                        .unwrap()
                        .as_millis() as i64,
                ),
            }))
        }
    }
    struct FakeHosts {
        place: Arc<FakePlace>,
    }
    #[async_trait::async_trait]
    impl quark_supervisor::WorkerHosts for FakeHosts {
        async fn ready(
            &self,
            _h: &quark_core::HostId,
        ) -> quark_core::Result<Arc<dyn quark_supervisor::HostPlace>> {
            Ok(self.place.clone())
        }
        fn connected(
            &self,
            _h: &quark_core::HostId,
        ) -> Option<Arc<dyn quark_supervisor::HostPlace>> {
            Some(self.place.clone())
        }
        fn wake(&self, _h: &quark_core::HostId) {}
    }
    let env = Env::new();
    let (p, t) = ids("t1");
    let calls = Arc::new(AtomicUsize::new(0));
    let place = Arc::new(FakePlace {
        dir: env.dir.path().join("host-state"),
        calls: calls.clone(),
        gone_after: 2,
    });
    let mut config = env.config();
    config.server_check_every = std::time::Duration::from_millis(500);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(FakeHosts {
            place: place.clone(),
        }));
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.host = Some(quark_core::HostId::from("h1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    // Present, then Gone twice (each at least one interval apart).
    let mut recovered = None;
    for _ in 0..40 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if let Some(g) = sup.task(&p, &t).unwrap().1.current.clone() {
            if g.id != first.id {
                recovered = Some(g);
                break;
            }
        }
    }
    let new = recovered.expect("the host worker was not recovered");
    assert_eq!(new.cause, Cause::Recover);
    assert!(
        calls.load(Ordering::SeqCst) >= 3,
        "the host was asked only {} times",
        calls.load(Ordering::SeqCst)
    );
}

/// During the "cannot tell" hold the claim moves: this worker's
/// server is gone, so that is another server. No second worker
/// starts; when the mark clears, the worker is recovered.
#[tokio::test]
async fn a_moved_claim_during_the_hold_stays_held_until_the_mark_clears() {
    use quark_harness::opencode::ServerState;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};
    let env = Env::new();
    let (p, t) = ids("t1");
    let db = env.dir.path().join("opencode.db");
    let probe = StdArc::new(StdMutex::new(ServerState::Present));
    let known = ById::new();
    async fn make_sup(
        env: &Env,
        known: &ById,
        probe: &StdArc<StdMutex<ServerState>>,
        db: &std::path::Path,
    ) -> Supervisor {
        let mut config = env.config();
        config.opencode_db = Some(db.to_path_buf());
        config.server_check_every = std::time::Duration::ZERO;
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_conversations(StdArc::new(known.shared()))
            .with_server_probe({
                let probe = probe.clone();
                StdArc::new(move |_| *probe.lock().unwrap())
            })
    }
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    let sup = make_sup(&env, &known, &probe, &db).await;
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    known.keep(&id);
    let _now_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    };
    // A steer the worker reads moves its last busy signal, so a
    // claim 1 s past it (but before the first Gone) is "cannot
    // tell", not this worker's own turn.
    sup.steer(&p, &t, "resume now", None).await.unwrap();
    eventually("the steer read", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .any(|s| s.read_at.is_some())
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .expect("last turn")
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
        )
        .unwrap();
        con.execute(
            "INSERT INTO session_v2 VALUES (?1, '/w', ?2, ?2)",
            rusqlite::params![id, last_turn + 1000],
        )
        .unwrap();
        drop(con);
    }
    sup.tick().await.unwrap();
    *probe.lock().unwrap() = ServerState::Gone;
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    // Let the recovery job record the claim as its baseline
    // before moving it, or it would capture the moved value.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    // The hold has started; the claim moves (another server).
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_busy = time_busy + 1000 WHERE id = ?1",
            rusqlite::params![id],
        )
        .unwrap();
        drop(con);
    }
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(
        w.current.as_ref().unwrap().id,
        first.id,
        "a second worker started beside the live session"
    );
    assert!(w.current.as_ref().unwrap().exited.is_some());
    // The mark clears: recovered on the same session.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_suspended = NULL WHERE id = ?1",
            rusqlite::params![id],
        )
        .unwrap();
        drop(con);
    }
    eventually("recovered after the mark clears", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_ne!(w.current.as_ref().unwrap().id, first.id);
    assert_eq!(
        w.current.as_ref().unwrap().agent_session.as_deref(),
        Some(id.as_str())
    );
    assert!(w.health().is_none());
}

/// A claim that moves once and then stands still for longer than
/// the hold is still another server: held, told once, and only
/// the mark clearing recovers it.
#[tokio::test]
async fn a_moved_claim_that_stands_still_stays_held() {
    use quark_harness::opencode::ServerState;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};
    let env = Env::new();
    let (p, t) = ids("t1");
    let db = env.dir.path().join("opencode.db");
    let probe = StdArc::new(StdMutex::new(ServerState::Present));
    let known = ById::new();
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = std::time::Duration::ZERO;
    config.unknown_hold = std::time::Duration::from_millis(200);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(StdArc::new(known.shared()))
        .with_server_probe({
            let probe = probe.clone();
            StdArc::new(move |_| *probe.lock().unwrap())
        });
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    known.keep(&id);
    sup.steer(&p, &t, "resume now", None).await.unwrap();
    eventually("the steer read", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .any(|s| s.read_at.is_some())
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .expect("last turn")
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
        )
        .unwrap();
        con.execute(
            "INSERT INTO session_v2 VALUES (?1, '/w', ?2, ?2)",
            rusqlite::params![id, last_turn + 1000],
        )
        .unwrap();
        drop(con);
    }
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    *probe.lock().unwrap() = ServerState::Gone;
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    // Let the recovery job record the claim as its baseline
    // before moving it, or it would capture the moved value.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    // The claim moves once, by a little: still before the first
    // Gone, so this is the "cannot tell" hold seeing the move.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_busy = time_busy + 10 WHERE id = ?1",
            rusqlite::params![id],
        )
        .unwrap();
        drop(con);
    }
    // Stand still for longer than the hold: still held, told once.
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert_eq!(
        w.health().map(|u| u.reason.as_str()),
        Some(quark_supervisor::Supervisor::LIVE_REASON)
    );
    // The mark clears: recovered on the same session.
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_suspended = NULL WHERE id = ?1",
            rusqlite::params![id],
        )
        .unwrap();
        drop(con);
    }
    eventually("recovered after the mark clears", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(
        w.current.as_ref().unwrap().agent_session.as_deref(),
        Some(id.as_str())
    );
    assert!(w.health().is_none());
}

/// An unmoved "cannot tell" reports nothing and recovers after
/// the hold, as on main.
#[tokio::test]
async fn an_unmoved_cannot_tell_recovers_after_the_hold_without_a_report() {
    use quark_harness::opencode::ServerState;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};
    let env = Env::new();
    let (p, t) = ids("t1");
    let db = env.dir.path().join("opencode.db");
    let probe = StdArc::new(StdMutex::new(ServerState::Present));
    let known = ById::new();
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = std::time::Duration::ZERO;
    config.unknown_hold = std::time::Duration::from_millis(200);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(StdArc::new(known.shared()))
        .with_server_probe({
            let probe = probe.clone();
            StdArc::new(move |_| *probe.lock().unwrap())
        });
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    known.keep(&id);
    sup.steer(&p, &t, "resume now", None).await.unwrap();
    eventually("the steer read", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .iter()
            .any(|s| s.read_at.is_some())
    })
    .await;
    let last_turn = sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .last_turn_at
        .expect("last turn")
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
        )
        .unwrap();
        con.execute(
            "INSERT INTO session_v2 VALUES (?1, '/w', ?2, ?2)",
            rusqlite::params![id, last_turn + 1000],
        )
        .unwrap();
        drop(con);
    }
    // Let the claim fall before the first Gone, so it is only
    // "cannot tell", not another server's.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    *probe.lock().unwrap() = ServerState::Gone;
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    // Held, but not reported as live elsewhere.
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert!(w.health().is_none());
    // After the hold, recovered as on main.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    eventually("recovered after the hold", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_ne!(w.current.as_ref().unwrap().id, first.id);
    assert_eq!(
        w.current.as_ref().unwrap().agent_session.as_deref(),
        Some(id.as_str())
    );
}

#[derive(Clone, Copy, PartialEq)]
enum HostMode {
    /// Answer Present, then Gone, with a claimed decision.
    Gone(quark_harness::opencode::Claimed),
    /// Every question fails (relay down).
    Fail,
    /// Present, then Gone, then hang for half a minute.
    HangAfterGone(quark_harness::opencode::Claimed),
    /// Gone with a claim that moves on every question.
    MoveClaim(quark_harness::opencode::Claimed),
}

/// A fake host whose answers are scripted by `mode`, counting
/// every question it is asked.
struct ScriptedPlace {
    dir: std::path::PathBuf,
    mode: Arc<std::sync::Mutex<HostMode>>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}
#[async_trait::async_trait]
impl quark_supervisor::HostPlace for ScriptedPlace {
    fn state_dir(&self) -> std::path::PathBuf {
        self.dir.clone()
    }
    fn worker_urls(&self) -> quark_supervisor::WorkerUrls {
        quark_supervisor::WorkerUrls {
            base: "http://127.0.0.1:1".into(),
        }
    }
    async fn write_private(&self, path: &std::path::Path, bytes: &[u8]) -> quark_core::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
        Ok(())
    }
    async fn read_from(
        &self,
        path: &std::path::Path,
        offset: u64,
    ) -> quark_core::Result<(u64, Vec<u8>)> {
        let bytes = std::fs::read(path).unwrap_or_default();
        let start = offset.min(bytes.len() as u64);
        Ok((start, bytes[start as usize..].to_vec()))
    }
    async fn remove(&self, path: &std::path::Path) -> quark_core::Result<()> {
        let _ = std::fs::remove_file(path);
        Ok(())
    }
    async fn prepare(
        &self,
        _m: &quark_core::harness::HarnessManifest,
        _f: &std::path::Path,
        _e: &std::collections::BTreeMap<String, String>,
    ) -> quark_core::Result<Option<bool>> {
        Ok(Some(true))
    }
    async fn opencode_server(
        &self,
        _pid: u32,
        _session: &str,
        _gone: Option<i64>,
        _busy: Option<i64>,
        mark_only: bool,
    ) -> quark_core::Result<Option<quark_supervisor::hosts::ServerAnswer>> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if *self.mode.lock().unwrap() == HostMode::Fail {
            return Err(quark_core::CoreError::Backend("relay gone".into()));
        }
        // Only the fresh decision ask (pid 0) hangs: the
        // background asks return Gone at once.
        if matches!(*self.mode.lock().unwrap(), HostMode::HangAfterGone(_)) && _pid == 0 {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let claimed = match *self.mode.lock().unwrap() {
            HostMode::Gone(c) | HostMode::HangAfterGone(c) | HostMode::MoveClaim(c) => c,
            HostMode::Fail => unreachable!(),
        };
        let state = if n == 0 && !mark_only {
            quark_harness::opencode::ServerState::Present
        } else {
            quark_harness::opencode::ServerState::Gone
        };
        Ok(Some(quark_supervisor::hosts::ServerAnswer {
            state,
            claimed,
            claim_ms: Some(match *self.mode.lock().unwrap() {
                HostMode::MoveClaim(_) => 42 + 10 * n as i64,
                _ => 42,
            }),
            now_ms: Some(now),
        }))
    }
}
struct ScriptedHosts {
    place: Arc<ScriptedPlace>,
}
#[async_trait::async_trait]
impl quark_supervisor::WorkerHosts for ScriptedHosts {
    async fn ready(
        &self,
        _h: &quark_core::HostId,
    ) -> quark_core::Result<Arc<dyn quark_supervisor::HostPlace>> {
        Ok(self.place.clone())
    }
    fn connected(&self, _h: &quark_core::HostId) -> Option<Arc<dyn quark_supervisor::HostPlace>> {
        Some(self.place.clone())
    }
    fn wake(&self, _h: &quark_core::HostId) {}
}

async fn scripted_sup(
    env: &Env,
    place: &Arc<ScriptedPlace>,
    unknown_hold: std::time::Duration,
) -> Supervisor {
    let mut config = env.config();
    config.server_check_every = std::time::Duration::from_millis(50);
    config.unknown_hold = unknown_hold;
    env.supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(ScriptedHosts {
            place: place.clone(),
        }))
}

async fn scripted_spawn(env: &Env, sup: &Supervisor) -> quark_supervisor::Generation {
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.host = Some(quark_core::HostId::from("h1"));
    sup.spawn(req).await.unwrap().current.unwrap()
}

/// A host that hangs right after it said Gone must not delay the
/// supervision pass: the confirmed Gone is acted on from the
/// background answer already in hand.
#[tokio::test]
async fn a_hanging_host_after_gone_does_not_delay_the_pass() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::HangAfterGone(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200)).await;
    let first = scripted_spawn(&env, &sup).await;
    // Present, then Gone in the background. Every pass must
    // return at once, even the one that acts on the Gone.
    for _ in 0..10 {
        tokio::time::timeout(std::time::Duration::from_secs(3), sup.tick())
            .await
            .expect("pass waited on the hanging host")
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if place.calls.load(std::sync::atomic::Ordering::SeqCst) >= 3 {
            break;
        }
    }
    eventually("exit recorded", async || {
        tokio::time::timeout(std::time::Duration::from_secs(3), sup.tick())
            .await
            .expect("pass waited on the hanging host")
            .unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some() && g.id == first.id)
    })
    .await;
}

/// Held as live on a host, then a new supervisor on the same log:
/// still held (the proof is in the event log), and recovered
/// when the relay next says not live.
#[tokio::test]
async fn a_host_worker_held_as_live_stays_held_over_a_restart() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Live,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let sup = scripted_sup(&env, &place, std::time::Duration::from_secs(60)).await;
    let first = scripted_spawn(&env, &sup).await;
    // Present, then Gone twice: the screen ends and recovery holds.
    for _ in 0..20 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .unwrap()
            .exited
            .is_some()
        {
            break;
        }
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w.current.as_ref().unwrap().exited.is_some());
    assert_eq!(
        w.health().map(|u| u.reason.as_str()),
        Some(quark_supervisor::Supervisor::LIVE_REASON)
    );
    // Restart: still held, from the event log alone.
    let sup2 = scripted_sup(&env, &place, std::time::Duration::from_secs(60)).await;
    sup2.tick().await.unwrap();
    let w = sup2.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert!(w.current.as_ref().unwrap().exited.is_some());
    // The other server ends: the relay says not live, recovered.
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::NotLive);
    for _ in 0..10 {
        sup2.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if !sup2
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .unwrap()
            .exited
            .is_some()
        {
            break;
        }
    }
    let w = sup2.task(&p, &t).unwrap().1;
    assert_ne!(w.current.as_ref().unwrap().id, first.id);
    assert!(w.health().is_none());
}

/// Held as live on a host, then the relay fails: still held, and
/// asked at most once per interval, also after a restart.
#[tokio::test]
async fn a_host_worker_held_as_live_stays_held_when_the_relay_fails() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Live,
    )));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: calls.clone(),
    });
    let sup = scripted_sup(&env, &place, std::time::Duration::from_secs(60)).await;
    let first = scripted_spawn(&env, &sup).await;
    for _ in 0..20 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .unwrap()
            .exited
            .is_some()
        {
            break;
        }
    }
    assert_eq!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .map(|u| u.reason.as_str()),
        Some(quark_supervisor::Supervisor::LIVE_REASON)
    );
    *mode.lock().unwrap() = HostMode::Fail;
    // Let any ask already in flight land before counting.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let before = calls.load(std::sync::atomic::Ordering::SeqCst);
    // Several passes inside one interval: at most one new question.
    for _ in 0..3 {
        sup.tick().await.unwrap();
    }
    assert!(
        calls.load(std::sync::atomic::Ordering::SeqCst) <= before + 1,
        "more than one question in an interval"
    );
    // Restart: one fresh question, it fails, still held.
    let sup2 = scripted_sup(&env, &place, std::time::Duration::from_secs(60)).await;
    sup2.tick().await.unwrap();
    let after = calls.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        (before + 1..=before + 2).contains(&after),
        "expected one fresh question after a restart, got {before} -> {after}"
    );
    let w = sup2.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert!(w.current.as_ref().unwrap().exited.is_some());
}

/// A takeover between the last Present and the first Gone on a
/// host is held, not recovered at once.
#[tokio::test]
async fn a_host_takeover_between_present_and_gone_is_held() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200)).await;
    let first = scripted_spawn(&env, &sup).await;
    for _ in 0..20 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .unwrap()
            .exited
            .is_some()
        {
            break;
        }
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert!(w.current.as_ref().unwrap().exited.is_some());
    // Not reported as live (only "cannot tell"), and not recovered.
    assert!(w.health().is_none());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    eventually("recovered after the hold", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_ne!(w.current.as_ref().unwrap().id, first.id);
}

/// Proven live on a host that always answers `Live`: held for
/// several holds, told once; then "mark cleared" recovers it.
#[tokio::test]
async fn a_host_worker_that_always_answers_live_stays_held_for_several_holds() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Live,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let mut config = env.config();
    config.server_check_every = std::time::Duration::from_millis(500);
    config.unknown_hold = std::time::Duration::from_millis(200);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(ScriptedHosts {
            place: place.clone(),
        }));
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.host = Some(quark_core::HostId::from("h1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    for _ in 0..40 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .unwrap()
            .exited
            .is_some()
        {
            break;
        }
    }
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .as_ref()
        .unwrap()
        .exited
        .is_some());
    // Several holds pass with `Live` every time: still held.
    for _ in 0..10 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert_eq!(
        w.health().map(|u| u.reason.as_str()),
        Some(quark_supervisor::Supervisor::LIVE_REASON)
    );
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::NotLive);
    for _ in 0..20 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if !sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .unwrap()
            .exited
            .is_some()
        {
            break;
        }
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert_ne!(w.current.as_ref().unwrap().id, first.id);
    assert!(w.health().is_none());
}

/// Proven live locally, then the database becomes unreadable for
/// longer than the hold: still held, and recovered when the mark
/// clears again.
#[tokio::test]
async fn a_proven_local_worker_stays_held_when_the_database_is_unreadable() {
    use quark_harness::opencode::ServerState;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};
    let env = Env::new();
    let (p, t) = ids("t1");
    let db = env.dir.path().join("opencode.db");
    let probe = StdArc::new(StdMutex::new(ServerState::Present));
    let known = ById::new();
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = std::time::Duration::ZERO;
    config.unknown_hold = std::time::Duration::from_millis(200);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(StdArc::new(known.shared()))
        .with_server_probe({
            let probe = probe.clone();
            StdArc::new(move |_| *probe.lock().unwrap())
        });
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    known.keep(&id);
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    };
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
        )
        .unwrap();
        con.execute(
            "INSERT INTO session_v2 VALUES (?1, '/w', ?2, ?2)",
            rusqlite::params![id, now() + 60_000],
        )
        .unwrap();
        drop(con);
    }
    sup.tick().await.unwrap(); // Present, so a later Gone counts.
    *probe.lock().unwrap() = ServerState::Gone;
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    // The database becomes unreadable for longer than the hold.
    let good = std::fs::read(&db).unwrap();
    std::fs::write(&db, b"not a database").unwrap();
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id,
        "released on an unreadable database"
    );
    // Readable again, mark cleared: recovered.
    std::fs::write(&db, &good).unwrap();
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute(
            "UPDATE session_v2 SET time_suspended = NULL WHERE id = ?1",
            rusqlite::params![id],
        )
        .unwrap();
    }
    eventually("recovered when the mark clears", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_ne!(w.current.as_ref().unwrap().id, first.id);
    assert!(w.health().is_none());
}

/// A fake host that answers through the real shared decision,
/// holding a claim and a mark in a small database. Three cases
/// with an 800 ms interval and a claim 400 ms after the last
/// Present (before the first Gone):
/// (a) that claim stands still: held during the hold, never
///     reported as live, recovered after it;
/// (b) that claim, then it moves once during the hold: reported
///     as live once, held longer than the hold, recovered when
///     the mark clears;
/// (c) a claim after the first Gone: `Live`, reported exactly
///     once, held, recovered when the mark clears.
#[tokio::test]
async fn a_host_decided_by_the_real_claim_function() {
    struct DbPlace {
        dir: std::path::PathBuf,
        state: Arc<std::sync::Mutex<(i64, Option<i64>)>>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
        last_now: Arc<std::sync::Mutex<i64>>,
        last_claimed: Arc<std::sync::Mutex<quark_harness::opencode::Claimed>>,
    }
    #[async_trait::async_trait]
    impl quark_supervisor::HostPlace for DbPlace {
        fn state_dir(&self) -> std::path::PathBuf {
            self.dir.clone()
        }
        fn worker_urls(&self) -> quark_supervisor::WorkerUrls {
            quark_supervisor::WorkerUrls {
                base: "http://127.0.0.1:1".into(),
            }
        }
        async fn write_private(
            &self,
            path: &std::path::Path,
            bytes: &[u8],
        ) -> quark_core::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, bytes).unwrap();
            Ok(())
        }
        async fn read_from(
            &self,
            path: &std::path::Path,
            offset: u64,
        ) -> quark_core::Result<(u64, Vec<u8>)> {
            let bytes = std::fs::read(path).unwrap_or_default();
            let start = offset.min(bytes.len() as u64);
            Ok((start, bytes[start as usize..].to_vec()))
        }
        async fn remove(&self, path: &std::path::Path) -> quark_core::Result<()> {
            let _ = std::fs::remove_file(path);
            Ok(())
        }
        async fn prepare(
            &self,
            _m: &quark_core::harness::HarnessManifest,
            _f: &std::path::Path,
            _e: &std::collections::BTreeMap<String, String>,
        ) -> quark_core::Result<Option<bool>> {
            Ok(Some(true))
        }
        async fn opencode_server(
            &self,
            _pid: u32,
            session: &str,
            gone: Option<i64>,
            last_present: Option<i64>,
            mark_only: bool,
        ) -> quark_core::Result<Option<quark_supervisor::hosts::ServerAnswer>> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
            *self.last_now.lock().unwrap() = now;
            let db = self.dir.join("opencode.db");
            let (claim, suspended) = *self.state.lock().unwrap();
            {
                let con = rusqlite::Connection::open(&db).unwrap();
                con.execute_batch(
                    "CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
                )
                .unwrap();
                con.execute(
                    "INSERT OR REPLACE INTO session_v2 VALUES (?1, '/w', ?2, ?3)",
                    rusqlite::params![session, claim, suspended],
                )
                .unwrap();
            }
            let claimed = if mark_only {
                quark_harness::opencode::claimed_by_mark(&db, session)
            } else {
                quark_harness::opencode::claimed(&db, session, gone, last_present).0
            };
            *self.last_claimed.lock().unwrap() = claimed;
            Ok(Some(quark_supervisor::hosts::ServerAnswer {
                state: if n == 0 {
                    quark_harness::opencode::ServerState::Present
                } else {
                    quark_harness::opencode::ServerState::Gone
                },
                claimed,
                claim_ms: Some(claim),
                now_ms: Some(now),
            }))
        }
    }
    struct DbHosts {
        place: Arc<DbPlace>,
    }
    #[async_trait::async_trait]
    impl quark_supervisor::WorkerHosts for DbHosts {
        async fn ready(
            &self,
            _h: &quark_core::HostId,
        ) -> quark_core::Result<Arc<dyn quark_supervisor::HostPlace>> {
            Ok(self.place.clone())
        }
        fn connected(
            &self,
            _h: &quark_core::HostId,
        ) -> Option<Arc<dyn quark_supervisor::HostPlace>> {
            Some(self.place.clone())
        }
        fn wake(&self, _h: &quark_core::HostId) {}
    }
    async fn spawn_case(
        env: &Env,
        place: &Arc<DbPlace>,
    ) -> (
        Supervisor,
        quark_core::ProjectId,
        quark_core::TaskId,
        quark_supervisor::Generation,
    ) {
        let mut config = env.config();
        config.server_check_every = std::time::Duration::from_millis(800);
        config.unknown_hold = std::time::Duration::from_millis(200);
        let sup = env
            .supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_hosts(Arc::new(DbHosts {
                place: place.clone(),
            }));
        let mut req = env.request("t1");
        req.assignment.harness = "oc".into();
        req.assignment.host = Some(quark_core::HostId::from("h1"));
        let first = sup.spawn(req).await.unwrap().current.unwrap();
        (sup, ProjectId::from("p"), TaskId::from("t1"), first)
    }
    async fn wait_exited(sup: &Supervisor, p: &ProjectId, t: &TaskId) {
        for _ in 0..30 {
            sup.tick().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if sup
                .task(p, t)
                .unwrap()
                .1
                .current
                .as_ref()
                .unwrap()
                .exited
                .is_some()
            {
                break;
            }
        }
    }
    async fn wait_recovered(sup: &Supervisor, p: &ProjectId, t: &TaskId, first_id: &str) {
        for _ in 0..30 {
            sup.tick().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if sup.task(p, t).unwrap().1.current.as_ref().unwrap().id != first_id {
                break;
            }
        }
    }
    async fn unhealthy_count(env: &Env, p: &ProjectId, t: &TaskId) -> usize {
        quark_eventlog::SqliteEventLog::open(env.log_path())
            .unwrap()
            .of_task(p.as_str(), t.as_str(), "supervisor.unhealthy")
            .await
            .unwrap()
            .iter()
            .filter(|e| {
                e.payload
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .is_some_and(|r| r.contains("live in another OpenCode server"))
            })
            .count()
    }

    // (a) Claim 400 ms after the last Present, stands still.
    {
        let env = Env::new();
        let state = Arc::new(std::sync::Mutex::new((0i64, Some(0i64))));
        let place = Arc::new(DbPlace {
            dir: env.dir.path().join("host-state"),
            state: state.clone(),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_now: Arc::new(std::sync::Mutex::new(0)),
            last_claimed: Arc::new(std::sync::Mutex::new(
                quark_harness::opencode::Claimed::Unknown,
            )),
        });
        let (sup, p, t, first) = spawn_case(&env, &place).await;
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let present_at = *place.last_now.lock().unwrap();
        assert_ne!(present_at, 0);
        *state.lock().unwrap() = (present_at + 400, Some(present_at + 400));
        wait_exited(&sup, &p, &t).await;
        assert_eq!(
            *place.last_claimed.lock().unwrap(),
            quark_harness::opencode::Claimed::Unknown,
            "the gap claim must be Unknown, not Live"
        );
        assert!(sup.task(&p, &t).unwrap().1.health().is_none());
        assert_eq!(unhealthy_count(&env, &p, &t).await, 0);
        // Recovered after the hold, never reported.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        wait_recovered(&sup, &p, &t, &first.id).await;
        assert_ne!(
            sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
            first.id
        );
    }
    // (b) Same claim, then it moves once during the hold.
    {
        let env = Env::new();
        let state = Arc::new(std::sync::Mutex::new((0i64, Some(0i64))));
        let place = Arc::new(DbPlace {
            dir: env.dir.path().join("host-state"),
            state: state.clone(),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_now: Arc::new(std::sync::Mutex::new(0)),
            last_claimed: Arc::new(std::sync::Mutex::new(
                quark_harness::opencode::Claimed::Unknown,
            )),
        });
        let (sup, p, t, first) = spawn_case(&env, &place).await;
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let present_at = *place.last_now.lock().unwrap();
        *state.lock().unwrap() = (present_at + 400, Some(present_at + 400));
        wait_exited(&sup, &p, &t).await;
        assert_eq!(
            *place.last_claimed.lock().unwrap(),
            quark_harness::opencode::Claimed::Unknown
        );
        *state.lock().unwrap() = (present_at + 410, Some(present_at + 410));
        // Held longer than the hold, reported once. Wait past one
        // ask interval so the move is seen by a fresh question.
        for _ in 0..12 {
            sup.tick().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let w = sup.task(&p, &t).unwrap().1;
        assert_eq!(w.current.as_ref().unwrap().id, first.id);
        assert_eq!(
            w.health().map(|u| u.reason.as_str()),
            Some(quark_supervisor::Supervisor::LIVE_REASON)
        );
        assert_eq!(unhealthy_count(&env, &p, &t).await, 1);
        // Mark clears: recovered.
        *state.lock().unwrap() = (present_at + 410, None);
        wait_recovered(&sup, &p, &t, &first.id).await;
        assert_ne!(
            sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
            first.id
        );
    }
    // (c) Claim after the first Gone: Live, reported exactly once.
    {
        let env = Env::new();
        let state = Arc::new(std::sync::Mutex::new((0i64, Some(0i64))));
        let place = Arc::new(DbPlace {
            dir: env.dir.path().join("host-state"),
            state: state.clone(),
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_now: Arc::new(std::sync::Mutex::new(0)),
            last_claimed: Arc::new(std::sync::Mutex::new(
                quark_harness::opencode::Claimed::Unknown,
            )),
        });
        let (sup, p, t, first) = spawn_case(&env, &place).await;
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // Wait for the first Gone answer, then move the claim past it.
        for _ in 0..20 {
            sup.tick().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if *place.last_now.lock().unwrap() > 0
                && *place.last_claimed.lock().unwrap() != quark_harness::opencode::Claimed::Unknown
            {
                break;
            }
        }
        let gone_at = *place.last_now.lock().unwrap();
        *state.lock().unwrap() = (gone_at + 1000, Some(gone_at + 1000));
        wait_exited(&sup, &p, &t).await;
        assert_eq!(
            *place.last_claimed.lock().unwrap(),
            quark_harness::opencode::Claimed::Live
        );
        for _ in 0..5 {
            sup.tick().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(
            sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
            first.id
        );
        assert_eq!(unhealthy_count(&env, &p, &t).await, 1);
        *state.lock().unwrap() = (gone_at + 1000, None);
        wait_recovered(&sup, &p, &t, &first.id).await;
        assert_ne!(
            sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
            first.id
        );
    }
}

/// A session that is gone starts a new conversation, under a new id.
#[tokio::test]
async fn a_gone_session_starts_fresh_instead_of_creating_it() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let first = {
        let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
        sup.spawn(ses_request(&env, "t1"))
            .await
            .unwrap()
            .current
            .unwrap()
    };
    let id = first.agent_session.clone().unwrap();
    let known = ById::new();
    // The id is not in the database: the session was deleted.
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_conversations(Arc::new(known));
    sup.recover().await.unwrap();
    new_generation(&sup, &p, &t, &first.id).await;
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_ne!(new.agent_session.as_deref(), Some(id.as_str()));
    assert!(new.agent_session.is_some());
    eventually("the fresh worker", async || {
        let got = received(&env, "t1", &new.id);
        got.iter().any(|l| l.contains("This is a new session"))
            && got
                .iter()
                .any(|l| l.contains(&format!("--session {}", new.agent_session.clone().unwrap())))
            && got.iter().any(|l| l.contains("Fix the parser."))
    })
    .await;
}

/// A session check window short enough to wait out. Ticks further apart than it start it again, so it must stay well
/// above how long a tick takes on a busy machine.
const SHORT_WINDOW_MS: u64 = 1500;

async fn past_short_window() {
    tokio::time::sleep(std::time::Duration::from_millis(SHORT_WINDOW_MS + 100)).await;
}

fn retry_config(env: &Env, window_ms: u64) -> quark_supervisor::Config {
    let mut c = env.config();
    c.session_check_window = std::time::Duration::from_millis(window_ms);
    c.session_check_interval = std::time::Duration::from_millis(0);
    c
}

async fn resume_unknown_count(env: &Env) -> usize {
    env.log()
        .read(Seq::ZERO, 1000)
        .await
        .unwrap()
        .iter()
        .filter(|e| e.kind.as_str() == "supervisor.resume_unknown")
        .count()
}

/// A session check that cannot tell (a locked database) is asked again
/// on later ticks, and a readable database then resumes the same id.
#[tokio::test]
async fn a_cannot_tell_session_check_that_clears_resumes_the_same_id() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let first = {
        let sup = env.supervisor(pty.clone()).await;
        sup.spawn(ses_request(&env, "t1"))
            .await
            .unwrap()
            .current
            .unwrap()
    };
    let id = first.agent_session.clone().unwrap();
    let known = ById::new();
    known.cannot_tell(true);
    let sup = env
        .supervisor_with(pty.clone(), retry_config(&env, 60_000))
        .await
        .with_conversations(Arc::new(known.shared()));
    sup.recover().await.unwrap();
    pty.kill(&first.session).await.unwrap();
    eventually("pending check recorded", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.resume_pending().is_some()
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, first.id);
    // Other tasks go on while this one is retried: a new spawn works.
    let other = env.supervisor(pty.clone()).await;
    other.spawn(env.request("t2")).await.unwrap();
    known.cannot_tell(false);
    known.keep(&id);
    new_generation(&sup, &p, &t, &first.id).await;
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
    assert!(sup.task(&p, &t).unwrap().1.resume_pending().is_none());
    assert_eq!(resume_unknown_count(&env).await, 0);
}

/// A session check that cannot tell for good starts fresh after the
/// limit, and the task's log says so in plain words, once.
#[tokio::test]
async fn a_cannot_tell_session_check_for_good_starts_fresh_and_says_so() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let first = {
        let sup = env.supervisor(pty.clone()).await;
        sup.spawn(ses_request(&env, "t1"))
            .await
            .unwrap()
            .current
            .unwrap()
    };
    let id = first.agent_session.clone().unwrap();
    let known = ById::new();
    known.cannot_tell(true);
    let sup = env
        .supervisor_with(pty.clone(), retry_config(&env, SHORT_WINDOW_MS))
        .await
        .with_conversations(Arc::new(known.shared()));
    sup.recover().await.unwrap();
    pty.kill(&first.session).await.unwrap();
    assert_eq!(sup.tick().await.unwrap().recovered, 0);
    past_short_window().await;
    // Several asks, spread over the window, before fresh.
    for _ in 0..40 {
        if sup.tick().await.unwrap().recovered == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    }
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_ne!(new.agent_session.as_deref(), Some(id.as_str()));
    eventually("the fresh worker", async || {
        received(&env, "t1", &new.id)
            .iter()
            .any(|l| l.contains("could not tell whether your previous conversation still exists"))
    })
    .await;
    assert_eq!(resume_unknown_count(&env).await, 1);
    // A further tick does not record it again or start another worker.
    assert_eq!(sup.tick().await.unwrap().recovered, 0);
    assert_eq!(resume_unknown_count(&env).await, 1);
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, new.id);
}

/// A restart of quarkd in the middle of the retries neither starts a
/// second worker nor loses the pending check.
#[tokio::test]
async fn a_restart_in_the_middle_of_session_check_retries_keeps_the_check() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let first = {
        let sup = env.supervisor(pty.clone()).await;
        sup.spawn(ses_request(&env, "t1"))
            .await
            .unwrap()
            .current
            .unwrap()
    };
    let id = first.agent_session.clone().unwrap();
    let known = ById::new();
    known.cannot_tell(true);
    let sup = env
        .supervisor_with(pty.clone(), retry_config(&env, 60_000))
        .await
        .with_conversations(Arc::new(known.shared()));
    sup.recover().await.unwrap();
    pty.kill(&first.session).await.unwrap();
    assert_eq!(sup.tick().await.unwrap().recovered, 0);
    // A fresh supervisor over the same log: the pending check is there.
    let sup2 = env
        .supervisor_with(pty.clone(), retry_config(&env, 60_000))
        .await
        .with_conversations(Arc::new(known.shared()));
    sup2.recover().await.unwrap();
    assert_eq!(sup2.tick().await.unwrap().recovered, 0);
    assert_eq!(sup2.task(&p, &t).unwrap().1.current.unwrap().id, first.id);
    known.cannot_tell(false);
    known.keep(&id);
    // The recovery runs as a background job and is reported by the first
    // pass after the job ends, which can come after the new generation
    // is already visible: add up `recovered` over the ticks until the
    // new generation is there and the one recovery has been reported,
    // rather than expecting a single tick to carry it.
    let mut total = 0;
    let mut new = None;
    // The same limit as `eventually`: 100 passes, 50 ms apart.
    for _ in 0..100 {
        total += sup2.tick().await.unwrap().recovered;
        let current = sup2.task(&p, &t).unwrap().1.current.unwrap();
        if current.id != first.id && total == 1 {
            new = Some(current);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let new = new.expect("one new generation, reported once");
    assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
    assert_eq!(sup2.tick().await.unwrap().recovered, 0);
    assert_eq!(sup2.task(&p, &t).unwrap().1.current.unwrap().id, new.id);
}

/// An explicit relaunch on another model keeps its current behaviour: a
/// new conversation, not a resume on the old model.
#[tokio::test]
async fn relaunch_on_another_model_starts_a_new_conversation() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let new = sup
        .relaunch(
            &p,
            &t,
            Relaunch {
                model: Some("other/model".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(new.cause, Cause::Relaunch);
    assert_eq!(new.model.as_deref(), Some("other/model"));
    assert_ne!(new.agent_session, first.agent_session);
    eventually("the relaunched worker", async || {
        let got = received(&env, "t1", &new.id);
        got.iter()
            .any(|l| l.starts_with("args: --model other/model --session "))
    })
    .await;
}

/// A reused worktree slot: the only conversation in it was logged by the
/// task that held the slot before, at `at`.
struct Earlier {
    at: std::time::SystemTime,
}

impl Conversations for Earlier {
    fn exists(
        &self,
        _: &quark_core::harness::HarnessManifest,
        _: &std::path::Path,
        _: &std::collections::BTreeMap<String, String>,
        since: Option<std::time::SystemTime>,
    ) -> bool {
        since.is_none_or(|since| self.at >= since)
    }
}

#[tokio::test]
async fn a_reused_slot_never_resumes_the_previous_tasks_conversation() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let before = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let first = {
        let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
        sup.spawn(env.request("t1")).await.unwrap().current.unwrap()
    };
    eventually("the first worker", async || {
        received(&env, "t1", &first.id).contains(&"args: ".to_string())
    })
    .await;
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_conversations(Arc::new(Earlier { at: before }));
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w.worktree_at.is_some_and(|at| at > before));
    sup.recover().await.unwrap();
    new_generation(&sup, &p, &t, &first.id).await;

    // A new session with the brief, not `--continue` into the other task's
    // conversation without it.
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    eventually("the relaunched worker", async || {
        let got = received(&env, "t1", &new.id);
        got.contains(&"args: ".to_string()) && got.contains(&"Fix the parser.".to_string())
    })
    .await;
    assert!(!received(&env, "t1", &new.id).contains(&"args: --continue".to_string()));
}

#[tokio::test]
async fn crashing_worker_is_recovered_then_failed() {
    let env = Env::new();
    let mut config = env.config();
    config.max_recoveries = 1;
    // This test is about the recovery count, not the fast-exit guard:
    // a window too short for any exit to count as fast. (A long window
    // would do the opposite: every exit would be within it.)
    config.fast_exit_after = std::time::Duration::from_millis(1);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();

    sup.steer(&p, &t, "crash", None).await.unwrap();
    eventually("one recovery", async || {
        sup.tick().await.unwrap();
        let w = sup.task(&p, &t).unwrap().1;
        w.recoveries == 1 && w.current.as_ref().unwrap().exited.is_none()
    })
    .await;
    let first = sup.task(&p, &t).unwrap().1.current.unwrap();
    eventually("the recovered worker", async || {
        received(&env, "t1", &first.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    sup.steer(&p, &t, "crash again", None).await.unwrap();
    eventually("failure", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.unwrap().exited, Some(Some(3)));
    // Failed tasks stay down.
    assert_eq!(sup.tick().await.unwrap().recovered, 0);
}

#[tokio::test]
async fn a_fast_exit_fails_without_recovering() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();

    sup.steer(&p, &t, "crash", None).await.unwrap();
    eventually("failure", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.unwrap().exited, Some(Some(3)));
    // Never recovered: the exit came within fast_exit_after of launch.
    assert_eq!(w.recoveries, 0);
    assert_eq!(sup.tick().await.unwrap().recovered, 0);
    // The last screen was captured before the session was closed.
    assert!(
        w.last_exit_screen
            .as_deref()
            .is_some_and(|s| s.contains("fake agent ready")),
        "{:?}",
        w.last_exit_screen
    );
}

#[tokio::test]
async fn the_same_screen_twice_stops_recovering() {
    let env = Env::new();
    let mut config = env.config();
    // No exit is ever "fast" here: only the repeated screen can stop it.
    config.fast_exit_after = std::time::Duration::from_millis(1);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();

    sup.steer(&p, &t, "crash", None).await.unwrap();
    eventually("one recovery", async || {
        sup.tick().await.unwrap();
        let w = sup.task(&p, &t).unwrap().1;
        w.recoveries == 1 && w.current.as_ref().unwrap().exited.is_none()
    })
    .await;

    // The relaunched worker dies on the same screen (the same steer,
    // so the fake agent prints the same crash line): stop, do not loop.
    sup.steer(&p, &t, "crash", None).await.unwrap();
    eventually("failure", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.recoveries, 1);
    assert_eq!(w.current.unwrap().exited, Some(Some(3)));
    assert_eq!(sup.tick().await.unwrap().recovered, 0);
}

#[tokio::test]
async fn cancel_keeps_work_and_teardown_never_discards_it() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let path = w.worktree.unwrap().path;

    assert!(matches!(
        sup.teardown(&p, &t).await,
        Err(CoreError::Refused(_))
    ));
    sup.steer(&p, &t, "commit", None).await.unwrap();
    eventually("a commit", async || {
        git(&path, &["rev-list", "--count", "main..HEAD"]).trim() == "1"
    })
    .await;

    sup.cancel(&p, &t).await.unwrap();
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Cancelled);
    let g = worker.current.unwrap();
    assert!(g.exited.is_some());
    assert!(received(&env, "t1", &g.id).iter().any(|l| l == "/exit"));
    assert_eq!(sup.tick().await.unwrap().recovered, 0);

    match sup.teardown(&p, &t).await.unwrap() {
        ReturnOutcome::Kept { work } => assert_eq!(work.unpushed_commits, 1),
        other => panic!("{other:?}"),
    }
    assert!(path.exists());
    assert_eq!(env.worktrees.held(), 1);

    // Only an explicit discard gives it back.
    assert_eq!(
        sup.discard_teardown(&p, &t).await.unwrap(),
        ReturnOutcome::Returned
    );
    assert!(!path.exists());
    assert_eq!(env.worktrees.held(), 0);
    assert!(sup.task(&p, &t).unwrap().1.is_released());
}

#[tokio::test]
async fn cancel_withdraws_questions_and_an_old_answer_never_relaunches() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ask now", None).await.unwrap();
    eventually("a decision", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;

    sup.cancel(&p, &t).await.unwrap();
    let (record, _) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Cancelled);
    assert!(
        record.open_decisions.is_empty(),
        "the question is withdrawn"
    );

    assert!(matches!(
        sup.answer(&p, &t, "k1", "left", "user", None).await,
        Err(CoreError::Refused(_))
    ));
    let t1 = sup.tick().await.unwrap();
    assert_eq!(t1.recovered, 0);
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Cancelled);
    assert_eq!(worker.current.as_ref().unwrap().id, g.id, "no new worker");
    assert!(
        worker.undelivered().next().is_none(),
        "nothing waits for one"
    );
}

#[tokio::test]
async fn a_pull_request_found_elsewhere_is_recorded_once_and_keeps_the_state() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    let url = "https://github.com/o/r/pull/9";
    assert!(sup.record_pull_request(&p, &t, url).await.unwrap());
    let (record, _) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert_eq!(record.pull_requests, vec![url.to_string()]);
    assert_eq!(record.pull_request.as_deref(), Some(url));
    assert!(!sup.record_pull_request(&p, &t, url).await.unwrap());
    sup.cancel(&p, &t).await.unwrap();
    assert!(!sup
        .record_pull_request(&p, &t, "https://github.com/o/r/pull/10")
        .await
        .unwrap());
}

#[tokio::test]
async fn a_removed_pull_request_stays_off_the_task_and_no_longer_holds_it() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let url = "https://github.com/o/r/pull/226";
    assert!(!sup.remove_pull_request(&p, &t, url).await.unwrap());
    sup.spawn(env.request("t1")).await.unwrap();
    assert!(sup.record_pull_request(&p, &t, url).await.unwrap());

    // Mid-task: it is dropped, and finding it again changes nothing.
    assert!(sup.remove_pull_request(&p, &t, url).await.unwrap());
    let (record, _) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert!(record.pull_requests.is_empty());
    assert_eq!(record.pull_request, None);
    assert!(!sup.record_pull_request(&p, &t, url).await.unwrap());

    // In review on one pull request; without it there is nothing to land.
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let (record, _) = sup.task(&p, &t).unwrap();
    let shipped = record.pull_request.unwrap();
    assert_eq!(record.pull_requests, vec![shipped.clone()]);
    assert!(sup.remove_pull_request(&p, &t, &shipped).await.unwrap());
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Done);
    // Again, on a finished task: a no-op.
    assert!(sup.remove_pull_request(&p, &t, &shipped).await.unwrap());
}

#[tokio::test]
async fn landed_task_gives_its_worktree_back() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let path = w.worktree.unwrap().path;
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    // The pull request merged.
    sup.complete(&p, &t).await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Done);
    // The worker is stopped and its session freed, even though it exited
    // by itself when asked to.
    assert!(pty.list().await.unwrap().is_empty());
    assert_eq!(sup.teardown(&p, &t).await.unwrap(), ReturnOutcome::Returned);
    assert!(!path.exists());
    assert!(sup.task(&p, &t).unwrap().1.is_released());
    assert_eq!(sup.tick().await.unwrap(), Default::default());
    assert!(matches!(
        sup.relaunch(&p, &t, Relaunch::default()).await,
        Err(CoreError::Refused(_))
    ));
}

#[tokio::test]
async fn ended_sessions_no_worker_waits_on_are_freed() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    // A worker session that ended long ago and was never killed, as an
    // older daemon left them: the backend still holds its terminal.
    let old = pty
        .create(&SessionSpec {
            task: Some(TaskId::from("gone")),
            name: "gone".into(),
            cwd: env.dir.path().into(),
            argv: vec!["true".into()],
            env: Default::default(),
            size: Default::default(),
            host: None,
        })
        .await
        .unwrap();
    // And a coordinator's, which no task owns: left alone.
    let coordinator = pty
        .create(&SessionSpec {
            task: None,
            name: "coordinator".into(),
            cwd: env.dir.path().into(),
            argv: vec!["true".into()],
            env: Default::default(),
            size: Default::default(),
            host: None,
        })
        .await
        .unwrap();
    eventually("both to end", async || {
        pty.list().await.unwrap().iter().all(|s| !s.alive)
    })
    .await;
    sup.tick().await.unwrap();
    let left: Vec<_> = pty
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(!left.contains(&old.id), "the ended worker session is freed");
    assert!(left.contains(&coordinator.id));
}

#[tokio::test]
async fn a_merged_task_gives_back_its_pre_squash_worktree_by_itself() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let path = w.worktree.unwrap().path;
    sup.steer(&p, &t, "commit", None).await.unwrap();
    eventually("a commit", async || {
        git(&path, &["rev-list", "--count", "main..HEAD"]).trim() == "1"
    })
    .await;
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;

    // Squash-merged: the branch's own commit never reaches main.
    sup.complete(&p, &t).await.unwrap();
    assert_eq!(sup.tick().await.unwrap().released, 1);
    assert!(!path.exists());
    assert!(sup.task(&p, &t).unwrap().1.is_released());
    assert_eq!(sup.tick().await.unwrap(), Default::default());
}

#[tokio::test]
async fn a_finished_reviews_worktree_waits_until_it_is_cleared() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("review.t1.1");
    let w = sup.spawn(env.request("review.t1.1")).await.unwrap();
    let path = w.worktree.unwrap().path;
    sup.complete(&p, &t).await.unwrap();
    for _ in 0..2 {
        assert_eq!(sup.tick().await.unwrap().released, 0);
    }
    // The files it shows are still there to be read.
    assert!(path.exists());
    sup.discard_teardown(&p, &t).await.unwrap();
    assert!(!path.exists());
}

#[tokio::test]
async fn relaunch_switches_effort_and_tells_the_new_worker() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let old = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    assert_eq!(old.effort.as_deref(), Some("high"));

    let new = sup
        .relaunch(
            &p,
            &t,
            Relaunch {
                effort: Some("low".into()),
                note: "Take over: the parser half is done.".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_ne!(new.id, old.id);
    assert_eq!(new.cause, Cause::Relaunch);
    assert_eq!(new.effort.as_deref(), Some("low"));
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.recoveries, 0);
    eventually("the note", async || {
        received(&env, "t1", &new.id)
            .iter()
            .any(|l| l == "Take over: the parser half is done.")
    })
    .await;
    assert!(received(&env, "t1", &old.id).iter().any(|l| l == "/exit"));

    let bad = Relaunch {
        effort: Some("max".into()),
        ..Default::default()
    };
    assert!(matches!(
        sup.relaunch(&p, &t, bad).await,
        Err(CoreError::Invalid(_))
    ));
}

#[tokio::test]
async fn relaunch_on_another_harness_drops_the_old_model_and_effort() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.model = Some("sonnet".into());
    sup.spawn(req).await.unwrap();

    let new = sup
        .relaunch(
            &p,
            &t,
            Relaunch {
                harness: Some("plain".into()),
                note: "Take over.".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(new.harness, "plain");
    assert_eq!(new.model, None);
    assert_eq!(new.effort, None);
}

#[tokio::test]
async fn harness_defaults_fill_what_a_launch_leaves_unnamed() {
    let env = Env::new();
    let mut config = env.config();
    let file = env.dir.path().join("harness-defaults.toml");
    std::fs::write(&file, "[esc]\nmodel = \"m1\"\neffort = \"high\"\n").unwrap();
    config.harness_defaults = Some(file);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.model = Some("sonnet".into());
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    // The fake harness has no default: its named model stays.
    assert_eq!(first.model.as_deref(), Some("sonnet"));

    let moved = sup
        .relaunch(
            &p,
            &t,
            Relaunch {
                harness: Some("esc".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(moved.model.as_deref(), Some("m1"));
    assert_eq!(moved.effort.as_deref(), Some("high"));

    let named = sup
        .relaunch(
            &p,
            &t,
            Relaunch {
                model: Some("m2".into()),
                effort: Some("low".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(named.model.as_deref(), Some("m2"));
    assert_eq!(named.effort.as_deref(), Some("low"));
}

#[tokio::test]
async fn a_refused_relaunch_leaves_the_worker_running() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let old = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    let bad = Relaunch {
        harness: Some("plain".into()),
        effort: Some("low".into()),
        ..Default::default()
    };
    assert!(matches!(
        sup.relaunch(&p, &t, bad).await,
        Err(CoreError::Invalid(_))
    ));
    let current = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(current.id, old.id);
    assert!(current.exited.is_none());
    assert!(!received(&env, "t1", &old.id).iter().any(|l| l == "/exit"));
}

#[tokio::test]
async fn interrupted_spawn_is_finished_and_orphans_are_killed() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let req = env.request("t1");
    // A crash right after the assignment was recorded.
    {
        let log = env.log();
        let ledger = quark_eventlog::TaskLedger::open(log.clone(), "h".into())
            .await
            .unwrap();
        ledger
            .record(
                p.clone(),
                t.clone(),
                TaskEvent::Queued { title: "x".into() },
            )
            .await
            .unwrap();
        let e = SupervisorEvent::Assigned {
            assignment: req.assignment.clone(),
        };
        log.append(NewEvent::new(
            "h".into(),
            p.clone(),
            Some(t.clone()),
            e.kind(),
            serde_json::to_value(&e).unwrap(),
        ))
        .await
        .unwrap();
    }
    // And a session started by a supervisor that died before recording it.
    let orphan = pty
        .create(&SessionSpec {
            task: Some(TaskId::from("t1")),
            name: "t1".into(),
            cwd: env.dir.path().into(),
            argv: vec!["sleep".into(), "30".into()],
            env: Default::default(),
            size: Default::default(),
            host: None,
        })
        .await
        .unwrap();

    let sup = env.supervisor(pty.clone()).await;
    assert_eq!(sup.recover().await.unwrap(), 1);
    eventually("the orphan to die", async || {
        pty.list()
            .await
            .unwrap()
            .iter()
            .all(|s| s.id != orphan.id || !s.alive)
    })
    .await;
    eventually("resumed spawn running", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Running
    })
    .await;
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert!(worker.worktree.is_some());
    assert!(matches!(sup.spawn(req).await, Err(CoreError::Invalid(_))));
}

/// A Kiro-style start: a selector dialog defaulting to "No, exit", read
/// one key at a time, before the agent's prompt.
const DIALOG_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
stty -icanon -echo
sel=0
draw() {
  printf '\033[2J\033[H'
  echo "You are running in trust all tools mode."
  for i in 0 1 2; do
    case $i in 0) o="No, exit" ;; 1) o="Yes, I accept" ;; 2) o="Yes, and don't ask again" ;; esac
    if [ "$i" = "$sel" ]; then echo "  ❯ $o"; else echo "    $o"; fi
  done
  echo " ↑↓ to navigate · enter to select"
}
draw
while :; do
  k=$(dd bs=1 count=1 2>/dev/null)
  if [ -z "$k" ]; then break; fi
  if [ "$k" = "$(printf '\033')" ]; then
    rest=$(dd bs=1 count=2 2>/dev/null)
    case "$rest" in "[A") [ $sel -gt 0 ] && sel=$((sel - 1)) ;; "[B") [ $sel -lt 2 ] && sel=$((sel + 1)) ;; esac
    draw
  fi
done
echo "chose $sel" >> "$dir/received"
[ "$sel" = 1 ] || exit 9
stty icanon echo
printf '\033[2J\033[H'
echo "ready for work"
while IFS= read -r line; do
  printf '%s\n' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g' >> "$dir/received"
done
"#;

#[tokio::test]
async fn start_up_dialogs_are_answered_before_the_brief() {
    the_dialog_is_answered_before_the_brief(DIALOG_AGENT, std::time::Duration::from_secs(20)).await;
}

/// On a worker host that just woke, the dialog can come after
/// `ready_timeout`: the brief's Enter would pick "No, exit".
#[tokio::test]
async fn a_brief_waits_for_an_agent_that_starts_slowly() {
    let agent = format!("sleep 2\n{DIALOG_AGENT}");
    the_dialog_is_answered_before_the_brief(&agent, std::time::Duration::from_secs(1)).await;
}

async fn the_dialog_is_answered_before_the_brief(script: &str, ready_timeout: std::time::Duration) {
    let mut env = Env::new();
    let agent = env.dir.path().join("dialog.sh");
    std::fs::write(&agent, script).unwrap();
    let manifest = quark_harness::parse(&format!(
        r#"
schema = 1
id = "fake"
name = "Fake agent"
efforts = ["low", "high"]
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}"]
prompt_via = "paste"
[[launch.dialogs]]
detect = ["running in trust all tools mode", "No, exit", "Yes, I accept", "to navigate"]
options = ["No, exit", "Yes, I accept", "Yes, and don't ask again"]
choose = "Yes, I accept"
cursor = "❯"
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["ready for work"]
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
        agent = agent.display()
    ))
    .unwrap();
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([manifest]));
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.ready_timeout = ready_timeout;
    let sup = env.supervisor_with(pty.clone(), config).await;
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    eventually("the brief after the dialog", async || {
        let got = received(&env, "t1", &g.id);
        got.first().map(String::as_str) == Some("chose 1")
            && got.iter().any(|l| l == "Fix the parser.")
    })
    .await;
}

/// agy's way: the brief rides on the command line, so no brief is typed,
/// and the start-up dialog is still answered.
#[tokio::test]
async fn start_up_dialogs_are_answered_for_a_brief_on_the_command_line() {
    let mut env = Env::new();
    let agent = env.dir.path().join("dialog.sh");
    std::fs::write(&agent, DIALOG_AGENT).unwrap();
    let manifest = quark_harness::parse(&format!(
        r#"
schema = 1
id = "fake"
name = "Fake agent"
efforts = ["low", "high"]
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}", "--prompt={{prompt}}"]
prompt_via = "argv"
[[launch.dialogs]]
detect = ["running in trust all tools mode", "No, exit", "Yes, I accept", "to navigate"]
options = ["No, exit", "Yes, I accept", "Yes, and don't ask again"]
choose = "Yes, I accept"
cursor = "❯"
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["ready for work"]
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
        agent = agent.display()
    ))
    .unwrap();
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([manifest]));
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    eventually("the dialog answered", async || {
        received(&env, "t1", &g.id).first().map(String::as_str) == Some("chose 1")
    })
    .await;
}

/// Notes its first message, then takes more as they are typed.
const WARM_UP_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "$1" >> "$dir/received"
echo "ready for work"
while IFS= read -r line; do
  printf '%s\n' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g' >> "$dir/received"
done
"#;

/// An agent that has Quark's tools only from its second turn (agy) gets its
/// brief once the first is over.
#[tokio::test]
async fn a_warm_up_turn_ends_before_the_brief_is_typed() {
    let mut env = Env::new();
    paste_agent(&mut env, WARM_UP_AGENT, "none");
    let mut m = (**env.manifests.get("fake").unwrap()).clone();
    m.launch.argv.push("{prompt}".into());
    m.launch.prompt_via = "argv".into();
    m.launch.warm_up = Some("say ready".into());
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([m]));
    let mut config = env.config();
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    config.ready_timeout = std::time::Duration::from_secs(20);
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let spawned = tokio::spawn({
        let (sup, req) = (sup.clone(), env.request("t1"));
        async move { sup.spawn(req).await }
    });
    let (p, t) = ids("t1");
    let generation = || Some(sup.task(&p, &t)?.1.current?.id);
    eventually("the warm-up message", async || {
        generation().is_some_and(|g| received(&env, "t1", &g) == ["say ready"])
    })
    .await;
    let g = generation().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    assert_eq!(received(&env, "t1", &g), ["say ready"]);

    let turn_end = quark_core::worker::WorkerEnvelope {
        task: t.clone(),
        generation: g.clone(),
        via: quark_core::worker::Transport::Hook,
        message: quark_core::WorkerMessage::Signal {
            signal: "turn_end".into(),
        },
        file: None,
    };
    sup.recorder().receive(turn_end).await.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    spawned.await.unwrap().unwrap();
}

/// A handed-over message is delivered with the brief, not before it:
/// a warm-up turn's `turn_end` must not answer it before the worker
/// has seen it.
#[tokio::test]
async fn a_warm_up_turn_end_does_not_answer_a_handed_over_message() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = Arc::new(env.supervisor(pty.clone()).await);
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    eventually("the message to reach the first worker", async || {
        received(&env, "t1", &first.id).contains(&"fix it".to_string())
    })
    .await;

    // Relaunch on a warm-up harness: its first turn is only "say ready".
    let mut env = env;
    paste_agent(&mut env, WARM_UP_AGENT, "none");
    let mut m = (**env.manifests.get("fake").unwrap()).clone();
    m.launch.argv.push("{prompt}".into());
    m.launch.prompt_via = "argv".into();
    m.launch.warm_up = Some("say ready".into());
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([m]));
    let mut config = env.config();
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    config.ready_timeout = std::time::Duration::from_secs(20);
    let sup = Arc::new(env.supervisor_with(pty.clone(), config).await);
    let relaunched = tokio::spawn({
        let (sup, p, t) = (sup.clone(), p.clone(), t.clone());
        async move { sup.relaunch(&p, &t, Relaunch::default()).await }
    });
    let generation = || Some(sup.task(&p, &t)?.1.current?.id);
    eventually("the warm-up message", async || {
        generation().is_some_and(|g| received(&env, "t1", &g) == ["say ready"])
    })
    .await;
    let g = generation().unwrap();
    // As Antigravity's hooks do: `busy` on the warm-up turn, then its
    // `turn_end`.
    for signal in ["busy", "turn_end"] {
        sup.recorder()
            .receive(quark_core::worker::WorkerEnvelope {
                task: t.clone(),
                generation: g.clone(),
                via: quark_core::worker::Transport::Hook,
                message: WorkerMessage::Signal {
                    signal: signal.into(),
                },
                file: None,
            })
            .await
            .unwrap();
    }
    eventually("the brief", async || {
        received(&env, "t1", &g).iter().any(|l| l == "- fix it")
    })
    .await;
    relaunched.await.unwrap().unwrap();
    // Apply the warm-up's signals to the fleet before looking.
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    let steer = w.steers.iter().find(|s| s.text == "fix it").unwrap();
    assert_eq!(steer.delivered_to.as_deref(), Some(g.as_str()));
    assert_eq!(steer.status(), SteerStatus::Delivered);
    // A turn on the brief answers it as usual.
    for signal in ["busy", "turn_end"] {
        sup.recorder()
            .receive(quark_core::worker::WorkerEnvelope {
                task: t.clone(),
                generation: g.clone(),
                via: quark_core::worker::Transport::Hook,
                message: WorkerMessage::Signal {
                    signal: signal.into(),
                },
                file: None,
            })
            .await
            .unwrap();
    }
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    let steer = w.steers.iter().find(|s| s.text == "fix it").unwrap();
    assert_eq!(steer.status(), SteerStatus::Answered);
}

#[tokio::test]
async fn a_model_the_catalog_does_not_list_is_refused() {
    let mut env = Env::new();
    let mut fake = (**env.manifests.get("fake").unwrap()).clone();
    fake.models.list = vec![
        "sh".into(),
        "-c".into(),
        r#"echo '{"models":[{"model_id":"auto"}]}'"#.into(),
    ];
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([fake]));
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let mut req = env.request("t1");
    req.assignment.model = Some("gpt-9".into());
    let err = sup.spawn(req).await.unwrap_err().to_string();
    assert!(
        err.contains("does not list model gpt-9 (it lists auto)"),
        "{err}"
    );
    let (p, t) = ids("t1");
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Failed);

    let mut req = env.request("t2");
    req.assignment.model = Some("auto".into());
    sup.spawn(req).await.unwrap();
}

/// An agent that draws its idle prompt a moment before it takes input and
/// throws away what was typed before then, as Kiro does when it switches
/// its terminal into raw mode.
const LATE_READER_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "ready for work"
sleep 1
python3 -c 'import termios; termios.tcflush(0, termios.TCIFLUSH)'
while IFS= read -r line; do
  printf '%s\n' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g' >> "$dir/received"
done
"#;

#[tokio::test]
async fn the_brief_waits_until_the_idle_prompt_has_settled() {
    let mut env = Env::new();
    let agent = env.dir.path().join("late.sh");
    std::fs::write(&agent, LATE_READER_AGENT).unwrap();
    let manifest = quark_harness::parse(&format!(
        r#"
schema = 1
id = "fake"
name = "Fake agent"
efforts = ["low", "high"]
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}"]
prompt_via = "paste"
[turn_signals]
busy = "none"
turn_end = "none"
idle_patterns = ["ready for work"]
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
        agent = agent.display()
    ))
    .unwrap();
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([manifest]));
    let mut config = env.config();
    config.ready_settle = std::time::Duration::from_millis(1500);
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor_with(pty.clone(), config).await;
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
}

/// A paste harness with an idle pattern, loaded as `fake`, whose `busy`
/// signal comes from hooks or nowhere.
fn paste_agent(env: &mut Env, script: &str, busy: &str) {
    let agent = env.dir.path().join("agent.sh");
    std::fs::write(&agent, script).unwrap();
    let manifest = quark_harness::parse(&format!(
        r#"
schema = 1
id = "fake"
name = "Fake agent"
efforts = ["low", "high"]
[detect]
bins = ["sh"]
[launch]
argv = ["sh", "{agent}"]
prompt_via = "paste"
[turn_signals]
busy = "{busy}"
turn_end = "none"
idle_patterns = ["ready for work"]
[keys]
interrupt = ["C-c"]
exit = "/exit"
"#,
        agent = agent.display()
    ))
    .unwrap();
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([manifest]));
}

/// Like OpenCode: takes its brief and its conversation's id on the command
/// line and Quark's configuration in the environment.
const OPENCODE_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "$OPENCODE_CONFIG_CONTENT" > "$dir/config"
echo "$OPENCODE_CONFIG" > "$dir/config-file"
printf '%s\n' "$@" > "$dir/args"
echo "working: on it" >> "$QUARK_STATUS_FILE"
while IFS= read -r line; do
  printf '%s\n' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g' >> "$dir/received"
done
"#;

fn opencode_agent(env: &mut Env) -> quark_supervisor::Config {
    let agent = env.dir.path().join("agent.sh");
    std::fs::write(&agent, OPENCODE_AGENT).unwrap();
    let mut m = (**quark_harness::ManifestRegistry::builtin()
        .get("opencode")
        .unwrap())
    .clone();
    m.launch
        .argv
        .splice(..1, ["sh".to_string(), agent.display().to_string()]);
    // A wake or recovery resumes through `resume_argv`, not `argv`.
    m.launch
        .resume_argv
        .splice(..1, ["sh".to_string(), agent.display().to_string()]);
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([m]));
    let mut config = env.config();
    // Nothing answers here: the agent never gets Quark's tools.
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    config.ready_timeout = std::time::Duration::from_millis(500);
    config
}

/// An OpenCode worker whose plugin and tools never load keeps running and
/// reports through its status file.
#[tokio::test]
async fn an_opencode_worker_without_its_tools_reports_through_the_status_file() {
    let mut env = Env::new();
    let config = opencode_agent(&mut env);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "opencode".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert!(g.dir.join("tools/server.ts").exists());
    eventually("the report in the status file", async || {
        sup.tick().await.unwrap();
        let events = env.log().read(quark_core::Seq::ZERO, 1000).await.unwrap();
        events.iter().any(|e| {
            e.decode::<quark_core::worker::WorkerEnvelope>()
                .is_ok_and(|m| m.via == quark_core::worker::Transport::File)
        })
    })
    .await;
    let now = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!((&now.id, now.exited), (&g.id, None), "still the same agent");

    // Quark knows the agent's conversation, and the agent got that id.
    let session = g.agent_session.expect("an id for the conversation");
    let args = std::fs::read_to_string(g.dir.join("args")).unwrap();
    assert!(args.contains(&format!("--session\n{session}\n")), "{args}");
    let config = std::fs::read_to_string(g.dir.join("config")).unwrap();
    assert!(config.contains("{env:QUARK_MCP_URL}") && !config.contains("127.0.0.1"));
    // The configuration the agent really got has no web search.
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&config).unwrap()["websearch"],
        false
    );
    // Nothing for git to pick up.
    let worktree = sup.task(&p, &t).unwrap().1.worktree.unwrap().path;
    assert_eq!(git(&worktree, &["status", "--porcelain"]), "");
}

/// On a worker host, OpenCode's configuration goes where the host's
/// session would not lose the person's: in `OPENCODE_CONFIG_CONTENT`
/// when neither variable is set there, in a file named by
/// `OPENCODE_CONFIG` when only the content one is, and in the content
/// variable when only the file one is. With both set, or the probe
/// unclear (an older relay, a lost link), the worker starts without
/// Quark's tools and still reports through its status file.
#[tokio::test]
async fn an_opencode_worker_on_a_worker_host_keeps_the_hosts_configuration() {
    for (markers, want) in [
        (vec![], "content"),
        (vec!["opencode-config-content"], "file"),
        (vec!["opencode-config-file"], "content"),
        (
            vec!["opencode-config-content", "opencode-config-file"],
            "neither",
        ),
        (vec!["opencode-config-unknown"], "neither"),
        (vec!["opencode-config-lost"], "neither"),
    ] {
        let mut env = Env::new();
        let config = opencode_agent(&mut env);
        let there = env.dir.path().join("there");
        std::fs::create_dir_all(&there).unwrap();
        for m in &markers {
            std::fs::write(there.join(m), "").unwrap();
        }
        let sup = env
            .supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_hosts(Arc::new(HereAsThere {
                root: there.clone(),
                reads: Arc::default(),
            }));
        let mut req = env.request("t1");
        req.assignment.harness = "opencode".into();
        req.assignment.effort = None;
        req.assignment.host = Some(quark_core::HostId::from("m1"));
        let g = sup.spawn(req).await.unwrap().current.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let read = |name: &str| std::fs::read_to_string(g.dir.join(name)).unwrap_or_default();
        match want {
            "content" => {
                assert!(
                    read("config").contains("{env:QUARK_MCP_URL}"),
                    "{markers:?}"
                );
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&read("config")).unwrap()
                        ["websearch"],
                    false,
                    "{markers:?}"
                );
                assert_eq!(read("config-file").trim(), "");
            }
            "file" => {
                assert_eq!(read("config").trim(), "");
                let file = read("config-file");
                assert!(
                    file.trim().ends_with("tools/opencode.json"),
                    "{markers:?}: {file}"
                );
                let written = std::fs::read_to_string(g.dir.join("tools/opencode.json")).unwrap();
                assert!(written.contains("{env:QUARK_MCP_URL}"), "{markers:?}");
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&written).unwrap()["websearch"],
                    false,
                    "{markers:?}"
                );
            }
            _ => {
                assert_eq!(read("config").trim(), "");
                assert_eq!(read("config-file").trim(), "");
                assert!(!g.dir.join("tools/opencode.json").exists(), "{markers:?}");
                assert!(!g.dir.join("tools/server.ts").exists(), "{markers:?}");
            }
        }
        // Never the value a host's variable holds: nothing here was
        // told one, and the worker still started.
        assert!(std::fs::read_to_string(g.dir.join("status"))
            .unwrap()
            .contains("working"));
    }
}

#[tokio::test]
async fn an_opencode_worker_host_warning_is_recorded_and_clears_on_a_good_launch() {
    for markers in [
        vec!["opencode-config-content", "opencode-config-file"],
        vec!["opencode-config-unknown"],
        vec!["opencode-config-lost"],
    ] {
        let mut env = Env::new();
        let config = opencode_agent(&mut env);
        let there = env.dir.path().join("there");
        std::fs::create_dir_all(&there).unwrap();
        for m in &markers {
            std::fs::write(there.join(m), "").unwrap();
        }
        let sup = env
            .supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await
            .with_hosts(Arc::new(HereAsThere {
                root: there.clone(),
                reads: Arc::default(),
            }));
        let mut req = env.request("t1");
        req.assignment.harness = "opencode".into();
        req.assignment.effort = None;
        req.assignment.host = Some(quark_core::HostId::from("m1"));
        let g = sup.spawn(req).await.unwrap().current.unwrap();
        let (p, t) = ids("t1");
        let worker = sup.task(&p, &t).unwrap().1;
        let warnings = worker
            .warnings()
            .into_iter()
            .map(|w| (w.kind, w.reason.clone()))
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 1, "{markers:?}");
        assert_eq!(
            warnings[0].0,
            quark_supervisor::WarningKind::OpenCodeConfig,
            "{markers:?}"
        );
        assert!(
            warnings[0].1.contains("OPENCODE_CONFIG_CONTENT"),
            "{:?}",
            warnings[0]
        );
        assert!(
            warnings[0].1.contains("OPENCODE_CONFIG"),
            "{:?}",
            warnings[0]
        );
        assert!(
            warnings[0].1.contains("may not notice"),
            "{:?}",
            warnings[0]
        );
        assert!(
            warnings[0].1.contains("no Quark tools"),
            "{:?}",
            warnings[0]
        );
        // A later launch that gets Quark's tools clears it.
        for m in &markers {
            std::fs::remove_file(there.join(m)).unwrap();
        }
        sup.relaunch(&p, &t, quark_supervisor::Relaunch::default())
            .await
            .unwrap();
        let next = sup.task(&p, &t).unwrap().1;
        let next = next.current.unwrap();
        assert_ne!(next.id, g.id);
        assert!(
            sup.task(&p, &t).unwrap().1.warnings().is_empty(),
            "{markers:?}"
        );
        // The relaunched worker's configuration has no web search.
        eventually("the relaunched worker's configuration", async || {
            std::fs::read_to_string(next.dir.join("config"))
                .map(|c| {
                    serde_json::from_str::<serde_json::Value>(&c)
                        .is_ok_and(|v| v["websearch"] == false)
                })
                .unwrap_or(false)
        })
        .await;
    }
}

/// A parked OpenCode worker woken by a message resumes on the same
/// session id, and the configuration of that new generation has no
/// web search either.
#[tokio::test]
async fn a_woken_opencode_worker_starts_without_web_search() {
    let mut env = Env::new();
    let mut config = opencode_agent(&mut env);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "opencode".into();
    req.assignment.effort = None;
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let session = first.agent_session.clone().expect("a session id");
    known.keep(&session);
    async fn no_websearch(dir: &std::path::Path) -> bool {
        std::fs::read_to_string(dir.join("config"))
            .map(|c| {
                serde_json::from_str::<serde_json::Value>(&c).is_ok_and(|v| v["websearch"] == false)
            })
            .unwrap_or(false)
    }
    let first_dir = first.dir.clone();
    eventually("the first start's configuration", async || {
        no_websearch(&first_dir).await
    })
    .await;
    eventually("the first report", async || {
        sup.tick().await.unwrap();
        std::fs::read_to_string(first.dir.join("status"))
            .is_ok_and(|s| s.contains("working: on it"))
    })
    .await;
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(first.dir.join("status"))
        .unwrap();
    writeln!(f, "done: PR https://github.com/o/r/pull/7 checks green").unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_eq!(woken.agent_session.as_deref(), Some(session.as_str()));
    // The wake runs as a background job: the generation is recorded
    // before its agent starts, so wait for the agent's own file.
    let woken_dir = woken.dir.clone();
    for _ in 0..100 {
        if woken_dir.join("config").exists() {
            break;
        }
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        woken_dir.join("config").exists(),
        "the woken agent never wrote its configuration"
    );
    assert!(no_websearch(&woken_dir).await);
}

/// The plugin's signals drive an OpenCode worker's state, and a message sent
/// while it works and one sent while it is idle each arrive once.
#[tokio::test]
async fn an_opencode_workers_turn_signals_show_it_busy_and_idle() {
    let mut env = Env::new();
    let config = opencode_agent(&mut env);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "opencode".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let signal = async |name: &str| {
        let message = quark_core::WorkerMessage::Signal {
            signal: name.into(),
        };
        let envelope = quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: quark_core::worker::Transport::Hook,
            message,
            file: None,
        };
        sup.recorder().receive(envelope).await.unwrap();
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1
    };
    let status = |w: &quark_supervisor::Worker, n: usize| w.steers[n].status();
    assert!(signal("busy").await.current.unwrap().in_turn);
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    // Read in the middle of the turn, which goes on.
    let w = signal("busy").await;
    assert_eq!(status(&w, 0), quark_supervisor::SteerStatus::Read);
    assert!(w.current.unwrap().in_turn);
    let w = signal("turn_end").await;
    assert_eq!(status(&w, 0), quark_supervisor::SteerStatus::Answered);
    assert!(!w.current.unwrap().in_turn);

    sup.steer(&p, &t, "while idle", None).await.unwrap();
    let w = signal("busy").await;
    assert_eq!(status(&w, 1), quark_supervisor::SteerStatus::Read);
    assert!(w.current.unwrap().in_turn);
    assert!(!signal("turn_end").await.current.unwrap().in_turn);
    eventually("both messages, each once", async || {
        received(&env, "t1", &g.id) == ["while busy", "while idle"]
    })
    .await;
}

/// Logs what each read of its terminal returned, in hex, one read a line.
/// It looks every 50 ms, as an interface does between redraws.
const READS_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
stty raw -echo
echo "ready for work"
while :; do
  dd bs=4096 count=1 2>/dev/null | od -An -v -tx1 | tr -d ' \n' >> "$dir/received"
  echo >> "$dir/received"
  sleep 0.05
done
"#;

/// OpenCode takes two Escapes to interrupt, and reads two that arrive
/// together as one Alt+Escape.
#[tokio::test]
async fn interrupt_keys_arrive_one_at_a_time() {
    let mut env = Env::new();
    paste_agent(&mut env, READS_AGENT, "none");
    let mut m = (**env.manifests.get("fake").unwrap()).clone();
    m.keys.interrupt = vec!["Escape".into(), "Escape".into()];
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([m]));
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    // The brief is a paste followed by Enter.
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .concat()
            .ends_with("1b5b3230317e0d")
    })
    .await;
    sup.interrupt(&p, &t).await.unwrap();
    eventually("both Escapes, each in a read of its own", async || {
        received(&env, "t1", &g.id).ends_with(&["1b".to_string(), "1b".to_string()])
    })
    .await;
}

/// A status-file line written before a steer, but polled only after it
/// was delivered, is not the worker reacting to the steer: the steer
/// stays Read until the turn ends.
#[tokio::test]
async fn a_status_line_written_before_a_steer_does_not_answer_it() {
    let mut env = Env::new();
    let config = opencode_agent(&mut env);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "opencode".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    // The agent's startup line is on disk, but no tick has polled it yet.
    eventually("the startup line in the status file", async || {
        std::fs::read_to_string(g.dir.join("status")).is_ok_and(|s| s.contains("working: on it"))
    })
    .await;
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    let signal = async |name: &str| {
        let envelope = quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: quark_core::worker::Transport::Hook,
            message: quark_core::WorkerMessage::Signal {
                signal: name.into(),
            },
            file: None,
        };
        sup.recorder().receive(envelope).await.unwrap();
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1
    };
    let w = signal("busy").await;
    assert_eq!(w.steers[0].status(), quark_supervisor::SteerStatus::Read);
    assert!(w.current.unwrap().in_turn);
    let w = signal("turn_end").await;
    assert_eq!(
        w.steers[0].status(),
        quark_supervisor::SteerStatus::Answered
    );
    assert!(!w.current.unwrap().in_turn);
}

fn append_status(path: &std::path::Path, line: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(f, "{line}").unwrap();
}

/// A line written into the gap between typing a steer and recording its
/// delivery was there before the message was typed: it never answers it.
/// A line past the delivery's mark does.
#[tokio::test]
async fn a_status_line_written_between_typing_and_the_record_does_not_answer() {
    let env = Env::new();
    let once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_before_delivered_hook({
            let once = once.clone();
            std::sync::Arc::new(move |path: &std::path::Path| {
                if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    append_status(path, "working: written in the gap");
                }
            })
        });
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Delivered,
        "the gap line predates the message"
    );
    append_status(&g.dir.join("status"), "working: after the message");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Answered,
        "a line past the mark answers"
    );
}

/// The mark survives a quarkd restart: a gap line still unpolled when the
/// supervisor is rebuilt from the log does not answer the message.
#[tokio::test]
async fn a_gap_line_does_not_answer_after_a_restart() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_before_delivered_hook(std::sync::Arc::new(|path: &std::path::Path| {
            append_status(path, "working: written in the gap");
        }));
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    drop(sup);
    let sup = env.supervisor(pty.clone()).await;
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Delivered
    );
    append_status(&g.dir.join("status"), "working: after the restart");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Answered
    );
}

/// Several messages in a row: a gap line at the first delivery answers
/// neither, and one line past both marks answers both.
#[tokio::test]
async fn a_gap_line_answers_neither_of_several_messages_in_a_row() {
    let env = Env::new();
    let once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_before_delivered_hook({
            let once = once.clone();
            std::sync::Arc::new(move |path: &std::path::Path| {
                if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    append_status(path, "working: written in the gap");
                }
            })
        });
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "first", None).await.unwrap();
    sup.steer(&p, &t, "second", None).await.unwrap();
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.steers.len(), 2);
    assert!(w
        .steers
        .iter()
        .all(|s| s.status() == quark_supervisor::SteerStatus::Delivered));
    append_status(&g.dir.join("status"), "working: after both");
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w
        .steers
        .iter()
        .all(|s| s.status() == quark_supervisor::SteerStatus::Answered));
}

/// The status file replaced between typing and the record: the delivery's
/// mark names the new file, so its line at or below the mark does not
/// answer, and a line past it does.
#[tokio::test]
async fn a_replaced_status_file_in_the_gap_does_not_answer() {
    let env = Env::new();
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_before_delivered_hook(std::sync::Arc::new(|path: &std::path::Path| {
            let tmp = path.with_extension("new");
            std::fs::write(&tmp, "working: in the replaced file\n").unwrap();
            std::fs::rename(&tmp, path).unwrap();
        }));
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    // A long line first, so the pre-delivery poll leaves a cursor past
    // the new file's length and the next poll re-reads it from the start.
    append_status(
        &g.dir.join("status"),
        "working: a long line that the poll before delivery consumes",
    );
    sup.tick().await.unwrap();
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Delivered
    );
    append_status(
        &g.dir.join("status"),
        "working: past the mark in the new file",
    );
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Answered
    );
}

/// The status file cut in place between typing and the record: the same
/// file, shorter than the delivery's mark, so its line does not answer;
/// the message answers once the file grows past the mark again.
#[tokio::test]
async fn a_cut_status_file_in_the_gap_does_not_answer_until_past_the_mark() {
    let env = Env::new();
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_before_delivered_hook(std::sync::Arc::new(|path: &std::path::Path| {
            std::fs::write(path, "working: in the cut file\n").unwrap();
        }));
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    append_status(
        &g.dir.join("status"),
        "working: a long line that the poll before delivery consumes",
    );
    sup.tick().await.unwrap();
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Delivered
    );
    append_status(&g.dir.join("status"), "working: past the mark again");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Answered
    );
}

/// The status file cut in place after delivery: the new line is shorter
/// than the delivery's mark, but it was written after the message was
/// typed, so it answers.
#[tokio::test]
async fn a_status_file_cut_after_delivery_answers_from_the_new_contents() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    append_status(
        &g.dir.join("status"),
        "working: a long line that the poll before delivery consumes",
    );
    sup.tick().await.unwrap();
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Delivered
    );
    // Cut in place (same file) to a short new line.
    std::fs::write(g.dir.join("status"), "working: after the cut\n").unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Answered
    );
}

/// Two messages delivered over one cut, before the next read: the cut
/// counts once, so the line already in the cut file answers neither.
#[tokio::test]
async fn two_marks_over_one_cut_do_not_answer_either_message() {
    let env = Env::new();
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_before_delivered_hook(std::sync::Arc::new(|path: &std::path::Path| {
            std::fs::write(path, "working: an old line in the cut file\n").unwrap();
        }));
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    append_status(
        &g.dir.join("status"),
        "working: a long line that the poll before delivery consumes",
    );
    sup.tick().await.unwrap();
    sup.steer(&p, &t, "first", None).await.unwrap();
    sup.steer(&p, &t, "second", None).await.unwrap();
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert!(
        w.steers
            .iter()
            .all(|s| s.status() == quark_supervisor::SteerStatus::Delivered),
        "{:?}",
        w.steers.iter().map(|s| s.status()).collect::<Vec<_>>()
    );
    append_status(&g.dir.join("status"), "working: after both marks");
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w
        .steers
        .iter()
        .all(|s| s.status() == quark_supervisor::SteerStatus::Answered));
}

/// Two messages delivered over one cut on a worker host: the same,
/// through the host's mark.
#[tokio::test]
async fn two_marks_over_one_cut_on_a_worker_host_answer_neither() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    std::fs::create_dir_all(&there).unwrap();
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }))
        .with_before_delivered_hook(std::sync::Arc::new(|path: &std::path::Path| {
            std::fs::write(path, "working: an old line in the cut file\n").unwrap();
        }));
    let (p, t) = ids("t1");
    let g = sup
        .spawn(host_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    append_status(
        &g.dir.join("status"),
        "working: a long line that the poll before delivery consumes",
    );
    sup.tick().await.unwrap();
    sup.steer(&p, &t, "first", None).await.unwrap();
    sup.steer(&p, &t, "second", None).await.unwrap();
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert!(
        w.steers
            .iter()
            .all(|s| s.status() == quark_supervisor::SteerStatus::Delivered),
        "{:?}",
        w.steers.iter().map(|s| s.status()).collect::<Vec<_>>()
    );
}

/// On a worker host, a gap line does not answer either: the delivery's
/// mark is read through the host, as are the lines.
#[tokio::test]
async fn a_gap_line_on_a_worker_host_does_not_answer() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    std::fs::create_dir_all(&there).unwrap();
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }))
        .with_before_delivered_hook(std::sync::Arc::new(|path: &std::path::Path| {
            append_status(path, "working: written in the gap");
        }));
    let (p, t) = ids("t1");
    let g = sup
        .spawn(host_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Delivered
    );
    append_status(&g.dir.join("status"), "working: after the message");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Answered
    );
}

/// On a worker host, a file cut and polled before the steer does not
/// make the delivery mark disagree with the reader: a gap line still
/// does not answer.
#[tokio::test]
async fn a_cut_host_status_file_before_the_steer_keeps_the_gap_guard() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    std::fs::create_dir_all(&there).unwrap();
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }))
        .with_before_delivered_hook(std::sync::Arc::new(|path: &std::path::Path| {
            append_status(path, "working: written in the gap");
        }));
    let (p, t) = ids("t1");
    let g = sup
        .spawn(host_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    append_status(
        &g.dir.join("status"),
        "working: a long line that the poll before the cut consumes",
    );
    sup.tick().await.unwrap();
    std::fs::write(g.dir.join("status"), "working: after the cut\n").unwrap();
    sup.tick().await.unwrap();
    sup.steer(&p, &t, "while busy", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        quark_supervisor::SteerStatus::Delivered
    );
}

/// Shows a still loading screen for longer than `ready_quiet`, throwing
/// away anything typed meanwhile, before its composer is live.
const SLOW_START_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "Loading..."
sleep 3
python3 -c 'import termios; termios.tcflush(0, termios.TCIFLUSH)'
echo "ready for work"
while IFS= read -r line; do
  printf '%s\n' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g' >> "$dir/received"
done
"#;

#[tokio::test]
async fn a_still_loading_screen_is_not_taken_for_a_ready_composer() {
    let mut env = Env::new();
    paste_agent(&mut env, SLOW_START_AGENT, "none");
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
}

/// Draws its idle prompt, then drops whatever arrives in its first two
/// seconds, the way Kiro loses a paste sent before its input is live.
const DROPS_FIRST_PASTE_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "ready for work"
sleep 2
python3 -c 'import termios; termios.tcflush(0, termios.TCIFLUSH)'
while IFS= read -r line; do
  printf '%s\n' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g' >> "$dir/received"
done
"#;

#[tokio::test]
async fn a_brief_with_no_busy_signal_is_typed_again() {
    let mut env = Env::new();
    paste_agent(&mut env, DROPS_FIRST_PASTE_AGENT, "hooks");
    let mut config = env.config();
    // Hooks would reach here; this agent never calls them.
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    config.brief_confirm = std::time::Duration::from_millis(1500);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief, typed again", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
}

/// Takes its brief at once and works quietly, sending no busy signal, the
/// way IBM Bob does when no hook reaches quarkd.
const QUIET_WORKER_AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "ready for work"
while IFS= read -r line; do
  printf '%s\n' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g' >> "$dir/received"
done
"#;

#[tokio::test]
async fn a_brief_is_typed_once_when_no_hook_reaches_quark() {
    let mut env = Env::new();
    paste_agent(&mut env, QUIET_WORKER_AGENT, "hooks");
    // Its hooks are Bob's settings file, which names no Quark hook.
    let manifests = env.manifests.clone();
    let mut m = (**manifests.get("fake").unwrap()).clone();
    m.hooks = Some(quark_core::harness::Hooks {
        install: "bob-settings".into(),
        events: Default::default(),
    });
    env.manifests = Arc::new(quark_harness::ManifestRegistry::with([m]));
    let mut config = env.config();
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    config.brief_confirm = std::time::Duration::from_millis(500);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    // Longer than the confirm path's two waits would take.
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    let briefs = received(&env, "t1", &g.id)
        .iter()
        .filter(|l| *l == "Fix the parser.")
        .count();
    assert_eq!(briefs, 1);
}

#[tokio::test]
async fn a_quiet_worker_is_nudged_unless_a_menu_is_up() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.clone().unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1);
    assert_eq!((&quiet[0].task, &quiet[0].generation), (&t, &g.id));

    let n = sup.nudge(&p, &t, "are you stuck?").await.unwrap();
    assert!(matches!(n, Nudge::Sent(_)), "{n:?}");
    eventually("the nudge", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "are you stuck?")
    })
    .await;

    // A menu on screen (here the terminal's echo of one): typed text and
    // Enter could choose for the worker, so nothing is typed.
    pty.input(&g.session, " ❯ 1. Yes\r".as_bytes())
        .await
        .unwrap();
    eventually("the menu", async || {
        sup.screen(&p, &t).await.unwrap().contains("❯ 1. Yes")
    })
    .await;
    let n = sup.nudge(&p, &t, "still stuck?").await.unwrap();
    assert!(
        matches!(&n, Nudge::Dialog(s) if s.contains("❯ 1. Yes")),
        "{n:?}"
    );
    assert!(!received(&env, "t1", &g.id)
        .iter()
        .any(|l| l == "still stuck?"));
}

#[tokio::test]
async fn quiet_workers_covers_an_in_review_worker_on_a_steer_but_not_one_at_rest() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    // In review with nothing to do: not quiet, never nudged.
    assert!(sup.quiet_workers().is_empty());

    sup.steer(&p, &t, "fix the review comment", None)
        .await
        .unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the review comment")
    })
    .await;
    // Delivered but never reacted to: quiet (a round is open),
    // counted from its last activity, so only once it goes quiet
    // for long enough does the fleet check nudge it.
    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1);
    assert!(
        quiet[0].idle < std::time::Duration::from_secs(10),
        "idle counts from the delivery: {:?}",
        quiet[0].idle
    );
    // It grows with the wait: a worker that never started a
    // turn after the delivery is quiet from the delivery.
    let first_idle = quiet[0].idle;
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1);
    assert!(
        quiet[0].idle >= first_idle + std::time::Duration::from_millis(400),
        "idle grew from {first_idle:?} to {:?}",
        quiet[0].idle
    );

    // The worker starts a turn on the steer.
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
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1, "{quiet:?}");
    assert_eq!((&quiet[0].task, &quiet[0].generation), (&t, &g.id));
}

#[tokio::test]
async fn an_in_review_worker_whose_screen_keeps_changing_is_not_quiet() {
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_millis(800);
    config.park_after = None;
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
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
    // The screen keeps changing for longer than stale_after: the
    // worker is working, not quiet, however long the turn runs.
    for i in 0..5 {
        pty.input(&g.session, format!("activity {i}\r").as_bytes())
            .await
            .unwrap();
        eventually("the screen", async || {
            sup.screen(&p, &t)
                .await
                .unwrap()
                .contains(&format!("activity {i}"))
        })
        .await;
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // quiet_workers lists candidates; the fleet check applies
        // stale_after to their idle time.
        let quiet = sup.quiet_workers();
        assert_eq!(quiet.len(), 1, "{quiet:?}");
        assert!(
            quiet[0].idle < std::time::Duration::from_millis(800),
            "after activity {i}: idle {:?}",
            quiet[0].idle
        );
    }
    // The screen stands still for longer than stale_after: quiet.
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1, "{quiet:?}");
    assert!(quiet[0].idle >= std::time::Duration::from_millis(800));
}

/// With parking off, a stopped-mid worker's changing screen still
/// refreshes `active_at`: the fleet check does not nudge it while
/// its background command prints, and nudges as before once the
/// screen stands still.
#[tokio::test]
async fn a_stopped_mid_worker_whose_screen_keeps_changing_is_not_quiet_with_parking_off() {
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_millis(800);
    config.park_after = None;
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("both steers read", async || {
        let got = received(&env, "t1", &g.id);
        got.contains(&"ship it".to_string()) && got.contains(&"resume the review".to_string())
    })
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: quark_core::worker::Transport::Hook,
            message: quark_core::worker::WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.stopped_mid());
    // The screen keeps changing for longer than stale_after: the
    // worker is not quiet, however long the turn has ended.
    for i in 0..3 {
        pty.input(&g.session, format!("activity {i}\r").as_bytes())
            .await
            .unwrap();
        eventually("the screen", async || {
            sup.screen(&p, &t)
                .await
                .unwrap()
                .contains(&format!("activity {i}"))
        })
        .await;
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let quiet = sup.quiet_workers();
        assert_eq!(quiet.len(), 1, "{quiet:?}");
        assert!(quiet[0].stopped_mid, "{quiet:?}");
        assert!(
            quiet[0].idle < std::time::Duration::from_millis(800),
            "after activity {i}: idle {:?}",
            quiet[0].idle
        );
    }
    // The screen stands still for longer than stale_after: quiet,
    // as before, so the fleet check nudges it.
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1, "{quiet:?}");
    assert!(quiet[0].idle >= std::time::Duration::from_millis(800));
}

#[tokio::test]
async fn a_steer_the_worker_ignores_stays_delivered() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    sup.steer(&p, &t, "are you there?", None).await.unwrap();
    eventually("the steer", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "are you there?")
    })
    .await;
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.steers[0].status(), SteerStatus::Delivered);
    assert_eq!(
        w.unanswered().map(|s| s.text.as_str()),
        Some("are you there?")
    );

    // A turn starting reads it; only a finished turn answers it.
    let signal = |s: &str| quark_core::worker::WorkerEnvelope {
        task: t.clone(),
        generation: g.id.clone(),
        via: quark_core::worker::Transport::Hook,
        message: quark_core::WorkerMessage::Signal { signal: s.into() },
        file: None,
    };
    let protocol = sup.recorder();
    protocol.receive(signal("busy")).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Read
    );
    protocol.receive(signal("turn_end")).await.unwrap();
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.steers[0].status(), SteerStatus::Answered);
    assert!(w.unanswered().is_none());
}

#[tokio::test]
async fn a_refused_sign_in_blocks_the_task_until_the_worker_works_again() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    // An error written before this worker started is an earlier worker's.
    let before = g.started_at.unwrap() - std::time::Duration::from_secs(60);
    assert!(!sup
        .mark_unhealthy(&p, &t, "signed out", Some(before))
        .await
        .unwrap());
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);

    assert!(sup
        .mark_unhealthy(&p, &t, "signed out", None)
        .await
        .unwrap());
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Blocked);
    assert_eq!(w.health().unwrap().reason, "signed out");
    // Reported again: nothing new.
    assert!(!sup
        .mark_unhealthy(&p, &t, "signed out", None)
        .await
        .unwrap());

    assert!(sup.mark_healthy(&p, &t).await.unwrap());
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert!(w.health().is_none());
    assert!(!sup.mark_healthy(&p, &t).await.unwrap());

    // A relaunch is a new worker, healthy until it says otherwise.
    sup.mark_unhealthy(&p, &t, "signed out", None)
        .await
        .unwrap();
    sup.relaunch(&p, &t, Relaunch::default()).await.unwrap();
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert!(w.health().is_none());
}

/// Type `text` into the worker's terminal, whose echo puts it on screen.
async fn show(pty: &PtySupervisor, session: &quark_core::session::SessionId, text: &str) {
    pty.input(session, text.replace('\n', "\r").as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_permission_prompt_on_screen_is_asked_and_answered_there() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.prompt_after = std::time::Duration::ZERO;
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    // The agent draws a permission prompt (here the terminal's echo of one).
    show(
        &pty,
        &g.session,
        "Allow execution of: 'make'?\n ● 1. Yes, allow once\n   2. No, suggest changes\n",
    )
    .await;
    eventually("the prompt asked as the worker's question", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    let record = sup.task(&p, &t).unwrap().0;
    let key = record.open_decisions.iter().next().unwrap().clone();
    assert!(key.starts_with("screen-"), "{key}");

    // A steer waits: pasted text would land in the prompt.
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Queued
    );
    // One still waiting can be taken back; the worker never gets it.
    let second = sup.steer(&p, &t, "never mind", None).await.unwrap();
    sup.withdraw(&p, &t, &second).await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().1.steers.len(), 1);
    assert!(sup.withdraw(&p, &t, &second).await.is_err());

    // An answer that names no choice is refused; one that does is pressed.
    assert!(sup
        .answer(&p, &t, &key, "maybe", "user", None)
        .await
        .is_err());
    let said = sup.answer(&p, &t, &key, "1", "user", None).await.unwrap();
    assert!(said.contains("1. Yes, allow once"), "{said}");
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
    // Still drawn until the agent redraws: not asked again.
    sup.tick().await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);

    // Another prompt answered in the terminal instead closes by itself.
    show(
        &pty,
        &g.session,
        "Allow execution of: 'rm'?\n ● 1. Yes, allow once\n   2. No, suggest changes\n",
    )
    .await;
    eventually("the second prompt asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    show(&pty, &g.session, &"done\n".repeat(16)).await;
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    eventually("the question closed and the steer delivered", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::Running && w.steers[0].status() != SteerStatus::Queued
    })
    .await;
    let first = sup.task(&p, &t).unwrap().1.steers[0].id.clone();
    assert!(sup.withdraw(&p, &t, &first).await.is_err());
    assert!(!received(&env, "t1", &g.id)
        .iter()
        .any(|l| l == "never mind"));
}

/// What a harness plugin reports when the harness asks for permission.
fn asked(id: &str, save: bool) -> WorkerMessage {
    WorkerMessage::PermissionAsked {
        request_id: id.into(),
        session_id: "ses_1".into(),
        action: "read".into(),
        resources: vec!["*.env".into()],
        save: save.then(|| "*.env".to_string()).into_iter().collect(),
    }
}

fn replied(id: &str, reply: &str) -> WorkerMessage {
    WorkerMessage::PermissionReplied {
        request_id: id.into(),
        session_id: "ses_1".into(),
        reply: reply.into(),
    }
}

async fn say(sup: &Supervisor, gen: &str, message: WorkerMessage) {
    sup.recorder()
        .receive(WorkerIdentity::new("t1", gen).envelope(Transport::Hook, message))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_opencode_permission_request_is_asked_and_answered_through_the_plugin() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    say(&sup, &g.id, asked("per_1", true)).await;
    eventually("the request asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    let record = sup.task(&p, &t).unwrap().0;
    assert!(record.open_decisions.contains("opencode-perm-per_1"));

    // A steer waits while the request is open.
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Queued
    );

    // An answer that names no choice is refused; `once` waits for the
    // harness to reply before the question closes.
    assert!(sup
        .answer(&p, &t, "opencode-perm-per_1", "maybe", "user", None)
        .await
        .is_err());
    sup.answer(&p, &t, "opencode-perm-per_1", "1", "user", None)
        .await
        .unwrap();
    assert_eq!(
        sup.recorder()
            .permission_answer(&t, &g.id, "per_1")
            .as_deref(),
        Some("once")
    );
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::NeedsDecision);
    say(&sup, &g.id, replied("per_1", "once")).await;
    eventually("the reply closes it and the steer goes", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::Running && w.steers[0].status() != SteerStatus::Queued
    })
    .await;
    assert!(sup
        .recorder()
        .permission_answer(&t, &g.id, "per_1")
        .is_none());

    // Without `save` patterns there is no `always`; `2` rejects.
    say(&sup, &g.id, asked("per_2", false)).await;
    eventually("the second request asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    assert!(sup
        .answer(&p, &t, "opencode-perm-per_2", "3", "user", None)
        .await
        .is_err());
    sup.answer(&p, &t, "opencode-perm-per_2", "2", "user", None)
        .await
        .unwrap();
    assert_eq!(
        sup.recorder()
            .permission_answer(&t, &g.id, "per_2")
            .as_deref(),
        Some("reject")
    );
    say(&sup, &g.id, replied("per_2", "reject")).await;

    // With `save` patterns, `always` is the person's choice alone.
    say(&sup, &g.id, asked("per_3", true)).await;
    eventually("the third request asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    sup.answer(&p, &t, "opencode-perm-per_3", "always", "user", None)
        .await
        .unwrap();
    assert_eq!(
        sup.recorder()
            .permission_answer(&t, &g.id, "per_3")
            .as_deref(),
        Some("always")
    );
    say(&sup, &g.id, replied("per_3", "always")).await;
    eventually("the third reply closes it", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Running
    })
    .await;
}

#[tokio::test]
async fn a_harness_form_is_asked_steers_wait_and_the_answer_goes_by_id() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(
        &sup,
        &g.id,
        WorkerMessage::FormAsked {
            form_id: "form_1".into(),
            session_id: "ses_1".into(),
            title: "Approve the plan?".into(),
            fields: vec![quark_core::worker::FormField {
                key: "q0".into(),
                title: "Approve?".into(),
                description: String::new(),
                field_type: "string".into(),
                options: vec![
                    quark_core::worker::FormOption {
                        value: "a".into(),
                        label: "Approve".into(),
                        description: String::new(),
                    },
                    quark_core::worker::FormOption {
                        value: "r".into(),
                        label: "Reject".into(),
                        description: String::new(),
                    },
                ],
                required: true,
                custom: false,
                min: None,
                max: None,
                min_length: None,
                max_length: None,
                pattern: None,
                min_items: None,
                max_items: None,
                url: None,
            }],
            dropped: vec![],
            nested: false,
        },
    )
    .await;
    eventually("the form asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .0
        .open_decisions
        .contains("form:form_1"));
    // A steer waits, and its result says so.
    let waited = sup.steer(&p, &t, "carry on", None).await.unwrap();
    assert!(waited.contains("waiting on form:form_1"), "{waited}");
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Queued
    );
    // A choice the form did not offer is refused; the question stays.
    assert!(sup
        .answer(&p, &t, "form:form_1", "Maybe", "user", None)
        .await
        .is_err());
    assert!(sup
        .answer(&p, &t, "form:form_1", "Approve", "user", None)
        .await
        .is_ok());
    assert_eq!(
        sup.recorder()
            .form_answer(&t, &g.id, "form_1")
            .map(|(_, v)| v),
        Some(serde_json::json!({ "q0": "a" }))
    );
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::NeedsDecision);
    say(
        &sup,
        &g.id,
        WorkerMessage::FormReplied {
            form_id: "form_1".into(),
            session_id: "ses_1".into(),
            answer: serde_json::json!({ "q0": "a" }),
        },
    )
    .await;
    eventually("the reply closes it and the steer goes", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::Running && w.steers[0].status() != SteerStatus::Queued
    })
    .await;
    // A cancelled form closes without an answer.
    say(
        &sup,
        &g.id,
        WorkerMessage::FormAsked {
            form_id: "form_2".into(),
            session_id: "ses_1".into(),
            title: "Again?".into(),
            fields: vec![],
            dropped: vec![],
            nested: false,
        },
    )
    .await;
    eventually("the second form asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_2")
    })
    .await;
    say(
        &sup,
        &g.id,
        WorkerMessage::FormCancelled {
            form_id: "form_2".into(),
            session_id: "ses_1".into(),
        },
    )
    .await;
    eventually("the cancel closes it", async || {
        sup.tick().await.unwrap();
        !sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_2")
    })
    .await;
}

#[tokio::test]
async fn two_forms_from_two_subagent_sessions_are_both_answerable_in_either_order() {
    for first in ["form_a", "form_b"] {
        let env = Env::new();
        let pty = Arc::new(PtySupervisor::new());
        let sup = env.supervisor(pty.clone()).await;
        let (p, t) = ids("t1");
        let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
        eventually("the brief", async || {
            received(&env, "t1", &g.id)
                .iter()
                .any(|l| l == "Fix the parser.")
        })
        .await;
        say(&sup, &g.id, form_asked("form_a", "ses_child", true)).await;
        say(&sup, &g.id, form_asked("form_b", "ses_grandchild", true)).await;
        eventually("both forms asked", async || {
            sup.tick().await.unwrap();
            let r = &sup.task(&p, &t).unwrap().0;
            r.state == TaskState::NeedsDecision
                && r.open_decisions.contains("form:form_a")
                && r.open_decisions.contains("form:form_b")
        })
        .await;
        // Each question woke the coordinator once: one `Ask` per key.
        assert_eq!(asks_for(&env, "form:form_a").await, 1);
        assert_eq!(asks_for(&env, "form:form_b").await, 1);
        sup.steer(&p, &t, "carry on", None).await.unwrap();
        sup.tick().await.unwrap();
        assert_eq!(
            sup.task(&p, &t).unwrap().1.steers[0].status(),
            SteerStatus::Queued
        );
        let (first_id, first_session, second_id, second_session) = if first == "form_a" {
            ("form_a", "ses_child", "form_b", "ses_grandchild")
        } else {
            ("form_b", "ses_grandchild", "form_a", "ses_child")
        };
        sup.answer(&p, &t, &format!("form:{first_id}"), "Approve", "user", None)
            .await
            .unwrap();
        say(&sup, &g.id, form_replied(first_id, first_session)).await;
        eventually("the first reply closes only the first", async || {
            sup.tick().await.unwrap();
            let (r, w) = sup.task(&p, &t).unwrap();
            !r.open_decisions.contains(&format!("form:{first_id}"))
                && r.open_decisions.contains(&format!("form:{second_id}"))
                && w.steers[0].status() == SteerStatus::Queued
        })
        .await;
        // Still answerable after the first closed.
        sup.answer(
            &p,
            &t,
            &format!("form:{second_id}"),
            "Approve",
            "user",
            None,
        )
        .await
        .unwrap();
        say(&sup, &g.id, form_replied(second_id, second_session)).await;
        eventually("the last reply delivers the waiting message", async || {
            sup.tick().await.unwrap();
            let (r, w) = sup.task(&p, &t).unwrap();
            r.open_decisions.is_empty()
                && r.state == TaskState::Running
                && w.steers[0].status() != SteerStatus::Queued
                && received(&env, "t1", &g.id).iter().any(|l| l == "carry on")
        })
        .await;
    }
}

#[tokio::test]
async fn steer_now_cancels_every_open_form_then_sends() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = std::sync::Arc::new(env.supervisor(pty.clone()).await);
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "esc".into();
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(&sup, &g.id, form_asked("form_a", "ses_child", true)).await;
    say(&sup, &g.id, form_asked("form_b", "ses_grandchild", true)).await;
    eventually("both forms asked", async || {
        sup.tick().await.unwrap();
        let r = &sup.task(&p, &t).unwrap().0;
        r.open_decisions.contains("form:form_a") && r.open_decisions.contains("form:form_b")
    })
    .await;
    let (sp, st) = (p.clone(), t.clone());
    let sender = sup.clone();
    let sending =
        tokio::spawn(async move { sender.steer_now(&sp, &st, "stop and rebase", None).await });
    // The plugin would fetch the cancel requests; stand in for it
    // once both have been asked for.
    eventually("both cancels asked for", async || {
        let watcher = sup.clone();

        watcher.tick().await.unwrap();
        watcher
            .recorder()
            .form_cancel_requested(&t, &g.id, "form_a")
            .is_some()
            && watcher
                .recorder()
                .form_cancel_requested(&t, &g.id, "form_b")
                .is_some()
    })
    .await;
    // Cancel both, as the plugin would once it fetches the requests.
    say(
        &sup,
        &g.id,
        WorkerMessage::FormCancelled {
            form_id: "form_a".into(),
            session_id: "ses_child".into(),
        },
    )
    .await;
    say(
        &sup,
        &g.id,
        WorkerMessage::FormCancelled {
            form_id: "form_b".into(),
            session_id: "ses_grandchild".into(),
        },
    )
    .await;
    eventually("both forms closed", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.open_decisions.is_empty()
    })
    .await;
    assert!(sending.await.unwrap().is_ok());
    eventually("the message arrives", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "stop and rebase")
    })
    .await;
}

#[tokio::test]
async fn steer_now_refuses_when_a_form_does_not_close() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = std::sync::Arc::new(env.supervisor(pty.clone()).await);
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(&sup, &g.id, form_asked("form_a", "ses_child", true)).await;
    say(&sup, &g.id, form_asked("form_b", "ses_grandchild", true)).await;
    eventually("both forms asked", async || {
        sup.tick().await.unwrap();
        let r = &sup.task(&p, &t).unwrap().0;
        r.open_decisions.contains("form:form_a") && r.open_decisions.contains("form:form_b")
    })
    .await;
    let (sp, st) = (p.clone(), t.clone());
    let sender = sup.clone();
    let sending =
        tokio::spawn(async move { sender.steer_now(&sp, &st, "stop and rebase", None).await });
    eventually("both cancels asked for", async || {
        let watcher = sup.clone();

        watcher.tick().await.unwrap();
        watcher
            .recorder()
            .form_cancel_requested(&t, &g.id, "form_a")
            .is_some()
            && watcher
                .recorder()
                .form_cancel_requested(&t, &g.id, "form_b")
                .is_some()
    })
    .await;
    // Only the first closes; form_b stays open for the whole wait.
    say(
        &sup,
        &g.id,
        WorkerMessage::FormCancelled {
            form_id: "form_a".into(),
            session_id: "ses_child".into(),
        },
    )
    .await;
    eventually("the first form closed", async || {
        sup.tick().await.unwrap();
        !sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_a")
    })
    .await;
    let err = sending.await.unwrap().unwrap_err();
    let text = err.to_string();
    assert!(text.contains("form_b"), "{text}");
    assert!(!text.contains("form_a"), "{text}");
    assert!(text.contains("nothing was typed"), "{text}");
    sup.tick().await.unwrap();
    assert!(
        !received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "stop and rebase"),
        "nothing was typed while a form stayed open"
    );
}

#[tokio::test]
async fn a_form_beside_a_permission_request_waits_for_both() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(&sup, &g.id, form_asked("form_1", "ses_child", true)).await;
    say(&sup, &g.id, asked("per_1", false)).await;
    eventually("both asked", async || {
        sup.tick().await.unwrap();
        let r = &sup.task(&p, &t).unwrap().0;
        r.open_decisions.contains("form:form_1") && r.open_decisions.contains("opencode-perm-per_1")
    })
    .await;
    assert_eq!(asks_for(&env, "form:form_1").await, 1);
    assert_eq!(asks_for(&env, "opencode-perm-per_1").await, 1);
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Queued
    );
    // Close the permission first: the form still holds the message.
    sup.answer(&p, &t, "opencode-perm-per_1", "1", "user", None)
        .await
        .unwrap();
    say(&sup, &g.id, replied("per_1", "once")).await;
    eventually("the permission closes, the form stays", async || {
        sup.tick().await.unwrap();
        let (r, w) = sup.task(&p, &t).unwrap();
        !r.open_decisions.contains("opencode-perm-per_1")
            && r.open_decisions.contains("form:form_1")
            && w.steers[0].status() == SteerStatus::Queued
    })
    .await;
    sup.answer(&p, &t, "form:form_1", "Approve", "user", None)
        .await
        .unwrap();
    say(&sup, &g.id, form_replied("form_1", "ses_child")).await;
    eventually("the form reply delivers", async || {
        sup.tick().await.unwrap();
        let (r, w) = sup.task(&p, &t).unwrap();
        r.open_decisions.is_empty() && w.steers[0].status() != SteerStatus::Queued
    })
    .await;
}

#[tokio::test]
async fn a_form_beside_a_worker_ask_waits_for_both() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(&sup, &g.id, form_asked("form_1", "ses_main", false)).await;
    say(
        &sup,
        &g.id,
        WorkerMessage::Ask {
            key: "k1".into(),
            question: "which way?".into(),
        },
    )
    .await;
    eventually("both asked", async || {
        sup.tick().await.unwrap();
        let r = &sup.task(&p, &t).unwrap().0;
        r.open_decisions.contains("form:form_1") && r.open_decisions.contains("k1")
    })
    .await;
    assert_eq!(asks_for(&env, "form:form_1").await, 1);
    assert_eq!(asks_for(&env, "k1").await, 1);
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Queued
    );
    // Answering the worker's ask moves the state to Running as before,
    // but the form stays open and the message still waits.
    sup.answer(&p, &t, "k1", "left", "user", None)
        .await
        .unwrap();
    eventually("the ask closes, the form stays", async || {
        sup.tick().await.unwrap();
        let (r, w) = sup.task(&p, &t).unwrap();
        !r.open_decisions.contains("k1")
            && r.open_decisions.contains("form:form_1")
            && w.steers[0].status() == SteerStatus::Queued
    })
    .await;
    sup.answer(&p, &t, "form:form_1", "Approve", "user", None)
        .await
        .unwrap();
    say(&sup, &g.id, form_replied("form_1", "ses_main")).await;
    eventually("the form reply delivers", async || {
        sup.tick().await.unwrap();
        let (r, w) = sup.task(&p, &t).unwrap();
        r.open_decisions.is_empty() && w.steers[0].status() != SteerStatus::Queued
    })
    .await;
}

#[tokio::test]
async fn a_form_asked_and_closed_in_one_pass_opens_no_decision() {
    // The reply or cancel is already in the log when the form is
    // handled, so the synthetic `Ask` lands behind it: it must not
    // open a decision for a form that is already closed.
    for closing in ["replied", "cancelled"] {
        let env = Env::new();
        let pty = Arc::new(PtySupervisor::new());
        let sup = env.supervisor(pty.clone()).await;
        let (p, t) = ids("t1");
        let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
        eventually("the brief", async || {
            received(&env, "t1", &g.id)
                .iter()
                .any(|l| l == "Fix the parser.")
        })
        .await;
        say(
            &sup,
            &g.id,
            WorkerMessage::FormAsked {
                form_id: "form_1".into(),
                session_id: "ses_1".into(),
                title: "Pick?".into(),
                fields: vec![form_field("q0", &[("a", "Approve")])],
                dropped: vec![],
                nested: false,
            },
        )
        .await;
        match closing {
            "replied" => {
                say(
                    &sup,
                    &g.id,
                    WorkerMessage::FormReplied {
                        form_id: "form_1".into(),
                        session_id: "ses_1".into(),
                        answer: serde_json::json!({ "q0": "a" }),
                    },
                )
                .await;
            }
            _ => {
                say(
                    &sup,
                    &g.id,
                    WorkerMessage::FormCancelled {
                        form_id: "form_1".into(),
                        session_id: "ses_1".into(),
                    },
                )
                .await;
            }
        }
        // One pass handles both, then the synthetic `Ask`.
        sup.tick().await.unwrap();
        sup.tick().await.unwrap();
        assert!(
            !sup.task(&p, &t)
                .unwrap()
                .0
                .open_decisions
                .contains("form:form_1"),
            "{closing}: a closed form opened a decision"
        );
        assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
        // A waiting message is delivered, not held for a dead form.
        sup.steer(&p, &t, "carry on", None).await.unwrap();
        eventually("the message is delivered", async || {
            sup.tick().await.unwrap();
            received(&env, "t1", &g.id).iter().any(|l| l == "carry on")
        })
        .await;
    }
}

#[tokio::test]
async fn relaunch_closes_an_open_form_and_delivers_to_the_new_worker() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(
        &sup,
        &g.id,
        WorkerMessage::FormAsked {
            form_id: "form_1".into(),
            session_id: "ses_1".into(),
            title: "Pick?".into(),
            fields: vec![form_field("q0", &[("a", "Approve")])],
            dropped: vec![],
            nested: false,
        },
    )
    .await;
    eventually("the form asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_1")
    })
    .await;
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Queued
    );
    let new_g = sup
        .relaunch(&p, &t, quark_supervisor::Relaunch::default())
        .await
        .unwrap();
    assert_ne!(new_g.id, g.id);
    // The waiting message reaches the new worker in its brief, and
    // the steer is marked delivered to this generation.
    eventually("the new worker gets the message", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &new_g.id)
            .iter()
            .any(|l| l == "- carry on")
            && sup.task(&p, &t).unwrap().1.steers[0].status() != SteerStatus::Queued
    })
    .await;
    assert!(
        !sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_1"),
        "the new worker inherited the old form"
    );
}

fn form_asked(id: &str, session_id: &str, nested: bool) -> WorkerMessage {
    WorkerMessage::FormAsked {
        form_id: id.into(),
        session_id: session_id.into(),
        title: format!("{id}?"),
        fields: vec![form_field("q0", &[("a", "Approve")])],
        dropped: vec![],
        nested,
    }
}

fn form_replied(id: &str, session_id: &str) -> WorkerMessage {
    WorkerMessage::FormReplied {
        form_id: id.into(),
        session_id: session_id.into(),
        answer: serde_json::json!({ "q0": "a" }),
    }
}

/// How many `Ask` events for `key` the log holds: one per question
/// the coordinator is woken about.
async fn asks_for(env: &Env, key: &str) -> usize {
    env.log()
        .read(Seq::ZERO, 1000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.decode::<quark_core::worker::WorkerEnvelope>()
                .is_ok_and(|m| matches!(&m.message, WorkerMessage::Ask { key: k, .. } if k == key))
        })
        .count()
}

fn form_field(key: &str, options: &[(&str, &str)]) -> quark_core::worker::FormField {
    quark_core::worker::FormField {
        key: key.into(),
        title: key.into(),
        description: String::new(),
        field_type: "string".into(),
        options: options
            .iter()
            .map(|(value, label)| quark_core::worker::FormOption {
                value: value.to_string(),
                label: label.to_string(),
                description: String::new(),
            })
            .collect(),
        required: true,
        custom: false,
        min: None,
        max: None,
        min_length: None,
        max_length: None,
        pattern: None,
        min_items: None,
        max_items: None,
        url: None,
    }
}

#[tokio::test]
async fn a_two_field_form_and_a_form_in_review_stay_in_review() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    // Two fields: the answer names each key.
    say(
        &sup,
        &g.id,
        WorkerMessage::FormAsked {
            form_id: "form_1".into(),
            session_id: "ses_1".into(),
            title: "Two questions".into(),
            fields: vec![
                form_field("q0", &[("a", "Approve"), ("r", "Reject")]),
                form_field("q1", &[("x", "X"), ("y", "Y")]),
            ],
            dropped: vec![],
            nested: false,
        },
    )
    .await;
    eventually("the form asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_1")
    })
    .await;
    assert!(sup
        .answer(&p, &t, "form:form_1", r#"{"q0":"Approve"}"#, "user", None)
        .await
        .is_err());
    sup.answer(
        &p,
        &t,
        "form:form_1",
        r#"{"q0":"Approve","q1":"Y"}"#,
        "user",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        sup.recorder()
            .form_answer(&t, &g.id, "form_1")
            .map(|(_, v)| v),
        Some(serde_json::json!({ "q0": "a", "q1": "y" }))
    );
    say(
        &sup,
        &g.id,
        WorkerMessage::FormReplied {
            form_id: "form_1".into(),
            session_id: "ses_1".into(),
            answer: serde_json::json!({ "q0": "a", "q1": "y" }),
        },
    )
    .await;
    eventually("the reply closes it", async || {
        sup.tick().await.unwrap();
        !sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_1")
    })
    .await;

    // In review: a form opens and closes without leaving review.
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    say(
        &sup,
        &g.id,
        WorkerMessage::FormAsked {
            form_id: "form_2".into(),
            session_id: "ses_1".into(),
            title: "One more".into(),
            fields: vec![form_field("q0", &[("a", "Yes")])],
            dropped: vec![],
            nested: false,
        },
    )
    .await;
    eventually("the review form asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_2")
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::InReview);
    sup.answer(&p, &t, "form:form_2", "Yes", "user", None)
        .await
        .unwrap();
    say(
        &sup,
        &g.id,
        WorkerMessage::FormReplied {
            form_id: "form_2".into(),
            session_id: "ses_1".into(),
            answer: serde_json::json!({ "q0": "a" }),
        },
    )
    .await;
    eventually("answered in review", async || {
        sup.tick().await.unwrap();
        !sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_2")
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::InReview);
    // A cancelled form in review also stays in review.
    say(
        &sup,
        &g.id,
        WorkerMessage::FormAsked {
            form_id: "form_3".into(),
            session_id: "ses_1".into(),
            title: "Again".into(),
            fields: vec![form_field("q0", &[("a", "Yes")])],
            dropped: vec![],
            nested: false,
        },
    )
    .await;
    eventually("the second review form asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_3")
    })
    .await;
    say(
        &sup,
        &g.id,
        WorkerMessage::FormCancelled {
            form_id: "form_3".into(),
            session_id: "ses_1".into(),
        },
    )
    .await;
    eventually("cancelled in review", async || {
        sup.tick().await.unwrap();
        !sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("form:form_3")
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::InReview);
}

#[tokio::test]
async fn a_menu_on_screen_without_a_detectable_prompt_still_holds_a_steer() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    // One option only: shows_menu sees it, prompt::detect does not.
    show(&pty, &g.session, "❯ 1. Yes\n").await;
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[0].status(),
        SteerStatus::Queued
    );
    show(&pty, &g.session, &"done\n".repeat(60)).await;
    eventually("the steer goes once the menu leaves", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.steers[0].status() != SteerStatus::Queued
    })
    .await;
}

#[tokio::test]
async fn a_coordinator_may_not_choose_always_for_a_permission() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(&sup, &g.id, asked("per_1", true)).await;
    eventually("the request asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    // `always` outlasts the session: the coordinator must put it to the
    // user, and the question stays open.
    let err = sup
        .answer(&p, &t, "opencode-perm-per_1", "always", "coordinator", None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ask_user"), "{err}");
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::NeedsDecision);
    assert!(sup
        .recorder()
        .permission_answer(&t, &g.id, "per_1")
        .is_none());
    // `once` from the coordinator is fine.
    sup.answer(&p, &t, "opencode-perm-per_1", "once", "coordinator", None)
        .await
        .unwrap();
    assert_eq!(
        sup.recorder()
            .permission_answer(&t, &g.id, "per_1")
            .as_deref(),
        Some("once")
    );
}

#[tokio::test]
async fn a_permission_answered_in_the_terminal_closes_its_question() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    // Two requests in a row, both answered in the terminal: the first
    // reply closes only the first.
    say(&sup, &g.id, asked("per_1", false)).await;
    eventually("the first request asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    say(&sup, &g.id, asked("per_2", false)).await;
    say(&sup, &g.id, replied("per_1", "reject")).await;
    eventually("only the first closes", async || {
        sup.tick().await.unwrap();
        let record = sup.task(&p, &t).unwrap().0;
        record.state == TaskState::NeedsDecision
            && !record.open_decisions.contains("opencode-perm-per_1")
            && record.open_decisions.contains("opencode-perm-per_2")
    })
    .await;
    say(&sup, &g.id, replied("per_2", "once")).await;
    eventually("the second closes", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Running
    })
    .await;
}

#[tokio::test]
async fn a_reply_before_the_question_is_asked_leaves_it_closed() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    // The harness answers in the terminal before any tick has asked
    // the question: the request and its reply are both unhandled.
    say(&sup, &g.id, asked("per_1", false)).await;
    say(&sup, &g.id, replied("per_1", "once")).await;
    sup.tick().await.unwrap();
    let (record, _) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert!(record.open_decisions.is_empty());
}

#[tokio::test]
async fn a_worker_ending_while_asking_closes_its_permission_question() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    say(&sup, &g.id, asked("per_1", false)).await;
    eventually("the request asked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    pty.input(&g.session, b"/exit\r").await.unwrap();
    eventually("the question closed when the worker ended", async || {
        sup.tick().await.unwrap();
        !sup.task(&p, &t)
            .unwrap()
            .0
            .open_decisions
            .contains("opencode-perm-per_1")
    })
    .await;
}

#[tokio::test]
async fn a_worker_stalled_on_a_connection_error_is_asked_to_carry_on_then_escalated() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.stall_settle = std::time::Duration::from_millis(500);
    config.stall_retries = 1;
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    // The agent's turn dies on a dropped connection (the terminal's echo of
    // its error line).
    show(
        &pty,
        &g.session,
        "Your connection was interrupted. Please try again.\n",
    )
    .await;
    eventually("the worker asked to carry on", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("stopped on a connection error"))
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);

    // It keeps stalling: past its allowance it is marked unhealthy and its
    // task blocked, which wakes the coordinator.
    show(
        &pty,
        &g.session,
        "Your connection was interrupted. Please try again.\n",
    )
    .await;
    eventually("the stall escalated", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Blocked
    })
    .await;
    let (_, w) = sup.task(&p, &t).unwrap();
    let reason = &w.health().unwrap().reason;
    assert!(reason.starts_with("the worker keeps stalling"), "{reason}");

    // Someone gets it going: the error scrolls away and the task resumes.
    show(&pty, &g.session, &"working\n".repeat(16)).await;
    eventually("the worker healthy again", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::Running && w.health().is_none()
    })
    .await;
}

#[tokio::test]
async fn a_refused_first_turn_blocks_at_once_instead_of_stalling() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let mut request = env.request("t1");
    request.assignment.model = Some("genesis/glimmer".into());
    let g = sup.spawn(request).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;

    // The model has no variant for the rule's effort: OpenCode prints the
    // refusal and sits at its prompt. No nudge is typed; the task blocks.
    show(
        &pty,
        &g.session,
        "Variant unavailable for genesis/glimmer: low\n",
    )
    .await;
    eventually("the task blocked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Blocked
    })
    .await;
    let (_, w) = sup.task(&p, &t).unwrap();
    let reason = &w.health().unwrap().reason;
    assert!(
        reason.contains("Variant unavailable for genesis/glimmer: low"),
        "{reason}"
    );
    assert!(reason.contains("no variant"), "{reason}");
    assert!(
        !received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("stopped on a connection error")),
        "a fatal refusal is not nudged"
    );
}

/// A worker host that is this machine under another directory. While it has a
/// file `asleep` it is not connected, until someone waits for it.
struct HereAsThere {
    root: std::path::PathBuf,
    /// Status file reads made through the host.
    reads: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl quark_supervisor::WorkerHosts for HereAsThere {
    fn wake(&self, _: &quark_core::HostId) {}

    fn connected(&self, host: &quark_core::HostId) -> Option<Arc<dyn quark_supervisor::HostPlace>> {
        (host.as_str() == "m1" && !self.root.join("asleep").exists()).then(|| {
            Arc::new(HereAsThere {
                root: self.root.clone(),
                reads: self.reads.clone(),
            }) as Arc<dyn quark_supervisor::HostPlace>
        })
    }

    async fn ready(
        &self,
        host: &quark_core::HostId,
    ) -> quark_core::Result<Arc<dyn quark_supervisor::HostPlace>> {
        let _ = std::fs::remove_file(self.root.join("asleep"));
        match host.as_str() {
            "m1" => Ok(Arc::new(HereAsThere {
                root: self.root.clone(),
                reads: self.reads.clone(),
            })),
            _ => Err(quark_core::CoreError::Backend(format!(
                "worker host {host} is not connected"
            ))),
        }
    }
}

#[async_trait::async_trait]
impl quark_supervisor::HostPlace for HereAsThere {
    fn state_dir(&self) -> std::path::PathBuf {
        self.root.clone()
    }

    fn worker_urls(&self) -> quark_supervisor::WorkerUrls {
        quark_supervisor::WorkerUrls {
            base: "http://127.0.0.1:1/v1/worker".into(),
        }
    }

    async fn write_private(&self, path: &std::path::Path, bytes: &[u8]) -> quark_core::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        f.write_all(bytes).unwrap();
        Ok(())
    }

    async fn read_from(
        &self,
        path: &std::path::Path,
        offset: u64,
    ) -> quark_core::Result<(u64, Vec<u8>)> {
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bytes = std::fs::read(path).unwrap_or_default();
        let start = if (bytes.len() as u64) < offset {
            0
        } else {
            offset
        };
        Ok((start, bytes[start as usize..].to_vec()))
    }

    async fn read_from_marked(
        &self,
        path: &std::path::Path,
        offset: u64,
    ) -> quark_core::Result<(u64, Vec<u8>, Option<String>)> {
        use std::os::unix::fs::MetadataExt;
        let (start, bytes) = self.read_from(path, offset).await?;
        let identity = std::fs::metadata(path)
            .ok()
            .map(|md| format!("{}:{}", md.dev(), md.ino()));
        Ok((start, bytes, identity))
    }

    async fn file_mark(
        &self,
        path: &std::path::Path,
    ) -> quark_core::Result<Option<quark_core::worker::StatusMark>> {
        use std::os::unix::fs::MetadataExt;
        Ok(std::fs::metadata(path)
            .ok()
            .map(|md| quark_core::worker::StatusMark {
                identity: format!("{}:{}", md.dev(), md.ino()),
                len: md.len(),
                epoch: 0,
            }))
    }

    async fn remove(&self, path: &std::path::Path) -> quark_core::Result<()> {
        let _ = std::fs::remove_file(path);
        Ok(())
    }

    /// Every worker there has logged its conversation, until the host loses
    /// them (`conversations-lost`).
    async fn has_conversation(
        &self,
        _: &quark_core::HarnessManifest,
        _: &std::path::Path,
        _: Option<std::time::SystemTime>,
    ) -> quark_core::Result<bool> {
        Ok(!self.root.join("conversations-lost").exists())
    }

    async fn restore_conversation(
        &self,
        _: &quark_core::HarnessManifest,
        _: &std::path::Path,
        _: Option<std::time::SystemTime>,
    ) -> quark_core::Result<bool> {
        Ok(std::fs::remove_file(self.root.join("conversations-lost")).is_ok())
    }

    /// The host's OpenCode database, as marker files: `opencode-sessions`
    /// lists the ids it holds, `session-unknown` cannot tell, `session-old`
    /// is a relay too old to know the question, and `session-lost` ends
    /// the link mid-check.
    async fn opencode_session_exists(
        &self,
        session: &str,
    ) -> quark_core::Result<Option<quark_harness::opencode::SessionState>> {
        use quark_harness::opencode::SessionState;
        if self.root.join("session-old").exists() {
            return Ok(None);
        }
        if self.root.join("session-lost").exists() {
            return Err(quark_core::CoreError::Backend(
                "the relay link ended before the command finished".into(),
            ));
        }
        if self.root.join("session-unknown").exists() {
            return Ok(Some(SessionState::Unknown));
        }
        let known = std::fs::read_to_string(self.root.join("opencode-sessions"))
            .unwrap_or_default()
            .lines()
            .any(|id| id == session);
        Ok(Some(if known {
            SessionState::Present
        } else {
            SessionState::Absent
        }))
    }

    /// The host's background jobs, as marker files: `jobs-old` is a
    /// relay too old to know the question, `jobs-running` has a
    /// command still running; otherwise nothing runs.
    async fn opencode_running_jobs(
        &self,
        _session: &str,
        _since_ms: i64,
    ) -> quark_core::Result<Option<quark_harness::opencode::BackgroundJobs>> {
        use quark_harness::opencode::BackgroundJobs;
        if self.root.join("jobs-old").exists() {
            return Ok(None);
        }
        Ok(Some(if self.root.join("jobs-running").exists() {
            BackgroundJobs::Running
        } else {
            BackgroundJobs::None
        }))
    }

    /// The host's OpenCode configuration variables, as marker files:
    /// `opencode-config-content` / `opencode-config-file` are set,
    /// `opencode-config-unknown` cannot tell, `opencode-config-lost`
    /// ends the link mid-probe.
    async fn opencode_config_set(
        &self,
    ) -> quark_core::Result<Option<quark_harness::opencode::ConfigPresence>> {
        use quark_harness::opencode::ConfigPresence;
        if self.root.join("opencode-config-lost").exists() {
            return Err(quark_core::CoreError::Backend(
                "the relay link ended before the probe finished".into(),
            ));
        }
        if self.root.join("opencode-config-unknown").exists() {
            return Ok(None);
        }
        Ok(Some(ConfigPresence {
            content: self.root.join("opencode-config-content").exists(),
            file: self.root.join("opencode-config-file").exists(),
        }))
    }

    /// The host's unpushed check, as marker files: `unpushed-old` is a
    /// relay too old to know the question, `unpushed-lost` ends the
    /// link mid-check, `unpushed-unknown` cannot tell; otherwise the
    /// worktree's real git count, as the relay would read it.
    async fn unpushed_commits(
        &self,
        worktree: &quark_core::worktree::Worktree,
    ) -> quark_core::Result<quark_supervisor::Unpushed> {
        use quark_supervisor::Unpushed;
        if self.root.join("unpushed-old").exists() {
            return Ok(Unpushed::NotAsked);
        }
        if self.root.join("unpushed-lost").exists() {
            return Err(quark_core::CoreError::Backend(
                "the relay link ended before the command finished".into(),
            ));
        }
        if self.root.join("unpushed-timeout").exists() {
            return Err(quark_core::CoreError::Backend(
                "no answer from the relay in 90s; the command's outcome is unknown".into(),
            ));
        }
        if self.root.join("unpushed-unknown").exists() {
            return Ok(Unpushed::Unknown);
        }
        Ok(
            match quark_worktree::checks::unpushed_commits_in(&worktree.path, Some(&worktree.repo))
                .await
            {
                Some(n) => Unpushed::Known(n),
                None => Unpushed::Unknown,
            },
        )
    }

    async fn local_work(
        &self,
        worktree: &quark_core::worktree::Worktree,
        head_sha: &str,
        query: &quark_worktree::checks::LocalWorkQuery,
    ) -> quark_core::Result<Option<quark_worktree::checks::LocalWork>> {
        if self.root.join("localwork-slow").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        if self.root.join("localwork-old").exists() {
            return Ok(None);
        }
        if self.root.join("localwork-lost").exists() {
            return Err(quark_core::CoreError::Backend(
                "the relay link ended before the command finished".into(),
            ));
        }
        Ok(Some(
            quark_worktree::checks::local_work_with(&worktree.path, head_sha, query).await,
        ))
    }

    async fn prepare(
        &self,
        _: &quark_core::HarnessManifest,
        _: &std::path::Path,
        _: &std::collections::BTreeMap<String, String>,
    ) -> quark_core::Result<Option<bool>> {
        // Marker files under the host's root, as `conversations-lost` is:
        // `prepare-unreachable` makes the prepare fail as if the link
        // dropped, `prepare-error` (its text is the error) fails it as
        // if the host answered, and `prepare-hooks-off` makes it succeed
        // with hooks not reaching quarkd.
        if self.root.join("prepare-unreachable").exists() {
            return Err(quark_core::CoreError::Unreachable(
                "worker host m1 is not connected".into(),
            ));
        }
        if let Ok(text) = std::fs::read_to_string(self.root.join("prepare-error")) {
            return Err(quark_core::CoreError::Backend(text));
        }
        Ok(self
            .root
            .join("prepare-hooks-off")
            .exists()
            .then_some(false))
    }
}

#[tokio::test]
async fn a_worker_on_a_worker_host_keeps_its_files_and_environment_there() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: reads.clone(),
        }));
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    req.assignment.env.insert("SECRET".into(), "s3cret".into());
    let w = sup.spawn(req).await.unwrap();
    let g = w.current.clone().unwrap();
    assert!(g.dir.starts_with(&there), "{}", g.dir.display());
    eventually("the brief, there", async || {
        std::fs::read_to_string(g.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    // The environment reached the agent through a file it removed, never
    // the session's command line.
    assert!(!g.dir.join(quark_supervisor::hosts::ENV_FILE).exists());
    let screen =
        String::from_utf8_lossy(&pty.snapshot(&g.session).await.unwrap().bytes).into_owned();
    assert!(!screen.contains("s3cret"));
    // Its reports are read where it writes them, on the host.
    let (p, t) = ids("t1");
    let m1 = quark_core::HostId::from("m1");
    assert!(sup.busy_on(&m1));
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    assert!(reads.load(std::sync::atomic::Ordering::Relaxed) > 0);
    // Waiting in review, it no longer keeps its host awake.
    assert!(!sup.busy_on(&m1));
    // A host that is not connected is refused, not run here.
    let mut req = env.request("t2");
    req.assignment.host = Some(quark_core::HostId::from("gone"));
    assert!(sup.spawn(req).await.is_err());
}

#[tokio::test]
async fn a_failed_prepare_fails_the_spawn_without_starting_a_session() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    std::fs::create_dir_all(&there).unwrap();
    // The error echoes a secret reference and an ordinary value from
    // the launch's environment: the reference must not reach the
    // failure reason, the ordinary value (the path that could not be
    // written) must stay, so the cause is still readable.
    std::fs::write(
        there.join("prepare-error"),
        "harness config unreadable: keychain:quark/acc_1 at /srv/work/wt-1",
    )
    .unwrap();
    struct FakeSecrets;
    #[async_trait::async_trait]
    impl quark_supervisor::Secrets for FakeSecrets {
        async fn get(&self, _: &str) -> std::result::Result<String, String> {
            Ok("sk-test".into())
        }
    }
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_secrets(Arc::new(FakeSecrets))
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    req.assignment
        .env
        .insert("QUARK_SECRET_API_KEY".into(), "keychain:quark/acc_1".into());
    req.assignment
        .env
        .insert("WORKTREE".into(), "/srv/work/wt-1".into());
    let err = sup.spawn(req).await.unwrap_err().to_string();
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Failed);
    let reason = &err;
    assert!(
        reason.contains("could not prepare the worker's harness on its worker host"),
        "{reason}"
    );
    assert!(reason.contains("harness config unreadable"), "{reason}");
    assert!(!reason.contains("keychain:quark/acc_1"), "{reason}");
    assert!(reason.contains("/srv/work/wt-1"), "{reason}");
    // Nothing was started, and the worktree is kept for a relaunch.
    assert!(worker.current.is_none());
    assert!(worker.worktree.is_some());
    assert!(pty.list().await.unwrap().is_empty());
    // A later tick does not retry it.
    sup.tick().await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Failed);
    assert!(pty.list().await.unwrap().is_empty());
    // Once the host prepares again, a relaunch starts the worker.
    std::fs::remove_file(there.join("prepare-error")).unwrap();
    sup.relaunch(&p, &t, Relaunch::default()).await.unwrap();
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    let g = worker.current.unwrap();
    assert_eq!(g.cause, Cause::Relaunch);
    eventually("the brief after the relaunch", async || {
        std::fs::read_to_string(g.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .any(|l| l == "Fix the parser.")
    })
    .await;
}

#[tokio::test]
async fn a_failed_prepare_on_recovery_fails_the_task_once() {
    let env = Env::new();
    let mut config = env.config();
    // About the prepare, not the fast-exit guard.
    config.fast_exit_after = std::time::Duration::from_millis(1);
    config.restart_retry_base = std::time::Duration::from_millis(10);
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    pty.kill(&g.session).await.unwrap();
    std::fs::write(there.join("prepare-error"), "the host's harness is broken").unwrap();
    eventually("failed by the recovery job", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert_eq!(worker.current.unwrap().id, g.id, "no new generation");
    // The recorded failure carries the cause.
    let events = env.log().read(Seq::ZERO, 1000).await.unwrap();
    let failed = events
        .iter()
        .filter_map(|ev| ev.decode::<TaskEvent>().ok())
        .find_map(|e| match e {
            TaskEvent::Failed { reason } => Some(reason),
            _ => None,
        })
        .expect("a recorded failure");
    assert!(
        failed.contains("could not prepare the worker's harness on its worker host"),
        "{failed}"
    );
    assert!(failed.contains("the host's harness is broken"), "{failed}");
    // A relaunch while the host is still broken reports the same cause,
    // and leaves the task failed rather than starting anything.
    let err = sup
        .relaunch(&p, &t, Relaunch::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("could not prepare the worker's harness on its worker host"),
        "{err}"
    );
    assert!(err.contains("the host's harness is broken"), "{err}");
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Failed);
    // Further ticks do not retry the prepare.
    for _ in 0..3 {
        assert_eq!(sup.tick().await.unwrap().recovered, 0);
    }
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Failed);
    // Once the host is healthy, a relaunch starts the worker normally.
    std::fs::remove_file(there.join("prepare-error")).unwrap();
    sup.relaunch(&p, &t, Relaunch::default()).await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
}

#[tokio::test]
async fn a_failed_local_prepare_fails_the_spawn_without_starting_a_session() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let home = env.dir.path().join("agent-home");
    std::fs::create_dir_all(&home).unwrap();
    // Claude Code's state file is not JSON: `prepare_folder` cannot
    // record the folder as trusted, so the agent would land on its
    // trust prompt. The launch must fail, not start anyway.
    std::fs::write(home.join(".claude.json"), "not json").unwrap();
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "claudeish".into();
    let err = sup.spawn(req).await.unwrap_err().to_string();
    assert!(
        err.contains("could not prepare the worker's harness"),
        "{err}"
    );
    assert!(!err.contains("on its worker host"), "{err}");
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert!(worker.current.is_none());
    assert!(worker.worktree.is_some());
    assert!(pty.list().await.unwrap().is_empty());
    // A later tick does not retry it.
    sup.tick().await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Failed);
    // Once the state file is readable again, a relaunch starts normally.
    std::fs::write(home.join(".claude.json"), "{}").unwrap();
    sup.relaunch(&p, &t, Relaunch::default()).await.unwrap();
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert_eq!(worker.current.unwrap().cause, Cause::Relaunch);
    eventually("the brief after the relaunch", async || {
        let g = sup.task(&p, &t).unwrap().1.current.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
}

#[tokio::test]
async fn a_local_prepare_recovery_with_a_busy_path_is_retried_not_failed() {
    let env = Env::new();
    let mut config = env.config();
    // About the prepare, not the fast-exit guard.
    config.fast_exit_after = std::time::Duration::from_millis(1);
    config.restart_retry_base = std::time::Duration::from_millis(10);
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "claudeish".into();
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    pty.kill(&g.session).await.unwrap();
    // A directory where Claude Code's state file belongs: the prepare
    // cannot write it right now, but that may pass. Recovery must not
    // lose the worker over it.
    let home = env.dir.path().join("agent-home");
    std::fs::remove_file(home.join(".claude.json")).unwrap();
    std::fs::create_dir(home.join(".claude.json")).unwrap();
    sup.tick().await.unwrap();
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    let current = worker.current.as_ref().unwrap();
    assert_eq!(current.id, g.id, "no new generation");
    assert!(current.exited.is_some());
    // Once the path is clear, the next tick recovers it.
    std::fs::remove_dir(home.join(".claude.json")).unwrap();
    eventually("recovered once the path is clear", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.current.unwrap().id != g.id
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.unwrap().cause,
        Cause::Recover
    );
}

#[tokio::test]
async fn a_prepare_that_never_passes_fails_the_task_after_its_tries() {
    let env = Env::new();
    let mut config = env.config();
    // About the prepare, not the fast-exit guard.
    config.fast_exit_after = std::time::Duration::from_millis(1);
    config.restart_retry_base = std::time::Duration::from_millis(10);
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "claudeish".into();
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    pty.kill(&g.session).await.unwrap();
    // A directory where Claude Code's state file belongs, and it stays:
    // the task says it is trying again, then fails with the cause.
    let home = env.dir.path().join("agent-home");
    std::fs::remove_file(home.join(".claude.json")).unwrap();
    std::fs::create_dir(home.join(".claude.json")).unwrap();
    eventually("failed after its tries", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, g.id);
    let events = env.log().read(Seq::ZERO, 1000).await.unwrap();
    let retrying = events
        .iter()
        .filter_map(|ev| ev.decode::<SupervisorEvent>().ok())
        .find_map(|e| match e {
            SupervisorEvent::Warning {
                reason, attempt, ..
            } if attempt.is_some() => Some((reason, attempt)),
            _ => None,
        })
        .expect("a retrying warning");
    assert!(retrying.0.contains("Trying again"), "{:?}", retrying);
    assert!(
        retrying
            .0
            .contains("could not prepare the worker's harness"),
        "{:?}",
        retrying
    );
    assert_eq!(retrying.1, Some(1));
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert_eq!(worker.current.unwrap().id, g.id, "no new generation");
    let failed = env
        .log()
        .read(Seq::ZERO, 1000)
        .await
        .unwrap()
        .iter()
        .filter_map(|ev| ev.decode::<TaskEvent>().ok())
        .find_map(|e| match e {
            TaskEvent::Failed { reason } => Some(reason),
            _ => None,
        })
        .expect("a recorded failure");
    assert!(
        failed.contains("could not prepare the worker's harness"),
        "{failed}"
    );
    assert!(failed.contains("after 5 tries"), "{failed}");
}

#[tokio::test]
async fn a_bob_launch_warning_is_recorded_on_the_task() {
    let env = Env::new();
    let home = env.dir.path().join("agent-home");
    let settings = home.join(".bob/settings/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // No outside-workspace opt-in: Bob will stop to ask before writing
    // its status file. That only loses convenience, so the worker
    // starts — and the warning is on the task, not only in the log.
    std::fs::write(&settings, r#"{"approval":{}}"#).unwrap();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let mut req = env.request("t1");
    req.assignment.harness = "bobish".into();
    let w = sup.spawn(req).await.unwrap();
    let g = w.current.clone().unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    let events = env.log().read(Seq::ZERO, 1000).await.unwrap();
    let warning = events
        .iter()
        .filter_map(|ev| ev.decode::<SupervisorEvent>().ok())
        .find_map(|e| match e {
            SupervisorEvent::Warning {
                generation, reason, ..
            } if generation == g.id => Some(reason),
            _ => None,
        })
        .expect("a recorded launch warning");
    assert!(warning.contains("outside the worktree"), "{warning}");
    assert!(
        warning.contains("add an approval.permissionOptions entry"),
        "{warning}"
    );
}

#[tokio::test]
async fn a_prepare_with_hooks_not_reaching_quarkd_still_launches() {
    let env = Env::new();
    let there = env.dir.path().join("there");
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("prepare-hooks-off"), "").unwrap();
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    assert_eq!(g.cause, Cause::Spawn);
    eventually("the brief", async || {
        std::fs::read_to_string(g.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .any(|l| l == "Fix the parser.")
    })
    .await;
}

#[tokio::test]
async fn a_failed_prepare_on_wake_fails_the_task_once() {
    let env = Env::new();
    let there = env.dir.path().join("there");
    let sup = parking(&env, false).await.with_hosts(Arc::new(HereAsThere {
        root: there.clone(),
        reads: Arc::default(),
    }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    std::fs::write(there.join("prepare-error"), "the host's harness is broken").unwrap();
    // The steer wakes it, and the wake fails the task with the cause.
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    eventually("failed by the wake job", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert_eq!(worker.current.unwrap().id, first.id, "no new generation");
    let events = env.log().read(Seq::ZERO, 1000).await.unwrap();
    let failed = events
        .iter()
        .filter_map(|ev| ev.decode::<TaskEvent>().ok())
        .find_map(|e| match e {
            TaskEvent::Failed { reason } => Some(reason),
            _ => None,
        })
        .expect("a recorded failure");
    assert!(failed.contains("the host's harness is broken"), "{failed}");
    // Further ticks do not retry the wake.
    for _ in 0..3 {
        sup.tick().await.unwrap();
    }
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Failed);
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, first.id);
    // Once the host prepares again, a relaunch starts the worker.
    std::fs::remove_file(there.join("prepare-error")).unwrap();
    sup.relaunch(&p, &t, Relaunch::default()).await.unwrap();
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert_ne!(worker.current.unwrap().id, first.id);
}

#[tokio::test]
async fn an_unreachable_prepare_on_recovery_is_retried_not_failed() {
    let env = Env::new();
    let mut config = env.config();
    config.fast_exit_after = std::time::Duration::from_millis(1);
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    pty.kill(&g.session).await.unwrap();
    std::fs::write(there.join("prepare-unreachable"), "").unwrap();
    sup.tick().await.unwrap();
    // The link dropped during prepare: no session, but the task is
    // not failed — the host may answer again.
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert_eq!(worker.current.as_ref().unwrap().id, g.id);
    assert!(worker.current.as_ref().unwrap().exited.is_some());
    std::fs::remove_file(there.join("prepare-unreachable")).unwrap();
    eventually("recovered once the host answers", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.current.unwrap().id != g.id
    })
    .await;
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    assert_eq!(worker.current.unwrap().cause, Cause::Recover);
}

#[tokio::test]
async fn an_unreachable_prepare_on_wake_is_retried_not_failed() {
    let env = Env::new();
    let there = env.dir.path().join("there");
    let sup = parking(&env, false).await.with_hosts(Arc::new(HereAsThere {
        root: there.clone(),
        reads: Arc::default(),
    }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    std::fs::write(there.join("prepare-unreachable"), "").unwrap();
    // The message is recorded and the wake runs as a background job:
    // its unreachable prepare leaves the task parked for a later try.
    sup.steer(&p, &t, "fix it", None).await.unwrap();
    eventually("still parked after the unreachable prepare", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert!(worker.parked_since().is_some(), "still parked");
    assert_eq!(worker.current.unwrap().id, first.id);
    // Once the host answers, the next steer wakes it.
    std::fs::remove_file(there.join("prepare-unreachable")).unwrap();
    sup.steer(&p, &t, "fix it again", None).await.unwrap();
    unparked(&sup, &p, &t).await;
    let (record, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let woken = worker.current.unwrap();
    assert_ne!(woken.id, first.id);
    assert_eq!(woken.cause, Cause::Wake);
    assert!(woken.exited.is_none());
}

/// Keeps the files `artifact` lines name.
#[derive(Default)]
struct Keeper(std::sync::Mutex<Vec<(String, String)>>);

#[async_trait::async_trait]
impl quark_worker::ArtifactSink for Keeper {
    async fn publish(
        &self,
        _: &ProjectId,
        _: &TaskId,
        _: quark_worker::ArtifactRequest,
    ) -> quark_core::Result<String> {
        unreachable!("only the MCP tool publishes through the sink")
    }

    async fn keep(
        &self,
        _: &ProjectId,
        _: &TaskId,
        _: Option<&quark_core::HostId>,
        worktree: &std::path::Path,
        path: &str,
    ) -> quark_core::Result<()> {
        let text = std::fs::read_to_string(worktree.join(path))
            .map_err(|e| CoreError::Invalid(e.to_string()))?;
        self.0.lock().unwrap().push((path.to_string(), text));
        Ok(())
    }
}

#[tokio::test]
async fn an_artifact_line_keeps_its_file_before_done_gives_the_worktree_back() {
    let env = Env::new();
    // Ignored files do not hold a worktree back.
    std::fs::write(env.repo.join(".git/info/exclude"), "out/\n").unwrap();
    let keeper = Arc::new(Keeper::default());
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_artifacts(keeper.clone());
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let (path, g) = (w.worktree.unwrap().path, w.current.unwrap());
    std::fs::create_dir(path.join("out")).unwrap();
    std::fs::write(path.join("out/plan.md"), "# Plan\n").unwrap();
    std::fs::write(
        g.dir.join("status"),
        "artifact [path=out/plan.md]: The plan\ndone: wrote the plan\n",
    )
    .unwrap();
    // One pass reads both lines and gives the worktree back.
    assert_eq!(sup.tick().await.unwrap().released, 1);
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Done);
    assert!(!path.exists());
    assert_eq!(
        *keeper.0.lock().unwrap(),
        [("out/plan.md".to_string(), "# Plan\n".to_string())]
    );
}

/// A supervisor that parks a waiting worker as soon as its screen settles.
async fn parking(env: &Env, conversations: bool) -> quark_supervisor::Supervisor {
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    // So launches hand the worker its access token.
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    config.restart_retry_base = std::time::Duration::from_millis(50);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    match conversations {
        true => sup.with_conversations(Arc::new(Logged)),
        false => sup,
    }
}

#[tokio::test]
async fn a_worker_waiting_in_review_is_parked_then_woken_by_a_message() {
    let env = Env::new();
    let sup = parking(&env, true).await;
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert!(
        w.current.as_ref().unwrap().exited.is_some(),
        "its session was stopped"
    );

    // Stopped on purpose: never recovered, and nothing wakes it unasked.
    for _ in 0..3 {
        let tick = sup.tick().await.unwrap();
        assert_eq!((tick.recovered, tick.woken), (0, 0));
    }
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());

    // A message wakes it at once, in its conversation, still in review.
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert!(w.parked_since().is_none());
    assert_eq!(w.recoveries, 0);
    let woken = w.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert!(woken.exited.is_none());
    eventually("the woken worker", async || {
        let got = received(&env, "t1", &woken.id);
        got.contains(&"args: --continue".to_string())
            && got
                .iter()
                .any(|l| l.starts_with("You were stopped while you waited"))
            && got.iter().any(|l| l == "- fix the failing check")
    })
    .await;
    assert!(!received(&env, "t1", &woken.id).contains(&"Fix the parser.".to_string()));
}

/// A worker that resumes by session id is parked too: the id is still
/// in the database, so waking it continues the same conversation.
#[tokio::test]
async fn a_session_id_worker_is_parked_then_woken_on_the_same_id() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .1
        .current
        .unwrap()
        .exited
        .is_some());

    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_eq!(woken.agent_session.as_deref(), Some(id.as_str()));
    assert_eq!(woken.model.as_deref(), Some("genesis/glimmer"));
    eventually("the woken worker", async || {
        received(&env, "t1", &woken.id).iter().any(|l| {
            l.starts_with(&format!(
                "args: --model genesis/glimmer --session {id} --prompt=You were stopped while you waited"
            ))
        })
    })
    .await;
}

/// A worker in review that reported `working` after its `done`, then
/// its turn ended, is not parked while a background command of its
/// generation still runs in OpenCode's database. Once the command is
/// gone it still waits for the fleet check's wake; only then is it
/// parked, marked as stopped before reporting done. A `running` row
/// from before the generation does not count.
#[tokio::test]
async fn a_stopped_mid_worker_is_not_parked_while_a_background_command_runs() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    config.background_cache = std::time::Duration::ZERO;
    let db = env.dir.path().join("opencode.db");
    config.opencode_db = Some(db.clone());
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let session = g.agent_session.clone().unwrap();
    known.keep(&session);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("both steers read", async || {
        let got = received(&env, "t1", &g.id);
        got.contains(&"ship it".to_string()) && got.contains(&"resume the review".to_string())
    })
    .await;
    // The turn ended without a new report: stopped in the middle.
    let envelope = quark_core::worker::WorkerEnvelope {
        task: t.clone(),
        generation: g.id.clone(),
        via: quark_core::worker::Transport::Hook,
        message: quark_core::worker::WorkerMessage::Signal {
            signal: "turn_end".into(),
        },
        file: None,
    };
    sup.recorder().receive(envelope).await.unwrap();
    sup.tick().await.unwrap();
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert!(
        w.stopped_mid(),
        "last report working after done, turn ended"
    );
    assert_eq!(w.parked_since(), None);

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let write_jobs = |rows: &[(&str, i64)]| {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch("DROP TABLE IF EXISTS job; CREATE TABLE job (notification_id TEXT PRIMARY KEY, id TEXT, session_id TEXT, child_session_id TEXT, kind TEXT, title TEXT, status TEXT, output TEXT, error TEXT, recovery TEXT, time_created INTEGER, time_updated INTEGER);").unwrap();
        for (id, created) in rows {
            con.execute(
                "INSERT INTO job VALUES (?1, 'j', ?2, NULL, 'shell', 't', 'running', NULL, NULL, NULL, ?3, ?3)",
                rusqlite::params![id, session, created],
            )
            .unwrap();
        }
    };
    // A leftover row from before this generation proves nothing.
    write_jobs(&[("old", 1)]);
    assert_eq!(
        sup.background_state(&p, &t).await,
        quark_supervisor::BackgroundState::None
    );
    // This generation's command still runs: never parked.
    write_jobs(&[("live", now_ms)]);
    for _ in 0..3 {
        assert_eq!(sup.tick().await.unwrap().parked, 0);
    }
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    // The command ends: still not parked until the fleet check woke.
    write_jobs(&[]);
    for _ in 0..3 {
        assert_eq!(sup.tick().await.unwrap().parked, 0);
    }
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    // The fleet check's wake opens the gate.
    sup.record_mid_round_woken(&p, &t, &g.id).await.unwrap();
    eventually("parked after the wake", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    let parked = sup.task(&p, &t).unwrap().1.parked.clone().unwrap();
    assert!(parked.stopped_mid, "parked for stopping, not waiting");
}

/// Ordinary branch: a waiting worker (done, no open round) with a
/// command still running is not parked silently. The fleet-check
/// wake (`mid_round_woken`) plus the limit opens the gate, and the
/// park records the command. `None` and `Unknown` park as before.
#[tokio::test]
async fn ordinary_park_waits_for_a_wake_when_a_background_command_runs() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::from_secs(2));
    config.background_limit = std::time::Duration::from_millis(300);
    config.background_cache = std::time::Duration::ZERO;
    let db = env.dir.path().join("opencode.db");
    config.opencode_db = Some(db.clone());
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let write_jobs = |session: &str, rows: &[(&str, i64)]| {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch("DROP TABLE IF EXISTS job; CREATE TABLE job (notification_id TEXT PRIMARY KEY, id TEXT, session_id TEXT, child_session_id TEXT, kind TEXT, title TEXT, status TEXT, output TEXT, error TEXT, recovery TEXT, time_created INTEGER, time_updated INTEGER);").unwrap();
        for (id, created) in rows {
            con.execute(
                "INSERT INTO job VALUES (?1, 'j', ?2, NULL, 'shell', 'sleep 90', 'running', NULL, NULL, NULL, ?3, ?3)",
                rusqlite::params![id, session, created],
            )
            .unwrap();
        }
    };
    // Running command: not parked, even past the limit, until woken.
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let session = g.agent_session.clone().unwrap();
    known.keep(&session);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    assert!(!sup.task(&p, &t).unwrap().1.round_open());
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // A second row far in the future: the read cannot miss the
    // generation's start time under load.
    write_jobs(&session, &[("live", now_ms), ("live-future", i64::MAX / 2)]);
    eventually("background state Running", async || {
        sup.background_state(&p, &t).await == quark_supervisor::BackgroundState::Running
    })
    .await;
    // Past park_after and the limit: still not parked, because
    // the command runs and nobody has been told yet.
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    assert_eq!(sup.tick().await.unwrap().parked, 0);
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    sup.record_mid_round_woken(&p, &t, &g.id).await.unwrap();
    eventually("parked after the wake", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    let parked = sup.task(&p, &t).unwrap().1.parked.clone().unwrap();
    assert!(!parked.stopped_mid);
    assert_eq!(parked.background_command.as_deref(), Some("sleep 90"));
    // No command: parks as before.
    let (p2, t2) = ids("t2");
    let mut req2 = env.request("t2");
    req2.assignment.harness = "oc".into();
    req2.assignment.effort = None;
    let g2 = sup.spawn(req2).await.unwrap().current.unwrap();
    known.keep(&g2.agent_session.clone().unwrap());
    sup.steer(&p2, &t2, "ship it", None).await.unwrap();
    eventually("t2 in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2).unwrap().0.state == TaskState::InReview
    })
    .await;
    write_jobs("", &[]);
    eventually("t2 parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p2, &t2).unwrap().1.parked_since().is_some()
    })
    .await;
    // Unknown (no readable OpenCode database): parks as before.
    let (p3, t3) = ids("t3");
    let mut req3 = env.request("t3");
    req3.assignment.harness = "oc".into();
    req3.assignment.effort = None;
    let g3 = sup.spawn(req3).await.unwrap().current.unwrap();
    known.keep(&g3.agent_session.clone().unwrap());
    std::fs::remove_file(&db).ok();
    sup.steer(&p3, &t3, "ship it", None).await.unwrap();
    eventually("t3 in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p3, &t3).unwrap().0.state == TaskState::InReview
    })
    .await;
    assert_eq!(
        sup.background_state(&p3, &t3).await,
        quark_supervisor::BackgroundState::Unknown
    );
    eventually("t3 parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p3, &t3).unwrap().1.parked_since().is_some()
    })
    .await;
    let _ = g3;
}

/// The command recorded on a park is redacted: a secret in the
/// job's title never reaches the event or the wake note.
#[tokio::test]
async fn a_parked_background_command_is_redacted() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    config.background_limit = std::time::Duration::ZERO;
    config.background_cache = std::time::Duration::ZERO;
    let db = env.dir.path().join("opencode.db");
    config.opencode_db = Some(db.clone());
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.effort = None;
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let session = g.agent_session.clone().unwrap();
    known.keep(&session);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("both steers read", async || {
        let got = received(&env, "t1", &g.id);
        got.contains(&"ship it".to_string()) && got.contains(&"resume the review".to_string())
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
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch("DROP TABLE IF EXISTS job; CREATE TABLE job (notification_id TEXT PRIMARY KEY, id TEXT, session_id TEXT, child_session_id TEXT, kind TEXT, title TEXT, status TEXT, output TEXT, error TEXT, recovery TEXT, time_created INTEGER, time_updated INTEGER);").unwrap();
    con.execute(
        "INSERT INTO job VALUES ('n1', 'j', ?1, NULL, 'shell', 'run API_KEY=supersecret123 now', 'running', NULL, NULL, NULL, ?2, ?2)",
        rusqlite::params![session, now_ms],
    )
    .unwrap();
    drop(con);
    sup.record_mid_round_woken(&p, &t, &g.id).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    let cmd = sup
        .task(&p, &t)
        .unwrap()
        .1
        .parked
        .clone()
        .unwrap()
        .background_command
        .unwrap();
    assert!(!cmd.contains("supersecret123"), "{cmd}");
    assert!(cmd.contains("[redacted]"), "{cmd}");
    // The wake note the woken worker is sent names the command,
    // redacted the same way.
    assert!(sup.wake_now(&p, &t, None).await.unwrap());
    eventually("woken", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_none()
    })
    .await;
    let woken = sup.task(&p, &t).unwrap().1;
    let brief = std::fs::read_to_string(woken.current.as_ref().unwrap().dir.join("brief.md"))
        .unwrap_or_default();
    assert!(
        brief.contains("A background command was still running when you were stopped"),
        "{brief}"
    );
    assert!(!brief.contains("supersecret123"), "{brief}");
    assert!(brief.contains("[redacted]"), "{brief}");
}

/// On a worker host, a background command the relay reports keeps a
/// stopped-mid worker from parking; an older relay cannot tell, and
/// with no command the fleet wake opens the gate.
#[tokio::test]
async fn a_stopped_mid_worker_on_a_host_waits_for_its_background_command() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::from_secs(2));
    config.background_cache = std::time::Duration::ZERO;
    config.background_limit = std::time::Duration::from_millis(200);
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    req.assignment.effort = None;
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    let session = g.agent_session.clone().unwrap();
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("opencode-sessions"), format!("{session}\n")).unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("both steers read", async || {
        let got: Vec<String> = std::fs::read_to_string(g.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
        got.contains(&"ship it".to_string()) && got.contains(&"resume the review".to_string())
    })
    .await;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g.id.clone(),
            via: quark_core::worker::Transport::Hook,
            message: quark_core::worker::WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.stopped_mid());
    // Older relay: cannot tell, never "nothing runs".
    std::fs::write(there.join("jobs-old"), "").unwrap();
    assert_eq!(
        sup.background_state(&p, &t).await,
        quark_supervisor::BackgroundState::Unknown
    );
    assert_eq!(sup.tick().await.unwrap().parked, 0);
    std::fs::remove_file(there.join("jobs-old")).unwrap();
    // A command is running: not parked, even after the wake gate.
    std::fs::write(there.join("jobs-running"), "").unwrap();
    assert_eq!(
        sup.background_state(&p, &t).await,
        quark_supervisor::BackgroundState::Running
    );
    sup.record_mid_round_woken(&p, &t, &g.id).await.unwrap();
    // Past the limit but not past limit + park_after: still held.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(sup.tick().await.unwrap().parked, 0);
    // No command: once the idle time is over, the gate opens parking.
    std::fs::remove_file(there.join("jobs-running")).unwrap();
    assert_eq!(
        sup.background_state(&p, &t).await,
        quark_supervisor::BackgroundState::None
    );
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(sup.tick().await.unwrap().parked, 1);
    assert!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .parked
            .clone()
            .unwrap()
            .stopped_mid
    );
}

/// A second stop in the same round is woken about again: a report
/// after the first wake closes the gate, so parking waits for a
/// second wake instead of going ahead on the first.
#[tokio::test]
async fn a_second_stop_in_the_same_round_is_not_parked_on_the_first_wake() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    config.background_limit = std::time::Duration::ZERO;
    config.background_cache = std::time::Duration::ZERO;
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(Logged));
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    sup.steer(&p, &t, "resume the review", None).await.unwrap();
    eventually("both steers read", async || {
        let got = received(&env, "t1", &g.id);
        got.contains(&"ship it".to_string()) && got.contains(&"resume the review".to_string())
    })
    .await;
    let signal = |message: quark_core::worker::WorkerMessage| {
        let sup = &sup;
        let t = t.clone();
        let g = g.clone();
        async move {
            sup.recorder()
                .receive(quark_core::worker::WorkerEnvelope {
                    task: t,
                    generation: g.id,
                    via: quark_core::worker::Transport::Hook,
                    message,
                    file: None,
                })
                .await
                .unwrap();
        }
    };
    signal(quark_core::worker::WorkerMessage::Signal {
        signal: "turn_end".into(),
    })
    .await;
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.stopped_mid());
    sup.record_mid_round_woken(&p, &t, &g.id).await.unwrap();
    // Stops again: reports working, turn ends. The first wake no
    // longer covers it.
    signal(quark_core::worker::WorkerMessage::Report {
        pull_requests: Vec::new(),
        state: "working".into(),
        note: "again".into(),
        key: None,
    })
    .await;
    signal(quark_core::worker::WorkerMessage::Signal {
        signal: "turn_end".into(),
    })
    .await;
    sup.tick().await.unwrap();
    assert!(sup.task(&p, &t).unwrap().1.stopped_mid());
    assert_eq!(sup.tick().await.unwrap().parked, 0);
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_none());
    sup.record_mid_round_woken(&p, &t, &g.id).await.unwrap();
    assert_eq!(sup.tick().await.unwrap().parked, 1);
    assert!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .parked
            .clone()
            .unwrap()
            .stopped_mid
    );
}

/// Waking a parked worker whose session check cannot tell waits and
/// asks again, keeping the waiting message undelivered until it wakes
/// on the same id.
#[tokio::test]
async fn a_parked_worker_waits_for_a_cannot_tell_check_then_wakes_on_the_same_id() {
    let env = Env::new();
    let mut config = retry_config(&env, 60_000);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    known.cannot_tell(true);
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    assert_eq!(sup.tick().await.unwrap().woken, 0);
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    known.cannot_tell(false);
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_eq!(woken.agent_session.as_deref(), Some(id.as_str()));
    eventually("the waiting message, once", async || {
        received(&env, "t1", &woken.id)
            .iter()
            .filter(|l| *l == "- fix the failing check")
            .count()
            == 1
    })
    .await;
    assert_eq!(resume_unknown_count(&env).await, 0);
}

/// Waking a parked worker whose session check cannot tell for good
/// starts fresh after the limit and says so once.
#[tokio::test]
async fn a_parked_worker_whose_check_cannot_tell_for_good_wakes_fresh() {
    let env = Env::new();
    let mut config = retry_config(&env, SHORT_WINDOW_MS);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    known.cannot_tell(true);
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    assert_eq!(sup.tick().await.unwrap().woken, 0);
    past_short_window().await;
    for _ in 0..40 {
        if sup.tick().await.unwrap().woken == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    }
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_ne!(woken.agent_session.as_deref(), Some(id.as_str()));
    eventually("the fresh wake", async || {
        let got = received(&env, "t1", &woken.id);
        got.iter()
            .any(|l| l.contains("could not tell whether your previous conversation still exists"))
            && got.iter().any(|l| l == "- fix the failing check")
    })
    .await;
    assert_eq!(resume_unknown_count(&env).await, 1);
}

/// Opening a paused worker's terminal while its session check cannot
/// tell records the opening in the pending check, so ticks carry it
/// through with no further click: readable again resumes the same id,
/// with the "wait for their message" note.
#[tokio::test]
async fn opening_a_paused_worker_while_locked_resumes_when_readable() {
    let env = Env::new();
    let mut config = retry_config(&env, 60_000);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    known.cannot_tell(true);
    assert!(!sup.wake_now(&p, &t, None).await.unwrap());
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .1
        .resume_pending()
        .is_some_and(|p| p.opened));
    // No message waiting and the task in review: the tick still carries it.
    known.cannot_tell(false);
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_eq!(woken.agent_session.as_deref(), Some(id.as_str()));
    eventually("the opened worker", async || {
        received(&env, "t1", &woken.id).iter().any(|l| {
            l.contains("You were stopped while you waited")
                && l.contains("A person opened your terminal: wait for their message")
        })
    })
    .await;
    assert_eq!(resume_unknown_count(&env).await, 0);
}

/// Opening a paused worker while locked for good starts fresh once,
/// after the limit, still with the "wait for their message" note.
#[tokio::test]
async fn opening_a_paused_worker_while_locked_for_good_wakes_fresh_once() {
    let env = Env::new();
    let mut config = retry_config(&env, SHORT_WINDOW_MS);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    known.cannot_tell(true);
    assert!(!sup.wake_now(&p, &t, None).await.unwrap());
    past_short_window().await;
    for _ in 0..40 {
        if sup.tick().await.unwrap().woken == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    }
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_ne!(woken.agent_session.as_deref(), Some(id.as_str()));
    eventually("the fresh opened worker", async || {
        received(&env, "t1", &woken.id)
            .iter()
            .any(|l| l.contains("A person opened your terminal: wait for their message"))
    })
    .await;
    assert_eq!(resume_unknown_count(&env).await, 1);
}

/// A pending check whose last ask is longer ago than the window
/// (quarkd down, scaled here) starts the window again: several asks
/// before fresh, never one stale "cannot tell".
#[tokio::test]
async fn a_stale_pending_check_starts_its_window_again() {
    let env = Env::new();
    let mut config = retry_config(&env, SHORT_WINDOW_MS);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    known.cannot_tell(true);
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    // The wake job asks once, then a tick again: two checks.
    eventually("two checks", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .resume_pending()
            .is_some_and(|p| p.checks >= 2)
    })
    .await;
    // Longer than the window since the last ask: the next tick restarts
    // the window instead of starting fresh.
    past_short_window().await;
    eventually("window restarted", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .resume_pending()
            .is_some_and(|p| p.checks == 1)
    })
    .await;
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    // Several asks over a fresh window, then fresh.
    past_short_window().await;
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_ne!(woken.agent_session.as_deref(), Some(id.as_str()));
    assert_eq!(resume_unknown_count(&env).await, 1);
}

/// A pending check whose message is withdrawn is dropped; a new
/// message later starts a full window again.
#[tokio::test]
async fn a_withdrawn_message_drops_the_pending_check() {
    let env = Env::new();
    let mut config = retry_config(&env, SHORT_WINDOW_MS);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    known.cannot_tell(true);
    let steer_id = sup
        .steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    eventually("pending check recorded", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.resume_pending().is_some()
    })
    .await;
    sup.withdraw(&p, &t, &steer_id).await.unwrap();
    eventually("pending check dropped", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.resume_pending().is_none()
    })
    .await;
    // A new message much later gets a full window again, not the stale one.
    past_short_window().await;
    sup.steer(&p, &t, "try again", None).await.unwrap();
    assert_eq!(sup.tick().await.unwrap().woken, 0);
    // Steer itself asks once, then the tick again: a fresh window, still
    // parked, not fresh. The wake runs as a background job, so the
    // pending check lands when the job asks.
    eventually("pending check recorded again", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.resume_pending().is_some()
    })
    .await;
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    known.cannot_tell(false);
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.agent_session.as_deref(), Some(id.as_str()));
    assert_eq!(resume_unknown_count(&env).await, 0);
}

#[tokio::test]
async fn a_parked_worker_wakes_when_its_decision_is_answered() {
    let env = Env::new();
    let sup = parking(&env, true).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ask now", None).await.unwrap();
    eventually("parked on its decision", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::NeedsDecision && w.parked_since().is_some()
    })
    .await;

    sup.answer(&p, &t, "k1", "left", "user", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    let woken = w.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    eventually("the answer", async || {
        received(&env, "t1", &woken.id)
            .iter()
            .any(|l| l == "- Answer to [k1]: left")
    })
    .await;
}

#[tokio::test]
async fn an_answer_to_a_parked_worker_carries_its_start_id_into_the_wake() {
    let env = Env::new();
    let sup = parking(&env, true).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ask now", None).await.unwrap();
    eventually("parked on its decision", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::NeedsDecision && w.parked_since().is_some()
    })
    .await;

    sup.answer(&p, &t, "k1", "left", "user", Some("start_answer"))
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    let woken = w.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(quark_supervisor::Cause::Wake, Some("start_answer".into())))
    );
    eventually("the answer", async || {
        received(&env, "t1", &woken.id)
            .iter()
            .any(|l| l == "- Answer to [k1]: left")
    })
    .await;
}

#[tokio::test]
async fn a_worker_that_cannot_resume_is_never_parked() {
    let env = Env::new();
    let sup = parking(&env, false).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    for _ in 0..3 {
        assert_eq!(sup.tick().await.unwrap().parked, 0);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w.parked_since().is_none());
    // Same generation, not relaunched; its turn bookkeeping (last_turn_at) moves on.
    let now = w.current.unwrap();
    assert_eq!((now.id, now.session, now.cause), (g.id, g.session, g.cause));
}

#[tokio::test]
async fn a_worker_on_a_worker_host_is_parked_and_resumed_there() {
    let env = Env::new();
    let there = env.dir.path().join("there");
    let sup = parking(&env, false).await.with_hosts(Arc::new(HereAsThere {
        root: there.clone(),
        reads: Arc::default(),
    }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert!(woken.dir.starts_with(&there));
    eventually("resumed there", async || {
        std::fs::read_to_string(woken.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .any(|l| l == "args: --continue")
    })
    .await;
}

/// A session-id worker on a worker host resumes after a crash when the
/// host's OpenCode database still holds its id.
#[tokio::test]
async fn a_session_id_worker_on_a_worker_host_resumes_after_a_crash() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = ses_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().unwrap();
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("opencode-sessions"), format!("{id}\n")).unwrap();
    pty.kill(&first.session).await.unwrap();
    eventually("recovered", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.current.unwrap().id != first.id
    })
    .await;
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
    eventually("resumed there", async || {
        std::fs::read_to_string(new.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .any(|l| l.starts_with(&format!(
                "args: --model genesis/glimmer --session {id} --prompt=Your previous session ended. This is the same conversation, resumed"
            )))
    })
    .await;
}

/// Without proof the id is still there — gone, or an older relay — a
/// session-id worker on a worker host starts a new conversation under a
/// new id at once, never the old one. "Cannot tell" (a locked database,
/// a link lost mid-check) is retried first; see the tests below.
#[tokio::test]
async fn a_session_id_worker_on_a_worker_host_starts_fresh_without_proof() {
    for marker in ["opencode-sessions", "session-old"] {
        let env = Env::new();
        let pty = Arc::new(PtySupervisor::new());
        let there = env.dir.path().join("there");
        let sup = env
            .supervisor(pty.clone())
            .await
            .with_hosts(Arc::new(HereAsThere {
                root: there.clone(),
                reads: Arc::default(),
            }));
        let (p, t) = ids("t1");
        let mut req = ses_request(&env, "t1");
        req.assignment.host = Some(quark_core::HostId::from("m1"));
        let first = sup.spawn(req).await.unwrap().current.unwrap();
        let id = first.agent_session.clone().unwrap();
        std::fs::create_dir_all(&there).unwrap();
        // `opencode-sessions` holds some other id, not this one's.
        std::fs::write(there.join(marker), "ses_other\n").unwrap();
        pty.kill(&first.session).await.unwrap();
        eventually("recovered", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().1.current.unwrap().id != first.id
        })
        .await;
        let new = sup.task(&p, &t).unwrap().1.current.unwrap();
        assert_eq!(new.cause, Cause::Recover, "{marker}");
        let new_id = new.agent_session.clone().unwrap();
        assert_ne!(new_id, id, "{marker}");
        assert!(new_id.starts_with("ses_"), "{marker}");
        eventually("a new conversation there", async || {
            std::fs::read_to_string(new.dir.join("received"))
                .unwrap_or_default()
                .lines()
                .any(|l| l.contains(&format!("--session {new_id}")))
        })
        .await;
    }
}

/// On a worker host, a "cannot tell" that clears resumes the same id.
#[tokio::test]
async fn a_session_id_worker_on_a_worker_host_waits_for_a_cannot_tell_check() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor_with(pty.clone(), retry_config(&env, 60_000))
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = ses_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().unwrap();
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("session-unknown"), "").unwrap();
    pty.kill(&first.session).await.unwrap();
    assert_eq!(sup.tick().await.unwrap().recovered, 0);
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, first.id);
    std::fs::remove_file(there.join("session-unknown")).unwrap();
    std::fs::write(there.join("opencode-sessions"), format!("{id}\n")).unwrap();
    new_generation(&sup, &p, &t, &first.id).await;
    let new = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
    assert_eq!(resume_unknown_count(&env).await, 0);
}

/// On a worker host, a "cannot tell" that does not clear — a locked
/// database or a link lost mid-check — starts fresh after the limit
/// and says so once.
#[tokio::test]
async fn a_session_id_worker_on_a_worker_host_starts_fresh_after_a_cannot_tell_window() {
    for marker in ["session-unknown", "session-lost"] {
        let env = Env::new();
        let pty = Arc::new(PtySupervisor::new());
        let there = env.dir.path().join("there");
        let sup = env
            .supervisor_with(pty.clone(), retry_config(&env, SHORT_WINDOW_MS))
            .await
            .with_hosts(Arc::new(HereAsThere {
                root: there.clone(),
                reads: Arc::default(),
            }));
        let (p, t) = ids("t1");
        let mut req = ses_request(&env, "t1");
        req.assignment.host = Some(quark_core::HostId::from("m1"));
        let first = sup.spawn(req).await.unwrap().current.unwrap();
        let id = first.agent_session.clone().unwrap();
        std::fs::create_dir_all(&there).unwrap();
        std::fs::write(there.join(marker), "").unwrap();
        pty.kill(&first.session).await.unwrap();
        assert_eq!(sup.tick().await.unwrap().recovered, 0, "{marker}");
        past_short_window().await;
        for _ in 0..40 {
            if sup.tick().await.unwrap().recovered == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        }
        let new = sup.task(&p, &t).unwrap().1.current.unwrap();
        assert_ne!(new.agent_session.as_deref(), Some(id.as_str()), "{marker}");
        eventually("the fresh worker", async || {
            std::fs::read_to_string(new.dir.join("received"))
                .unwrap_or_default()
                .contains("could not tell whether your previous conversation still exists")
        })
        .await;
        assert_eq!(resume_unknown_count(&env).await, 1, "{marker}");
    }
}

/// A session-id worker on a worker host is parked only when the host
/// proves its id is still there, and wakes on the same id.
#[tokio::test]
async fn a_session_id_worker_on_a_worker_host_is_parked_when_proven() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = ses_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().unwrap();
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("opencode-sessions"), format!("{id}\n")).unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_eq!(woken.agent_session.as_deref(), Some(id.as_str()));
    eventually("woken on the same id", async || {
        std::fs::read_to_string(woken.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .any(|l| l.starts_with(&format!(
                "args: --model genesis/glimmer --session {id} --prompt=You were stopped while you waited"
            )))
    })
    .await;
}

/// Without proof, a session-id worker on a worker host is never parked:
/// it would wake without its conversation.
#[tokio::test]
async fn a_session_id_worker_on_a_worker_host_is_not_parked_without_proof() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = ses_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("session-unknown"), "").unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    for _ in 0..3 {
        assert_eq!(sup.tick().await.unwrap().parked, 0);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w.parked_since().is_none());
    assert_eq!(w.current.unwrap().id, g.id);
}

/// Waking a parked worker on a worker host whose check cannot tell
/// waits and asks again, then wakes on the same id.
#[tokio::test]
async fn a_parked_worker_on_a_worker_host_waits_for_a_cannot_tell_check() {
    let env = Env::new();
    let mut config = retry_config(&env, 60_000);
    config.park_after = Some(std::time::Duration::ZERO);
    let there = env.dir.path().join("there");
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = ses_request(&env, "t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().unwrap();
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("opencode-sessions"), format!("{id}\n")).unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    std::fs::write(there.join("session-unknown"), "").unwrap();
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    assert_eq!(sup.tick().await.unwrap().woken, 0);
    assert!(sup.task(&p, &t).unwrap().1.parked_since().is_some());
    std::fs::remove_file(there.join("session-unknown")).unwrap();
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    assert_eq!(woken.agent_session.as_deref(), Some(id.as_str()));
    assert_eq!(resume_unknown_count(&env).await, 0);
}

#[tokio::test]
async fn a_parked_worker_whose_host_lost_its_worktree_wakes_in_it_restored() {
    let env = Env::new();
    let there = env.dir.path().join("there");
    let sup = parking(&env, false).await.with_hosts(Arc::new(HereAsThere {
        root: there.clone(),
        reads: Arc::default(),
    }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let wt = sup.spawn(req).await.unwrap().worktree.unwrap().path;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // The host is replaced while the worker is parked: its clone is gone.
    std::fs::remove_dir_all(&wt).unwrap();
    std::fs::write(there.join("conversations-lost"), "").unwrap();
    sup.steer(&p, &t, "fix the conflict", None).await.unwrap();
    unparked(&sup, &p, &t).await;
    assert!(
        wt.is_dir(),
        "the worktree is taken again before the worker starts"
    );
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    eventually("woken in its worktree", async || {
        let got = std::fs::read_to_string(woken.dir.join("received")).unwrap_or_default();
        got.lines().any(|l| l == "- fix the conflict")
            && got.lines().any(|l| l == "args: --continue")
    })
    .await;
    for _ in 0..3 {
        sup.tick().await.unwrap();
    }
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert!(
        w.current.as_ref().unwrap().exited.is_none(),
        "still running"
    );
}

#[tokio::test]
async fn losing_its_host_again_and_again_does_not_fail_a_worker() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let lost = env.dir.path().join("there/conversations-lost");
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: env.dir.path().join("there"),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let wt = sup.spawn(req).await.unwrap().worktree.unwrap().path;
    // More often than a worker that ends by itself is started again.
    for n in 1..=4 {
        let g = sup.task(&p, &t).unwrap().1.current.unwrap();
        pty.kill(&g.session).await.unwrap();
        std::fs::remove_dir_all(&wt).unwrap();
        std::fs::write(&lost, "").unwrap();
        std::fs::write(lost.with_file_name("asleep"), "").unwrap();
        eventually("relaunched", async || {
            sup.tick().await.unwrap();
            let cur = sup.task(&p, &t).unwrap().1.current.unwrap();
            // Wait for the brief to be typed, not just the launch to
            // be recorded: the background job types it after Launched.
            cur.id != g.id
                && std::fs::read_to_string(cur.dir.join("received"))
                    .unwrap_or_default()
                    .lines()
                    .any(|l| l.starts_with("Your previous session ended"))
        })
        .await;
        let (record, w) = sup.task(&p, &t).unwrap();
        assert_eq!(record.state, TaskState::Running);
        assert_eq!((w.host_losses, w.recoveries), (n, 0));
        assert!(wt.is_dir(), "its worktree is taken again");
        assert!(!lost.exists(), "its conversation is put back");
        let g = w.current.unwrap();
        eventually("resumed", async || {
            std::fs::read_to_string(g.dir.join("received"))
                .unwrap_or_default()
                .lines()
                .any(|l| l == "args: --continue")
        })
        .await;
    }
}

#[tokio::test]
async fn a_worker_in_review_lost_with_its_host_is_woken_by_a_message() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: env.dir.path().join("there"),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    pty.kill(&first.session).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    sup.steer(&p, &t, "fix the conflict", None).await.unwrap();
    unparked(&sup, &p, &t).await;
    let woken = sup.task(&p, &t).unwrap().1.current.unwrap();
    assert_ne!(woken.id, first.id);
    assert_eq!(woken.cause, Cause::Wake);
}

#[tokio::test]
async fn opening_a_parked_workers_terminal_wakes_it_to_wait() {
    let env = Env::new();
    let sup = parking(&env, true).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    // Not parked: nothing to wake.
    assert!(!sup.wake_now(&p, &t, None).await.unwrap());
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    assert!(sup.wake_now(&p, &t, None).await.unwrap());
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let woken = w.current.unwrap();
    eventually("told to wait", async || {
        received(&env, "t1", &woken.id)
            .iter()
            .any(|l| l.contains("A person opened your terminal: wait for their message"))
    })
    .await;
}

/// A forge slow enough that the task is cancelled while it is asked.
#[derive(Default)]
struct CancelsMeanwhile(std::sync::OnceLock<std::sync::Weak<quark_supervisor::Supervisor>>);

#[async_trait::async_trait]
impl quark_supervisor::PullRequestLookup for CancelsMeanwhile {
    async fn claimed(
        &self,
        _: &quark_supervisor::TaskWork,
        _: &str,
    ) -> quark_core::Result<quark_supervisor::Claimed> {
        let (p, t) = ids("t1");
        let sup = self.0.get().unwrap().upgrade().unwrap();
        sup.cancel(&p, &t).await?;
        Ok(quark_supervisor::Claimed::Missing)
    }

    async fn by_branch(&self, _: &quark_supervisor::TaskWork) -> quark_core::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn a_task_cancelled_while_its_pull_request_is_looked_up_stays_cancelled() {
    let env = Env::new();
    let origin = "https://github.com/o/r";
    git(&env.repo, &["remote", "add", "origin", origin]);
    let lookup = Arc::new(CancelsMeanwhile::default());
    let sup = Arc::new(
        env.supervisor(Arc::new(PtySupervisor::new()))
            .await
            .with_pull_request_lookup(lookup.clone()),
    );
    lookup.0.set(Arc::downgrade(&sup)).unwrap();
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    std::fs::write(g.dir.join("status"), "done: PR #100\n").unwrap();
    sup.tick().await.unwrap();
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Cancelled);
}

/// A worker host that is out of reach until it is woken, if it ever is, and
/// its sessions as a backend that serves several hosts reports them: listed
/// as last seen, and [`SessionBackend::unknown`].
struct Sleepy {
    there: HereAsThere,
    pty: Arc<PtySupervisor>,
    up: std::sync::atomic::AtomicBool,
    wakes: std::sync::atomic::AtomicBool,
}

impl Sleepy {
    fn is_up(&self) -> bool {
        self.up.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn set(&self, up: bool, wakes: bool) {
        self.up.store(up, std::sync::atomic::Ordering::SeqCst);
        self.wakes.store(wakes, std::sync::atomic::Ordering::SeqCst);
    }

    fn reach(&self) -> quark_core::Result<&PtySupervisor> {
        match self.is_up() {
            true => Ok(&self.pty),
            false => Err(CoreError::Backend("worker host m1 is not connected".into())),
        }
    }
}

#[async_trait::async_trait]
impl quark_supervisor::WorkerHosts for Sleepy {
    fn wake(&self, _: &quark_core::HostId) {
        if self.wakes.load(std::sync::atomic::Ordering::SeqCst) {
            self.up.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn connected(&self, host: &quark_core::HostId) -> Option<Arc<dyn quark_supervisor::HostPlace>> {
        self.is_up().then(|| self.there.connected(host)).flatten()
    }

    async fn ready(
        &self,
        host: &quark_core::HostId,
    ) -> quark_core::Result<Arc<dyn quark_supervisor::HostPlace>> {
        self.wake(host);
        self.reach()?;
        self.there.ready(host).await
    }
}

#[async_trait::async_trait]
impl SessionBackend for Sleepy {
    fn name(&self) -> &'static str {
        self.pty.name()
    }

    async fn create(
        &self,
        spec: &SessionSpec,
    ) -> quark_core::Result<quark_core::session::SessionInfo> {
        self.reach()?.create(spec).await
    }

    async fn attach(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<Box<dyn quark_core::session::OutputStream>> {
        self.reach()?.attach(id).await
    }

    async fn input(
        &self,
        id: &quark_core::session::SessionId,
        bytes: &[u8],
    ) -> quark_core::Result<()> {
        self.reach()?.input(id, bytes).await
    }

    async fn resize(
        &self,
        id: &quark_core::session::SessionId,
        size: quark_core::session::TermSize,
    ) -> quark_core::Result<()> {
        self.reach()?.resize(id, size).await
    }

    async fn snapshot(
        &self,
        id: &quark_core::session::SessionId,
    ) -> quark_core::Result<quark_core::session::Snapshot> {
        self.reach()?.snapshot(id).await
    }

    async fn kill(&self, id: &quark_core::session::SessionId) -> quark_core::Result<()> {
        self.reach()?.kill(id).await
    }

    fn unknown(&self, _: &quark_core::session::SessionId) -> bool {
        !self.is_up()
    }

    async fn list(&self) -> quark_core::Result<Vec<quark_core::session::SessionInfo>> {
        self.pty.list().await
    }
}

/// A supervisor with worker t1 on host m1, which has just gone to sleep.
async fn asleep(env: &Env) -> (quark_supervisor::Supervisor, Arc<Sleepy>) {
    let host = Arc::new(Sleepy {
        there: HereAsThere {
            root: env.dir.path().join("there"),
            reads: Arc::default(),
        },
        pty: Arc::new(PtySupervisor::new()),
        up: true.into(),
        wakes: true.into(),
    });
    let sup = env.supervisor(host.clone()).await.with_hosts(host.clone());
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    sup.spawn(req).await.unwrap();
    host.set(false, false);
    (sup, host)
}

#[tokio::test]
async fn a_worker_on_a_sleeping_host_is_cancelled_at_once_and_stopped_when_it_wakes() {
    let env = Env::new();
    let (sup, host) = asleep(&env).await;
    let (p, t) = ids("t1");
    sup.cancel(&p, &t).await.unwrap();
    // Again, as a person would who still sees it.
    sup.cancel(&p, &t).await.unwrap();
    sup.tick().await.unwrap();
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Cancelled);
    assert!(
        w.current.as_ref().unwrap().exited.is_none(),
        "not stopped yet"
    );

    host.set(true, true);
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert!(w.current.as_ref().unwrap().exited.is_some());
    assert!(w.worktree.unwrap().path.exists(), "its worktree is kept");
    assert!(host.pty.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn clearing_a_worker_on_a_sleeping_host_wakes_it_and_checks_its_work() {
    let env = Env::new();
    let (sup, host) = asleep(&env).await;
    let (p, t) = ids("t1");
    let wt = sup.task(&p, &t).unwrap().1.worktree.unwrap().path;
    std::fs::write(wt.join("unsaved.txt"), "work").unwrap();
    sup.cancel(&p, &t).await.unwrap();

    // It does not wake: nothing is given back unchecked.
    assert!(matches!(
        sup.teardown(&p, &t).await,
        Err(CoreError::Unreachable(_))
    ));
    assert!(!sup.task(&p, &t).unwrap().1.is_released());

    // It wakes: the work there keeps the worktree.
    host.set(false, true);
    assert!(matches!(
        sup.teardown(&p, &t).await.unwrap(),
        ReturnOutcome::Kept { work } if work.uncommitted
    ));
    assert!(wt.join("unsaved.txt").exists());

    // Asleep again, with the work saved elsewhere: given back.
    std::fs::remove_file(wt.join("unsaved.txt")).unwrap();
    host.set(false, true);
    assert_eq!(sup.teardown(&p, &t).await.unwrap(), ReturnOutcome::Returned);
    assert!(!wt.exists());
}

#[tokio::test]
async fn discarding_a_worker_on_a_host_that_never_wakes_lets_go_of_it() {
    let env = Env::new();
    let (sup, host) = asleep(&env).await;
    let (p, t) = ids("t1");
    sup.cancel(&p, &t).await.unwrap();
    assert_eq!(
        sup.discard_teardown(&p, &t).await.unwrap(),
        ReturnOutcome::Returned
    );
    assert!(sup.task(&p, &t).unwrap().1.is_released());
    // Back after all: the agent left there is stopped.
    host.set(true, true);
    sup.tick().await.unwrap();
    assert!(host.pty.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_message_wakes_the_sleeping_host_of_its_worker() {
    let env = Env::new();
    let (sup, host) = asleep(&env).await;
    let (p, t) = ids("t1");
    let _ = sup.steer(&p, &t, "carry on", None).await;
    host.set(false, true);
    // The wake runs as a background job: the host comes up when
    // the job (or the pass) reaches it, not on one tick.
    eventually("the message woke it", async || {
        sup.tick().await.unwrap();
        host.is_up()
    })
    .await;
    eventually("the message delivered", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.undelivered().next().is_none()
    })
    .await;
}

/// Finish `task` with `trigger` (a `finish*` or `none*` line), then end its
/// session, leaving the task done with the generation exited.
async fn finish_and_end(
    _env: &Env,
    sup: &quark_supervisor::Supervisor,
    pty: &PtySupervisor,
    task: &str,
    trigger: &str,
) {
    let (p, t) = ids(task);
    sup.steer(&p, &t, trigger, None).await.unwrap();
    eventually("done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Done
    })
    .await;
    let g = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    let _ = pty.kill(&g.session).await;
    eventually("exited", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .unwrap()
            .exited
            .is_some()
    })
    .await;
}

#[tokio::test]
async fn a_message_to_a_finished_worker_restarts_it_resumed() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "none meant", None).await.unwrap();
    // The first supervisor is dropped so the restart runs with a
    // conversation probe that finds one.
    drop(sup);
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_conversations(Arc::new(Logged));
    finish_and_end(&env, &sup, &pty, "t1", "none meant again").await;
    let before = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    sup.steer(&p, &t, "one more thing", None).await.unwrap();
    let (_, worker) = sup.task(&p, &t).unwrap();
    let new = worker.current.clone().unwrap();
    assert_ne!(new.id, before.id);
    assert_eq!(new.cause, Cause::Relaunch);
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
    eventually("the resumed worker", async || {
        let got = received(&env, "t1", &new.id);
        got.contains(&"args: --continue".to_string()) && got.iter().any(|l| l == "- one more thing")
    })
    .await;
}

#[tokio::test]
async fn a_message_to_a_finished_worker_starts_fresh_without_a_conversation() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    finish_and_end(&env, &sup, &pty, "t1", "none meant").await;
    let before = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    sup.steer(&p, &t, "start again", None).await.unwrap();
    let (_, worker) = sup.task(&p, &t).unwrap();
    let new = worker.current.clone().unwrap();
    assert_ne!(new.id, before.id);
    eventually("the fresh worker", async || {
        let got = received(&env, "t1", &new.id);
        got.iter().any(|l| l.contains("same worktree"))
            && got.iter().any(|l| l == "Fix the parser.")
            && got.iter().any(|l| l == "- start again")
    })
    .await;
}

#[tokio::test]
async fn a_message_to_a_finished_worker_whose_worktree_is_gone_is_refused() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    // No commit: the worktree lands and is given back on the next tick.
    finish_and_end(&env, &sup, &pty, "t1", "finish it").await;
    let before = sup.task(&p, &t).unwrap().1.steers.len();
    let err = sup.steer(&p, &t, "one more thing", None).await.unwrap_err();
    assert!(
        matches!(err, CoreError::Refused(ref m) if m.contains("worktree")),
        "{err}"
    );
    assert_eq!(sup.task(&p, &t).unwrap().1.steers.len(), before);
}

#[tokio::test]
async fn a_message_to_a_finished_worker_at_the_worker_limit_is_refused() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.max_workers = Some(1);
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    finish_and_end(&env, &sup, &pty, "t1", "none meant").await;
    sup.spawn(env.request("t2")).await.unwrap();
    let err = sup.steer(&p, &t, "one more thing", None).await.unwrap_err();
    assert!(
        matches!(err, CoreError::Refused(ref m) if m.contains("no room")),
        "{err}"
    );
}

#[tokio::test]
async fn relaunch_restarts_a_finished_task() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    finish_and_end(&env, &sup, &pty, "t1", "none meant").await;
    let before = sup.task(&p, &t).unwrap().1.current.clone().unwrap();
    let new = sup
        .relaunch(&p, &t, quark_supervisor::Relaunch::default())
        .await
        .unwrap();
    assert_ne!(new.id, before.id);
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
}

#[tokio::test]
async fn done_with_unpushed_commits_is_asked_to_push_once_then_fails() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "finish it", None).await.unwrap();
    eventually("asked to push", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.contains("on no remote"))
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
    sup.steer(&p, &t, "finish it again", None).await.unwrap();
    eventually("failed plainly", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
    let (record, _) = sup.task(&p, &t).unwrap();
    assert_eq!(
        record.state,
        TaskState::Failed,
        "a task that stays unpushed is not marked done"
    );
}

/// A supervisor with one worker host, `m1`, rooted at `there`.
async fn host_supervisor(
    env: &Env,
    pty: &Arc<PtySupervisor>,
    there: std::path::PathBuf,
) -> Supervisor {
    env.supervisor(pty.clone())
        .await
        .with_hosts(Arc::new(HereAsThere {
            root: there,
            reads: Arc::default(),
        }))
}

fn host_request(env: &Env, task: &str) -> quark_supervisor::SpawnRequest {
    let mut req = env.request(task);
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    req
}

#[tokio::test]
async fn done_on_a_worker_host_with_unpushed_commits_is_asked_then_fails() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = host_supervisor(&env, &pty, there).await;
    let (p, t) = ids("t1");
    let g = sup
        .spawn(host_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "finish it", None).await.unwrap();
    eventually("asked to push", async || {
        sup.tick().await.unwrap();
        std::fs::read_to_string(g.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
            .iter()
            .any(|l| l.contains("on no remote"))
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Running);
    sup.steer(&p, &t, "finish it again", None).await.unwrap();
    eventually("failed plainly", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Failed
    })
    .await;
}

#[tokio::test]
async fn done_on_a_worker_host_finishes_once_the_commit_is_pushed() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = host_supervisor(&env, &pty, there).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(host_request(&env, "t1")).await.unwrap();
    let wt = w.worktree.clone().unwrap();
    let g = w.current.clone().unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "finish it", None).await.unwrap();
    eventually("asked to push", async || {
        sup.tick().await.unwrap();
        std::fs::read_to_string(g.dir.join("received"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
            .iter()
            .any(|l| l.contains("on no remote"))
    })
    .await;
    // The worker pushes: a bare remote, then the branch with upstream.
    let bare = env.dir.path().join("remote.git");
    git(
        env.dir.path(),
        &["init", "-q", "--bare", bare.to_str().unwrap()],
    );
    git(
        &env.repo,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git(&env.repo, &["push", "-q", "origin", "main"]);
    git(&wt.path, &["push", "-q", "-u", "origin", "quark/t1"]);
    sup.steer(&p, &t, "finish it again", None).await.unwrap();
    eventually("done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Done
    })
    .await;
}

#[tokio::test]
async fn done_on_a_worker_host_finishes_when_the_check_cannot_be_made() {
    for marker in [
        "unpushed-old",
        "unpushed-lost",
        "unpushed-timeout",
        "unpushed-unknown",
    ] {
        let env = Env::new();
        let pty = Arc::new(PtySupervisor::new());
        let there = env.dir.path().join("there");
        std::fs::create_dir_all(&there).unwrap();
        std::fs::write(there.join(marker), "").unwrap();
        let sup = host_supervisor(&env, &pty, there).await;
        let (p, t) = ids("t1");
        sup.spawn(host_request(&env, "t1")).await.unwrap();
        sup.steer(&p, &t, "commit it", None).await.unwrap();
        sup.steer(&p, &t, "finish it", None).await.unwrap();
        eventually("done despite the unmade check", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().0.state == TaskState::Done
        })
        .await;
        // The done report says the check was not made, once.
        let said = env
            .log()
            .read(quark_core::Seq::ZERO, 1000)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|e| e.decode::<quark_core::worker::WorkerEnvelope>().ok())
            .filter(|e| {
                matches!(&e.message, quark_core::worker::WorkerMessage::Report { note, .. }
                    if note.contains("could not check for unpushed commits"))
            })
            .count();
        assert_eq!(said, 1, "marker {marker}");
    }
}

#[tokio::test]
async fn local_work_on_a_worker_host_asks_the_host_and_errors_when_it_cannot() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = host_supervisor(&env, &pty, there.clone()).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(host_request(&env, "t1")).await.unwrap();
    let wt = w.worktree.clone().unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    eventually("a commit", async || {
        sup.tick().await.unwrap();
        git(&wt.path, &["rev-list", "--count", "main..HEAD"]).trim() == "1"
    })
    .await;
    let (_, worker) = sup.task(&p, &t).unwrap();
    let head = git(&env.repo, &["rev-parse", "main"]).trim().to_string();
    let work = sup
        .local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(work.commits, vec!["x".to_string()], "{work:?}");
    // Connected but unaskable is None, never the kept answer: the
    // worker may have committed since it was asked.
    std::fs::write(there.join("localwork-old"), "").unwrap();
    assert_eq!(
        sup.local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    std::fs::remove_file(there.join("localwork-old")).unwrap();
    std::fs::write(there.join("localwork-lost"), "").unwrap();
    assert_eq!(
        sup.local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    std::fs::remove_file(there.join("localwork-lost")).unwrap();
    // Asleep, a kept answer with commits still holds; another head
    // has none.
    std::fs::write(there.join("asleep"), "").unwrap();
    let work = sup
        .local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(work.commits, vec!["x".to_string()]);
    let other = git(&wt.path, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(
        sup.local_work_on_host(
            &worker,
            &other,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    // A kept clean answer asked while the worker was still running
    // is not trusted while asleep: it may have committed since.
    std::fs::remove_file(there.join("asleep")).unwrap();
    let clean = sup
        .local_work_on_host(
            &worker,
            &other,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(clean.commits.is_empty(), "{clean:?}");
    std::fs::write(there.join("asleep"), "").unwrap();
    assert_eq!(
        sup.local_work_on_host(
            &worker,
            &other,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    // In review, the turn is over: a clean answer asked then is
    // trusted while asleep.
    std::fs::remove_file(there.join("asleep")).unwrap();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let (_, worker) = sup.task(&p, &t).unwrap();
    let clean = sup
        .local_work_on_host(
            &worker,
            &other,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(clean.commits.is_empty(), "{clean:?}");
    std::fs::write(there.join("asleep"), "").unwrap();
    let clean = sup
        .local_work_on_host(
            &worker,
            &other,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(clean.commits.is_empty(), "{clean:?}");
    // A steer drops kept answers.
    std::fs::remove_file(there.join("asleep")).unwrap();
    sup.steer(&p, &t, "check again", None).await.unwrap();
    std::fs::write(there.join("asleep"), "").unwrap();
    assert_eq!(
        sup.local_work_on_host(
            &worker,
            &other,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
}

#[tokio::test]
async fn warm_asks_only_after_the_turn_and_trusts_it_while_asleep() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = host_supervisor(&env, &pty, there.clone()).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(host_request(&env, "t1")).await.unwrap();
    let wt = w.worktree.clone().unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    eventually("a commit", async || {
        sup.tick().await.unwrap();
        git(&wt.path, &["rev-list", "--count", "main..HEAD"]).trim() == "1"
    })
    .await;
    let head = git(&wt.path, &["rev-parse", "HEAD"]).trim().to_string();
    // During the turn (still Running): no ask, nothing kept.
    let (_, worker) = sup.task(&p, &t).unwrap();
    assert_eq!(
        sup.warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    // Push, so the done check sees nothing unpushed.
    let bare = env.dir.path().join("remote.git");
    git(
        env.dir.path(),
        &["init", "-q", "--bare", bare.to_str().unwrap()],
    );
    git(
        &env.repo,
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git(&env.repo, &["push", "-q", "origin", "main"]);
    git(&wt.path, &["push", "-q", "-u", "origin", "quark/t1"]);
    // Done: the turn is over, so the refresh asks and keeps a
    // trusted clean answer for this head.
    sup.steer(&p, &t, "finish it", None).await.unwrap();
    eventually("done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Done
    })
    .await;
    let (_, worker) = sup.task(&p, &t).unwrap();
    let work = sup
        .warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(work.commits.is_empty(), "{work:?}");
    // Asleep: the trusted answer still stands.
    std::fs::write(there.join("asleep"), "").unwrap();
    let work = sup
        .local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(work.commits.is_empty(), "{work:?}");
    // A second refresh while asleep asks nothing and keeps it.
    assert_eq!(
        sup.warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    let work = sup
        .local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(work.commits.is_empty(), "{work:?}");
}

#[tokio::test]
async fn a_steer_drops_the_answer_and_the_refresh_asks_again() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    let sup = host_supervisor(&env, &pty, there.clone()).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(host_request(&env, "t1")).await.unwrap();
    let wt = w.worktree.clone().unwrap();
    let head = git(&wt.path, &["rev-parse", "HEAD"]).trim().to_string();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let (_, worker) = sup.task(&p, &t).unwrap();
    assert!(sup
        .warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap()
        .is_some());
    // A steer drops the kept answer: asleep, nothing is trusted.
    sup.steer(&p, &t, "check again", None).await.unwrap();
    std::fs::write(there.join("asleep"), "").unwrap();
    assert_eq!(
        sup.local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    // Awake and the turn ended: the refresh asks again. End the
    // turn with a `ship` report, not `/exit`: an exit starts a
    // recovery that relaunches the task in the background, and
    // warming against the exited generation races that launch,
    // which drops kept answers and makes the ask store an
    // untrusted one (the turn is over before the ask and not
    // over after it). A Done report ends the turn in place, so
    // the ask stores a trusted answer.
    std::fs::remove_file(there.join("asleep")).unwrap();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("the turn ended", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview
            && w.current.as_ref().is_some_and(|g| !g.in_turn)
            && w.steers.last().is_some_and(|s| s.answered_at.is_some())
    })
    .await;
    let (_, worker) = sup.task(&p, &t).unwrap();
    assert!(sup
        .warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap()
        .is_some());
    std::fs::write(there.join("asleep"), "").unwrap();
    let work = sup
        .local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(work.commits.is_empty(), "{work:?}");
}

#[tokio::test]
async fn a_host_that_never_answers_is_not_asked_ahead_again_for_a_while() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("localwork-lost"), "").unwrap();
    let sup = env
        .supervisor(pty.clone())
        .await
        .warm_backoff_after(std::time::Duration::from_millis(200))
        .with_hosts(Arc::new(HereAsThere {
            root: there.clone(),
            reads: Arc::default(),
        }));
    let (p, t) = ids("t1");
    let w = sup.spawn(host_request(&env, "t1")).await.unwrap();
    let wt = w.worktree.clone().unwrap();
    let head = git(&wt.path, &["rev-parse", "HEAD"]).trim().to_string();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let (_, worker) = sup.task(&p, &t).unwrap();
    // Asked ahead once, and the host gave no answer.
    assert_eq!(
        sup.warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    // The host answers now, but the backoff holds the next ask
    // ahead, so the next pass does not wait for it.
    std::fs::remove_file(there.join("localwork-lost")).unwrap();
    assert_eq!(
        sup.warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
    // The merge check itself still asks.
    let work = sup
        .local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(work.commits.is_empty(), "{work:?}");
    // After the backoff, asking ahead works again.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(sup
        .warm_host_local_work(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn a_steer_during_the_ask_is_not_stored_as_trusted() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let there = env.dir.path().join("there");
    std::fs::create_dir_all(&there).unwrap();
    std::fs::write(there.join("localwork-slow"), "").unwrap();
    let sup = host_supervisor(&env, &pty, there.clone()).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(host_request(&env, "t1")).await.unwrap();
    let wt = w.worktree.clone().unwrap();
    let head = git(&wt.path, &["rev-parse", "HEAD"]).trim().to_string();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let (_, worker) = sup.task(&p, &t).unwrap();
    // The ask takes 300 ms on the slow host; steer inside it.
    let query = quark_worktree::checks::LocalWorkQuery::default();
    let warm = sup.warm_host_local_work(&worker, &head, &query);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    sup.steer(&p, &t, "one more thing", None).await.unwrap();
    assert!(warm.await.unwrap().is_some());
    // Asleep, the answer stored during the steer is not trusted.
    std::fs::write(there.join("asleep"), "").unwrap();
    assert_eq!(
        sup.local_work_on_host(
            &worker,
            &head,
            &quark_worktree::checks::LocalWorkQuery::default()
        )
        .await
        .unwrap(),
        None
    );
}

#[tokio::test]
async fn done_with_no_pull_request_meant_finishes_normally() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "none meant", None).await.unwrap();
    eventually("done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Done
    })
    .await;
}

#[tokio::test]
async fn a_done_without_a_pull_request_keeps_the_live_worker_access() {
    // A local `done` is not a landing: the binding must carry no
    // `landed_at`, so the live generation keeps access past any
    // grace window.
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    sup.steer(&p, &t, "none meant", None).await.unwrap();
    eventually("done", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::Done
    })
    .await;
    let binding = sup.recorder().binding(&t).await.unwrap();
    // The generation may have ended with the task, but the task did
    // not land: no `landed_at`, so access ends only with the
    // generation's own end, not as a landing.
    assert!(binding.landed_at.is_none(), "a local done is not a landing");
    assert!(!binding.cancelled && !binding.released);
}

#[tokio::test]
async fn a_message_to_a_merged_task_is_refused() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.complete(&p, &t).await.unwrap();
    let err = sup
        .steer(&p, &t, "a late review comment", None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, CoreError::Refused(ref m) if m.contains("landed")),
        "{err}"
    );
}

#[tokio::test]
async fn relaunch_of_a_done_task_onto_another_harness_starts_fresh() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "commit it", None).await.unwrap();
    finish_and_end(&env, &sup, &pty, "t1", "none meant").await;
    let new = sup
        .relaunch(
            &p,
            &t,
            quark_supervisor::Relaunch {
                harness: Some("plain".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(new.harness, "plain");
    eventually("the fresh worker", async || {
        let got = received(&env, "t1", &new.id);
        got.iter().any(|l| l == "Fix the parser.") && !got.iter().any(|l| l.contains("--continue"))
    })
    .await;
}

async fn held_back_events(env: &Env) -> Vec<quark_supervisor::SupervisorEvent> {
    let events = env.log().read(Seq::ZERO, 1000).await.unwrap();
    events
        .iter()
        .filter_map(|e| e.decode::<quark_supervisor::SupervisorEvent>().ok())
        .filter(|e| matches!(e, quark_supervisor::SupervisorEvent::MessageHeldBack { .. }))
        .collect()
}

async fn form_refused_events(env: &Env) -> Vec<quark_supervisor::SupervisorEvent> {
    let events = env.log().read(Seq::ZERO, 1000).await.unwrap();
    events
        .iter()
        .filter_map(|e| e.decode::<quark_supervisor::SupervisorEvent>().ok())
        .filter(|e| matches!(e, quark_supervisor::SupervisorEvent::FormRefused { .. }))
        .collect()
}

async fn ask_form(sup: &Supervisor, g: &quark_supervisor::Generation, form_id: &str) {
    say(
        sup,
        &g.id,
        WorkerMessage::FormAsked {
            form_id: form_id.into(),
            session_id: "ses_1".into(),
            title: "Approve?".into(),
            fields: vec![form_field("q0", &[("a", "Approve")])],
            dropped: vec![],
            nested: false,
        },
    )
    .await;
    eventually("the form asked", async || {
        sup.tick().await.unwrap();
        sup.task(&ids("t1").0, &ids("t1").1)
            .unwrap()
            .0
            .open_decisions
            .contains(&format!("form:{form_id}"))
    })
    .await;
}

#[tokio::test]
async fn a_held_back_message_is_told_in_review_without_leaving_review() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.ready_timeout = std::time::Duration::from_millis(50);
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    // A menu on screen (no form decision, so only the screen block
    // can tell the coordinator) holds the message in review.
    show(&pty, &g.session, "❯ 1. Yes\n").await;
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    eventually("held back told in review", async || {
        sup.tick().await.unwrap();
        !held_back_events(&env).await.is_empty()
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::InReview);
    assert_eq!(
        sup.task(&p, &t).unwrap().1.steers[1].status(),
        SteerStatus::Queued
    );
    show(&pty, &g.session, &"done\n".repeat(60)).await;
    eventually("the steer goes once the menu leaves", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.steers[1].status() != SteerStatus::Queued
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::InReview);
}

#[tokio::test]
async fn a_held_back_message_is_told_while_running_and_the_same_answer_can_be_given_again_after_a_refusal(
) {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.ready_timeout = std::time::Duration::from_millis(50);
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    ask_form(&sup, &g, "form_1").await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::NeedsDecision);
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    sup.tick().await.unwrap();
    // A form block does not record a held-back event: the decision
    // itself already woke the coordinator.
    assert!(held_back_events(&env).await.is_empty());
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::NeedsDecision);
    // Answer, then OpenCode refuses it by id: the coordinator hears
    // it, the answer is dropped, the decision stays open, and the
    // same correct answer can be given again under a new id.
    sup.answer(&p, &t, "form:form_1", "Approve", "user", None)
        .await
        .unwrap();
    let (answer_id, _) = sup.recorder().form_answer(&t, &g.id, "form_1").unwrap();
    say(
        &sup,
        &g.id,
        WorkerMessage::FormReplyFailed {
            form_id: "form_1".into(),
            session_id: "ses_1".into(),
            error: "OpenCode refused it".into(),
            answer_id: Some(answer_id.clone()),
        },
    )
    .await;
    eventually("refusal recorded", async || {
        sup.tick().await.unwrap();
        !form_refused_events(&env).await.is_empty()
    })
    .await;
    assert!(sup.recorder().form_answer(&t, &g.id, "form_1").is_none());
    assert!(sup
        .task(&p, &t)
        .unwrap()
        .0
        .open_decisions
        .contains("form:form_1"));
    sup.answer(&p, &t, "form:form_1", "Approve", "user", None)
        .await
        .unwrap();
    let (again_id, value) = sup.recorder().form_answer(&t, &g.id, "form_1").unwrap();
    assert_ne!(again_id, answer_id, "a fresh answer gets a fresh id");
    assert_eq!(value, serde_json::json!({ "q0": "a" }));
}

#[tokio::test]
async fn the_second_enter_waits_for_a_form_reported_after_the_paste() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.harness = "enter".into();
    let g = sup.spawn(req).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let empties_before = received(&env, "t1", &g.id)
        .iter()
        .filter(|l| l.is_empty())
        .count();
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    // A form opens before the second Enter fires: the gate, not just
    // the screen, must hold it.
    ask_form(&sup, &g, "form_1").await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let empties_after = received(&env, "t1", &g.id)
        .iter()
        .filter(|l| l.is_empty())
        .count();
    assert_eq!(
        empties_before, empties_after,
        "second Enter went in over an open form"
    );
    assert!(received(&env, "t1", &g.id).iter().any(|l| l == "carry on"));
}

#[tokio::test]
async fn a_worker_exit_with_an_open_form_in_review_closes_it_and_stays_in_review() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the brief", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    ask_form(&sup, &g, "form_1").await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::InReview);
    let _ = pty.kill(&g.session).await;
    eventually("the exit closes the form", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.open_decisions.is_empty()
    })
    .await;
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::InReview);
}

struct RecordingHostSettle(Arc<std::sync::Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl quark_supervisor::HostOpencodeSettle for RecordingHostSettle {
    async fn settle(
        &self,
        _host: &quark_core::HostId,
        session: &str,
        _deadline: Option<std::time::SystemTime>,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> quark_supervisor::opencode_settle::SettleOutcome {
        self.0.lock().unwrap().push(session.to_string());
        quark_supervisor::opencode_settle::SettleOutcome::Settled
    }
}

/// A done host worker with no relay answer yet: the exit is
/// "cannot tell", so the settle waits out the hold, then runs.
/// No new worker is started.
#[tokio::test]
async fn a_done_host_worker_with_no_answer_yet_is_settled_after_the_hold() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode,
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut config = env.config();
    config.server_check_every = std::time::Duration::from_millis(50);
    config.unknown_hold = std::time::Duration::from_millis(200);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(ScriptedHosts {
            place: place.clone(),
        }))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let first = scripted_spawn(&env, &sup).await;
    sup.steer(&p, &t, "finish", None).await.unwrap();
    // No answer was ever asked for: held, not settled at once.
    let seen_held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let seen_held = seen_held.clone();
        eventually("done", async || {
            sup.tick().await.unwrap();
            let done = sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::Done
                && sup
                    .task(&p, &t)
                    .unwrap()
                    .1
                    .current
                    .as_ref()
                    .is_some_and(|g| g.exited.is_some());
            if done && host_calls.lock().unwrap().is_empty() {
                seen_held.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            done
        })
        .await;
    }
    assert!(
        seen_held.load(std::sync::atomic::Ordering::SeqCst),
        "settled before the hold ran out: calls={:?}",
        host_calls.lock().unwrap()
    );
    eventually("settled after the hold", async || {
        sup.tick().await.unwrap();
        !host_calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().0.state,
        quark_systems::TaskState::Done
    );
}

/// A host session proven live in review: the mark is re-asked
/// every interval, not settled, until it clears.
#[tokio::test]
async fn a_proven_live_host_session_in_review_is_settled_only_when_the_mark_clears() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Live,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200))
        .await
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let first = scripted_spawn(&env, &sup).await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    for _ in 0..6 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled while proven live"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::NotLive);
    eventually("settled when the mark clears", async || {
        sup.tick().await.unwrap();
        !host_calls.lock().unwrap().is_empty()
    })
    .await;
}

/// Proven live in review on a host, across a restart of quarkd:
/// the new supervisor holds the session at start (its watches are
/// empty), settles it when the mark clears, and starts no worker.
#[tokio::test]
async fn a_proven_live_host_session_in_review_survives_a_restart() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Live,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let first = {
        let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200))
            .await
            .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
        let first = scripted_spawn(&env, &sup).await;
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("review", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
        })
        .await;
        eventually("reported live elsewhere", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t)
                .unwrap()
                .1
                .health()
                .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
                && sup
                    .task(&p, &t)
                    .unwrap()
                    .1
                    .current
                    .as_ref()
                    .is_some_and(|g| g.exited.is_some())
        })
        .await;
        assert!(
            host_calls.lock().unwrap().is_empty(),
            "settled during the hold"
        );
        first
    };
    // A fresh supervisor on the same log, as at quarkd start.
    let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200))
        .await
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    sup.recover().await.unwrap();
    for _ in 0..6 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled after the restart while the mark is set"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id,
        "a new worker was started after the restart"
    );
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::NotLive);
    eventually("settled when the mark clears", async || {
        sup.tick().await.unwrap();
        !host_calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// How many times the coordinator was told a session is live in
/// another OpenCode server.
async fn live_unhealthy_count(env: &Env, t: &TaskId) -> usize {
    env.log()
        .read(quark_core::Seq::ZERO, 1000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind.as_str() == "supervisor.unhealthy"
                && e.task.as_ref().is_some_and(|id| id == t)
                && e.payload
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .is_some_and(|r| r == quark_supervisor::Supervisor::LIVE_REASON)
        })
        .count()
}

/// A host session that turns out live only during the hold: the
/// stored `Live` answer must be recorded, so the mark-only
/// question takes over and the session is settled once the mark
/// clears — not held for good past `unknown_hold`.
#[tokio::test]
async fn a_host_session_live_only_during_the_hold_is_asked_again() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200))
        .await
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let first = scripted_spawn(&env, &sup).await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    for _ in 0..40 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
        {
            break;
        }
    }
    assert!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some()),
        "exit never recorded"
    );
    // The answer in hand is "cannot tell"; the next one says live.
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::Live);
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    assert_eq!(live_unhealthy_count(&env, &t).await, 1);
    // Well past `unknown_hold` (200 ms), with the mark still set:
    // not settled, still told only once, no new worker.
    for _ in 0..10 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled while the mark is set: {:?}",
        host_calls.lock().unwrap()
    );
    assert_eq!(live_unhealthy_count(&env, &t).await, 1);
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id,
        "a new worker was started"
    );
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::NotLive);
    eventually("settled when the mark clears", async || {
        sup.tick().await.unwrap();
        !host_calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    assert_eq!(live_unhealthy_count(&env, &t).await, 1);
}

/// The same, for a cancelled task: the hold is decided by the
/// pass, not by recovery.
#[tokio::test]
async fn a_cancelled_host_session_live_only_during_the_hold_is_asked_again() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200))
        .await
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let first = scripted_spawn(&env, &sup).await;
    sup.cancel(&p, &t).await.unwrap();
    assert!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some()),
        "exit never recorded"
    );
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled at cancel, before the hold"
    );
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::Live);
    eventually("reported live elsewhere", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .health()
            .is_some_and(|u| u.reason == quark_supervisor::Supervisor::LIVE_REASON)
    })
    .await;
    assert_eq!(live_unhealthy_count(&env, &t).await, 1);
    for _ in 0..10 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled while the mark is set: {:?}",
        host_calls.lock().unwrap()
    );
    assert_eq!(live_unhealthy_count(&env, &t).await, 1);
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id,
        "a new worker was started"
    );
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::NotLive);
    eventually("settled when the mark clears", async || {
        sup.tick().await.unwrap();
        !host_calls.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
    assert_eq!(live_unhealthy_count(&env, &t).await, 1);
}

/// A host "cannot tell" hold lasts `unknown_hold` from the hold
/// starting, measured by time, before the settle is queued.
#[tokio::test]
async fn a_host_unknown_hold_waits_for_unknown_hold_before_settling() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode,
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut config = env.config();
    config.server_check_every = std::time::Duration::from_millis(50);
    config.unknown_hold = std::time::Duration::from_millis(1000);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(ScriptedHosts {
            place: place.clone(),
        }))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let first = scripted_spawn(&env, &sup).await;
    let mut exited_at = None;
    for _ in 0..40 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
        {
            exited_at = Some(std::time::Instant::now());
            break;
        }
    }
    assert!(exited_at.is_some(), "exit never recorded");
    // Still inside the hold measured from the exit: not settled,
    // and the host is asked again during the hold.
    let calls_before = place.calls.load(std::sync::atomic::Ordering::SeqCst);
    let mut asked_fresh = false;
    for _ in 0..8 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if place.calls.load(std::sync::atomic::Ordering::SeqCst) > calls_before {
            asked_fresh = true;
            break;
        }
    }
    assert!(asked_fresh, "no fresh ask during the hold");
    // Give the check a tick after the fresh ask landed, still
    // inside the hold: it must not settle on a stale answer.
    sup.tick().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    sup.tick().await.unwrap();
    assert!(
        exited_at.unwrap().elapsed() < std::time::Duration::from_millis(1000),
        "test ran longer than the hold"
    );
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled before unknown_hold passed"
    );
    eventually("settled after unknown_hold", async || {
        sup.tick().await.unwrap();
        !host_calls.lock().unwrap().is_empty()
    })
    .await;
    // A Running task is recovered once the hold runs out.
    eventually("recovered after unknown_hold", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.id != first.id)
    })
    .await;
}

/// A claim that moves during a host hold is another server: the
/// session stays held past `unknown_hold`.
#[tokio::test]
async fn a_host_claim_that_moves_during_the_hold_stays_held() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::MoveClaim(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode,
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sup = scripted_sup(&env, &place, std::time::Duration::from_millis(200))
        .await
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let first = scripted_spawn(&env, &sup).await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    for _ in 0..40 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
        {
            break;
        }
    }
    for _ in 0..10 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled while the claim moved"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// One failed ask does not mean `NotLive` for good: a later real
/// answer of `Live` holds the session again.
#[tokio::test]
async fn a_host_failed_ask_then_live_is_not_settled() {
    let env = Env::new();
    let (p, t) = ids("t1");
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Unknown,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let host_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut config = env.config();
    config.server_check_every = std::time::Duration::from_millis(50);
    config.unknown_hold = std::time::Duration::from_millis(1000);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(ScriptedHosts {
            place: place.clone(),
        }))
        .with_host_settle(Arc::new(RecordingHostSettle(host_calls.clone())));
    let first = scripted_spawn(&env, &sup).await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == quark_systems::TaskState::InReview
    })
    .await;
    for _ in 0..40 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        if sup
            .task(&p, &t)
            .unwrap()
            .1
            .current
            .as_ref()
            .is_some_and(|g| g.exited.is_some())
        {
            break;
        }
    }
    *mode.lock().unwrap() = HostMode::Fail;
    for _ in 0..4 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    *mode.lock().unwrap() = HostMode::Gone(quark_harness::opencode::Claimed::Live);
    // Well past `unknown_hold`: only a fresh Live answer holds it.
    for _ in 0..16 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        host_calls.lock().unwrap().is_empty(),
        "settled after a failed ask, before the Live answer"
    );
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

/// Bring a task to InReview, open a round with a `working` report,
/// then deliver a steer the worker never reacts to. Returns the
/// generation that was killed by the caller.
async fn in_review_with_unread_steer(
    sup: &Supervisor,
    env: &Env,
    pty: &PtySupervisor,
    p: &ProjectId,
    t: &TaskId,
) -> quark_supervisor::Generation {
    let _ = pty;
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(p, t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(p, t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(p, t, "resume the review work", None)
        .await
        .unwrap();
    eventually("a round open", async || {
        sup.tick().await.unwrap();
        sup.task(p, t).unwrap().1.round_open()
    })
    .await;
    sup.steer(p, t, "fix the last comment", None).await.unwrap();
    eventually("the unread steer", async || {
        sup.tick().await.unwrap();
        received(env, "t1", &g.id)
            .iter()
            .any(|l| l == "fix the last comment")
    })
    .await;
    g
}

#[tokio::test]
async fn a_worker_lost_in_review_with_a_round_open_is_started_again_with_the_unanswered_steer() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_conversations(Arc::new(Logged));
    let (p, t) = ids("t1");
    let first = in_review_with_unread_steer(&sup, &env, &pty, &p, &t).await;
    pty.kill(&first.session).await.unwrap();
    new_generation(&sup, &p, &t, &first.id).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let new = w.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    // The conversation is resumed and the unanswered steer handed
    // over exactly once.
    eventually("the handed-over steer", async || {
        received(&env, "t1", &new.id)
            .iter()
            .filter(|l| *l == "- fix the last comment")
            .count()
            == 1
    })
    .await;
    assert!(
        received(&env, "t1", &new.id)
            .iter()
            .any(|l| l == "args: --continue"),
        "{:?}",
        received(&env, "t1", &new.id)
    );
}

#[tokio::test]
async fn a_worker_lost_in_review_with_no_open_round_is_parked_not_started() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    assert!(!sup.task(&p, &t).unwrap().1.round_open());
    pty.kill(&first.session).await.unwrap();
    eventually("parked", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert!(!w.parked.as_ref().unwrap().stopped_mid);
}

/// A worker that exits by itself in review, with nothing left to answer, is
/// started again by the next message.
#[tokio::test]
async fn a_worker_that_exited_in_review_is_woken_by_a_message() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    assert!(!sup.task(&p, &t).unwrap().1.round_open());
    pty.input(&first.session, b"/exit\r").await.unwrap();
    eventually("its exit", async || {
        sup.tick().await.unwrap();
        let w = sup.task(&p, &t).unwrap().1;
        w.current.unwrap().exited == Some(Some(0)) && w.parked.is_some()
    })
    .await;
    sup.steer(&p, &t, "fix the last comment", None)
        .await
        .unwrap();
    new_generation(&sup, &p, &t, &first.id).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let new = w.current.unwrap();
    assert_eq!(new.cause, Cause::Wake);
    eventually("the message", async || {
        received(&env, "t1", &new.id)
            .iter()
            .any(|l| l == "- fix the last comment")
    })
    .await;
}

#[tokio::test]
async fn a_worker_lost_again_and_again_in_review_stays_in_review_and_is_told_once() {
    let env = Env::new();
    let mut config = env.config();
    config.max_recoveries = 0;
    config.fast_exit_after = std::time::Duration::from_millis(1);
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor_with(pty.clone(), config).await;
    let (p, t) = ids("t1");
    let first = in_review_with_unread_steer(&sup, &env, &pty, &p, &t).await;
    pty.kill(&first.session).await.unwrap();
    eventually("parked at the limit", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .parked
            .as_ref()
            .is_some_and(|parked| parked.stopped_mid)
    })
    .await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert_eq!(w.current.as_ref().unwrap().id, first.id);
    assert_eq!(w.round_limit_told.as_deref(), Some(first.id.as_str()));
    assert!(w.parked.as_ref().is_some_and(|parked| parked.stopped_mid));
    // Exactly one telling in the log, with the real reason, and
    // still exactly one after more passes and a restart.
    let told = round_limit_told_events(&env).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0]
            .get("reason")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("restarted 0 times"),
        "{told:?}"
    );
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let (record, _w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert_eq!(round_limit_told_events(&env).await.len(), 1);
    drop(sup);
    let mut config = env.config();
    config.max_recoveries = 0;
    config.fast_exit_after = std::time::Duration::from_millis(1);
    let sup = env.supervisor_with(pty.clone(), config).await;
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(round_limit_told_events(&env).await.len(), 1);
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.as_ref().unwrap().id,
        first.id
    );
}

#[tokio::test]
async fn quiet_workers_covers_an_in_review_worker_with_an_unread_steer() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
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
    // Delivered but never read: quiet, unlike a worker at rest.
    assert_eq!(sup.quiet_workers().len(), 1);
}

#[tokio::test]
async fn quiet_workers_running_worker_keeps_no_review_fields() {
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_millis(800);
    config.park_after = None;
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "carry on", None).await.unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id).iter().any(|l| l == "carry on")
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
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1, "{quiet:?}");
    assert!(!quiet[0].read_round, "{quiet:?}");
    assert!(!quiet[0].read_round_nudged, "{quiet:?}");
    assert!(!quiet[0].stopped_read, "{quiet:?}");
    assert_eq!(quiet[0].read_message, None);
}

#[tokio::test]
async fn quiet_workers_covers_a_needs_decision_worker_that_read_and_ended_without_a_report() {
    let env = Env::new();
    let mut config = env.config();
    config.stale_after = std::time::Duration::from_millis(800);
    config.park_after = None;
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ask now", None).await.unwrap();
    eventually("needs decision", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::NeedsDecision
    })
    .await;
    sup.steer(&p, &t, "look again", None).await.unwrap();
    eventually("the steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l == "look again")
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
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1, "{quiet:?}");
    assert!(quiet[0].read_round, "{quiet:?}");
    assert!(quiet[0].stopped_read, "{quiet:?}");
}

#[tokio::test]
async fn quiet_workers_last_branch_covers_a_resumed_worker_that_read_and_ended_without_a_report() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_conversations(Arc::new(Logged));
    let (p, t) = ids("t1");
    let g = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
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
    // Read (busy), then lost, resumed, then the turn ends with
    // no report: the last quiet_workers branch must list it.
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
    pty.kill(&g.session).await.unwrap();
    new_generation(&sup, &p, &t, &g.id).await;
    let g2 = sup.task(&p, &t).unwrap().1.current.unwrap().id;
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: g2.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Signal {
                signal: "turn_end".into(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1, "{quiet:?}");
    assert!(quiet[0].read_round, "{quiet:?}");
    assert!(quiet[0].round_open, "{quiet:?}");
    assert_eq!(quiet[0].generation, g2);
}

#[tokio::test]
async fn a_worker_lost_in_review_is_recovered_by_a_restarted_supervisor() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let first = {
        let sup = env
            .supervisor(pty.clone())
            .await
            .with_conversations(Arc::new(Logged));
        let first = in_review_with_unread_steer(&sup, &env, &pty, &p, &t).await;
        pty.kill(&first.session).await.unwrap();
        // quarkd restarts before any pass records the exit.
        first
    };
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_conversations(Arc::new(Logged));
    new_generation(&sup, &p, &t, &first.id).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert_eq!(w.current.unwrap().cause, Cause::Recover);
}

#[tokio::test]
async fn a_worker_lost_in_review_with_a_round_open_is_recovered_when_its_server_dies() {
    use quark_harness::opencode::ServerState;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};
    let env = Env::new();
    let (p, t) = ids("t1");
    let db = env.dir.path().join("opencode.db");
    let probe = StdArc::new(StdMutex::new(ServerState::Present));
    let known = ById::new();
    let mut config = env.config();
    config.opencode_db = Some(db.clone());
    config.server_check_every = std::time::Duration::ZERO;
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(StdArc::new(known.shared()))
        .with_server_probe({
            let probe = probe.clone();
            StdArc::new(move |_| *probe.lock().unwrap())
        });
    let mut req = env.request("t1");
    req.assignment.harness = "oc".into();
    let first = sup.spawn(req).await.unwrap().current.unwrap();
    let id = first.agent_session.clone().expect("a session id");
    known.keep(&id);
    let started_ms = first
        .started_at
        .expect("started")
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    {
        let con = rusqlite::Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_busy INTEGER, time_suspended INTEGER);",
        )
        .unwrap();
        con.execute(
            "INSERT INTO session_v2 VALUES (?1, '/w', ?2, NULL)",
            rusqlite::params![id, started_ms + 1000],
        )
        .unwrap();
    }
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    sup.steer(&p, &t, "resume the review work", None)
        .await
        .unwrap();
    eventually("a round open", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.round_open()
    })
    .await;
    sup.steer(&p, &t, "fix the last comment", None)
        .await
        .unwrap();
    eventually("the unread steer", async || {
        sup.tick().await.unwrap();
        received(&env, "t1", &first.id)
            .iter()
            .any(|l| l == "fix the last comment")
    })
    .await;
    sup.tick().await.unwrap();
    // The server dies: the exit is recorded and the worker is
    // started again on the same conversation, handed over once.
    *probe.lock().unwrap() = ServerState::Gone;
    new_generation(&sup, &p, &t, &first.id).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let new = w.current.unwrap();
    assert_eq!(new.cause, Cause::Recover);
    assert_eq!(new.agent_session.as_deref(), Some(id.as_str()));
    eventually("the handed-over steer", async || {
        received(&env, "t1", &new.id)
            .iter()
            .filter(|l| *l == "- fix the last comment")
            .count()
            == 1
    })
    .await;
}

#[tokio::test]
async fn a_worker_lost_in_review_is_recovered_after_a_restart_between_the_exit_and_the_recovery() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let first = {
        let sup = env
            .supervisor(pty.clone())
            .await
            .with_conversations(Arc::new(Logged));
        let first = in_review_with_unread_steer(&sup, &env, &pty, &p, &t).await;
        pty.kill(&first.session).await.unwrap();
        // quarkd restarts before any pass runs: the exit is in
        // the log (appended here, as a pass would), but no
        // supervisor has started a recovery job for it yet.
        drop(sup);
        let ev = SupervisorEvent::Exited {
            generation: first.id.clone(),
            code: None,
            screen: None,
        };
        env.log()
            .append(NewEvent::new(
                "h".into(),
                p.clone(),
                Some(t.clone()),
                ev.kind(),
                serde_json::to_value(&ev).unwrap(),
            ))
            .await
            .unwrap();
        first
    };
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_conversations(Arc::new(Logged));
    new_generation(&sup, &p, &t, &first.id).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    assert_eq!(w.current.as_ref().unwrap().cause, Cause::Recover);
    // Only the second supervisor started it: exactly two
    // launches in the log, no more after further passes.
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let launches = env
        .log()
        .read(Seq::ZERO, 100_000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.as_str() == "supervisor.launched")
        .count();
    assert_eq!(launches, 2);
}

#[tokio::test]
async fn a_worker_parked_wrongly_with_a_round_open_is_woken_once_at_start() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let (first, finished_gen) = {
        let sup = env
            .supervisor(pty.clone())
            .await
            .with_conversations(Arc::new(Logged));
        let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("in review", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().0.state == TaskState::InReview
        })
        .await;
        // The finished task: same history below, but Done.
        let done_task = TaskId::from("t2");
        let finished = sup
            .spawn(SpawnRequest {
                project: p.clone(),
                task: done_task.clone(),
                assignment: env.request("t2").assignment,
            })
            .await
            .unwrap()
            .current
            .unwrap();
        sup.complete(&p, &done_task).await.unwrap();
        let finished_gen = finished.id.clone();
        // The log holds both tasks parked with `stopped_mid:
        // false` and a delivered, unanswered message, as a
        // version before this fix would have left them. The
        // in-review worker's session is stopped, as a real
        // park stops it.
        pty.kill(&first.session).await.unwrap();
        let ev = SupervisorEvent::Exited {
            generation: first.id.clone(),
            code: None,
            screen: None,
        };
        env.log()
            .append(NewEvent::new(
                "h".into(),
                p.clone(),
                Some(t.clone()),
                ev.kind(),
                serde_json::to_value(&ev).unwrap(),
            ))
            .await
            .unwrap();
        for (task, gen, text) in [
            (t.clone(), first.id.clone(), "fix the comment"),
            (done_task, finished_gen.clone(), "fix the comment"),
        ] {
            for ev in [
                SupervisorEvent::Steer {
                    id: format!("s-{task}"),
                    text: text.into(),
                    start_id: None,
                },
                SupervisorEvent::Delivered {
                    id: format!("s-{task}"),
                    generation: gen.clone(),
                    mark: None,
                },
                SupervisorEvent::Parked {
                    generation: gen.clone(),
                    idle_secs: 0,
                    stopped_mid: false,
                    background_command: None,
                },
            ] {
                env.log()
                    .append(NewEvent::new(
                        "h".into(),
                        p.clone(),
                        Some(task.clone()),
                        ev.kind(),
                        serde_json::to_value(&ev).unwrap(),
                    ))
                    .await
                    .unwrap();
            }
        }
        (first, finished_gen)
    };
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_conversations(Arc::new(Logged));
    new_generation(&sup, &p, &t, &first.id).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let new = w.current.unwrap();
    assert_eq!(new.cause, Cause::Wake);
    // The message is handed over exactly once.
    eventually("the handed-over message", async || {
        received(&env, "t1", &new.id)
            .iter()
            .filter(|l| *l == "- fix the comment")
            .count()
            == 1
    })
    .await;
    // Not started again in the following passes, and the
    // finished task is not started at all.
    let done_task = TaskId::from("t2");
    for _ in 0..3 {
        sup.tick().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(sup.task(&p, &t).unwrap().1.current.unwrap().id, new.id);
    assert_eq!(
        sup.task(&p, &done_task).unwrap().1.current.unwrap().id,
        finished_gen
    );
}

/// Payloads of every `supervisor.round_limit_told` event in the log.
async fn round_limit_told_events(env: &Env) -> Vec<serde_json::Value> {
    env.log()
        .read(Seq::ZERO, 100_000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.as_str() == "supervisor.round_limit_told")
        .map(|e| e.payload)
        .collect()
}

/// A supervision pass that watches the new generation while its launch
/// is still typing the brief must not lose that watch when the launch
/// finishes: `launch` used to drop the watch unconditionally at its end,
/// resetting the worker's idle clock. The agent never shows its idle
/// pattern, so `type_brief` holds the launch for `ready_timeout` after
/// `Launched` is recorded.
#[tokio::test]
async fn a_watch_made_while_a_launch_is_still_open_survives_the_launch() {
    let mut env = Env::new();
    paste_agent(
        &mut env,
        r#"#!/bin/sh
dir=$(dirname "$QUARK_STATUS_FILE")
echo "starting"
while IFS= read -r line; do
  clean=$(printf '%s' "$line" | tr -d '\033\r' | sed 's/\[20[01]~//g')
  printf '%s\n' "$clean" >> "$dir/received"
done
"#,
        "none",
    );
    let mut config = env.config();
    config.ready_timeout = std::time::Duration::from_secs(3);
    let sup = Arc::new(
        env.supervisor_with(Arc::new(PtySupervisor::new()), config)
            .await,
    );
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();

    let sup2 = sup.clone();
    let (p2, t2) = (p.clone(), t.clone());
    let relaunch = tokio::spawn(async move { sup2.relaunch(&p2, &t2, Relaunch::default()).await });
    // Wait for `Launched` (recorded before the brief is typed) without
    // ticking: the launch is still held in `type_brief` then.
    for _ in 0..300 {
        if sup
            .task(&p, &t)
            .is_some_and(|(_, w)| w.current.is_some_and(|g| g.id != first.id))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let new_id = sup.task(&p, &t).unwrap().1.current.unwrap().id;
    assert_ne!(new_id, first.id, "the new generation was recorded");
    // One pass watches the new generation, creating its watch.
    sup.tick().await.unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(
        quiet.len(),
        1,
        "the new generation is listed while the launch is held"
    );
    let idle_before = quiet[0].idle;
    // Let the launch finish, without another tick.
    relaunch.await.unwrap().unwrap();
    let quiet = sup.quiet_workers();
    assert_eq!(
        quiet.len(),
        1,
        "the watch made during the launch survives the launch's end"
    );
    assert_eq!(quiet[0].generation, new_id);
    assert!(
        quiet[0].idle >= idle_before,
        "idle was not reset by the launch's end: before {idle_before:?}, after {:?}",
        quiet[0].idle
    );
}

/// The launch itself makes the new generation's watch when it
/// records `Launched`, so right after a relaunch returns — with no
/// supervision pass in between — the worker is already in
/// `quiet_workers` instead of going missing until the next pass.
#[tokio::test]
async fn a_relaunch_is_quiet_without_a_pass_in_between() {
    let env = Env::new();
    let sup = env.supervisor(Arc::new(PtySupervisor::new())).await;
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    let new = sup.relaunch(&p, &t, Relaunch::default()).await.unwrap();
    assert_ne!(new.id, first.id);
    // No tick, no poll: the launch's own watch lists the worker.
    let quiet = sup.quiet_workers();
    assert_eq!(quiet.len(), 1, "the relaunched worker is quiet at once");
    assert_eq!(quiet[0].generation, new.id);
}

#[tokio::test]
async fn a_read_unanswered_steer_keeps_the_round_open_after_a_resume() {
    use quark_core::worker::Transport;
    use quark_core::{WorkerMessage, WorkerProtocol};
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env
        .supervisor(pty.clone())
        .await
        .with_conversations(Arc::new(Logged));
    let (p, t) = ids("t1");
    let first = in_review_with_unread_steer(&sup, &env, &pty, &p, &t).await;
    // The worker reads the steer, then dies before answering it.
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
    new_generation(&sup, &p, &t, &first.id).await;
    let signal = |sup: &Supervisor, generation: String, signal: String| {
        let sup = sup.clone();
        let t = t.clone();
        async move {
            sup.recorder()
                .receive(quark_core::worker::WorkerEnvelope {
                    task: t,
                    generation,
                    via: Transport::Hook,
                    message: WorkerMessage::Signal { signal },
                    file: None,
                })
                .await
                .unwrap();
            sup.tick().await.unwrap();
        }
    };
    let new_id = sup.task(&p, &t).unwrap().1.current.unwrap().id;
    assert_eq!(
        sup.task(&p, &t).unwrap().1.current.unwrap().cause,
        Cause::Recover
    );
    assert!(
        sup.task(&p, &t).unwrap().1.round_open(),
        "a steer read by the previous generation keeps the round open"
    );
    assert_eq!(sup.quiet_workers().len(), 1);
    // No turn, no report: still listed, round still open.
    signal(&sup, new_id.clone(), "turn_end".into()).await;
    assert!(sup.task(&p, &t).unwrap().1.round_open());
    assert_eq!(sup.quiet_workers().len(), 1);
    // A turn that ends without a report: still listed.
    signal(&sup, new_id.clone(), "busy".into()).await;
    signal(&sup, new_id.clone(), "turn_end".into()).await;
    assert!(sup.task(&p, &t).unwrap().1.round_open());
    assert_eq!(sup.quiet_workers().len(), 1);
    // A done from the resumed worker ends it: not listed.
    sup.recorder()
        .receive(quark_core::worker::WorkerEnvelope {
            task: t.clone(),
            generation: new_id.clone(),
            via: Transport::Hook,
            message: WorkerMessage::Done {
                summary: "done with it".into(),
                pull_request: None,
                more_pull_requests: Vec::new(),
            },
            file: None,
        })
        .await
        .unwrap();
    sup.tick().await.unwrap();
    assert!(!sup.task(&p, &t).unwrap().1.round_open());
    assert!(sup.quiet_workers().is_empty());
}

/// Every `Launched` event recorded so far, in log order.
async fn launched(env: &Env) -> Vec<(quark_supervisor::Cause, Option<String>)> {
    let log = env.log();
    let mut out = Vec::new();
    let mut after = quark_core::Seq::ZERO;
    loop {
        let events = log.read(after, 1000).await.unwrap();
        if events.is_empty() {
            break;
        }
        for ev in &events {
            after = ev.seq;
            if ev.kind.0 == "supervisor.launched" {
                if let Ok(quark_supervisor::SupervisorEvent::Launched {
                    cause, start_id, ..
                }) = ev.decode::<quark_supervisor::SupervisorEvent>()
                {
                    out.push((cause, start_id));
                }
            }
        }
    }
    out
}

#[tokio::test]
async fn a_relaunch_carries_the_start_id_it_was_given() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    let relaunch = Relaunch {
        note: "again".into(),
        start_id: Some("start_ada".into()),
        ..Default::default()
    };
    sup.relaunch(&p, &t, relaunch).await.unwrap();
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(quark_supervisor::Cause::Relaunch, Some("start_ada".into())))
    );
}

#[tokio::test]
async fn a_wake_by_opening_carries_the_id_it_was_given() {
    let env = Env::new();
    let sup = parking(&env, true).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    sup.wake_now(&p, &t, Some("start_open")).await.unwrap();
    eventually("a wake launch", async || {
        launched(&env)
            .await
            .iter()
            .any(|(c, _)| *c == quark_supervisor::Cause::Wake)
    })
    .await;
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(quark_supervisor::Cause::Wake, Some("start_open".into())))
    );
}

#[tokio::test]
async fn a_deferred_opening_keeps_its_start_id_up_to_the_launch() {
    let env = Env::new();
    let mut config = retry_config(&env, 60_000);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    // The first session check cannot tell: the opening is
    // deferred and no launch happens yet.
    known.cannot_tell(true);
    assert!(!sup.wake_now(&p, &t, Some("start_open")).await.unwrap());
    assert!(!launched(&env)
        .await
        .iter()
        .any(|(c, _)| *c == quark_supervisor::Cause::Wake));
    // The check clears: the launch carries the opening's id.
    known.cannot_tell(false);
    sup.wake_now(&p, &t, None).await.unwrap();
    eventually("a wake launch", async || {
        launched(&env)
            .await
            .iter()
            .any(|(c, _)| *c == quark_supervisor::Cause::Wake)
    })
    .await;
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(quark_supervisor::Cause::Wake, Some("start_open".into())))
    );
}

#[tokio::test]
async fn a_second_opening_after_a_long_break_names_the_second_opener() {
    let env = Env::new();
    // A short session-check window, so the break between the
    // two openings is a long one for the pending check.
    let mut config = retry_config(&env, 50);
    config.park_after = Some(std::time::Duration::ZERO);
    let known = ById::new();
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(known.shared()));
    let (p, t) = ids("t1");
    let first = sup
        .spawn(ses_request(&env, "t1"))
        .await
        .unwrap()
        .current
        .unwrap();
    let id = first.agent_session.clone().unwrap();
    known.keep(&id);
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    known.cannot_tell(true);
    assert!(!sup.wake_now(&p, &t, Some("start_first")).await.unwrap());
    // Past the window: a new opening starts the window again.
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(!sup.wake_now(&p, &t, Some("start_second")).await.unwrap());
    known.cannot_tell(false);
    sup.wake_now(&p, &t, None).await.unwrap();
    eventually("a wake launch", async || {
        launched(&env)
            .await
            .iter()
            .any(|(c, _)| *c == quark_supervisor::Cause::Wake)
    })
    .await;
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(quark_supervisor::Cause::Wake, Some("start_second".into())))
    );
}

#[tokio::test]
async fn a_wake_takes_the_oldest_undelivered_message_id() {
    let env = Env::new();
    let sup = parking(&env, true).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    sup.steer(&p, &t, "first", Some("start_first"))
        .await
        .unwrap();
    sup.steer(&p, &t, "second", Some("start_second"))
        .await
        .unwrap();
    eventually("a wake launch", async || {
        launched(&env)
            .await
            .iter()
            .any(|(c, _)| *c == quark_supervisor::Cause::Wake)
    })
    .await;
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(quark_supervisor::Cause::Wake, Some("start_first".into())))
    );
}

#[tokio::test]
async fn a_message_to_a_finished_worker_relaunches_with_its_id() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let sup = env.supervisor(pty.clone()).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ship", None).await.unwrap();
    eventually("review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let (record, _) = sup.task(&p, &t).unwrap();
    assert!(sup
        .remove_pull_request(&p, &t, &record.pull_request.clone().unwrap())
        .await
        .unwrap());
    assert_eq!(sup.task(&p, &t).unwrap().0.state, TaskState::Done);
    sup.steer(&p, &t, "one more thing", Some("start_finished"))
        .await
        .unwrap();
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(
            quark_supervisor::Cause::Relaunch,
            Some("start_finished".into())
        ))
    );
}

#[tokio::test]
async fn a_message_to_a_running_worker_does_not_name_its_sender_on_a_later_wake() {
    let env = Env::new();
    let sup = parking(&env, true).await;
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    // Delivered to the running worker: no wake is owed to it.
    sup.steer(&p, &t, "hello", Some("start_person"))
        .await
        .unwrap();
    eventually("delivered", async || {
        sup.task(&p, &t)
            .unwrap()
            .1
            .steers
            .first()
            .is_some_and(|s| s.delivered_to.is_some())
    })
    .await;
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().1.parked_since().is_some()
    })
    .await;
    // Quark wakes it itself: the launch carries no start id.
    sup.wake_now(&p, &t, None).await.unwrap();
    eventually("a wake launch", async || {
        launched(&env)
            .await
            .iter()
            .any(|(c, _)| *c == quark_supervisor::Cause::Wake)
    })
    .await;
    let launches = launched(&env).await;
    assert_eq!(
        launches.last(),
        Some(&(quark_supervisor::Cause::Wake, None))
    );
}

#[cfg(target_os = "linux")]
async fn real_supervisor(
    env: &Env,
    pty: Arc<quark_sessions::pty::PtySupervisor>,
    enabled: Option<bool>,
) -> (Supervisor, PathBuf) {
    let mut config = env.config();
    let file = env.dir.path().join("process-only.json");
    config.process_only_file = Some(file.clone());
    if let Some(enabled) = enabled {
        quark_supervisor::process_only::write(&file, enabled).unwrap();
    }
    let iso = Arc::new(common::RealIsolation(Arc::new(
        quark_isolation::HostIsolation::detect().await,
    )));
    let sup = env.supervisor_with_isolation(pty, config, iso).await;
    (sup, file)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_is_off_by_default_and_records_it() {
    let env = Env::new();
    let (sup, _file) = real_supervisor(&env, Arc::new(PtySupervisor::new()), None).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    assert_eq!(w.current.unwrap().process_only, Some(false));
    assert!(sup.task(&p, &t).unwrap().1.warnings.is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_on_wraps_or_warns_with_the_reason() {
    let env = Env::new();
    // The generation's record is the truth: wrapped exactly when
    // this host passes the check, else unwrapped with a visible
    // launch warning naming the reason.
    let iso = quark_isolation::HostIsolation::detect().await;
    let usable =
        <quark_isolation::HostIsolation as quark_core::Isolation>::check_process_only(&iso)
            .await
            .is_ok();
    let (sup, _file) = real_supervisor(&env, Arc::new(PtySupervisor::new()), Some(true)).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    assert_eq!(w.current.unwrap().process_only, Some(usable));
    if !usable {
        let warnings = &sup.task(&p, &t).unwrap().1.warnings;
        assert!(
            warnings.iter().any(|w| w
                .reason
                .contains("process-only isolation is on but cannot be used here")),
            "warnings: {warnings:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_wrapped_worker_stops_cleanly() {
    let env = Env::new();
    let iso = quark_isolation::HostIsolation::detect().await;
    if <quark_isolation::HostIsolation as quark_core::Isolation>::check_process_only(&iso)
        .await
        .is_err()
    {
        eprintln!("SKIPPED process_only_wrapped_worker_stops_cleanly: host check failed");
        return;
    }
    let pty = Arc::new(PtySupervisor::new());
    let (sup, _file) = real_supervisor(&env, pty.clone(), Some(true)).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    assert_eq!(w.current.unwrap().process_only, Some(true));
    sup.cancel(&p, &t).await.unwrap();
    eventually("the wrapped worker to exit", async || {
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_wrapped_worker_lives_past_the_spawning_thread() {
    let env = Env::new();
    let iso = quark_isolation::HostIsolation::detect().await;
    if <quark_isolation::HostIsolation as quark_core::Isolation>::check_process_only(&iso)
        .await
        .is_err()
    {
        eprintln!(
            "SKIPPED process_only_wrapped_worker_lives_past_the_spawning_thread: host check failed"
        );
        return;
    }
    let (sup, _file) = real_supervisor(&env, Arc::new(PtySupervisor::new()), Some(true)).await;
    let w = sup.spawn(env.request("t1")).await.unwrap();
    assert_eq!(w.current.unwrap().process_only, Some(true));
    // Sessions are started on a thread that lives as long as the
    // program, so a wrapped worker should live past the old
    // 10-second mark. Wait past that and confirm it is alive.
    tokio::time::sleep(Duration::from_secs(11)).await;
    let (p, t) = ids("t1");
    assert!(
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_none()),
        "wrapped worker ended with its starting thread"
    );
}

async fn fake_supervisor(
    env: &Env,
    behaviour: common::FakeProcessOnly,
    file_text: Option<&str>,
) -> (Supervisor, PathBuf) {
    let mut config = env.config();
    let file = env.dir.path().join("process-only.json");
    config.process_only_file = Some(file.clone());
    match file_text {
        Some(text) => {
            std::fs::write(&file, text).unwrap();
        }
        None => {
            quark_supervisor::process_only::write(&file, true).unwrap();
        }
    }
    let sup = env
        .supervisor_with_isolation(
            Arc::new(PtySupervisor::new()),
            config,
            Arc::new(common::FakeIsolation(behaviour)),
        )
        .await;
    (sup, file)
}

/// The API form of a stored generation's start, as the task API
/// reports it: state, and the reason only for a fallback.
fn api_process_only(g: &quark_supervisor::Generation) -> quark_systems::ProcessOnly {
    quark_systems::process_only_from_start(
        g.process_only,
        g.process_only_fallback.clone(),
        g.process_only_setting,
    )
}

fn process_only_warning(sup: &Supervisor, p: &ProjectId, t: &TaskId) -> Vec<String> {
    sup.task(p, t)
        .unwrap()
        .1
        .warnings
        .iter()
        .map(|w| w.reason.clone())
        .collect()
}

#[tokio::test]
async fn process_only_fake_usable_wraps() {
    let env = Env::new();
    let (sup, _file) = fake_supervisor(&env, common::FakeProcessOnly::Usable, None).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let gen = w.current.unwrap();
    assert_eq!(gen.process_only, Some(true));
    assert_eq!(gen.process_only_fallback, None);
    assert!(
        !process_only_warning(&sup, &p, &t)
            .iter()
            .any(|r| r.contains("process-only")),
        "warnings: {:?}",
        process_only_warning(&sup, &p, &t)
    );
}

#[tokio::test]
async fn process_only_fake_check_no_falls_back_with_the_reason() {
    let env = Env::new();
    let (sup, _file) = fake_supervisor(&env, common::FakeProcessOnly::CheckNo, None).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let gen = w.current.unwrap();
    assert_eq!(gen.process_only, Some(false));
    assert!(
        gen.process_only_fallback
            .as_deref()
            .is_some_and(|r| r.contains("fake: no bubblewrap")),
        "fallback: {:?}",
        gen.process_only_fallback
    );
    let warnings = process_only_warning(&sup, &p, &t);
    assert!(
        warnings.iter().any(|r| r.contains("fake: no bubblewrap")),
        "warnings: {warnings:?}"
    );
}

#[tokio::test]
async fn process_only_fake_wrap_failure_falls_back_with_the_reason() {
    let env = Env::new();
    let (sup, _file) = fake_supervisor(&env, common::FakeProcessOnly::WrapFails, None).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let gen = w.current.unwrap();
    assert_eq!(gen.process_only, Some(false));
    assert!(
        gen.process_only_fallback
            .as_deref()
            .is_some_and(|r| r.contains("wrapping failed")),
        "fallback: {:?}",
        gen.process_only_fallback
    );
    let warnings = process_only_warning(&sup, &p, &t);
    assert!(
        warnings.iter().any(|r| r.contains("wrapping failed")),
        "warnings: {warnings:?}"
    );
}

/// A fake that lists `Container` in `modes()` and has a usable
/// process-only wrapper, so a `Container` spawn reaches `launch`
/// instead of being refused by `modes()`. Its `wrap` answers
/// for `Container` as `HostIsolation` does, and
/// `wrap_process_only_at` writes a marker: if the launch took
/// the process-only path, the marker appears.
#[cfg(target_os = "linux")]
struct ContainerFakeIsolation {
    exe: PathBuf,
    marker: PathBuf,
}

#[cfg(target_os = "linux")]
#[async_trait::async_trait]
impl quark_core::Isolation for ContainerFakeIsolation {
    fn modes(&self) -> Vec<quark_core::IsolationMode> {
        vec![
            quark_core::IsolationMode::Native,
            quark_core::IsolationMode::Container,
        ]
    }
    async fn wrap(
        &self,
        spec: &quark_core::isolation::ProcessSpec,
    ) -> quark_core::Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        if spec.mode == quark_core::IsolationMode::Container {
            return Err(quark_core::CoreError::Unsupported(
                "container isolation arrives with Cloud mode".into(),
            ));
        }
        Ok((spec.argv.clone(), spec.env.clone()))
    }
    async fn wrap_process_only_at(
        &self,
        spec: &quark_core::isolation::ProcessSpec,
        _exe: &std::path::Path,
    ) -> quark_core::Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        std::fs::write(&self.marker, "wrapper ran").unwrap();
        let iso = quark_isolation::HostIsolation::new(quark_isolation::Sandbox::Bubblewrap(
            self.exe.clone(),
        ));
        <quark_isolation::HostIsolation as quark_core::Isolation>::wrap_process_only_at(
            &iso, spec, &self.exe,
        )
        .await
    }
    async fn process_only_exe(&self) -> Result<PathBuf, String> {
        Ok(self.exe.clone())
    }
    async fn check_process_only(&self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn container_assignment_fails_in_wrap_not_in_the_process_only_wrapper() {
    // With the process-only setting on and a usable fake
    // wrapper, a `Container` assignment must still fail in
    // `wrap`: never wrapped, no session, nothing recorded.
    let env = Env::new();
    let mut config = env.config();
    let file = env.dir.path().join("process-only.json");
    config.process_only_file = Some(file.clone());
    quark_supervisor::process_only::write(&file, true).unwrap();
    let exe = env.dir.path().join("fake-bwrap");
    write_script(&exe, "#!/bin/sh\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n");
    let marker = env.dir.path().join("wrapper-ran");
    let sup = env
        .supervisor_with_isolation(
            Arc::new(PtySupervisor::new()),
            config,
            Arc::new(ContainerFakeIsolation {
                exe,
                marker: marker.clone(),
            }),
        )
        .await;
    let mut req = env.request("t1");
    req.assignment.isolation = quark_core::IsolationMode::Container;
    let (p, t) = ids("t1");
    let err = sup.spawn(req).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("container isolation arrives with Cloud mode"),
        "err: {err}"
    );
    assert!(!marker.exists(), "the process-only wrapper ran");
    let sessions = sup.sessions().list().await.unwrap();
    assert!(
        sessions.iter().all(|s| s.task != Some(t.clone())),
        "a session was started: {sessions:?}"
    );
    assert!(
        sup.task(&p, &t).unwrap().1.current.is_none(),
        "a generation was recorded as started"
    );
}

/// A stand-in `bwrap` for the wrapped start: it fails in bwrap
/// itself (the mount-list race) on agent invocations, per `mode`,
/// and otherwise runs the command after `--`, like a real bwrap
/// that made no namespace. The real wrapper (outer script, start
/// start token) is used, so the retry and the fallback are exercised.
#[cfg(target_os = "linux")]
struct FakeBwrapIsolation {
    exe: PathBuf,
}

#[cfg(target_os = "linux")]
#[async_trait::async_trait]
impl quark_core::Isolation for FakeBwrapIsolation {
    fn modes(&self) -> Vec<quark_core::IsolationMode> {
        vec![quark_core::IsolationMode::Native]
    }
    async fn wrap(
        &self,
        spec: &quark_core::isolation::ProcessSpec,
    ) -> quark_core::Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        Ok((spec.argv.clone(), spec.env.clone()))
    }
    async fn wrap_process_only_at(
        &self,
        spec: &quark_core::isolation::ProcessSpec,
        _exe: &std::path::Path,
    ) -> quark_core::Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        let iso = quark_isolation::HostIsolation::new(quark_isolation::Sandbox::Bubblewrap(
            self.exe.clone(),
        ));
        <quark_isolation::HostIsolation as quark_core::Isolation>::wrap_process_only_at(
            &iso, spec, &self.exe,
        )
        .await
    }
    async fn process_only_exe(&self) -> Result<PathBuf, String> {
        Ok(self.exe.clone())
    }
    async fn check_process_only(&self) -> Result<(), String> {
        Ok(())
    }
}

/// How many times the stand-in wrapper actually ran: one line per
/// run, appended when the stand-in starts, so a try whose program
/// never ran leaves no line.
#[cfg(target_os = "linux")]
fn wrapped_tries(env: &Env) -> usize {
    std::fs::read_to_string(env.dir.path().join("bwrap-count"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// On a process_only failure, print the warnings and, for each
/// session the PTY backend still holds, its exit code and last
/// screen lines. Killed tries are gone from the backend, so
/// this is evidence, not a full record.
#[cfg(target_os = "linux")]
async fn process_only_diagnostic(sup: &Supervisor, p: &ProjectId, t: &TaskId, test: &str) {
    eprintln!("--- process_only diagnostic: {test} ---");
    match sup.sessions().list().await {
        Ok(sessions) => {
            if sessions.is_empty() {
                eprintln!("sessions: (none listed)");
            }
            for session in &sessions {
                eprintln!(
                    "session {} alive={} exit_code={:?}",
                    session.id.0, session.alive, session.exit_code
                );
                match sup.sessions().snapshot(&session.id).await {
                    Ok(snap) => {
                        let text = String::from_utf8_lossy(&snap.bytes);
                        let last: Vec<&str> = text
                            .lines()
                            .filter(|line| !line.trim().is_empty())
                            .take(5)
                            .collect();
                        eprintln!("  last screen lines: {last:?}");
                    }
                    Err(e) => eprintln!("  snapshot failed: {e}"),
                }
            }
        }
        Err(e) => eprintln!("session list failed: {e}"),
    }
    match sup.task(p, t) {
        Some((_, worker)) => {
            if let Some(g) = &worker.current {
                eprintln!(
                    "generation {} session={} process_only={:?} exited={:?}",
                    g.id, g.session.0, g.process_only, g.exited
                );
            } else {
                eprintln!("generation: (none)");
            }
            eprintln!("warnings: {:?}", process_only_warning(sup, p, t));
        }
        None => eprintln!("task: (not found)"),
    }
    eprintln!("--- end diagnostic ---");
}

#[cfg(target_os = "linux")]
async fn fake_bwrap_supervisor(env: &Env, mode: &str) -> (Supervisor, PathBuf) {
    let mut config = env.config();
    let file = env.dir.path().join("process-only.json");
    config.process_only_file = Some(file.clone());
    quark_supervisor::process_only::write(&file, true).unwrap();
    let count = env.dir.path().join("bwrap-count");
    let exe = env.dir.path().join("fake-bwrap");
    let body = match mode {
        "bwrap_line" => format!(
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\necho ran >> {count}; n=$(wc -l < {count} | tr -d \" \")\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec sh -c \"$5\" sh \"$7\" sh -c 'echo \"bwrap: agent says so\"; echo ran >> {dir}/fake-ran; exit 1'\n",
            count = count.display(),
            dir = env.dir.path().display(),
        ),
        "ssh_once" => format!(
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\necho ran >> {count}; n=$(wc -l < {count} | tr -d \" \")\nfor fd in 3 4 5 6 7 8 9; do if [ -r /dev/fd/$fd ]; then c=$(wc -c <&$fd 2>/dev/null || echo 0); echo \"fd$fd:$c\" >> {dir}/ssh-fds-$n; fi; done\nif [ \"$n\" -eq 1 ]; then echo 'bwrap: Cannot bind mount /oldroot/ on /newroot/' >&2; exit 1; fi\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
            count = count.display(),
            dir = env.dir.path().display(),
        ),
        "exit_now" => format!(
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\necho ran >> {count}; n=$(wc -l < {count} | tr -d \" \")\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec sh -c \"$5\" sh \"$7\" sh -c 'echo ran >> {dir}/fake-ran; exit 1'\n",
            count = count.display(),
            dir = env.dir.path().display(),
        ),
        "no_claim" => format!(
            "#!/bin/sh\necho ran >> {count}; n=$(wc -l < {count} | tr -d \" \")\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexit 1\n",
            count = count.display(),
        ),
        "dir_token" => format!(
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\necho ran >> {count}; n=$(wc -l < {count} | tr -d \" \")\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nrm -f \"$7\"; mkdir \"$7\"\nexec \"$@\"\n",
            count = count.display(),
        ),
        _ => format!(
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\necho ran >> {count}; n=$(wc -l < {count} | tr -d \" \")\nfor a in \"$@\"; do case \"$a\" in */agent.sh) agent=1;; esac; done\nif [ -n \"$agent\" ]; then\n  if [ \"{mode}\" = \"always\" ] || {{ [ \"{mode}\" = \"once\" ] && [ \"$n\" -eq 1 ]; }}; then echo 'bwrap: Cannot bind mount /oldroot/ on /newroot/: Unable to remount recursively with correct flags: Invalid argument' >&2; exit 1; fi\nfi\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
            count = count.display(),
            mode = mode,
        ),
    };
    write_script(&exe, body);
    let sup = env
        .supervisor_with_isolation(
            Arc::new(PtySupervisor::new()),
            config,
            Arc::new(FakeBwrapIsolation { exe }),
        )
        .await;
    (sup, file)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_start_arguments_arrive_as_written_in_a_scope() {
    let dbus_reachable = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .map(|v| !v.is_empty() && v != "disabled:")
        .unwrap_or(false);
    if !std::env::var_os("XDG_RUNTIME_DIR")
        .map(|dir| std::path::Path::new(&dir).join("systemd/private").exists())
        .unwrap_or(false)
        && !dbus_reachable
    {
        eprintln!("SKIPPED process_only_start_arguments_arrive_as_written_in_a_scope: no user systemd manager");
        return;
    }
    let env = Env::new();
    let dir = env.dir.path().join("gen");
    std::fs::create_dir_all(&dir).unwrap();
    let out = env.dir.path().join("printed-args");
    let printer = env.dir.path().join("print-args");
    write_script(
        &printer,
        "#!/bin/sh\nout=$1; shift\nfor a in \"$@\"; do printf '%s\\0' \"$a\" >> \"$out\"; done\nsleep 600\n",
    );
    // A stand-in wrapper that runs the command after `--`.
    let exe = env.dir.path().join("fake-bwrap");
    write_script(
        &exe,
        "#!/bin/sh\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
    );
    let want: Vec<String> = [
        "${QUARK_ARGV_NAME}",
        "a${QUARK_ARGV_NAME}b",
        "$QUARK_ARGV_NAME",
        "x $QUARK_ARGV_NAME y",
        "$$",
        "a $$ b",
        "a${QUARK_ARGV_UNSET}b",
        "\\${X}",
        "say \"hi\"",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let token = quark_isolation::create_start_token(&dir).unwrap();
    let mut inner = vec![
        printer.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    ];
    inner.extend(want.iter().cloned());
    inner = quark_isolation::with_start_token(inner, &token);
    let spec = quark_core::isolation::ProcessSpec {
        argv: inner,
        cwd: env.repo.clone(),
        env: [("QUARK_ARGV_NAME".to_string(), "made-up-value".to_string())].into(),
        mode: quark_core::IsolationMode::Native,
        policy: Default::default(),
    };
    let iso =
        quark_isolation::HostIsolation::new(quark_isolation::Sandbox::Bubblewrap(exe.clone()));
    let (argv, session_env) =
        <quark_isolation::HostIsolation as quark_core::Isolation>::wrap_process_only_at(
            &iso, &spec, &exe,
        )
        .await
        .unwrap();
    let sup = PtySupervisor::new();
    let info = sup
        .create(&quark_core::session::SessionSpec {
            task: Some(TaskId::from("t1")),
            name: "t1".into(),
            cwd: env.repo.clone(),
            argv,
            env: session_env,
            size: quark_core::session::TermSize {
                cols: 200,
                rows: 50,
            },
            host: None,
        })
        .await
        .unwrap();
    eventually("the printer to write every argument", async || {
        std::fs::read(&out)
            .map(|bytes| {
                bytes
                    .split(|b| *b == 0)
                    .filter(|part| !part.is_empty())
                    .count()
                    == want.len()
            })
            .unwrap_or(false)
    })
    .await;
    let got: Vec<String> = std::fs::read(&out)
        .unwrap()
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    assert_eq!(got, want);
    sup.kill(&info.id).await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_wrapped_start_retried_once_runs_the_agent_once() {
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "once").await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    assert_eq!(g.process_only, Some(true));
    // The second try succeeded, so the stored start is wrapped
    // with the setting on and no fallback reason, and the API
    // form says so with no reason.
    assert_eq!(g.process_only_setting, Some(true));
    assert_eq!(g.process_only_fallback, None);
    assert_eq!(api_process_only(&g), quark_systems::ProcessOnly::wrapped());
    assert_eq!(
        serde_json::to_string(&api_process_only(&g)).unwrap(),
        r#"{"state":"wrapped"}"#
    );
    // The agent logged exactly one start, despite two bwrap tries.
    eventually("the agent to log its start", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.starts_with("args:"))
    })
    .await;
    let starts = received(&env, "t1", &g.id)
        .iter()
        .filter(|l| l.starts_with("args:"))
        .count();
    assert_eq!(starts, 1, "agent started {starts} times");
    // The retried try's session was ended: exactly one session
    // for this task remains.
    let sessions = sup.sessions().list().await.unwrap();
    assert_eq!(
        sessions
            .iter()
            .filter(|s| s.task == Some(t.clone()))
            .count(),
        1,
        "sessions for the task: {sessions:?}"
    );
    assert!(
        !process_only_warning(&sup, &p, &t)
            .iter()
            .any(|r| r.contains("process-only")),
        "warnings: {:?}",
        process_only_warning(&sup, &p, &t)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_wrapped_start_always_failing_falls_back_unwrapped_once() {
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "always").await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    assert_eq!(g.process_only, Some(false));
    // The stored start keeps the setting (from the last try) and
    // the fallback reason, and the API form is a fallback with it.
    assert_eq!(g.process_only_setting, Some(true));
    let fallback = g.process_only_fallback.clone().expect("fallback reason");
    assert!(
        fallback.contains("could not start the wrapper after 3 tries"),
        "fallback: {fallback}"
    );
    assert_eq!(
        api_process_only(&g),
        quark_systems::ProcessOnly::fallback(fallback.clone())
    );
    let api_json = serde_json::to_string(&api_process_only(&g)).unwrap();
    assert!(
        api_json.starts_with(r#"{"state":"fallback","reason":"#),
        "{api_json}"
    );
    assert!(
        api_json.contains("could not start the wrapper after 3 tries"),
        "{api_json}"
    );
    let warnings = process_only_warning(&sup, &p, &t);
    let warning = warnings
        .iter()
        .find(|r| r.contains("could not start the wrapper after 3 tries"))
        .unwrap_or_else(|| panic!("warnings: {warnings:?}"));
    // The warning carries bwrap's own last line, as plain text:
    // no terminal control codes from the screen.
    assert!(warning.contains("Cannot bind mount"), "warning: {warning}");
    assert!(
        !warning.chars().any(|c| c.is_control() && c != '\n'),
        "warning has control codes: {warning:?}"
    );
    // Three wrapped tries (the PTY scope may re-run a command
    // that ends before its scope is active; the token stops it
    // running the agent again), then one unwrapped start.
    let tries = wrapped_tries(&env);
    if tries < 3 {
        process_only_diagnostic(
            &sup,
            &p,
            &t,
            "process_only_wrapped_start_always_failing_falls_back_unwrapped_once",
        )
        .await;
    }
    assert!(tries >= 3, "wrapped tries: {tries}");
    eventually("the unwrapped agent to log its start", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.starts_with("args:"))
    })
    .await;
    let starts = received(&env, "t1", &g.id)
        .iter()
        .filter(|l| l.starts_with("args:"))
        .count();
    assert_eq!(starts, 1, "agent started {starts} times");
    // No token file or directory is left behind.
    assert!(
        !std::fs::read_dir(&g.dir).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("start-token-")),
        "token left in {}",
        g.dir.display()
    );
}

fn agent_starts(env: &Env, generation: &str) -> usize {
    received(env, "t1", generation)
        .iter()
        .filter(|l| l.starts_with("args:"))
        .count()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_wrapped_agent_that_ends_by_itself_starts_once_even_after_waiting() {
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "never").await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    if g.process_only != Some(true) {
        process_only_diagnostic(
            &sup,
            &p,
            &t,
            "process_only_wrapped_agent_that_ends_by_itself_starts_once_even_after_waiting",
        )
        .await;
    }
    assert_eq!(g.process_only, Some(true));
    eventually("the agent to log its start", async || {
        agent_starts(&env, &g.id) == 1
    })
    .await;
    sup.steer(&p, &t, "/exit", None).await.unwrap();
    eventually("the generation ended", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        agent_starts(&env, &g.id),
        1,
        "agent started again after ending"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_wrapped_agent_that_ends_after_a_stop_starts_once() {
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "never").await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    assert_eq!(g.process_only, Some(true));
    eventually("the agent to log its start", async || {
        agent_starts(&env, &g.id) == 1
    })
    .await;
    sup.cancel(&p, &t).await.unwrap();
    eventually("the generation ended", async || {
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.exited.is_some())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        agent_starts(&env, &g.id),
        1,
        "agent started again after a stop"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_agent_printing_bwrap_and_exiting_1_is_not_started_again() {
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "bwrap_line").await;
    // The agent runs once, prints a `bwrap:` line and exits 1:
    // spawn fails at the brief, but the wrapped start itself
    // must not be tried again.
    let _ = sup.spawn(env.request("t1")).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    // The agent ran exactly once, however many times the start
    // command itself was invoked (the PTY scope's direct restart
    // re-runs the same command with the same token; the token
    // stops the agent from running again).
    let ran = std::fs::read_to_string(env.dir.path().join("fake-ran")).unwrap_or_default();
    assert_eq!(ran.lines().count(), 1, "agent ran {ran:?}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_agent_that_ends_at_once_is_not_started_again() {
    // The agent claims its token, then ends at once on its own,
    // before the PTY scope is active. A direct re-run of the same
    // command (the scope's fallback, or a supervisor retry) must
    // not run the agent again: the token is already claimed.
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "exit_now").await;
    let _ = sup.spawn(env.request("t1")).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let ran = std::fs::read_to_string(env.dir.path().join("fake-ran")).unwrap_or_default();
    assert_eq!(ran.lines().count(), 1, "agent ran {ran:?}");
}

/// A session whose program has already ended: `input` answers
/// with the service's text (which carries the value on the
/// screen), `list` names the exit code, and `snapshot` replays
/// the screen. The supervisor must rebuild the reason from
/// those, not pass the service's text on.
struct EarlyExitBackend {
    screen: Vec<u8>,
    size: quark_core::session::TermSize,
    exit_code: Option<i32>,
    fail_snapshot: bool,
    fail_list: bool,
    alive: bool,
    info: std::sync::Mutex<Option<quark_core::session::SessionInfo>>,
}

struct EmptyStream;
#[async_trait::async_trait]
impl quark_core::session::OutputStream for EmptyStream {
    async fn next(&mut self) -> Option<quark_core::session::Output> {
        None
    }
}

#[async_trait::async_trait]
impl SessionBackend for EarlyExitBackend {
    fn name(&self) -> &'static str {
        "early-exit"
    }
    async fn create(
        &self,
        spec: &SessionSpec,
    ) -> quark_core::Result<quark_core::session::SessionInfo> {
        let info = quark_core::session::SessionInfo {
            id: quark_core::session::SessionId("early-1".into()),
            name: spec.name.clone(),
            task: spec.task.clone(),
            alive: self.alive,
            exit_code: self.exit_code,
            pid: None,
        };
        *self.info.lock().unwrap() = Some(info.clone());
        Ok(info)
    }
    async fn attach(
        &self,
        _id: &quark_core::session::SessionId,
    ) -> quark_core::Result<Box<dyn quark_core::session::OutputStream>> {
        Ok(Box::new(EmptyStream))
    }
    async fn input(
        &self,
        _id: &quark_core::session::SessionId,
        _bytes: &[u8],
    ) -> quark_core::Result<()> {
        // The service's own text, with the screen's value in it.
        let text = String::from_utf8_lossy(&self.screen).into_owned();
        Err(CoreError::Refused(format!(
            "the program has exited (exit code {}): {text}",
            self.exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".into())
        )))
    }
    async fn resize(
        &self,
        _id: &quark_core::session::SessionId,
        _size: quark_core::session::TermSize,
    ) -> quark_core::Result<()> {
        Ok(())
    }
    async fn snapshot(
        &self,
        _id: &quark_core::session::SessionId,
    ) -> quark_core::Result<quark_core::session::Snapshot> {
        if self.fail_snapshot {
            return Err(CoreError::Backend("no snapshot".into()));
        }
        Ok(quark_core::session::Snapshot {
            size: self.size,
            bytes: self.screen.clone(),
        })
    }
    async fn kill(&self, _id: &quark_core::session::SessionId) -> quark_core::Result<()> {
        Ok(())
    }
    async fn list(&self) -> quark_core::Result<Vec<quark_core::session::SessionInfo>> {
        if self.fail_list {
            return Err(CoreError::Backend("host out of reach".into()));
        }
        Ok(self.info.lock().unwrap().clone().into_iter().collect())
    }
}

fn early_exit_backend(
    screen: &str,
    cols: u16,
    exit_code: Option<i32>,
    fail_snapshot: bool,
) -> EarlyExitBackend {
    EarlyExitBackend {
        screen: screen.as_bytes().to_vec(),
        size: quark_core::session::TermSize { cols, rows: 24 },
        exit_code,
        fail_snapshot,
        fail_list: false,
        alive: false,
        info: std::sync::Mutex::new(None),
    }
}

async fn spawn_early_exit(env: &Env, backend: EarlyExitBackend) -> CoreError {
    let sup = env.supervisor(Arc::new(backend)).await;
    sup.spawn(env.request("t1")).await.unwrap_err()
}

#[tokio::test]
async fn early_exit_reason_names_the_code_and_harmless_line_not_the_value() {
    quark_redact::remember("plainvalue-Kq83zt-1");
    let env = Env::new();
    let err = spawn_early_exit(
        &env,
        early_exit_backend(
            "plainvalue-Kq83zt-1\nlast harmless line\n",
            80,
            Some(3),
            false,
        ),
    )
    .await;
    let msg = err.to_string();
    assert!(matches!(err, CoreError::Refused(_)), "{err:?}");
    assert!(msg.contains("exit code 3"), "{msg}");
    assert!(msg.contains("last harmless line"), "{msg}");
    assert!(!msg.contains("plainvalue-Kq83zt-1"), "{msg}");
    // The service's text is not passed on, twice or at all.
    assert_eq!(msg.matches("the program has exited").count(), 1, "{msg}");
}

#[tokio::test]
async fn early_exit_reason_strikes_a_value_wider_than_the_row() {
    let value = "plainvalue-Kq83zt-1-AAAAAAAAAAAAAAAAAAAA";
    quark_redact::remember(value);
    let env = Env::new();
    let err = spawn_early_exit(
        &env,
        early_exit_backend(
            &format!("{value}\nlast harmless line\n"),
            20,
            Some(3),
            false,
        ),
    )
    .await;
    let msg = err.to_string();
    assert!(msg.contains("exit code 3"), "{msg}");
    assert!(msg.contains("last harmless line"), "{msg}");
    assert!(!msg.contains(value), "{msg}");
    // Neither in one piece nor in parts: no row of the wrapped
    // value survives.
    for part in [
        "plainvalue-Kq83zt-1",
        "AAAAAAAAAAAAAAAAAAAA",
        "plainvalue",
        "Kq83zt",
    ] {
        assert!(!msg.contains(part), "part {part} in {msg}");
    }
}

#[tokio::test]
async fn early_exit_reason_redacts_a_key_over_several_lines() {
    let env = Env::new();
    let err = spawn_early_exit(
        &env,
        early_exit_backend(
            "-----BEGIN PRIVATE KEY-----\nsecret-middle-line-xyz\n-----END PRIVATE KEY-----\nlast harmless line\n",
            80,
            Some(2),
            false,
        ),
    )
    .await;
    let msg = err.to_string();
    assert!(msg.contains("exit code 2"), "{msg}");
    assert!(msg.contains("last harmless line"), "{msg}");
    assert!(!msg.contains("secret-middle-line-xyz"), "{msg}");
    assert!(!msg.contains("BEGIN PRIVATE KEY"), "{msg}");
}

#[tokio::test]
async fn early_exit_reason_without_a_snapshot_is_the_plain_sentence() {
    quark_redact::remember("plainvalue-Kq83zt-1");
    let env = Env::new();
    let err = spawn_early_exit(
        &env,
        early_exit_backend(
            "plainvalue-Kq83zt-1\nlast harmless line\n",
            80,
            Some(3),
            true,
        ),
    )
    .await;
    // Only the plain sentence: no screen lines, no value, and
    // not the service's text.
    let msg = err.to_string();
    assert!(
        msg.contains("the program has exited (exit code 3)"),
        "{msg}"
    );
    assert!(!msg.contains("last harmless line"), "{msg}");
    assert!(!msg.contains("plainvalue-Kq83zt-1"), "{msg}");
    assert_eq!(msg.matches("the program has exited").count(), 1, "{msg}");
}

#[tokio::test]
async fn early_exit_reason_with_an_unreadable_list_redacts_the_service_text_once() {
    quark_redact::remember("plainvalue-Kq83zt-1");
    let env = Env::new();
    let mut backend = early_exit_backend(
        "plainvalue-Kq83zt-1\nlast harmless line\n",
        80,
        Some(3),
        false,
    );
    backend.fail_list = true;
    let err = spawn_early_exit(&env, backend).await;
    let msg = err.to_string();
    // Whether the program ended cannot be told: the service's
    // text is passed on, redacted, with its kind named once.
    assert_eq!(msg.matches("refused:").count(), 1, "{msg}");
    assert!(!msg.contains("plainvalue-Kq83zt-1"), "{msg}");
    assert!(
        msg.contains("the program has exited (exit code 3)"),
        "{msg}"
    );
}

#[tokio::test]
async fn early_exit_reason_for_a_live_session_redacts_the_service_text_once() {
    quark_redact::remember("plainvalue-Kq83zt-1");
    let env = Env::new();
    let mut backend = early_exit_backend(
        "plainvalue-Kq83zt-1\nlast harmless line\n",
        80,
        Some(3),
        false,
    );
    backend.alive = true;
    let err = spawn_early_exit(&env, backend).await;
    let msg = err.to_string();
    assert_eq!(msg.matches("refused:").count(), 1, "{msg}");
    assert!(!msg.contains("plainvalue-Kq83zt-1"), "{msg}");
    assert!(
        msg.contains("the program has exited (exit code 3)"),
        "{msg}"
    );
}

#[tokio::test]
async fn early_exit_reason_from_a_real_pty_strikes_a_value_that_wraps() {
    // Through the real PTY service: the snapshot is a repaint of
    // the screen, and a value wider than the row wraps there.
    let value = "plainvalue-Kq83zt-1-AAAAAAAAAAAAAAAAAAAA";
    quark_redact::remember(value);
    let env = Env::new();
    write_script(
        &env.agent,
        format!("#!/bin/sh\necho '{value}'\necho 'last harmless line'\nexit 3\n"),
    );
    let mut config = env.config();
    config.size = quark_core::session::TermSize { cols: 20, rows: 10 };
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await;
    let err = sup.spawn(env.request("t1")).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("exit code 3"), "{msg}");
    assert!(msg.contains("last harmless line"), "{msg}");
    assert!(!msg.contains(value), "{msg}");
    for part in [
        "plainvalue-Kq83zt-1",
        "AAAAAAAAAAAAAAAAAAAA",
        "plainvalue",
        "Kq83zt",
    ] {
        assert!(!msg.contains(part), "part {part} in {msg}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_token_replaced_by_a_directory_fails_the_launch() {
    // The claim answers Unknown (a directory, not a missing
    // file): end the session, start nothing more, fail the
    // launch with a plain reason.
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "dir_token").await;
    let err = sup.spawn(env.request("t1")).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("could not tell whether the wrapped start ran its agent"),
        "err: {err}"
    );
    // The agent never ran: no generation dir got a received log.
    let mut found = Vec::new();
    let mut stack = vec![env.dir.path().join("state")];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(e.path());
                } else if e.file_name() == "received" {
                    found.push(e.path());
                }
            }
        }
    }
    assert!(found.is_empty(), "agent ran: {found:?}");
    // The claim failed, so the supervisor started nothing more:
    // at most the one try, plus a PTY-scope re-run of that same
    // command (which the token stops from running the agent).
    let tries = wrapped_tries(&env);
    assert!((1..=2).contains(&tries), "wrapped tries: {tries}");
    // No token file or folder of ours is left behind except the
    // directory that replaced the token (product code never
    // removes a directory).
    let mut leftovers = Vec::new();
    let mut stack = vec![env.dir.path().join("state")];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    if e.file_name().to_string_lossy().starts_with("start-token-") {
                        leftovers.push((e.path(), true));
                    }
                    stack.push(e.path());
                } else if e.file_name().to_string_lossy().starts_with("start-token-") {
                    leftovers.push((e.path(), false));
                }
            }
        }
    }
    assert_eq!(
        leftovers.len(),
        1,
        "token leftovers: {leftovers:?} (expected only the directory)"
    );
    assert!(
        leftovers[0].1,
        "leftover is not the directory: {leftovers:?}"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_inner_shell_that_never_claims_is_tried_again_then_unwrapped() {
    // The wrapper ends without the inner shell removing the
    // token: the supervisor claims it (the agent did not run),
    // tries again, and after 3 tries starts unwrapped.
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "no_claim").await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    assert_eq!(g.process_only, Some(false));
    assert_eq!(g.process_only_setting, Some(true));
    let fallback = g.process_only_fallback.clone().expect("fallback reason");
    assert!(
        fallback.contains("could not start the wrapper after 3 tries"),
        "fallback: {fallback}"
    );
    assert_eq!(
        api_process_only(&g),
        quark_systems::ProcessOnly::fallback(fallback)
    );
    let warnings = process_only_warning(&sup, &p, &t);
    assert!(
        warnings
            .iter()
            .any(|r| r.contains("could not start the wrapper after 3 tries")),
        "warnings: {warnings:?}"
    );
    eventually("the unwrapped agent to log its start", async || {
        agent_starts(&env, &g.id) == 1
    })
    .await;
    assert_eq!(agent_starts(&env, &g.id), 1);
    // Three wrapped tries in all before the unwrapped start (a
    // PTY-scope re-run of a try can add to the count).
    let tries = wrapped_tries(&env);
    if tries < 3 {
        process_only_diagnostic(
            &sup,
            &p,
            &t,
            "process_only_inner_shell_that_never_claims_is_tried_again_then_unwrapped",
        )
        .await;
    }
    assert!(tries >= 3, "wrapped tries: {tries}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_only_retried_start_reopens_the_ssh_files() {
    let env = Env::new();
    let (sup, _file) = fake_bwrap_supervisor(&env, "ssh_once").await;
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let g = w.current.unwrap();
    assert_eq!(g.process_only, Some(true));
    eventually("the agent to log its start", async || {
        agent_starts(&env, &g.id) == 1
    })
    .await;
    let second = env.dir.path().join("ssh-fds-2");
    let Some(second_text) = std::fs::read_to_string(&second).ok() else {
        eprintln!("SKIPPED process_only_retried_start_reopens_the_ssh_files: no ssh files opened on this host");
        return;
    };
    let first_text = std::fs::read_to_string(env.dir.path().join("ssh-fds-1")).unwrap_or_default();
    // The second try opened the ssh files afresh: same fds, same
    // byte counts as the first (which consumed its copies).
    assert_eq!(first_text, second_text, "ssh files not reopened complete");
    assert!(second_text.contains(':'));
}

#[tokio::test]
async fn process_only_broken_setting_file_starts_unwrapped_with_a_warning_naming_it() {
    let env = Env::new();
    let (sup, file) =
        fake_supervisor(&env, common::FakeProcessOnly::Usable, Some("{not json")).await;
    let (p, t) = ids("t1");
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let gen = w.current.unwrap();
    assert_eq!(gen.process_only, Some(false));
    assert!(
        gen.process_only_fallback
            .as_deref()
            .is_some_and(|r| r.contains(file.to_str().unwrap())),
        "fallback: {:?}",
        gen.process_only_fallback
    );
    let warnings = process_only_warning(&sup, &p, &t);
    assert!(
        warnings.iter().any(|r| r.contains(file.to_str().unwrap())),
        "warnings: {warnings:?}"
    );
}

#[tokio::test]
async fn process_only_setting_without_enabled_or_with_a_misspelled_key_warns() {
    for text in ["{}", r#"{"enable": true}"#] {
        let env = Env::new();
        let (sup, file) = fake_supervisor(&env, common::FakeProcessOnly::Usable, Some(text)).await;
        let (p, t) = ids("t1");
        let w = sup.spawn(env.request("t1")).await.unwrap();
        assert_eq!(w.current.unwrap().process_only, Some(false), "{text}");
        let warnings = process_only_warning(&sup, &p, &t);
        assert!(
            warnings.iter().any(|r| r.contains(file.to_str().unwrap())),
            "{text} warnings: {warnings:?}"
        );
    }
}

/// A stand-in `bwrap` for a Sandbox start, plus an isolation that
/// wraps with it. `wrap` (the unwrapped path) writes a marker
/// file, so a test can prove no Sandbox launch ever took it.
#[cfg(target_os = "linux")]
struct FakeSandboxIsolation {
    exe: PathBuf,
    marker: PathBuf,
    check_no: bool,
}

#[cfg(target_os = "linux")]
#[async_trait::async_trait]
impl quark_core::Isolation for FakeSandboxIsolation {
    fn modes(&self) -> Vec<quark_core::IsolationMode> {
        vec![
            quark_core::IsolationMode::Native,
            quark_core::IsolationMode::Sandbox,
        ]
    }
    fn sandbox_backend(&self) -> quark_core::SandboxBackend {
        quark_core::SandboxBackend::Bubblewrap
    }
    async fn sandbox_exe(&self) -> Result<PathBuf, String> {
        if self.check_no {
            Err("fake: no bubblewrap".into())
        } else {
            Ok(self.exe.clone())
        }
    }
    async fn wrap_sandbox_at(
        &self,
        spec: &quark_core::isolation::ProcessSpec,
        exe: &std::path::Path,
        token: &std::path::Path,
    ) -> quark_core::Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        let iso = quark_isolation::HostIsolation::new(quark_isolation::Sandbox::Bubblewrap(
            self.exe.clone(),
        ));
        <quark_isolation::HostIsolation as quark_core::Isolation>::wrap_sandbox_at(
            &iso, spec, exe, token,
        )
        .await
    }
    async fn wrap(
        &self,
        spec: &quark_core::isolation::ProcessSpec,
    ) -> quark_core::Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
        if spec.mode == quark_core::IsolationMode::Sandbox {
            std::fs::write(&self.marker, "unwrapped").unwrap();
        }
        Ok((spec.argv.clone(), spec.env.clone()))
    }
}

#[cfg(target_os = "linux")]
async fn fake_sandbox_supervisor(env: &Env, mode: &str) -> (Supervisor, PathBuf) {
    let count = env.dir.path().join("bwrap-count");
    let exe = env.dir.path().join("fake-bwrap");
    let body = match mode {
        "claim_then_exit" => format!(
            "#!/bin/sh\nn=$(cat {count} 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > {count}\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\n# $1=sh $2=-c $3=token script $4=sh $5=token: claim it, then end without the agent.\necho \"$5\" >> {dir}/tokens-seen\nexec sh -c \"$3\" sh \"$5\" sh -c 'exit 1'\n",
            count = count.display(),
            dir = env.dir.path().display()
        ),
        _ => format!(
            "#!/bin/sh\ncase \"$1\" in -*) ;; *) echo 'fake: first argument is not a flag' >&2; exit 1;; esac\nn=$(cat {count} 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > {count}\nfor a in \"$@\"; do case \"$a\" in */agent.sh) agent=1;; esac; done\nif [ -n \"$agent\" ]; then\n  if [ \"{mode}\" = \"always\" ] || {{ [ \"{mode}\" = \"once\" ] && [ \"$n\" -eq 1 ]; }}; then echo 'bwrap: Cannot bind mount /oldroot/ on /newroot/: Unable to remount recursively with correct flags: Invalid argument' >&2; exit 1; fi\nfi\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
            count = count.display(),
            mode = mode,
        ),
    };
    write_script(&exe, body);
    let marker = env.dir.path().join("unwrapped-wrap");
    let sup = env
        .supervisor_with_isolation(
            Arc::new(PtySupervisor::new()),
            env.config(),
            Arc::new(FakeSandboxIsolation {
                exe,
                marker,
                check_no: mode == "check_no",
            }),
        )
        .await;
    (sup, env.dir.path().join("process-only.json"))
}

#[cfg(target_os = "linux")]
fn sandbox_request(env: &Env, task: &str) -> SpawnRequest {
    let mut req = env.request(task);
    req.assignment.isolation = quark_core::IsolationMode::Sandbox;
    req
}

#[cfg(target_os = "linux")]
fn any_received(env: &Env) -> bool {
    fn walk(dir: &std::path::Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.filter_map(|e| e.ok()).any(|e| {
            let path = e.path();
            path.is_dir() && walk(&path) || path.file_name().is_some_and(|n| n == "received")
        })
    }
    walk(&env.dir.path().join("state"))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sandbox_start_retried_once_runs_the_agent_once_sandboxed() {
    let env = Env::new();
    let (sup, _) = fake_sandbox_supervisor(&env, "once").await;
    let w = sup.spawn(sandbox_request(&env, "t1")).await.unwrap();
    let g = w.current.unwrap();
    // A Sandbox start records no process-only setting or fallback:
    // the API form is unknown, not off.
    assert_eq!(g.process_only, Some(false));
    assert_eq!(g.process_only_setting, None);
    assert_eq!(g.process_only_fallback, None);
    assert_eq!(api_process_only(&g), quark_systems::ProcessOnly::unknown());
    eventually("the agent to log its start", async || {
        received(&env, "t1", &g.id)
            .iter()
            .any(|l| l.starts_with("args:"))
    })
    .await;
    assert_eq!(agent_starts(&env, &g.id), 1);
    assert_eq!(
        std::fs::read_to_string(env.dir.path().join("bwrap-count"))
            .unwrap()
            .trim(),
        "2"
    );
    // The retried try's session was ended: exactly one session
    // for this task remains.
    let (_, t) = ids("t1");
    let sessions = sup.sessions().list().await.unwrap();
    assert_eq!(
        sessions
            .iter()
            .filter(|s| s.task == Some(t.clone()))
            .count(),
        1,
        "sessions for the task: {sessions:?}"
    );
    assert!(!env.dir.path().join("unwrapped-wrap").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sandbox_start_that_claims_the_token_is_not_tried_again() {
    let env = Env::new();
    let (sup, _) = fake_sandbox_supervisor(&env, "claim_then_exit").await;
    // The try ends the moment it claims the token, before the
    // brief is typed, so the spawn may fail after that one try.
    let _ = sup.spawn(sandbox_request(&env, "t1")).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    // The PTY scope may re-run the finished command, but only
    // with the same (already claimed) token: one distinct token
    // means the supervisor never made a second try.
    let seen = std::fs::read_to_string(env.dir.path().join("tokens-seen")).unwrap();
    let distinct: std::collections::BTreeSet<&str> = seen.lines().collect();
    assert_eq!(distinct.len(), 1, "tokens seen: {seen:?}");
    assert!(!any_received(&env));
    assert!(!env.dir.path().join("unwrapped-wrap").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sandbox_start_always_failing_fails_with_the_reason_and_no_unwrapped_start() {
    let env = Env::new();
    let (sup, _) = fake_sandbox_supervisor(&env, "always").await;
    let err = sup.spawn(sandbox_request(&env, "t1")).await.unwrap_err();
    let text = err.to_string();
    assert!(text.contains("sandbox isolation could not start"), "{text}");
    assert!(text.contains("Cannot bind mount"), "{text}");
    // Three wrapped tries (a re-run of a finished command by the
    // PTY scope can add one more; the token stops the agent).
    let tries: usize = std::fs::read_to_string(env.dir.path().join("bwrap-count"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(tries >= 3, "wrapped tries: {tries}");
    assert!(!any_received(&env), "an unwrapped agent would have logged");
    assert!(!env.dir.path().join("unwrapped-wrap").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sandbox_becomes_usable_without_a_restart_when_the_probe_starts_working() {
    // A stand-in `bwrap` that fails the probe for its first
    // three invocations, then works. The supervisor is built
    // once, with a HostIsolation pointed at the stand-in's
    // folder and no probe-cache interval: the first Sandbox
    // spawn names the reason, the second starts the agent
    // sandboxed, with no restart.
    let env = Env::new();
    let count = env.dir.path().join("bwrap-count");
    let exe = env.dir.path().join("bwrap");
    write_script(
        &exe,
        format!(
            "#!/bin/sh\nn=$(cat {count} 2>/dev/null || echo 0); n=$((n + 1)); echo \"$n\" > {count}\nif [ \"$n\" -le 3 ]; then echo 'bwrap: Cannot bind mount /oldroot/ on /newroot/' >&2; exit 1; fi\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
            count = count.display()
        ),
    );
    let iso = quark_isolation::HostIsolation::for_path(
        quark_isolation::Sandbox::None,
        Some(env.dir.path().as_os_str().to_os_string()),
        Duration::ZERO,
    );
    let sup = env
        .supervisor_with_isolation(Arc::new(PtySupervisor::new()), env.config(), Arc::new(iso))
        .await;
    let err = sup.spawn(sandbox_request(&env, "t1")).await.unwrap_err();
    assert!(err.to_string().contains("Cannot bind mount"), "{err}");
    let w = sup.spawn(sandbox_request(&env, "t2")).await.unwrap();
    let g = w.current.unwrap();
    eventually("the agent to log its start", async || {
        received(&env, "t2", &g.id)
            .iter()
            .any(|l| l.starts_with("args:"))
    })
    .await;
    assert_eq!(
        received(&env, "t2", &g.id)
            .iter()
            .filter(|l| l.starts_with("args:"))
            .count(),
        1
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sandbox_start_with_no_bwrap_fails_naming_the_reason() {
    let env = Env::new();
    let (sup, _) = fake_sandbox_supervisor(&env, "check_no").await;
    let err = sup.spawn(sandbox_request(&env, "t1")).await.unwrap_err();
    assert!(err.to_string().contains("no bubblewrap"), "{err}");
    assert!(!any_received(&env));
    assert!(!env.dir.path().join("unwrapped-wrap").exists());
}

/// Memory for the worker-access tests: one known entry.
struct FixedMemory;

#[async_trait::async_trait]
impl quark_worker::ProjectMemory for FixedMemory {
    async fn memories(
        &self,
        _project: &quark_core::ProjectId,
    ) -> quark_core::Result<std::collections::BTreeMap<String, String>> {
        Ok(std::collections::BTreeMap::from([(
            "gates".to_string(),
            "Run the gates.".to_string(),
        )]))
    }
}

/// The token the supervisor gave `gen` (written by the fake agent
/// into its own generation directory, atomically). Never printed.
/// A launch being recorded does not mean the shell has run yet,
/// so wait for the file to be there and complete.
async fn worker_token(gen: &quark_supervisor::Generation) -> String {
    let path = gen.dir.join("token");
    eventually("the worker's token file", async || {
        std::fs::read_to_string(&path).is_ok_and(|s| !s.trim().is_empty())
    })
    .await;
    std::fs::read_to_string(&path).unwrap().trim().to_string()
}

async fn http_call(
    app: &axum::Router,
    method: axum::http::Method,
    uri: &str,
    token: Option<&str>,
    body: &str,
) -> (axum::http::StatusCode, serde_json::Value, String) {
    use tower::ServiceExt;
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(tok) = token {
        req = req.header("authorization", format!("Bearer {tok}"));
    }
    let req = req.body(axum::body::Body::from(body.to_string())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (status, json, text)
}

fn worker_app(sup: &Supervisor) -> axum::Router {
    quark_worker::router(sup.recorder())
}

/// A hook, a report over MCP and a memory read, all with `gen`'s
/// own token. Memory gets no end grace, so it proves full access.
async fn access_works(sup: &Supervisor, gen: &quark_supervisor::Generation) {
    let app = worker_app(sup);
    let token = worker_token(gen).await;
    let (s, _, _) = http_call(
        &app,
        axum::http::Method::POST,
        &format!("/hooks/t1/{}/turn_end", gen.id),
        Some(&token),
        "",
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::OK, "hook with the token");
    let (s, b, _) = http_call(
        &app,
        axum::http::Method::POST,
        &format!("/mcp/t1/{}", gen.id),
        Some(&token),
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"report","arguments":{"state":"working","note":"access check"}}}"#,
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::OK, "MCP report");
    assert_eq!(b["result"]["isError"], false, "MCP report accepted: {b}");
    let (s, _, text) = http_call(
        &app,
        axum::http::Method::GET,
        &format!("/memory/t1/{}?key=gates", gen.id),
        Some(&token),
        "",
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::OK, "memory with the token");
    assert_eq!(text, "Run the gates.");
}

/// A session backend that, once `hold` is set, starts the session
/// for real and then holds `create` until the test lets it go, so
/// `Launched` is recorded late while the agent is already up.
struct HeldCreate {
    inner: Arc<PtySupervisor>,
    hold: Arc<std::sync::atomic::AtomicBool>,
    release: tokio::sync::watch::Sender<bool>,
}

impl HeldCreate {
    fn release(&self) {
        self.release.send_replace(true);
    }
}

#[async_trait::async_trait]
impl quark_core::session::SessionBackend for HeldCreate {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    async fn create(
        &self,
        spec: &quark_core::session::SessionSpec,
    ) -> quark_core::Result<quark_core::session::SessionInfo> {
        let info = self.inner.create(spec).await?;
        if self.hold.load(std::sync::atomic::Ordering::SeqCst) {
            let mut released = self.release.subscribe();
            let _ = released.wait_for(|released| *released).await;
        }
        Ok(info)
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
    fn unknown(&self, id: &quark_core::session::SessionId) -> bool {
        self.inner.unknown(id)
    }
    async fn list(&self) -> quark_core::Result<Vec<quark_core::session::SessionInfo>> {
        self.inner.list().await
    }
}

/// The newest generation directory (other than `except`) whose agent
/// has written its token file.
fn token_dir(env: &Env, except: &str) -> Option<(String, String)> {
    let root = env.dir.path().join("state/p/t1");
    for entry in std::fs::read_dir(&root).ok()?.flatten() {
        let gen = entry.file_name().to_string_lossy().into_owned();
        if gen == except {
            continue;
        }
        let token = entry.path().join("token");
        if let Ok(text) = std::fs::read_to_string(&token) {
            if !text.trim().is_empty() {
                return Some((gen, text.trim().to_string()));
            }
        }
    }
    None
}

/// A call from a generation whose session is up but whose `Launched`
/// has not been recorded yet (a slow host) is refused and records
/// nothing; once the launch lands, the same token works and the
/// brief is typed.
#[tokio::test]
async fn a_call_before_its_launch_is_recorded_is_refused_then_works() {
    use std::sync::atomic::Ordering;
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (release, _) = tokio::sync::watch::channel(false);
    let held = Arc::new(HeldCreate {
        inner: pty,
        hold: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        release,
    });
    let mut config = env.config();
    // So launches hand the worker its access token.
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    let sup = Arc::new(
        env.supervisor_with(held.clone(), config)
            .await
            .with_memory(Arc::new(FixedMemory))
            .with_launch_grace(std::time::Duration::from_millis(200)),
    );
    let (p, t) = ids("t1");
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    eventually("the first brief", async || {
        received(&env, "t1", &first.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
    // Hold the next `create` after the session is up: the agent
    // writes its token, but `Launched` is not recorded until release.
    held.hold.store(true, Ordering::SeqCst);
    let sup2 = sup.clone();
    let p2 = p.clone();
    let t2 = t.clone();
    let relaunching =
        tokio::spawn(async move { sup2.relaunch(&p2, &t2, Relaunch::default()).await });
    // The session is up: a new generation has written its token.
    let (gen_id, token) = eventually_result("the new worker's token", async || {
        token_dir(&env, &first.id)
    })
    .await;
    let app = worker_app(&sup);
    // Both early calls are answered while `create` is still held,
    // so the refusals cannot be a race with the launch landing.
    for event in ["ready", "turn_end"] {
        let (s, b, _) = http_call(
            &app,
            axum::http::Method::POST,
            &format!("/hooks/t1/{gen_id}/{event}"),
            Some(&token),
            "",
        )
        .await;
        assert_eq!(s, axum::http::StatusCode::CONFLICT, "early {event}: {b}");
        assert!(
            b["error"]
                .as_str()
                .is_some_and(|e| e.contains("does not know")),
            "early {event}: {b}"
        );
    }
    // Nothing from the new generation was recorded.
    let events = env.log().read(Seq::ZERO, 1000).await.unwrap();
    let recorded: Vec<_> = events
        .iter()
        .filter(|e| e.kind.as_str() == quark_core::event::kinds::WORKER)
        .filter_map(|e| e.decode::<quark_core::worker::WorkerEnvelope>().ok())
        .filter(|e| e.generation == gen_id)
        .collect();
    assert!(recorded.is_empty(), "early calls recorded: {recorded:?}");
    held.release();
    relaunching.await.unwrap().unwrap();
    // `Launched` is recorded before the later calls.
    eventually("the new generation", async || {
        sup.task(&p, &t)
            .unwrap()
            .1
            .current
            .is_some_and(|g| g.id == gen_id)
    })
    .await;
    let gen = sup.task(&p, &t).unwrap().1.current.unwrap();
    access_works(&sup, &gen).await;
    eventually("the brief", async || {
        received(&env, "t1", &gen.id)
            .iter()
            .any(|l| l == "Fix the parser.")
    })
    .await;
}

/// `eventually` that returns what it waited for.
async fn eventually_result<T: Send + 'static>(
    what: &str,
    mut f: impl AsyncFnMut() -> Option<T> + Send,
) -> T {
    for _ in 0..100 {
        if let Some(v) = f().await {
            return v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}")
}

/// Park the first generation in review, then wake it by a message.
/// Returns the first and woken generations.
async fn park_and_wake(
    env: &Env,
    sup: &Supervisor,
    p: &ProjectId,
    t: &TaskId,
) -> (quark_supervisor::Generation, quark_supervisor::Generation) {
    let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
    access_works(sup, &first).await;
    sup.steer(p, t, "ship it", None).await.unwrap();
    eventually("parked in review", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(p, t).unwrap();
        record.state == TaskState::InReview && w.parked_since().is_some()
    })
    .await;
    sup.steer(p, t, "fix the failing check", None)
        .await
        .unwrap();
    unparked(sup, p, t).await;
    let (record, w) = sup.task(p, t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let woken = w.current.unwrap();
    assert_ne!(woken.id, first.id);
    assert_eq!(woken.cause, Cause::Wake);
    (first, woken)
}

/// A library sink that accepts everything, for access tests.
struct AcceptingLibrary;

#[async_trait::async_trait]
impl quark_worker::ArtifactSink for AcceptingLibrary {
    async fn publish(
        &self,
        _: &ProjectId,
        _: &TaskId,
        _: quark_worker::ArtifactRequest,
    ) -> quark_core::Result<String> {
        Ok("Published.".into())
    }
}

/// (a) The host is out of reach, so cancelling records nothing but
/// the transition: the binding must still say cancelled, and the
/// worker's token must be refused for a report and for memory.
#[tokio::test]
async fn a_cancel_on_an_unreachable_host_cuts_access_at_once() {
    let env = Env::new();
    let (sup, _host) = asleep(&env).await;
    let sup = sup
        .with_memory(Arc::new(FixedMemory))
        .with_artifacts(Arc::new(AcceptingLibrary));
    let (p, t) = ids("t1");
    let gen = sup.task(&p, &t).unwrap().1.current.unwrap();
    let token = worker_token(&gen).await;
    sup.cancel(&p, &t).await.unwrap();
    // No tick, no refresh: the transition itself must have brought
    // the Fleet up to date.
    assert!(sup.recorder().binding(&t).await.unwrap().cancelled);
    let app = worker_app(&sup);
    let (s, _, _) = http_call(
        &app,
        axum::http::Method::GET,
        &format!("/memory/t1/{}?key=gates", gen.id),
        Some(&token),
        "",
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::CONFLICT);
    let (s, b, _) = http_call(
        &app,
        axum::http::Method::POST,
        &format!("/mcp/t1/{}", gen.id),
        Some(&token),
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"report","arguments":{"state":"working"}}}"#,
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::OK);
    assert_eq!(b["result"]["isError"], true);
}

/// (b) The host is out of reach, so completing records nothing but
/// the transition: memory and artifacts are refused at once, while
/// a report within the end grace still passes.
#[tokio::test]
async fn a_landing_on_an_unreachable_host_cuts_reads_but_keeps_the_grace() {
    let env = Env::new();
    let host = Arc::new(Sleepy {
        there: HereAsThere {
            root: env.dir.path().join("there"),
            reads: Arc::default(),
        },
        pty: Arc::new(PtySupervisor::new()),
        up: true.into(),
        wakes: true.into(),
    });
    let sup = env.supervisor(host.clone()).await.with_hosts(host.clone());
    let (p, t) = ids("t1");
    let mut req = env.request("t1");
    req.assignment.host = Some(quark_core::HostId::from("m1"));
    let gen = sup.spawn(req).await.unwrap().current.unwrap();
    sup.steer(&p, &t, "ship it", None).await.unwrap();
    eventually("in review", async || {
        sup.tick().await.unwrap();
        sup.task(&p, &t).unwrap().0.state == TaskState::InReview
    })
    .await;
    let sup = sup
        .with_memory(Arc::new(FixedMemory))
        .with_artifacts(Arc::new(AcceptingLibrary));
    let token = worker_token(&gen).await;
    host.set(false, false);
    sup.complete(&p, &t).await.unwrap();
    let binding = sup.recorder().binding(&t).await.unwrap();
    assert!(binding.landed_at.is_some());
    let app = worker_app(&sup);
    let (s, _, _) = http_call(
        &app,
        axum::http::Method::GET,
        &format!("/memory/t1/{}?key=gates", gen.id),
        Some(&token),
        "",
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::CONFLICT);
    let (s, b, _) = http_call(
        &app,
        axum::http::Method::POST,
        &format!("/mcp/t1/{}", gen.id),
        Some(&token),
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"artifact","arguments":{"content":"x","name":"x.md"}}}"#,
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::OK);
    assert_eq!(b["result"]["isError"], true);
    // Within the grace a report still passes.
    let (s, b, _) = http_call(
        &app,
        axum::http::Method::POST,
        &format!("/mcp/t1/{}", gen.id),
        Some(&token),
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"report","arguments":{"state":"working"}}}"#,
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::OK);
    assert_eq!(b["result"]["isError"], false);
}

#[tokio::test]
async fn a_parked_worker_has_access_again_after_a_wake() {
    let env = Env::new();
    let sup = parking(&env, true).await.with_memory(Arc::new(FixedMemory));
    let (p, t) = ids("t1");
    let (_first, woken) = park_and_wake(&env, &sup, &p, &t).await;
    access_works(&sup, &woken).await;
}

#[tokio::test]
async fn the_old_token_is_stopped_after_a_wake_and_the_new_one_is_undisturbed() {
    let env = Env::new();
    let sup = parking(&env, true).await.with_memory(Arc::new(FixedMemory));
    let (p, t) = ids("t1");
    let (first, woken) = park_and_wake(&env, &sup, &p, &t).await;
    let app = worker_app(&sup);
    let old = worker_token(&first).await;
    // Memory gets no grace: the old generation is refused, and the
    // refusal says the worker was stopped.
    let (s, _, text) = http_call(
        &app,
        axum::http::Method::GET,
        &format!("/memory/t1/{}?key=gates", first.id),
        Some(&old),
        "",
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::CONFLICT);
    assert!(text.contains("this worker was stopped"), "{text}");
    // A report from the old generation changes nothing in the task.
    let before = sup.task(&p, &t).unwrap().0.state;
    let (s, b, _) = http_call(
        &app,
        axum::http::Method::POST,
        &format!("/mcp/t1/{}", first.id),
        Some(&old),
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"report","arguments":{"state":"blocked","note":"old worker"}}}"#,
    )
    .await;
    assert_eq!(s, axum::http::StatusCode::OK);
    // Within the end grace a report from the old generation is
    // recorded, then refused as replaced; it still changes nothing.
    assert_eq!(b["result"]["isError"], true);
    assert_eq!(sup.task(&p, &t).unwrap().0.state, before);
    // The new generation is undisturbed.
    access_works(&sup, &woken).await;
}

#[tokio::test]
async fn a_parked_worker_has_access_again_after_a_restart_and_a_wake() {
    let env = Env::new();
    let (p, t) = ids("t1");
    {
        let sup = parking(&env, true).await.with_memory(Arc::new(FixedMemory));
        let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
        access_works(&sup, &first).await;
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("parked in review", async || {
            sup.tick().await.unwrap();
            let (record, w) = sup.task(&p, &t).unwrap();
            record.state == TaskState::InReview && w.parked_since().is_some()
        })
        .await;
    }
    // Quark restarts while the worker is parked.
    let sup = parking(&env, true).await.with_memory(Arc::new(FixedMemory));
    sup.recover().await.unwrap();
    sup.steer(&p, &t, "fix the failing check", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let woken = w.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    access_works(&sup, &woken).await;
}

#[tokio::test]
async fn a_running_worker_keeps_access_after_a_quark_restart() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (p, t) = ids("t1");
    let first = {
        let mut config = env.config();
        config.worker_urls = Some(quark_supervisor::WorkerUrls {
            base: "http://127.0.0.1:9/worker".into(),
        });
        let sup = env
            .supervisor_with(pty.clone(), config)
            .await
            .with_memory(Arc::new(FixedMemory));
        let first = sup.spawn(env.request("t1")).await.unwrap().current.unwrap();
        sup.steer(&p, &t, "ship it", None).await.unwrap();
        eventually("in review", async || {
            sup.tick().await.unwrap();
            sup.task(&p, &t).unwrap().0.state == TaskState::InReview
        })
        .await;
        access_works(&sup, &first).await;
        first
    };
    let mut config = env.config();
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_memory(Arc::new(FixedMemory));
    sup.tick().await.unwrap();
    let w = sup.task(&p, &t).unwrap().1;
    assert_eq!(w.current.as_ref().unwrap().id, first.id, "same generation");
    access_works(&sup, &w.current.unwrap()).await;
}

#[tokio::test]
async fn a_parked_worker_woken_by_an_answer_has_access_again() {
    let env = Env::new();
    let sup = parking(&env, true).await.with_memory(Arc::new(FixedMemory));
    let (p, t) = ids("t1");
    sup.spawn(env.request("t1")).await.unwrap();
    sup.steer(&p, &t, "ask now", None).await.unwrap();
    eventually("parked on its decision", async || {
        sup.tick().await.unwrap();
        let (record, w) = sup.task(&p, &t).unwrap();
        record.state == TaskState::NeedsDecision && w.parked_since().is_some()
    })
    .await;
    sup.answer(&p, &t, "k1", "left", "user", None)
        .await
        .unwrap();
    unparked(&sup, &p, &t).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::Running);
    let woken = w.current.unwrap();
    assert_eq!(woken.cause, Cause::Wake);
    access_works(&sup, &woken).await;
}

#[tokio::test]
async fn a_recovered_worker_in_review_has_access_again() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let mut config = env.config();
    config.worker_urls = Some(quark_supervisor::WorkerUrls {
        base: "http://127.0.0.1:9/worker".into(),
    });
    let sup = env
        .supervisor_with(pty.clone(), config)
        .await
        .with_conversations(Arc::new(Logged))
        .with_memory(Arc::new(FixedMemory));
    let (p, t) = ids("t1");
    let first = in_review_with_unread_steer(&sup, &env, &pty, &p, &t).await;
    pty.kill(&first.session).await.unwrap();
    new_generation(&sup, &p, &t, &first.id).await;
    let (record, w) = sup.task(&p, &t).unwrap();
    assert_eq!(record.state, TaskState::InReview);
    let recovered = w.current.unwrap();
    assert_eq!(recovered.cause, Cause::Recover);
    access_works(&sup, &recovered).await;
}

/// A supervisor restarted over the same event log must read back
/// exactly how each worker was started: wrapped, unwrapped because
/// the setting is off, or unwrapped with the fallback reason.
#[tokio::test]
async fn process_only_start_survives_a_supervisor_restart() {
    for (name, behaviour, file_text, want_wrapped, want_setting, want_reason) in [
        (
            "wrapped",
            common::FakeProcessOnly::Usable,
            None,
            Some(true),
            Some(true),
            None,
        ),
        (
            "fallback",
            common::FakeProcessOnly::CheckNo,
            None,
            Some(false),
            Some(true),
            Some("fake: no bubblewrap"),
        ),
        (
            "off",
            common::FakeProcessOnly::Usable,
            Some(r#"{"enabled": false}"#),
            Some(false),
            Some(false),
            None,
        ),
    ] {
        let env = Env::new();
        let (sup, _file) = fake_supervisor(&env, behaviour, file_text).await;
        let (p, t) = ids("t1");
        sup.spawn(env.request("t1")).await.unwrap();
        drop(sup);
        // Restart: a fresh supervisor over the same event log.
        let mut config = env.config();
        config.process_only_file = Some(env.dir.path().join("process-only.json"));
        let sup = env
            .supervisor_with_isolation(
                Arc::new(PtySupervisor::new()),
                config,
                Arc::new(common::FakeIsolation(behaviour)),
            )
            .await;
        let gen = sup.task(&p, &t).unwrap().1.current.unwrap();
        assert_eq!(gen.process_only, want_wrapped, "{name}");
        assert_eq!(gen.process_only_setting, want_setting, "{name}");
        if let Some(want) = want_reason {
            assert!(
                gen.process_only_fallback
                    .as_deref()
                    .is_some_and(|r| r.contains(want)),
                "{name}: fallback {:?}",
                gen.process_only_fallback
            );
        } else {
            assert_eq!(gen.process_only_fallback, None, "{name}");
        }
    }
}

/// A worker on a worker host is not wrapped, even with the setting
/// on: its start records neither wrapped nor a fallback.
#[tokio::test]
async fn process_only_worker_host_start_records_neither() {
    let env = Env::new();
    let file = env.dir.path().join("process-only.json");
    quark_supervisor::process_only::write(&file, true).unwrap();
    let mode = Arc::new(std::sync::Mutex::new(HostMode::Gone(
        quark_harness::opencode::Claimed::Live,
    )));
    let place = Arc::new(ScriptedPlace {
        dir: env.dir.path().join("host-state"),
        mode: mode.clone(),
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    });
    let mut config = env.config();
    config.process_only_file = Some(file);
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_hosts(Arc::new(ScriptedHosts {
            place: place.clone(),
        }));
    let gen = scripted_spawn(&env, &sup).await;
    assert_eq!(gen.process_only, None);
    assert_eq!(gen.process_only_fallback, None);
}

/// A launch without a setting file has no answer to "was it on":
/// the record says neither wrapped nor that the setting was off.
#[tokio::test]
async fn process_only_without_a_setting_file_is_unknown() {
    let env = Env::new();
    let sup = env
        .supervisor_with_isolation(
            Arc::new(PtySupervisor::new()),
            env.config(),
            Arc::new(common::FakeIsolation(common::FakeProcessOnly::Usable)),
        )
        .await;
    let w = sup.spawn(env.request("t1")).await.unwrap();
    let gen = w.current.unwrap();
    // Unwrapped, but with no setting recorded: not `off`, unknown.
    assert_eq!(gen.process_only, Some(false));
    assert_eq!(gen.process_only_setting, None);
    assert_eq!(gen.process_only_fallback, None);
}
