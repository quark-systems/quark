//! Which OpenCode sessions get settled when a worker ends, with a
//! fake settle behind the trait: the settle itself (mark, live watch,
//! providers) is covered by the unit tests and the isolated-home
//! reproduction; here the supervisor decides, in the background.

mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::{eventually, Env};
use quark_core::{ProjectId, SessionBackend, TaskId};
use quark_sessions::pty::PtySupervisor;
use quark_supervisor::{opencode_settle::SettleOutcome, Conversations, OpencodeSettle, Supervisor};

struct AlwaysConversations;

impl Conversations for AlwaysConversations {
    fn exists(
        &self,
        _manifest: &quark_core::harness::HarnessManifest,
        _cwd: &std::path::Path,
        _env: &std::collections::BTreeMap<String, String>,
        _since: Option<std::time::SystemTime>,
    ) -> bool {
        true
    }
    fn session_exists(
        &self,
        _manifest: &quark_core::harness::HarnessManifest,
        _session: &str,
    ) -> bool {
        true
    }
}

fn ids(task: &str) -> (ProjectId, TaskId) {
    (ProjectId::from("p"), TaskId::from(task))
}

struct RecordingSettle(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl OpencodeSettle for RecordingSettle {
    async fn settle(&self, session: &str) -> SettleOutcome {
        self.0.lock().unwrap().push(session.to_string());
        SettleOutcome::Settled
    }
}

async fn settle_sup(env: &Env) -> (Supervisor, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor(Arc::new(PtySupervisor::new()))
        .await
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    (sup, calls)
}

fn oc_request(env: &Env, task: &str) -> quark_supervisor::SpawnRequest {
    let mut req = env.request(task);
    req.assignment.harness = "oc".into();
    req
}

fn agent_session(sup: &Supervisor, p: &ProjectId, t: &TaskId) -> String {
    sup.task(p, t)
        .unwrap()
        .1
        .current
        .unwrap()
        .agent_session
        .expect("oc generation has a session id")
}

#[tokio::test]
async fn a_finished_worker_is_settled() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "finish").await.unwrap();
    eventually("settled", async || {
        sup.tick().await.unwrap();
        calls.lock().unwrap().contains(&session)
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_worker_is_settled() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.cancel(&p, &t).await.unwrap();
    eventually("settled", async || calls.lock().unwrap().contains(&session)).await;
}

#[tokio::test]
async fn a_relaunched_workers_earlier_session_is_settled() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let old = agent_session(&sup, &p, &t);
    sup.relaunch(&p, &t, Default::default()).await.unwrap();
    let new = agent_session(&sup, &p, &t);
    assert_ne!(old, new);
    eventually("old session settled", async || {
        calls.lock().unwrap().contains(&old)
    })
    .await;
    assert!(
        !calls.lock().unwrap().contains(&new),
        "the live replacement is not settled"
    );
}

#[tokio::test]
async fn a_parked_worker_is_settled() {
    let env = Env::new();
    let mut config = env.config();
    config.park_after = Some(std::time::Duration::ZERO);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sup = env
        .supervisor_with(Arc::new(PtySupervisor::new()), config)
        .await
        .with_conversations(Arc::new(AlwaysConversations))
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.steer(&p, &t, "ship it").await.unwrap();
    eventually("settled after parking", async || {
        sup.tick().await.unwrap();
        calls.lock().unwrap().contains(&session)
    })
    .await;
}

#[tokio::test]
async fn a_killed_workers_session_is_settled_at_the_next_start() {
    let env = Env::new();
    let pty = Arc::new(PtySupervisor::new());
    let (sup, calls, session) = {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let sup = env
            .supervisor_with(pty.clone(), env.config())
            .await
            .with_settle(Arc::new(RecordingSettle(calls.clone())));
        let (p, t) = ids("t1");
        sup.spawn(oc_request(&env, "t1")).await.unwrap();
        let session = agent_session(&sup, &p, &t);
        // Killed out from under the supervisor: no stop runs.
        let session_id = sup.task(&p, &t).unwrap().1.current.unwrap().session.clone();
        pty.kill(&session_id).await.unwrap();
        (sup, calls, session)
    };
    drop(sup);
    // A fresh supervisor on the same log, as at quarkd start.
    let sup2 = env
        .supervisor_with(pty, env.config())
        .await
        .with_settle(Arc::new(RecordingSettle(calls.clone())));
    sup2.recover().await.unwrap();
    eventually("settled at start", async || {
        calls.lock().unwrap().contains(&session)
    })
    .await;
}

#[tokio::test]
async fn a_live_session_is_never_queued() {
    let env = Env::new();
    let (sup, calls) = settle_sup(&env).await;
    let (p, t) = ids("t1");
    sup.spawn(oc_request(&env, "t1")).await.unwrap();
    let session = agent_session(&sup, &p, &t);
    sup.queue_settle(&session);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(calls.lock().unwrap().is_empty(), "live session queued");
}
