//! The dispatcher end to end over the in-memory log, with a fake host
//! supervisor that records `Started` the way the real one does.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use quark_core::event::kinds;
use quark_core::fake::{MemoryEventLog, MemoryHosts};
use quark_core::host::{Capacity, Health, Host, HostRegistry, Platform, RuntimeKind};
use quark_core::isolation::IsolationMode;
use quark_core::task::TaskEvent;
use quark_core::telemetry::{HostSample, QuarkDisk};
use quark_core::verify::{Change, MainHealth, Permit, Verdict};
use quark_core::{EventLog, HostId, MergeGuard, NewEvent, ProjectId, Result, TaskId};
use quark_dispatch::classify::{Answer, Classification};
use quark_dispatch::{
    Controls, DispatchConfig, DispatchEvent, Dispatcher, FixedConfig, FixedQuota, Given, IdlePool,
    Parts, PoolAccount, Profile, ProviderFamilies, QuotaSnapshot, Request, Settings, Spawner,
    Stage, StaticAccounts,
};
use quark_supervisor::SpawnRequest;
use time::OffsetDateTime;

#[derive(Clone)]
struct FakeHosts {
    log: MemoryEventLog,
    spawned: Arc<Mutex<Vec<(HostId, SpawnRequest)>>>,
}

#[async_trait]
impl Spawner for FakeHosts {
    async fn spawn(&self, host: &HostId, request: SpawnRequest) -> Result<()> {
        // As the one supervisor records it: from this machine, wherever
        // the worker runs.
        let started = NewEvent::typed(
            "mac".into(),
            request.project.clone(),
            Some(request.task.clone()),
            kinds::TASK,
            &TaskEvent::Started {
                generation: "g1".into(),
            },
        )?;
        self.log.append(started).await?;
        self.spawned.lock().unwrap().push((host.clone(), request));
        Ok(())
    }

    async fn has(&self, _: &HostId, _: &ProjectId, task: &TaskId) -> Result<bool> {
        Ok(self
            .spawned
            .lock()
            .unwrap()
            .iter()
            .any(|(_, r)| &r.task == task))
    }
}

#[derive(Default)]
struct Guard(Mutex<Option<String>>);

#[async_trait]
impl MergeGuard for Guard {
    async fn main_health(&self, _: &ProjectId) -> Result<MainHealth> {
        Ok(MainHealth::Green)
    }
    async fn may_merge(&self, _: &Change, _: &Verdict) -> Result<Permit> {
        Ok(Permit::Allow)
    }
    async fn may_dispatch(&self, _: &ProjectId, _: &TaskId) -> Result<Permit> {
        Ok(match self.0.lock().unwrap().clone() {
            None => Permit::Allow,
            Some(reason) => Permit::Deny { reason },
        })
    }
}

#[derive(Default)]
struct Pool(Mutex<Vec<HostId>>);

#[async_trait]
impl IdlePool for Pool {
    async fn prune_idle(&self, host: &HostId) -> Result<String> {
        self.0.lock().unwrap().push(host.clone());
        Ok("pruned 2 idle worktrees".into())
    }
}

const RULES: &str = r#"{"classifier":{"provider":"system1"},
  "rules":[{"when":"anything","use":[{"harness":"claude","model":"claude-sonnet-5","pool":"team"},{"harness":"codex"}]}],
  "default":{"harness":"claude"}}"#;

fn host(id: &str, max: u32) -> Host {
    Host {
        id: id.into(),
        name: id.into(),
        runtime: RuntimeKind::Local,
        platform: Platform {
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        capacity: Capacity {
            cpus: 8,
            memory_bytes: 16 << 30,
            disk_bytes: 100 << 30,
            max_workers: max,
        },
        health: Health::Healthy,
        projects: Vec::new(),
        tasks: Vec::new(),
    }
}

fn quota(claude: f64, codex: f64) -> QuotaSnapshot {
    let p = |name: &str, sp: f64| {
        serde_json::json!({"provider": name, "quotaSemantics": {"status": "known", "effectiveAvailability": [
            {"scope": "all_models", "status": "known", "effectivePercentRemaining": 60,
             "runway": {"status": "ok"}, "selection": {"spendPriority": sp}}]}})
    };
    QuotaSnapshot::from_value(
        &serde_json::json!({"providers": [p("claude", claude), p("codex", codex)]}),
    )
    .unwrap()
}

fn answer(choice: &str, confidence: f64) -> Classification {
    Classification::Answered {
        answer: Answer {
            choice: choice.into(),
            confidence,
            probabilities: Default::default(),
            model: None,
            latency_ms: None,
            input_tokens: None,
            output_tokens: None,
        },
    }
}

fn request(title: &str) -> Request {
    Request {
        title: title.into(),
        brief: format!("Do {title}."),
        repo: PathBuf::from("/repo"),
        branch: format!("quark/{title}"),
        base: None,
        isolation: IsolationMode::Native,
        policy: Default::default(),
        env: BTreeMap::from([("A".to_string(), "1".to_string())]),
        profile: None,
    }
}

fn accounts() -> StaticAccounts {
    StaticAccounts(BTreeMap::from([(
        "claude".to_string(),
        vec![
            PoolAccount {
                id: "default-claude".into(),
                default: true,
                launchable: true,
                ready: true,
                ..PoolAccount::default()
            },
            PoolAccount {
                id: "acc_work".into(),
                pools: vec!["team".into()],
                launchable: true,
                ready: true,
                env: BTreeMap::from([("CLAUDE_CONFIG_DIR".to_string(), "/acc/work".to_string())]),
                ..PoolAccount::default()
            },
        ],
    )]))
}

struct FakePressure(Arc<Mutex<Option<quark_dispatch::PressureSample>>>);

impl quark_dispatch::PressureSource for FakePressure {
    fn read(&self) -> Option<quark_dispatch::PressureSample> {
        *self.0.lock().unwrap()
    }
}

struct Rig {
    log: MemoryEventLog,
    hosts: Arc<MemoryHosts>,
    fake: FakeHosts,
    guard: Arc<Guard>,
    hold: Option<quark_dispatch::Hold>,
    pool: Arc<Pool>,
    pressure: Arc<Mutex<Option<quark_dispatch::PressureSample>>>,
}

impl Rig {
    async fn new() -> Self {
        let log = MemoryEventLog::new();
        let hosts = Arc::new(MemoryHosts::default());
        hosts.register(host("mac", 1)).await.unwrap();
        Self {
            fake: FakeHosts {
                log: log.clone(),
                spawned: Arc::default(),
            },
            log,
            hosts,
            guard: Arc::default(),
            hold: None,
            pool: Arc::default(),
            pressure: Arc::default(),
        }
    }

    async fn dispatcher(
        &self,
        classification: Classification,
        unhealthy_after: Duration,
    ) -> Dispatcher {
        self.dispatcher_with(RULES, classification, unhealthy_after)
            .await
    }

    async fn dispatcher_with(
        &self,
        rules: &str,
        classification: Classification,
        unhealthy_after: Duration,
    ) -> Dispatcher {
        Dispatcher::open(
            Parts {
                log: Arc::new(self.log.clone()),
                host: "mac".into(),
                configs: Arc::new(FixedConfig(DispatchConfig::parse(rules).unwrap())),
                classifier: Arc::new(Given(classification)),
                quota: Arc::new(FixedQuota(Some(quota(0.8, 0.3)))),
                families: ProviderFamilies::builtin(),
                accounts: Arc::new(accounts()),
                hosts: self.hosts.clone(),
                spawner: Arc::new(self.fake.clone()),
                guard: Some(self.guard.clone()),
                hold: self.hold.clone(),
                pool: Some(self.pool.clone()),
                pressure: Some(Arc::new(FakePressure(self.pressure.clone()))),
            },
            Settings {
                unhealthy_after,
                ..Settings::default()
            },
        )
        .await
        .unwrap()
    }

    fn kinds(&self) -> Vec<String> {
        self.log
            .events()
            .into_iter()
            .filter(|e| e.kind.prefix() == "dispatch")
            .map(|e| e.kind.0)
            .collect()
    }

    async fn sample(&self, host: &str, free_gib: u64) {
        let s = HostSample {
            host: host.into(),
            ts: OffsetDateTime::now_utc(),
            cpu: 0.1,
            memory_used_bytes: 0,
            memory_total_bytes: 16 << 30,
            memory_pressure: 0.1,
            disk_free_bytes: free_gib << 30,
            quark_disk: QuarkDisk::default(),
            usage: Vec::new(),
        };
        self.log
            .append(quark_hosts::recorder::sample_event(&s).unwrap())
            .await
            .unwrap();
    }

    async fn finish(&self, task: &str) {
        let e = NewEvent::typed(
            "mac".into(),
            "p".into(),
            Some(task.into()),
            kinds::TASK,
            &TaskEvent::Completed,
        )
        .unwrap();
        self.log.append(e).await.unwrap();
    }
}

#[tokio::test]
async fn resolves_chooses_an_account_and_places_by_capacity() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;

    let stage = d
        .submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    let Stage::Chosen { choice } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(choice.profile.harness, "claude");
    assert_eq!(choice.account.as_deref(), Some("acc_work"));

    d.submit("p".into(), "t2".into(), request("two"))
        .await
        .unwrap();
    assert!(d
        .submit("p".into(), "t2".into(), request("two"))
        .await
        .is_err());

    let t = d.tick().await.unwrap();
    assert_eq!((t.placed, t.spawned, t.held), (1, 1, 1));
    {
        let spawned = rig.fake.spawned.lock().unwrap();
        let a = &spawned[0].1.assignment;
        assert_eq!(spawned[0].1.task.as_str(), "t1");
        assert_eq!(a.harness, "claude");
        assert_eq!(a.model.as_deref(), Some("claude-sonnet-5"));
        assert_eq!(a.env["A"], "1");
        assert_eq!(a.env["CLAUDE_CONFIG_DIR"], "/acc/work");
    }
    // Still full: the hold is not recorded again.
    d.tick().await.unwrap();
    let held = rig.kinds().iter().filter(|k| *k == "dispatch.held").count();
    assert_eq!(held, 1);
    let pending = d.pending().await.unwrap();
    assert_eq!(
        pending[0].held.as_deref(),
        Some("host mac is full (1 of 1 workers)")
    );

    rig.finish("t1").await;
    let t = d.tick().await.unwrap();
    assert_eq!(t.spawned, 1);
    assert!(d.pending().await.unwrap().is_empty());
}

#[tokio::test]
async fn workers_count_against_the_host_they_were_placed_on() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let mut remote = host("nyc", 1);
    remote.projects = vec!["p".into()];
    rig.hosts.register(remote).await.unwrap();
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    for t in ["t1", "t2"] {
        d.submit("p".into(), t.into(), request(t)).await.unwrap();
    }
    let t = d.tick().await.unwrap();
    // p is pinned to nyc, which takes one worker: the second waits even
    // though the Mac has room.
    assert_eq!((t.spawned, t.held), (1, 1));
    assert_eq!(rig.fake.spawned.lock().unwrap()[0].0.as_str(), "nyc");
    d.tick().await.unwrap();
    assert_eq!(rig.fake.spawned.lock().unwrap().len(), 1);
    rig.finish("t1").await;
    assert_eq!(d.tick().await.unwrap().spawned, 1);
}

#[tokio::test]
async fn escalations_wait_for_the_coordinator() {
    let rig = Rig::new().await;
    let d = rig
        .dispatcher(answer("rule_1", 0.2), Duration::from_secs(600))
        .await;
    let stage = d
        .submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    let Stage::Escalated { reason } = stage else {
        panic!("{stage:?}");
    };
    assert!(reason.contains("ambiguous"), "{reason}");
    // The rules as they are now, so the coordinator matches against them
    // and not against rules it remembers, with the classifier's leaning.
    assert!(
        reason.contains("dispatch rules as they are now")
            && reason.contains("rule_1: anything")
            && reason.contains("default: ")
            && reason.contains("The classifier leaned to rule_1 0.20"),
        "{reason}"
    );
    assert_eq!(d.tick().await.unwrap().placed, 0);

    let mut codex = Profile::new("codex");
    codex.effort = Some("high".into());
    d.choose(&"p".into(), &"t1".into(), codex).await.unwrap();
    let t = d.tick().await.unwrap();
    assert_eq!(t.spawned, 1);
    // No sample yet: placed by worker count, with a note.
    let placed = rig
        .log
        .events()
        .into_iter()
        .find(|e| e.kind.as_str() == "dispatch.placed")
        .unwrap();
    let DispatchEvent::Placed { notes, .. } = placed.decode().unwrap() else {
        panic!();
    };
    assert!(notes[0].contains("no telemetry sample"));
}

/// RULES with no classifier: the coordinator matches the rule.
const NO_CLASSIFIER: &str = r#"{"classifier":{"provider":"none"},
  "rules":[{"name":"docs","when":"Documentation only.","use":{"harness":"codex","effort":"low"}},
           {"when":"anything","use":[{"harness":"claude","model":"claude-sonnet-5","pool":"team"},{"harness":"codex"}]}],
  "default":{"harness":"claude","effort":"high"}}"#;

fn resolutions(log: &MemoryEventLog) -> Vec<quark_dispatch::Resolution> {
    log.events()
        .into_iter()
        .filter(|e| e.kind.as_str() == "dispatch.resolved")
        .map(|e| match e.decode().unwrap() {
            DispatchEvent::Resolved { resolution } => resolution,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[tokio::test]
async fn with_no_classifier_the_coordinator_matches_a_rule() {
    let rig = Rig::new().await;
    let never = answer("rule_1", 1.0);
    let d = rig
        .dispatcher_with(NO_CLASSIFIER, never, Duration::from_secs(600))
        .await;

    // Escalated with the rules to match.
    let stage = d
        .submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    let Stage::Escalated { reason } = stage else {
        panic!("{stage:?}");
    };
    assert!(
        reason.contains("rule_1 (docs): Documentation only.")
            && reason.contains("rule_2: anything")
            && reason.contains("default: ")
            && reason.contains("choose_profile"),
        "{reason}"
    );

    // An unknown rule is refused and the task still waits.
    let err = d
        .choose_rule(&"p".into(), &"t1".into(), "rule_9")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("rule_2: anything"), "{err}");

    // The matched rule's candidates are selected on quota, as a classifier
    // answer's would be: claude ranks first, in its pool's account.
    let stage = d
        .choose_rule(&"p".into(), &"t1".into(), "rule_2")
        .await
        .unwrap();
    let Stage::Chosen { choice } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(choice.profile.harness, "claude");
    assert_eq!(choice.account.as_deref(), Some("acc_work"));
    let r = resolutions(&rig.log).pop().unwrap();
    assert_eq!(r.rule.as_deref(), Some("rule_2"));
    assert!(r.answer.is_none());
    assert_eq!(r.notes[0], "the coordinator matched rule_2");

    // Started with the rule named up front, by its name.
    let stage = d
        .submit_rule("p".into(), "t2".into(), request("two"), "Docs")
        .await
        .unwrap();
    let Stage::Chosen { choice } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(choice.profile.harness, "codex");
    assert_eq!(
        resolutions(&rig.log).pop().unwrap().rule.as_deref(),
        Some("rule_1")
    );
    assert!(d
        .submit_rule("p".into(), "t3".into(), request("three"), "nope")
        .await
        .is_err());
}

#[tokio::test]
async fn a_configured_classifier_decides_over_the_coordinators_rule() {
    let rig = Rig::new().await;
    let d = rig
        .dispatcher_with(
            r#"{"classifier":{"provider":"ollama","model":"d1"},
              "rules":[{"name":"docs","when":"Documentation only.","use":{"harness":"codex"}},
                       {"when":"anything","use":{"harness":"claude"}}],
              "default":{"harness":"claude"}}"#,
            answer("rule_1", 0.9),
            Duration::from_secs(600),
        )
        .await;
    let stage = d
        .submit_rule("p".into(), "t1".into(), request("one"), "rule_2")
        .await
        .unwrap();
    let Stage::Chosen { choice } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(choice.profile.harness, "codex");
    let r = resolutions(&rig.log).pop().unwrap();
    assert_eq!(r.rule.as_deref(), Some("rule_1"));
    assert!(r.answer.is_some(), "the classifier was asked");
}

#[tokio::test]
async fn the_coordinators_match_keeps_the_classifier_that_did_not_decide() {
    let rig = Rig::new().await;
    let d = rig
        .dispatcher_with(
            r#"{"classifier":{"provider":"ollama","model":"d1"},
              "rules":[{"name":"docs","when":"Documentation only.","use":{"harness":"codex"}},
                       {"when":"anything","use":{"harness":"claude"}}],
              "default":{"harness":"claude"}}"#,
            answer("rule_1", 0.3),
            Duration::from_secs(600),
        )
        .await;
    // Below the floor: the coordinator is asked.
    let stage = d
        .submit_rule("p".into(), "t1".into(), request("one"), "rule_2")
        .await
        .unwrap();
    assert!(matches!(stage, Stage::Escalated { .. }), "{stage:?}");
    let stage = d
        .choose_rule(&"p".into(), &"t1".into(), "rule_2")
        .await
        .unwrap();
    let Stage::Chosen { choice } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(choice.profile.harness, "claude");
    let r = resolutions(&rig.log).pop().unwrap();
    assert_eq!(r.rule.as_deref(), Some("rule_2"));
    assert_eq!(r.notes[0], "the coordinator matched rule_2");
    assert!(
        r.notes[1].starts_with(quark_dispatch::CLASSIFIER_ESCALATED)
            && r.notes[1].contains("below floor 0.6"),
        "{:?}",
        r.notes
    );
    assert_eq!(r.answer.map(|a| a.choice).as_deref(), Some("rule_1"));
}

#[tokio::test]
async fn with_no_classifier_and_no_rules_the_default_applies() {
    let rig = Rig::new().await;
    let d = rig
        .dispatcher_with(
            r#"{"classifier":{"provider":"none"},"rules":[],"default":{"harness":"claude","effort":"high"}}"#,
            answer("rule_1", 1.0),
            Duration::from_secs(600),
        )
        .await;
    let stage = d
        .submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    let Stage::Chosen { choice } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(choice.profile.effort.as_deref(), Some("high"));
    let r = resolutions(&rig.log).pop().unwrap();
    assert_eq!(r.rule.as_deref(), Some("default"));
    assert_eq!(r.notes[0], quark_dispatch::ONLY_DEFAULT);
}

#[tokio::test]
async fn low_memory_holds_new_work_until_there_is_room() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let full = Arc::new(AtomicBool::new(true));
    let mut rig = Rig::new().await;
    let asked = full.clone();
    rig.hold = Some(Arc::new(move || {
        asked.load(Ordering::SeqCst).then(|| "no memory".into())
    }));
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    d.submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    for _ in 0..2 {
        let t = d.tick().await.unwrap();
        assert_eq!((t.spawned, t.held), (0, 1));
    }
    let held = rig.kinds().iter().filter(|k| *k == "dispatch.held").count();
    assert_eq!(held, 1, "the same reason is recorded once");
    assert_eq!(
        d.pending().await.unwrap()[0].held.as_deref(),
        Some("no memory")
    );
    full.store(false, Ordering::SeqCst);
    assert_eq!(d.tick().await.unwrap().spawned, 1);
}

#[tokio::test]
async fn red_main_holds_new_work() {
    let rig = Rig::new().await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    *rig.guard.0.lock().unwrap() = Some("main is red: ci failed at abc123".into());
    d.submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    assert_eq!(d.tick().await.unwrap().held, 1);
    assert!(rig.fake.spawned.lock().unwrap().is_empty());
    *rig.guard.0.lock().unwrap() = None;
    assert_eq!(d.tick().await.unwrap().spawned, 1);
}

#[tokio::test]
async fn a_new_dispatcher_finishes_what_a_crash_left() {
    let rig = Rig::new().await;
    // A request recorded but never resolved.
    let e = NewEvent::typed(
        "mac".into(),
        "p".into(),
        Some("t1".into()),
        "dispatch.requested",
        &DispatchEvent::Requested {
            request: request("one"),
        },
    )
    .unwrap();
    rig.log.append(e).await.unwrap();
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    let t = d.tick().await.unwrap();
    assert_eq!((t.resolved, t.spawned), (1, 1));

    // A placement the host took but the dispatcher never confirmed.
    let mut lost = request("two");
    lost.profile = Some(Profile::new("codex"));
    rig.hosts.register(host("mac", 0)).await.unwrap();
    d.submit("p".into(), "t2".into(), lost).await.unwrap();
    let placed = NewEvent::typed(
        "mac".into(),
        "p".into(),
        Some("t2".into()),
        "dispatch.placed",
        &DispatchEvent::Placed {
            host: "mac".into(),
            notes: Vec::new(),
        },
    )
    .unwrap();
    rig.log.append(placed).await.unwrap();
    let again = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    let t = again.tick().await.unwrap();
    assert_eq!(t.spawned, 1);
    assert_eq!(rig.fake.spawned.lock().unwrap().len(), 2);
    assert!(again.pending().await.unwrap().is_empty());
}

#[tokio::test]
async fn prunes_low_disk_once_and_raises_unhealthy_hosts_once() {
    let rig = Rig::new().await;
    rig.hosts.register(host("ssh-box", 4)).await.unwrap();
    rig.sample("mac", 1).await;
    let d = rig.dispatcher(answer("rule_1", 0.9), Duration::ZERO).await;
    rig.hosts
        .set_health(
            &"ssh-box".into(),
            Health::Unreachable {
                reason: "no route".into(),
            },
        )
        .await
        .unwrap();
    d.submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();

    let t = d.tick().await.unwrap();
    assert_eq!((t.pruned, t.alerts, t.held), (1, 1, 1));
    let t = d.tick().await.unwrap();
    assert_eq!((t.pruned, t.alerts), (0, 0));
    assert_eq!(rig.pool.0.lock().unwrap().len(), 1);

    rig.hosts
        .set_health(&"ssh-box".into(), Health::Healthy)
        .await
        .unwrap();
    rig.sample("mac", 50).await;
    let t = d.tick().await.unwrap();
    assert_eq!(t.spawned, 1);
    assert!(rig.kinds().contains(&"dispatch.host_recovered".to_string()));
}

#[tokio::test]
async fn a_parked_worker_frees_its_slot_until_it_wakes() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    for t in ["t1", "t2", "t3"] {
        d.submit("p".into(), t.into(), request(t)).await.unwrap();
    }
    let t = d.tick().await.unwrap();
    assert_eq!((t.spawned, t.held), (1, 2));

    let supervisor = |e: quark_supervisor::SupervisorEvent| {
        NewEvent::typed(
            "mac".into(),
            "p".into(),
            Some("t1".into()),
            e.kind().as_str(),
            &e,
        )
        .unwrap()
    };
    // t1's worker waits in review and is parked: t2 takes its slot.
    rig.log
        .append(supervisor(quark_supervisor::SupervisorEvent::Parked {
            generation: "g1".into(),
            idle_secs: 600,
            stopped_mid: false,
            background_command: None,
        }))
        .await
        .unwrap();
    assert_eq!(d.tick().await.unwrap().spawned, 1);

    // t1 wakes: it counts again, so t3 waits for a slot.
    rig.log
        .append(supervisor(quark_supervisor::SupervisorEvent::Launched {
            generation: "g2".into(),
            session: quark_core::session::SessionId("s".into()),
            backend: "pty".into(),
            cause: quark_supervisor::Cause::Wake,
            dir: "/state".into(),
            harness: "claude".into(),
            model: None,
            effort: None,
            agent_session: None,
            token_hash: None,
            start_id: None,
            process_only: None,
            process_only_setting: None,
            process_only_fallback: None,
        }))
        .await
        .unwrap();
    rig.finish("t2").await;
    assert_eq!(d.tick().await.unwrap().spawned, 0);
    rig.finish("t1").await;
    assert_eq!(d.tick().await.unwrap().spawned, 1);
}

#[tokio::test]
async fn the_coordinator_can_take_one_of_a_rules_own_candidates() {
    let rig = Rig::new().await;
    let d = rig
        .dispatcher_with(
            NO_CLASSIFIER,
            answer("rule_1", 1.0),
            Duration::from_secs(600),
        )
        .await;
    let stage = d
        .submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    assert!(matches!(stage, Stage::Escalated { .. }), "{stage:?}");

    // Numbered from 1 in the rule's order, by the rule's id or name.
    let err = d
        .choose_candidate(&"p".into(), &"t1".into(), "rule_2", 3)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("1 claude:claude-sonnet-5, 2 codex:-"),
        "{err}"
    );
    assert!(d
        .choose_candidate(&"p".into(), &"t1".into(), "nope", 1)
        .await
        .is_err());
    let stage = d
        .choose_candidate(&"p".into(), &"t1".into(), "rule_2", 2)
        .await
        .unwrap();
    let Stage::Chosen { choice } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(choice.profile.harness, "codex");
}

#[test]
fn an_escalated_rule_lists_its_candidates_with_their_verdicts() {
    use quark_dispatch::dispatcher::escalation_reason;
    use quark_dispatch::resolve::{Candidate, Resolution, Status, Verdict};

    let config = DispatchConfig::parse(
        r#"{"rules":[{"name":"Complex","when":"Big work.","use":[
              {"harness":"bob"},{"harness":"kiro","model":"claude-opus-5.5","effort":"medium"}]}],
            "default":{"harness":"claude"}}"#,
    )
    .unwrap();
    let mut r = Resolution::error(String::new());
    r.status = Status::Escalate;
    r.reason = Some("first eligible candidate bob:- has unverifiable quota evidence".into());
    r.rule = Some("rule_1".into());
    let mut answer = match answer("rule_1", 0.9) {
        Classification::Answered { answer } => answer,
        Classification::Failed { .. } => unreachable!(),
    };
    answer.probabilities = BTreeMap::from([("rule_1".into(), 0.9), ("default".into(), 0.1)]);
    r.answer = Some(answer);
    r.candidates = vec![Candidate {
        profile: Profile::new("bob"),
        provider: Some("bob".into()),
        verdict: Verdict::Unranked {
            reason: "quota unverifiable".into(),
            unknown: true,
        },
        scope: None,
        percent_remaining: None,
        runway: None,
        spend_priority: None,
        bounds: Vec::new(),
        overage_active: false,
    }];

    let reason = escalation_reason(&r, Some(&config));
    assert!(
        reason.starts_with("dispatch resolution is escalate: first eligible candidate bob")
            && reason.contains("rule_1 (Complex): Big work.")
            && reason.contains("The classifier leaned to rule_1 (Complex) 0.90, default 0.10.")
            && reason.contains(
                "rule_1 (Complex)'s candidates, in its order: 1 bob:- (quota unverifiable); \
                 2 kiro:claude-opus-5.5 effort medium."
            )
            && reason.contains("`candidate`"),
        "{reason}"
    );

    // An ambiguous answer lists no candidates: the rule was not matched.
    r.status = Status::Ambiguous;
    assert!(!escalation_reason(&r, Some(&config)).contains("candidates, in its order"));
    // Rules that cannot be read are said so.
    assert!(escalation_reason(&r, None).contains("could not be read"));
}

#[tokio::test]
async fn a_paused_or_full_project_waits_and_the_backlog_is_counted_back() {
    let rig = Rig::new().await;
    rig.hosts.register(host("ssh-box", 4)).await.unwrap();
    rig.sample("mac", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    let paused = Controls {
        paused: true,
        ..Controls::default()
    };
    let (p, engine) = (ProjectId::from("p"), ProjectId::engine());
    d.set_controls(&engine, paused).await.unwrap();
    for t in ["t1", "t2", "t3"] {
        d.submit("p".into(), t.into(), request(t)).await.unwrap();
    }
    let t = d.tick().await.unwrap();
    assert_eq!((t.spawned, t.held), (0, 3));
    let held = d.pending().await.unwrap()[0].held.clone();
    assert_eq!(held.as_deref(), Some(quark_dispatch::dispatcher::PAUSED));

    // Resumed, but this Project runs one worker at a time.
    d.set_controls(&engine, Controls::default()).await.unwrap();
    let one = Controls {
        paused: false,
        max_workers: Some(1),
        ..Controls::default()
    };
    d.set_controls(&p, one).await.unwrap();
    let t = d.tick().await.unwrap();
    assert_eq!((t.spawned, t.held), (1, 2));
    let held = d.pending().await.unwrap()[0].held.clone().unwrap();
    assert!(held.contains("already runs 1 of its 1 workers"), "{held}");
    let none = Controls {
        paused: false,
        max_workers: Some(0),
        ..Controls::default()
    };
    assert!(d.set_controls(&p, none).await.is_err());

    // A new dispatcher on the same log remembers the controls. Three waited
    // at once in the last step, though two do now; none did before.
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    let step = Duration::from_secs(300);
    let q = d.queue(Some(&p), step, 3).await.unwrap();
    assert!(!q.paused);
    assert_eq!(q.projects, BTreeMap::from([(p, one)]));
    let waiting: Vec<u32> = q.backlog.iter().map(|b| b.1).collect();
    assert_eq!(waiting, [0, 0, 3]);
    let other = d.queue(Some(&"q".into()), step, 3).await.unwrap();
    assert!(other.projects.is_empty() && other.backlog.iter().all(|b| b.1 == 0));
}

#[tokio::test]
async fn machine_overload_holds_new_workers_and_start_anyway_lifts_it() {
    let rig = Rig::new().await;
    rig.hosts.register(host("b", 4)).await.unwrap();
    rig.sample("mac", 50).await;
    rig.sample("b", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    d.submit("p".into(), "t1".into(), request("t1"))
        .await
        .unwrap();
    let t = d.tick().await.unwrap();
    assert_eq!((t.spawned, t.held), (1, 0));
    d.submit("p".into(), "t2".into(), request("t2"))
        .await
        .unwrap();
    *rig.pressure.lock().unwrap() = Some(quark_dispatch::PressureSample {
        memory_avg10: 30.0,
        memory_avg60: 20.0,
        io_avg10: 0.0,
        io_avg60: 0.0,
        available_fraction: Some(0.5),
    });
    let t = d.tick().await.unwrap();
    assert_eq!((t.spawned, t.held), (0, 1));
    let held = d.pending().await.unwrap()[0].held.clone().unwrap();
    assert!(held.contains("this machine is overloaded"), "{held}");
    assert!(held.contains("start by themselves"), "{held}");
    d.start_anyway();
    let t = d.tick().await.unwrap();
    assert_eq!(t.spawned, 1);
}

#[tokio::test]
async fn the_machine_limit_holds_across_projects() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    d.set_controls(
        &ProjectId::engine(),
        Controls {
            machine_max_workers: Some(1),
            ..Controls::default()
        },
    )
    .await
    .unwrap();
    d.submit("p".into(), "t1".into(), request("t1"))
        .await
        .unwrap();
    d.submit("q".into(), "t2".into(), request("t2"))
        .await
        .unwrap();
    let t = d.tick().await.unwrap();
    assert_eq!((t.spawned, t.held), (1, 1));
    let held = d.pending().await.unwrap()[0].held.clone().unwrap();
    assert!(
        held.contains("this machine already runs 1 of its 1"),
        "{held}"
    );
}

#[tokio::test]
async fn a_held_task_starts_by_itself_when_the_pressure_ends() {
    let rig = Rig::new().await;
    rig.hosts.register(host("b", 4)).await.unwrap();
    rig.sample("mac", 50).await;
    rig.sample("b", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    d.submit("p".into(), "t1".into(), request("t1"))
        .await
        .unwrap();
    *rig.pressure.lock().unwrap() = Some(quark_dispatch::PressureSample {
        memory_avg10: 30.0,
        memory_avg60: 20.0,
        io_avg10: 0.0,
        io_avg60: 0.0,
        available_fraction: Some(0.5),
    });
    let t = d.tick().await.unwrap();
    assert_eq!((t.spawned, t.held), (0, 1));
    // Pressure ends; no new request, no user action: the next pass
    // starts the task on its own.
    *rig.pressure.lock().unwrap() = Some(quark_dispatch::PressureSample {
        memory_avg10: 1.0,
        memory_avg60: 1.0,
        io_avg10: 1.0,
        io_avg60: 1.0,
        available_fraction: Some(0.6),
    });
    let t = d.tick().await.unwrap();
    assert_eq!(t.spawned, 1);
}

/// A spawner that holds a spawn until the test releases it, so a cancel
/// can be raced against a start without a sleep.
#[derive(Clone)]
struct Gated {
    inner: FakeHosts,
    entered: Arc<tokio::sync::Notify>,
    released: Arc<Mutex<bool>>,
}

#[async_trait]
impl Spawner for Gated {
    async fn spawn(&self, host: &HostId, request: SpawnRequest) -> Result<()> {
        self.entered.notify_waiters();
        while !*self.released.lock().unwrap() {
            self.entered.notified().await;
        }
        self.inner.spawn(host, request).await
    }

    async fn has(&self, host: &HostId, project: &ProjectId, task: &TaskId) -> Result<bool> {
        self.inner.has(host, project, task).await
    }
}

async fn gated_dispatcher(rig: &Rig, gate: Gated) -> Dispatcher {
    Dispatcher::open(
        Parts {
            log: Arc::new(rig.log.clone()),
            host: "mac".into(),
            configs: Arc::new(FixedConfig(DispatchConfig::parse(RULES).unwrap())),
            classifier: Arc::new(Given(answer("rule_1", 0.9))),
            quota: Arc::new(FixedQuota(Some(quota(0.8, 0.3)))),
            families: ProviderFamilies::builtin(),
            accounts: Arc::new(accounts()),
            hosts: rig.hosts.clone(),
            spawner: Arc::new(gate),
            guard: Some(rig.guard.clone()),
            hold: rig.hold.clone(),
            pool: Some(rig.pool.clone()),
            pressure: None,
        },
        Settings::default(),
    )
    .await
    .unwrap()
}

fn gate(rig: &Rig) -> Gated {
    Gated {
        inner: rig.fake.clone(),
        entered: Arc::new(tokio::sync::Notify::new()),
        released: Arc::new(Mutex::new(false)),
    }
}

#[tokio::test]
async fn withdraw_takes_back_a_task_waiting_in_each_stage() {
    // Escalated: waiting for its agent to be chosen.
    let rig = Rig::new().await;
    let d = rig
        .dispatcher(answer("rule_1", 0.2), Duration::from_secs(600))
        .await;
    d.submit("p".into(), "esc".into(), request("esc"))
        .await
        .unwrap();
    d.withdraw(&"p".into(), &"esc".into()).await.unwrap();
    assert!(d.pending().await.unwrap().is_empty());
    assert_eq!(d.withdrawn().await.unwrap()[0].task.as_str(), "esc");
    assert!(d.tick().await.unwrap().spawned == 0);
    assert!(d.withdraw(&"p".into(), &"esc".into()).await.is_err());

    // Chosen, held for room: the host is full with the first task.
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    d.submit("p".into(), "one".into(), request("one"))
        .await
        .unwrap();
    d.submit("p".into(), "two".into(), request("two"))
        .await
        .unwrap();
    assert_eq!(d.tick().await.unwrap().held, 1);
    d.withdraw(&"p".into(), &"two".into()).await.unwrap();
    assert!(d
        .withdrawn()
        .await
        .unwrap()
        .iter()
        .any(|x| x.task.as_str() == "two"));
    assert!(d.pending().await.unwrap().is_empty());
    // The started task is not pending any more.
    assert!(d.withdraw(&"p".into(), &"one".into()).await.is_err());

    // A fresh dispatcher on the same log still knows it was withdrawn.
    let again = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    assert_eq!(again.withdrawn().await.unwrap().len(), 1);
}

#[tokio::test]
async fn withdraw_before_a_tick_never_spawns() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let g = gate(&rig);
    let d = gated_dispatcher(&rig, g).await;
    d.submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    d.withdraw(&"p".into(), &"t1".into()).await.unwrap();
    assert_eq!(d.tick().await.unwrap().spawned, 0);
    assert!(rig.fake.spawned.lock().unwrap().is_empty());
}

#[tokio::test]
async fn withdraw_during_a_spawn_waits_and_finds_it_started() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let g = gate(&rig);
    let entered = g.entered.clone();
    let released = g.released.clone();
    let d = Arc::new(gated_dispatcher(&rig, g).await);
    d.submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    let ticking = {
        let d = d.clone();
        tokio::spawn(async move { d.tick().await })
    };
    // The spawn is under way and holds the dispatcher's lock.
    entered.notified().await;
    let withdrawing = {
        let d = d.clone();
        tokio::spawn(async move { d.withdraw(&"p".into(), &"t1".into()).await })
    };
    // Let the withdraw run until it waits on the dispatcher's lock,
    // which the gated spawn still holds.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(!withdrawing.is_finished());
    *released.lock().unwrap() = true;
    entered.notify_waiters();
    assert!(ticking.await.unwrap().unwrap().spawned == 1);
    // The withdraw then sees no pending task: the caller cancels with
    // the supervisor, which has the worker by now.
    assert!(matches!(
        withdrawing.await.unwrap(),
        Err(quark_core::CoreError::NotFound(_))
    ));
    assert_eq!(rig.fake.spawned.lock().unwrap().len(), 1);
}

/// Answers `has` as told, so a task left in `Placed` (quarkd stopped
/// between `dispatch.placed` and `dispatch.spawned`) can be withdrawn
/// or not according to whether the host has it.
#[derive(Clone)]
struct Probe {
    inner: FakeHosts,
    answer: Arc<Mutex<ProbeAnswer>>,
}

#[derive(Clone, Copy, PartialEq)]
enum ProbeAnswer {
    There,
    NotThere,
    Unreachable,
}

#[async_trait]
impl Spawner for Probe {
    async fn spawn(&self, host: &HostId, request: SpawnRequest) -> Result<()> {
        self.inner.spawn(host, request).await
    }

    async fn has(&self, _host: &HostId, _project: &ProjectId, _task: &TaskId) -> Result<bool> {
        match *self.answer.lock().unwrap() {
            ProbeAnswer::There => Ok(true),
            ProbeAnswer::NotThere => Ok(false),
            ProbeAnswer::Unreachable => Err(quark_core::CoreError::Unreachable("host away".into())),
        }
    }
}

async fn probe_dispatcher(rig: &Rig, probe: Probe) -> Dispatcher {
    Dispatcher::open(
        Parts {
            log: Arc::new(rig.log.clone()),
            host: "mac".into(),
            configs: Arc::new(FixedConfig(DispatchConfig::parse(RULES).unwrap())),
            classifier: Arc::new(Given(answer("rule_1", 0.9))),
            quota: Arc::new(FixedQuota(Some(quota(0.8, 0.3)))),
            families: ProviderFamilies::builtin(),
            accounts: Arc::new(accounts()),
            hosts: rig.hosts.clone(),
            spawner: Arc::new(probe),
            guard: Some(rig.guard.clone()),
            hold: rig.hold.clone(),
            pool: Some(rig.pool.clone()),
            pressure: None,
        },
        Settings::default(),
    )
    .await
    .unwrap()
}

async fn record_placed(rig: &Rig, task: &str) {
    let placed = DispatchEvent::Placed {
        host: "mac".into(),
        notes: vec![],
    };
    let e = NewEvent::typed(
        "mac".into(),
        "p".into(),
        Some(task.into()),
        placed.kind(),
        &placed,
    )
    .unwrap();
    rig.log.append(e).await.unwrap();
}

#[tokio::test]
async fn withdraw_takes_back_a_placed_task_the_host_has_not() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let probe = Probe {
        inner: rig.fake.clone(),
        answer: Arc::new(Mutex::new(ProbeAnswer::NotThere)),
    };
    let d = probe_dispatcher(&rig, probe.clone()).await;
    d.submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    record_placed(&rig, "t1").await;
    let d = probe_dispatcher(&rig, probe).await;
    assert!(matches!(
        d.pending_task(&"p".into(), &"t1".into())
            .await
            .unwrap()
            .unwrap()
            .stage,
        Stage::Placed { .. }
    ));
    d.withdraw(&"p".into(), &"t1".into()).await.unwrap();
    assert!(d.pending().await.unwrap().is_empty());
    assert_eq!(d.withdrawn().await.unwrap().len(), 1);
    // No later pass starts it.
    assert_eq!(d.tick().await.unwrap().spawned, 0);
    // A fresh dispatcher on the same log still knows it was withdrawn.
    let probe = Probe {
        inner: rig.fake.clone(),
        answer: Arc::new(Mutex::new(ProbeAnswer::NotThere)),
    };
    let again = probe_dispatcher(&rig, probe).await;
    assert_eq!(again.withdrawn().await.unwrap().len(), 1);
    assert_eq!(again.tick().await.unwrap().spawned, 0);
}

#[tokio::test]
async fn withdraw_refuses_a_placed_task_the_host_has_and_says_so_when_it_cannot_tell() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let probe = Probe {
        inner: rig.fake.clone(),
        answer: Arc::new(Mutex::new(ProbeAnswer::There)),
    };
    let d = probe_dispatcher(&rig, probe.clone()).await;
    d.submit("p".into(), "t1".into(), request("one"))
        .await
        .unwrap();
    record_placed(&rig, "t1").await;
    let d = probe_dispatcher(&rig, probe).await;
    // With the worker there, the supervisor's cancel applies.
    assert!(matches!(
        d.withdraw(&"p".into(), &"t1".into()).await,
        Err(quark_core::CoreError::Invalid(_))
    ));
    assert!(!d.pending().await.unwrap().is_empty());

    let probe = Probe {
        inner: rig.fake.clone(),
        answer: Arc::new(Mutex::new(ProbeAnswer::Unreachable)),
    };
    let d = probe_dispatcher(&rig, probe).await;
    let err = d.withdraw(&"p".into(), &"t1".into()).await.unwrap_err();
    assert!(
        matches!(&err, quark_core::CoreError::Unreachable(m) if m.contains("out of reach")),
        "{err}"
    );
    assert!(!d.pending().await.unwrap().is_empty());
}

#[tokio::test]
async fn pending_and_withdrawn_never_hold_the_same_task() {
    let rig = Rig::new().await;
    rig.sample("mac", 50).await;
    let d = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    d.submit("p".into(), "one".into(), request("one"))
        .await
        .unwrap();
    d.submit("p".into(), "two".into(), request("two"))
        .await
        .unwrap();
    assert_eq!(d.tick().await.unwrap().held, 1);
    let (pending, withdrawn) = d.pending_and_withdrawn().await.unwrap();
    assert_eq!(
        pending.iter().map(|p| p.task.as_str()).collect::<Vec<_>>(),
        ["two"]
    );
    assert!(withdrawn.is_empty());

    d.withdraw(&"p".into(), &"two".into()).await.unwrap();
    let (pending, withdrawn) = d.pending_and_withdrawn().await.unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        withdrawn
            .iter()
            .map(|p| p.task.as_str())
            .collect::<Vec<_>>(),
        ["two"]
    );

    // A fresh dispatcher on the same log sees the same split.
    let again = rig
        .dispatcher(answer("rule_1", 0.9), Duration::from_secs(600))
        .await;
    let (pending, withdrawn) = again.pending_and_withdrawn().await.unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        withdrawn
            .iter()
            .map(|p| p.task.as_str())
            .collect::<Vec<_>>(),
        ["two"]
    );
}
