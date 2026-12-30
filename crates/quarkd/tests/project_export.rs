//! Exporting a Project as a `quark.project.v1` bundle (quark#614): the dry
//! run's counts, the packed bundle's layout and hashes, the Project repo as
//! a git bundle that clones, and that no secret goes in.
//!
//! The Beads half drives the real `bd` and `dolt` and is skipped where they
//! are not installed; set `QUARK_BD` to use a `bd` that is not on `PATH`.

mod common;

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::{BundleManifest, MemoryEvidence, MemorySource};
use quarkd::api::{self, AppState};
use quarkd::beads::Beads;
use quarkd::chat::RecordingInput;
use quarkd::engine::{Hold, StubEngine};
use quarkd::harness::HarnessRegistry;
use quarkd::provision::Layout;
use quarkd::store::{NewProposal, Store};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const SECRET: &str = "TOP-SECRET-KEY-VALUE";

struct Harness {
    home: tempfile::TempDir,
    app: Router,
    store: Arc<Store>,
}

impl Drop for Harness {
    /// Server mode leaves a Dolt sql-server running for the database.
    fn drop(&mut self) {
        common::stop_dolt_for_home(self.home.path(), &bd());
    }
}

fn bd() -> String {
    std::env::var("QUARK_BD").unwrap_or_else(|_| "bd".into())
}

fn installed() -> bool {
    let runs = |bin: &str| {
        std::process::Command::new(bin)
            .arg("version")
            .output()
            .is_ok_and(|o| o.status.success())
    };
    runs(&bd()) && runs("dolt")
}

fn harness() -> Harness {
    harness_with(None)
}

/// A Quark whose memory reads `memory`: a hosted one, when given.
fn harness_with(memory: Option<quarkd::memory_guard::Memory>) -> Harness {
    common::sweep_dead_test_homes();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let home = common::test_home();
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        common::agent_host(home.path()),
    ));
    let state = AppState {
        store: store.clone(),
        engine: Arc::new(StubEngine::new()),
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(home.path()).with_user_memory(Some(home.path().join("shared"))),
        chat: Arc::new(RecordingInput::new()),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
        beads: Arc::new(
            Beads::new(Some(bd().into()), "http://127.0.0.1:7380".into()).with_auto_setup(),
        ),
    };
    Harness {
        home,
        app: api::router_with_runtime(
            state,
            Arc::new(quarkd::runtime::DaemonRuntime {
                memory: memory.map(|m| quarkd::memory_guard::MemoryGuard::reading(move || Some(m))),
                ..Default::default()
            }),
            &[],
        ),
        store,
    }
}

async fn raw(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec())
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let (status, bytes) = raw(app, method, uri, body).await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

async fn ready_project(h: &Harness) -> String {
    let (status, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({
            "name": "Tempo: Portability",
            "goal": "Move the lake between clouds",
            "repos": [{"url": "https://github.com/acme/tempo-api.git"}],
            "agent_config": {"harness": "claude-code"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        let (_, p) = call(&h.app, "GET", &format!("/v1/projects/{id}"), None).await;
        if p["status"] == "ready" {
            return id;
        }
        assert_ne!(p["status"], "failed", "{p}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("Project {id} still provisioning");
}

async fn beads_ready(h: &Harness, pid: &str) {
    for _ in 0..600 {
        let (_, s) = call(&h.app, "GET", &format!("/v1/projects/{pid}/beads"), None).await;
        match s["state"].as_str() {
            Some("ready") => return,
            Some("setting_up") => tokio::time::sleep(Duration::from_millis(100)).await,
            _ => panic!("setup did not finish: {s}"),
        }
    }
    panic!("Beads still setting up");
}

fn seed_decisions_and_proposals(h: &Harness, pid: &str) {
    let hold = |id: &str, q: &str| Hold {
        id: id.into(),
        task_id: None,
        question: q.into(),
        answer: None,
        answered_by: None,
        brief: serde_json::from_value(json!({
            "context": "Two teams share the gateway.",
            "options": ["Gateway team owns it", "Each team owns its route"],
            "recommended": "Gateway team owns it"
        }))
        .unwrap(),
    };
    h.store
        .apply_holds(
            pid,
            &[
                hold("owner", "Who owns the gateway routes?"),
                hold("naming", "Which branch naming do the teams share?"),
            ],
            "2026-12-18T00:00:00Z",
        )
        .unwrap();
    let naming = h
        .store
        .list_project_decisions(Some(pid), None)
        .unwrap()
        .into_iter()
        .find(|d| d.question.starts_with("Which branch"))
        .unwrap();
    h.store
        .answer_decision(&naming.id, "team/<name>/<topic>", "matt")
        .unwrap();
    h.store
        .propose_memory(
            pid,
            NewProposal {
                task_event_id: None,
                task_id: None,
                text: "Run the lake tests against the dev3 cluster.".into(),
                evidence: MemoryEvidence::default(),
                source: MemorySource::Coordinator,
                change: Default::default(),
                target: None,
                reason: None,
                replaces: Vec::new(),
            },
        )
        .unwrap();
}

/// Unpacks a gzipped tar into name to bytes.
fn unpack(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in tar.entries().unwrap() {
        let mut entry = entry.unwrap();
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry.path().unwrap().to_string_lossy().into_owned();
        let mut body = Vec::new();
        entry.read_to_end(&mut body).unwrap();
        out.insert(name, body);
    }
    out
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn an_unknown_project_is_not_found() {
    let h = harness();
    let (status, _) = call(&h.app, "GET", "/v1/projects/nope/export?dry_run=true", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_project_exports_as_one_bundle() {
    let h = harness();
    let pid = ready_project(&h).await;
    seed_decisions_and_proposals(&h, &pid);
    // A secret the Project could reach must never be in the bundle.
    std::env::set_var("QUARK_TEST_EXPORT_KEY", SECRET);
    let with_beads = installed();
    if with_beads {
        beads_ready(&h, &pid).await;
        let dir = quarkd::beads::dir_of(h.home.path(), &pid);
        let run = |args: &[&str]| {
            let out = std::process::Command::new(bd())
                .args(args)
                .current_dir(&dir)
                .env("BD_NON_INTERACTIVE", "1")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let a = run(&["create", "Write the lake mover", "--silent"]);
        let b = run(&["create", "Plan the cut-over", "--silent"]);
        run(&["dep", "add", &b, &a]);
        run(&["close", &a]);
        run(&[
            "remember",
            "--key",
            "branch-naming",
            "--",
            "Branches are team/<name>/<topic>.",
        ]);
    } else {
        eprintln!("skipping the Beads half: bd or dolt is not installed");
    }

    // A dry run counts and writes nothing.
    let (status, m) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{pid}/export?dry_run=true"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{m}");
    let dry: BundleManifest = serde_json::from_value(m).unwrap();
    assert_eq!(dry.format, "quark.project.v1");
    assert_eq!(dry.source.project_id, pid);
    assert_eq!(dry.targets.len(), 1);
    let t = &dry.targets[0];
    assert_eq!(t.dir, "tempo-portability");
    assert!(t.files.is_empty());
    assert_eq!(t.counts.decisions, 2);
    assert_eq!(t.counts.open_decisions, 1);
    assert_eq!(t.counts.memory_proposals, 1);

    // The bundle itself.
    let (status, bytes) = raw(&h.app, "GET", &format!("/v1/projects/{pid}/export"), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let files = unpack(&bytes);
    let manifest: BundleManifest = serde_json::from_slice(&files["manifest.json"]).unwrap();
    let t = &manifest.targets[0];
    assert_eq!(t.counts, dry.targets[0].counts);
    for name in [
        "project.json",
        "issues.jsonl",
        "memories.jsonl",
        "decisions.jsonl",
        "memory-proposals.jsonl",
    ] {
        assert!(
            t.files.contains_key(name),
            "{name} missing from {:?}",
            t.files
        );
    }
    for (rel, hash) in &t.files {
        let body = &files[&format!("targets/{}/{rel}", t.dir)];
        assert_eq!(&sha256(body), hash, "{rel}");
    }
    for (name, body) in &files {
        assert!(
            !String::from_utf8_lossy(body).contains(SECRET),
            "{name} holds a secret"
        );
    }

    let at = |rel: &str| {
        String::from_utf8_lossy(&files[&format!("targets/{}/{rel}", t.dir)]).into_owned()
    };
    let project: Value = serde_json::from_str(&at("project.json")).unwrap();
    assert_eq!(project["name"], "Tempo: Portability");
    assert_eq!(
        project["repos"][0]["url"],
        "https://github.com/acme/tempo-api.git"
    );
    assert!(project.get("id").is_none(), "{project}");
    assert!(project.get("workspace_path").is_none(), "{project}");
    let decisions: Vec<Value> = at("decisions.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(decisions.len(), 2);
    assert!(decisions
        .iter()
        .any(|d| d["answer"] == "team/<name>/<topic>"));
    assert!(decisions
        .iter()
        .any(|d| d["brief"]["recommended"] == "Gateway team owns it"));
    assert!(at("memory-proposals.jsonl").contains("dev3 cluster"));

    // The Project repo comes as a git bundle that clones.
    {
        let head = t
            .project_repo_head
            .as_ref()
            .expect("a provisioned Project has a Project repo");
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("project.git");
        std::fs::write(&bundle, &files[&format!("targets/{}/project.git", t.dir)]).unwrap();
        let clone = dir.path().join("clone");
        let out = std::process::Command::new("git")
            .args(["clone", "--quiet", "--branch", "main"])
            .arg(&bundle)
            .arg(&clone)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(clone.join("instructions.md").is_file());
        assert!(clone.join("dispatch.yaml").is_file());
        let got = std::process::Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&got.stdout).trim(), head);
    }

    if with_beads {
        assert_eq!(t.counts.issues, 2, "{}", at("issues.jsonl"));
        assert_eq!(t.counts.open_issues, 1);
        assert_eq!(t.counts.memories, 1);
        let issues = at("issues.jsonl");
        let planned: Value = issues
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|i| i["title"] == "Plan the cut-over")
            .unwrap();
        assert_eq!(
            planned["dependencies"].as_array().map(Vec::len),
            Some(1),
            "{planned}"
        );
        assert!(at("memories.jsonl").contains("branch-naming"));
        assert!(!issues.contains("\"_type\":\"memory\""));
    }
}

async fn post_bundle(app: &Router, uri: &str, bytes: Vec<u8>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/gzip")
        .body(Body::from(bytes))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn git_out(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Repacks `files` as a gzipped tar.
fn pack(files: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (name, body) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, body.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[tokio::test]
async fn a_bundle_imports_into_another_quark() {
    let from = harness();
    let pid = ready_project(&from).await;
    seed_decisions_and_proposals(&from, &pid);
    let with_beads = installed();
    if with_beads {
        beads_ready(&from, &pid).await;
        let dir = quarkd::beads::dir_of(from.home.path(), &pid);
        for args in [
            &["create", "Write the lake mover", "--silent"][..],
            &["remember", "--key", "dev3", "--", "Deploys go to dev3."][..],
        ] {
            let out = std::process::Command::new(bd())
                .args(args)
                .current_dir(&dir)
                .env("BD_NON_INTERACTIVE", "1")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    } else {
        eprintln!("skipping the Beads half: bd or dolt is not installed");
    }
    let (status, bytes) = raw(
        &from.app,
        "GET",
        &format!("/v1/projects/{pid}/export"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let manifest: BundleManifest =
        serde_json::from_slice(&unpack(&bytes)["manifest.json"]).unwrap();
    let head = manifest.targets[0].project_repo_head.clone().unwrap();

    let to = harness();
    // A preview writes nothing.
    let (status, preview) =
        post_bundle(&to.app, "/v1/imports/project?dry_run=true", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["dry_run"], true);
    let t = &preview["targets"][0];
    assert_eq!(t["project_id"], pid.as_str());
    assert_eq!(t["project"], "created");
    assert_eq!(t["project_repo"], "imported");
    assert_eq!(t["decisions"]["imported"], 2);
    assert_eq!(to.store.list_projects().unwrap().len(), 0);

    // The import keeps the id, the Project repo and the decisions.
    let (status, report) =
        post_bundle(&to.app, "/v1/imports/project?wait_secs=60", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let t = &report["targets"][0];
    assert_eq!(t["outcome"], "imported", "{report}");
    assert_eq!(t["project"], "created");
    assert_eq!(t["decisions"]["imported"], 2);
    assert_eq!(t["memory_proposals"]["imported"], 1);
    let p = to.store.get_project(&pid).unwrap();
    assert_eq!(p.name, "Tempo: Portability");
    let bare = std::path::PathBuf::from(p.project_repo_path.unwrap());
    assert_eq!(git_out(&bare, &["rev-parse", "refs/heads/main"]), head);
    let decisions = to.store.list_project_decisions(Some(&pid), None).unwrap();
    assert_eq!(decisions.len(), 2);
    assert!(decisions
        .iter()
        .any(|d| d.answer.as_deref() == Some("team/<name>/<topic>")));
    let proposals = to.store.list_memory_proposals(&pid, None).unwrap();
    assert!(proposals[0].text.contains("dev3 cluster"));
    if with_beads {
        assert_eq!(t["issues"]["imported"], 1, "{report}");
        assert_eq!(t["memories"]["imported"], 1, "{report}");
        let (_, issues) = call(&to.app, "GET", &format!("/v1/projects/{pid}/issues"), None).await;
        assert!(
            issues.to_string().contains("Write the lake mover"),
            "{issues}"
        );
    }

    // The open decision is answerable here: the coordinator hears it.
    let open = decisions
        .iter()
        .find(|d| d.answer.is_none())
        .expect("one decision is open");
    let (status, answered) = call(
        &to.app,
        "POST",
        &format!("/v1/decisions/{}:answer", open.id),
        Some(json!({"answer": "Gateway team owns it"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    // Withdrawing holds the engine no longer has leaves it alone.
    to.store
        .apply_holds(&pid, &[], "2026-12-18T01:00:00Z")
        .unwrap();
    assert_eq!(
        to.store.get_decision(&open.id).unwrap().answer.as_deref(),
        Some("Gateway team owns it")
    );

    // Importing again finds everything there.
    let (status, again) =
        post_bundle(&to.app, "/v1/imports/project?wait_secs=60", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    let t = &again["targets"][0];
    assert_eq!(t["project"], "existing");
    assert_eq!(t["decisions"]["present"], 2);
    assert_eq!(t["memory_proposals"]["present"], 1);
    if with_beads {
        assert_eq!(t["issues"]["present"], 1, "{again}");
        assert_eq!(t["memories"]["present"], 1, "{again}");
    }

    // Only a bundle of that Project goes to its own import route.
    let (status, _) = post_bundle(&to.app, "/v1/projects/prj_other/import", bytes.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A changed file is refused before anything is written.
    let mut files = unpack(&bytes);
    let key = format!("targets/{}/project.json", manifest.targets[0].dir);
    files.get_mut(&key).unwrap().extend_from_slice(b" ");
    let third = harness();
    let (status, body) = post_bundle(&third.app, "/v1/imports/project", pack(&files)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string().contains("does not match its hash"),
        "{body}"
    );
    assert_eq!(third.store.list_projects().unwrap().len(), 0);
    let (status, _) =
        post_bundle(&third.app, "/v1/imports/project", b"not a bundle".to_vec()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

async fn add_artifact(app: &Router, pid: &str, name: &str) -> String {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/v1/projects/{pid}/artifacts?name={name}"))
        .header("content-type", "application/octet-stream")
        .body(Body::from(format!("# {name}\n")))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["artifact"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no artifact id in {body}"))
        .to_string()
}

#[tokio::test]
async fn a_project_splits_into_two() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let from = harness();
    let pid = ready_project(&from).await;
    seed_decisions_and_proposals(&from, &pid);
    let plan = add_artifact(&from.app, &pid, "plan.md").await;
    let lake = add_artifact(&from.app, &pid, "lake.md").await;
    beads_ready(&from, &pid).await;
    let dir = quarkd::beads::dir_of(from.home.path(), &pid);
    let run = |args: &[&str]| {
        let out = std::process::Command::new(bd())
            .args(args)
            .current_dir(&dir)
            .env("BD_NON_INTERACTIVE", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let gateway = run(&[
        "create",
        "Own the gateway",
        "--labels",
        "team-a",
        "--silent",
    ]);
    let lake_issue = run(&["create", "Move the lake", "--labels", "team-b", "--silent"]);
    let stays = run(&["create", "Tidy the laptop", "--silent"]);
    run(&["dep", "add", &lake_issue, &gateway]);
    run(&["dep", "add", &gateway, &stays]);
    run(&[
        "remember",
        "--key",
        "gateway-owner",
        "--",
        "Team A owns the gateway.",
    ]);
    let owner = from
        .store
        .list_project_decisions(Some(&pid), None)
        .unwrap()
        .into_iter()
        .find(|d| d.question.starts_with("Who owns"))
        .unwrap()
        .id;

    let spec = json!({"targets": [
        {"name": "Team A", "labels": ["team-a"], "memories": ["gateway-owner"],
         "decisions": [owner], "artifacts": [plan]},
        {"name": "Team B", "labels": ["team-b"], "artifacts": [lake], "repos": [],
         "instructions": "# Team B\n\nMove the lake.\n"}
    ], "parent": "Team A"});
    // Naming something the Project lacks, or one item twice, is refused.
    let (status, _) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}/export?dry_run=true"),
        Some(json!({"targets": [{"name": "X", "issues": ["nope-1"]}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}/export?dry_run=true"),
        Some(json!({"targets": [{"name": "X", "labels": ["team-a"]}, {"name": "Y", "issues": [gateway]}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, m) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}/export?dry_run=true"),
        Some(spec.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{m}");
    let m: BundleManifest = serde_json::from_value(m).unwrap();
    assert_eq!(m.targets.len(), 2);
    let (a, b) = (&m.targets[0].counts, &m.targets[1].counts);
    assert_eq!(
        (a.issues, a.memories, a.decisions, a.artifacts),
        (1, 1, 1, 1)
    );
    assert_eq!(
        (b.issues, b.memories, b.decisions, b.artifacts),
        (1, 0, 0, 1)
    );
    assert_eq!(m.left_behind.issues, 1);
    assert_eq!(m.left_behind.decisions, 1);
    assert_eq!(m.left_behind.memory_proposals, 1);
    assert_eq!(m.links.len(), 2, "{:?}", m.links);

    let req = Request::builder()
        .method("POST")
        .uri(format!("/v1/projects/{pid}/export"))
        .header("content-type", "application/json")
        .body(Body::from(spec.to_string()))
        .unwrap();
    let res = from.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    let files = unpack(&bytes);
    let issues_b = String::from_utf8_lossy(&files["targets/team-b/issues.jsonl"]).into_owned();
    assert!(issues_b.contains("Move the lake"));
    assert!(
        !issues_b.contains(&gateway),
        "the cut dependency is gone: {issues_b}"
    );
    let project_b: Value = serde_json::from_slice(&files["targets/team-b/project.json"]).unwrap();
    assert_eq!(project_b["name"], "Team B");
    assert_eq!(project_b["repos"], json!([]));

    let to = harness();
    let (status, report) =
        post_bundle(&to.app, "/v1/imports/project?wait_secs=60", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["links"]["imported"], 2, "{report}");
    let id_a = report["targets"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_string();
    let id_b = report["targets"][1]["project_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(id_a, pid);
    for t in report["targets"].as_array().unwrap() {
        assert_eq!(t["outcome"], "imported", "{report}");
    }
    // Team B's library has only its artifact.
    let pb = to.store.get_project(&id_b).unwrap();
    let listed = git_out(
        std::path::Path::new(pb.project_repo_path.as_deref().unwrap()),
        &["ls-tree", "--name-only", "main", "library/"],
    );
    assert!(
        listed.contains("library/lake") && !listed.contains("library/plan"),
        "{listed}"
    );
    let ins = git_out(
        std::path::Path::new(pb.project_repo_path.as_deref().unwrap()),
        &["show", "main:instructions.md"],
    );
    assert!(ins.contains("Move the lake."), "{ins}");
    assert_eq!(pb.parent_id.as_deref(), Some(id_a.as_str()));
    assert!(to.store.get_project(&id_a).unwrap().parent_id.is_none());
    let (_, links) = call(&to.app, "GET", &format!("/v1/projects/{id_a}/links"), None).await;
    let links = links.as_array().unwrap().clone();
    assert!(
        links.iter().any(|l| l["project_id"] == id_b.as_str()
            && l["issue_id"] == lake_issue.as_str()
            && l["depends_on_project"] == id_a.as_str()
            && l["depends_on_issue"] == gateway.as_str()),
        "{links:?}"
    );
    assert!(
        links.iter().any(|l| l["project_id"] == id_a.as_str()
            && l["depends_on_project"] == pid.as_str()
            && l["depends_on_issue"] == stays.as_str()),
        "{links:?}"
    );

    // Importing again makes nothing new: the split's ids are stable.
    let (_, again) = post_bundle(&to.app, "/v1/imports/project?wait_secs=60", bytes).await;
    assert_eq!(again["targets"][0]["project_id"], id_a.as_str());
    assert_eq!(again["targets"][0]["project"], "existing");
    assert_eq!(again["links"]["present"], 2, "{again}");
}

/// `bytes` with target file `rel` changed by `edit` and the manifest's
/// hash for it brought up to date.
fn rewrite(bytes: &[u8], rel: &str, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut files = unpack(bytes);
    let mut manifest: BundleManifest = serde_json::from_slice(&files["manifest.json"]).unwrap();
    let dir = manifest.targets[0].dir.clone();
    let key = format!("targets/{dir}/{rel}");
    let mut v: Value = serde_json::from_slice(&files[&key]).unwrap();
    edit(&mut v);
    let body = serde_json::to_vec_pretty(&v).unwrap();
    manifest.targets[0].files.insert(rel.into(), sha256(&body));
    files.insert(key, body);
    files.insert(
        "manifest.json".into(),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    );
    pack(&files)
}

#[tokio::test]
async fn preflight_switches_agents_and_blocks_local_folders() {
    let from = harness();
    let pid = ready_project(&from).await;
    let (_, bytes) = raw(
        &from.app,
        "GET",
        &format!("/v1/projects/{pid}/export"),
        None,
    )
    .await;

    // A coordinator agent this Quark lacks runs on one it has.
    let foreign = rewrite(&bytes, "project.json", |p| {
        p["agent_config"] = json!({"harness": "not-set-up-here"});
    });
    let to = harness();
    let (status, preview) =
        post_bundle(&to.app, "/v1/imports/project?dry_run=true", foreign.clone()).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let checks = preview["targets"][0]["checks"].to_string();
    assert!(checks.contains("coordinator_switched"), "{preview}");
    let (_, report) = post_bundle(&to.app, "/v1/imports/project?wait_secs=60", foreign).await;
    assert_eq!(report["targets"][0]["outcome"], "imported", "{report}");
    assert_ne!(report["targets"][0]["dispatch"], "not_imported", "{report}");
    let harness_here = to
        .store
        .get_project(&pid)
        .unwrap()
        .agent_config
        .unwrap()
        .harness;
    assert_ne!(harness_here, "not-set-up-here");
    let bare = to
        .store
        .get_project(&pid)
        .unwrap()
        .project_repo_path
        .unwrap();
    let dispatch = git_out(std::path::Path::new(&bare), &["show", "main:dispatch.yaml"]);
    assert!(!dispatch.contains("not-set-up-here"), "{dispatch}");

    // A repo that is a folder on the other machine blocks the target.
    let local = rewrite(&bytes, "project.json", |p| {
        p["repos"] = json!([{"url": "/Users/someone/src/tempo-api", "name": "tempo-api"}]);
    });
    let third = harness();
    let (status, report) = post_bundle(&third.app, "/v1/imports/project", local).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["targets"][0]["outcome"], "not_imported", "{report}");
    assert!(report["targets"][0]["checks"]
        .to_string()
        .contains("repo_local"));
    assert!(third.store.list_projects().unwrap().is_empty());
}

#[tokio::test]
async fn memories_about_this_machine_stay_behind() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let from = harness();
    let pid = ready_project(&from).await;
    beads_ready(&from, &pid).await;
    let dir = quarkd::beads::dir_of(from.home.path(), &pid);
    for (key, text) in [
        ("dev3", "Deploy with the script in ~/.cache/dev3."),
        ("naming", "Branches are team-name-topic."),
    ] {
        let out = std::process::Command::new(bd())
            .args(["remember", "--key", key, "--", text])
            .current_dir(&dir)
            .env("BD_NON_INTERACTIVE", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let (_, m) = call(
        &from.app,
        "GET",
        &format!("/v1/projects/{pid}/export?dry_run=true"),
        None,
    )
    .await;
    let m: BundleManifest = serde_json::from_value(m).unwrap();
    assert_eq!(m.targets[0].counts.memories, 1);
    assert_eq!(m.left_behind.memories, 1);
    assert!(m
        .checks
        .iter()
        .any(|c| c.code == "memory_host_bound" && c.message.contains("dev3")));
    // Naming it moves it anyway.
    let (_, m) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}/export?dry_run=true"),
        Some(json!({"targets": [{"name": "All", "rest": true, "memories": ["dev3"]}]})),
    )
    .await;
    assert_eq!(m["targets"][0]["counts"]["memories"], 2, "{m}");
}

/// Serves `app` on a loopback port and returns its base URL.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_project_moves_and_the_move_can_be_undone() {
    let from = harness();
    let pid = ready_project(&from).await;
    seed_decisions_and_proposals(&from, &pid);
    let to = harness();
    let url = serve(to.app.clone()).await;

    let (status, body) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": "not a url", "token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, report) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": format!("{url}/"), "token": "short-lived", "wait_secs": 60})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(
        report["import"]["targets"][0]["outcome"], "imported",
        "{report}"
    );
    assert_eq!(report["moved"]["generation"], 1, "{report}");
    assert_eq!(report["moved"]["moved_to"], url.as_str());

    // Frozen here, live there.
    let here = from.store.get_project(&pid).unwrap();
    assert!(here.archived_at.is_some());
    let there = to.store.get_project(&pid).unwrap();
    assert!(there.archived_at.is_none());
    assert_eq!(
        to.store
            .list_project_decisions(Some(&pid), None)
            .unwrap()
            .len(),
        2
    );
    let (status, _) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:unarchive"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": url, "token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, m) = call(&from.app, "GET", &format!("/v1/projects/{pid}/move"), None).await;
    assert!(m["returned_at"].is_null(), "{m}");

    // Undo: the copy there is archived, the Project here comes back.
    let (status, back) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:unmove"),
        Some(json!({"token": "short-lived"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert!(back["returned_at"].is_string());
    assert!(from.store.get_project(&pid).unwrap().archived_at.is_none());
    assert!(to.store.get_project(&pid).unwrap().archived_at.is_some());
    let (status, _) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:unmove"),
        Some(json!({"token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// An import that stopped before a Project's settings leaves a note; the
/// next one finishes them, and only then.
#[tokio::test]
async fn importing_again_finishes_the_settings() {
    let from = harness();
    let pid = ready_project(&from).await;
    let (status, body) = call(
        &from.app,
        "PATCH",
        &format!("/v1/projects/{pid}"),
        Some(json!({"icon": "rocket"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    from.store
        .set_memory_charter(&pid, "Run the gates.", "user")
        .unwrap();
    let uri = format!("/v1/projects/{pid}/export");
    let (_, bundle) = raw(&from.app, "GET", &uri, None).await;
    let to = harness();
    let import = || post_bundle(&to.app, "/v1/imports/project?wait_secs=60", bundle.clone());
    let (status, body) = import().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let icon = || to.store.get_project(&pid).unwrap().icon;
    assert_eq!(icon().as_deref(), Some("rocket"));
    let charter = to.store.memory_curator(&pid).unwrap().charter.unwrap();
    assert_eq!(charter.text, "Run the gates.");
    let note = to
        .home
        .path()
        .join("projects")
        .join(format!("{pid}.importing"));
    assert!(!note.exists());

    let clear = quark_systems::UpdateProject {
        icon: Some("leaf".into()),
        ..Default::default()
    };
    to.store.update_project(&pid, clear).unwrap();
    import().await;
    assert_eq!(icon().as_deref(), Some("leaf"), "settled: left alone");
    std::fs::write(&note, "").unwrap();
    import().await;
    assert_eq!(icon().as_deref(), Some("rocket"));
    assert!(!note.exists());
}

/// A Project the last import could not set up is set up again.
#[tokio::test]
async fn importing_again_sets_a_failed_project_up() {
    let from = harness();
    let pid = ready_project(&from).await;
    let uri = format!("/v1/projects/{pid}/export");
    let (_, bundle) = raw(&from.app, "GET", &uri, None).await;
    let to = harness();
    let import = || post_bundle(&to.app, "/v1/imports/project?wait_secs=60", bundle.clone());
    import().await;
    to.store
        .set_project_status(
            &pid,
            quark_systems::ProjectStatus::Failed,
            Some("Cloning app: no network"),
            None,
            None,
        )
        .unwrap();
    let (status, body) = import().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["targets"][0]["outcome"], "imported", "{body}");
    let p = to.store.get_project(&pid).unwrap();
    assert_eq!(p.status, quark_systems::ProjectStatus::Ready);
}

/// A target whose answer began before its import failed: the error is in a
/// 200, and nothing here changes.
#[tokio::test]
async fn a_move_reads_an_error_after_a_long_answer() {
    let from = harness();
    let pid = ready_project(&from).await;
    let late = Router::new().fallback(|| async {
        (
            [("content-type", "application/json")],
            r#"   {"error":{"code":"internal","message":"the disk is full"}}"#,
        )
    });
    let url = serve(late).await;
    let (status, body) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": url, "token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.ends_with("the disk is full"), "{message}");
    assert!(from.store.get_project(&pid).unwrap().archived_at.is_none());
}

#[tokio::test]
async fn a_move_that_does_not_fit_in_memory_never_starts() {
    let from = harness();
    let pid = ready_project(&from).await;
    let full = harness_with(Some(quarkd::memory_guard::Memory {
        used: 51 << 27,
        total: 6 << 30,
    }));
    let url = serve(full.app.clone()).await;
    let (status, body) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": url, "token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert_eq!(body["error"]["code"], "low_memory");
    assert!(from.store.get_project(&pid).unwrap().archived_at.is_none());
    assert!(full.store.list_projects().unwrap().is_empty());

    // An older sender doesn't ask first; its bundle is refused unread.
    let (status, body) = call(
        &full.app,
        "POST",
        &format!("/v1/projects/{pid}/import?moved=true"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
}

#[tokio::test]
async fn a_bundle_is_held_to_the_projects_it_really_holds() {
    let from = harness();
    let pid = ready_project(&from).await;
    let (status, bundle) = raw(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}/export"),
        Some(json!({"targets": [{"name": "Engine"}, {"name": "Office", "rest": true}]})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bundle)
    );
    // Room for one more Project: 4 of 6 GiB in use.
    let to = harness_with(Some(quarkd::memory_guard::Memory {
        used: 4 << 30,
        total: 6 << 30,
    }));
    // The sender does not say it brings two.
    let (status, body) = post_bundle(&to.app, "/v1/imports/project", bundle).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert_eq!(body["error"]["code"], "low_memory");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("2 more Projects"), "{message}");
    assert!(to.store.list_projects().unwrap().is_empty());
}

#[tokio::test]
async fn a_bundle_still_coming_in_keeps_its_room() {
    let to = harness_with(Some(quarkd::memory_guard::Memory {
        used: 4 << 30,
        total: 6 << 30,
    }));
    let room = || call(&to.app, "GET", "/v1/imports/room", None);
    assert_eq!(room().await.0, StatusCode::NO_CONTENT);
    let (send, chunks) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(1);
    let body = Body::from_stream(futures_util::stream::unfold(chunks, |mut c| async {
        c.recv().await.map(|x| (x, c))
    }));
    let req = Request::builder()
        .method("POST")
        .uri("/v1/imports/project")
        .body(body)
        .unwrap();
    let first = tokio::spawn(to.app.clone().oneshot(req));
    // The second send goes through once the first chunk was taken.
    send.send(Ok(vec![0; 16])).await.unwrap();
    send.send(Ok(vec![0; 16])).await.unwrap();
    let (status, body) = room().await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    // It was no bundle: refused, and its room is free again.
    drop(send);
    let res = first.await.unwrap().unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(room().await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_move_waits_for_running_workers() {
    let from = harness();
    let pid = ready_project(&from).await;
    from.store
        .apply_snapshot(
            &pid,
            &quarkd::engine::FleetSnapshot {
                tasks: vec![quarkd::engine::EngineTask {
                    id: "t1".into(),
                    title: "Write the lake mover".into(),
                    kind: Some(quark_systems::TaskKind::Ship),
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
                    host: None,
                    unhealthy: None,
                    unanswered_since: None,
                    steer_working_since: None,
                    parked_at: None,
                    process_only: quark_systems::ProcessOnly::unknown(),
                    started_at: None,
                    no_sign_of_life_since: None,
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    let (status, body) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": "http://127.0.0.1:9", "token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "workers_running");
    assert!(from.store.get_project(&pid).unwrap().archived_at.is_none());
}

#[tokio::test]
async fn a_moved_project_moves_back_with_its_new_work() {
    let from = harness();
    let pid = ready_project(&from).await;
    seed_decisions_and_proposals(&from, &pid);
    let to = harness();
    let url = serve(to.app.clone()).await;

    let (status, back) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:return"),
        Some(json!({"token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{back}");

    let (status, report) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": url, "token": "short-lived", "wait_secs": 60})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert!(report["moved"].is_object(), "{report}");

    // Work there after the move: a decision answered, a commit to the
    // Project repo, a memory.
    let open = to
        .store
        .list_project_decisions(Some(&pid), None)
        .unwrap()
        .into_iter()
        .find(|d| d.answer.is_none())
        .unwrap();
    let (status, answered) = call(
        &to.app,
        "POST",
        &format!("/v1/decisions/{}:answer", open.id),
        Some(json!({"answer": "Gateway team owns it"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    let bare_there = to
        .store
        .get_project(&pid)
        .unwrap()
        .project_repo_path
        .unwrap();
    let work = tempfile::tempdir().unwrap();
    let clone = work.path().join("c");
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(work.path(), &["clone", "--quiet", &bare_there, "c"]);
    std::fs::write(clone.join("plan.md"), "Cut over in March.\n").unwrap();
    git(&clone, &["add", "plan.md"]);
    git(&clone, &["commit", "--quiet", "-m", "Plan the cut-over"]);
    git(&clone, &["push", "--quiet", "origin", "HEAD:main"]);
    let head_there = git_out(std::path::Path::new(&bare_there), &["rev-parse", "main"]);
    let beads = installed();
    if beads {
        beads_ready(&to, &pid).await;
        let out = std::process::Command::new(bd())
            .args(["remember", "--key", "cutover", "--", "Cut over in March."])
            .current_dir(quarkd::beads::dir_of(to.home.path(), &pid))
            .env("BD_NON_INTERACTIVE", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let (status, back) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:return"),
        Some(json!({"token": "short-lived", "wait_secs": 60})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert!(back["moved"]["returned_at"].is_string(), "{back}");
    assert_eq!(
        back["import"]["targets"][0]["outcome"], "imported",
        "{back}"
    );

    // Live here with the work done there; frozen there.
    assert!(from.store.get_project(&pid).unwrap().archived_at.is_none());
    assert!(to.store.get_project(&pid).unwrap().archived_at.is_some());
    assert_eq!(
        from.store.get_decision(&open.id).unwrap().answer.as_deref(),
        Some("Gateway team owns it")
    );
    let bare_here = from
        .store
        .get_project(&pid)
        .unwrap()
        .project_repo_path
        .unwrap();
    assert_eq!(
        git_out(std::path::Path::new(&bare_here), &["rev-parse", "main"]),
        head_there
    );
    if beads {
        let out = std::process::Command::new(bd())
            .args(["memories", "--json"])
            .current_dir(quarkd::beads::dir_of(from.home.path(), &pid))
            .env("BD_NON_INTERACTIVE", "1")
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("cutover"));
    }
    let (status, _) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:return"),
        Some(json!({"token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_program_office_holds_team_projects() {
    let h = harness();
    let mk = |name: &'static str| {
        let app = h.app.clone();
        async move {
            let (status, p) = call(
                &app,
                "POST",
                "/v1/projects",
                Some(json!({"name": name, "goal": "g"})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{p}");
            p["id"].as_str().unwrap().to_string()
        }
    };
    let office = mk("Tempo").await;
    let engine = mk("Tempo Engine").await;
    let writes = mk("Tempo Lake Writes").await;
    let put = |id: String, parent: Value| {
        let app = h.app.clone();
        async move {
            call(
                &app,
                "PUT",
                &format!("/v1/projects/{id}/parent"),
                Some(json!({ "parent_id": parent })),
            )
            .await
        }
    };
    let (status, p) = put(engine.clone(), json!(office)).await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert_eq!(p["parent_id"], office.as_str());
    let (status, _) = put(writes.clone(), json!(office)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, kids) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{office}/children"),
        None,
    )
    .await;
    let names: Vec<&str> = kids
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Tempo Engine", "Tempo Lake Writes"]);

    // One level only, never itself, and the parent must exist.
    let (status, _) = put(office.clone(), json!(engine)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = put(writes.clone(), json!(engine)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = put(office.clone(), json!(office)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = put(writes.clone(), json!("prj_nope")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Out of the parent, and the parent gone clears the rest.
    let (status, p) = put(writes.clone(), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(p["parent_id"].is_null());
    h.store.delete_project(&office).unwrap();
    assert!(h.store.get_project(&engine).unwrap().parent_id.is_none());
}

#[tokio::test]
async fn a_team_or_its_office_does_not_move_alone() {
    let from = harness();
    let office = ready_project(&from).await;
    let team = ready_project(&from).await;
    let named = |id: &str| from.store.get_project(id).unwrap().name;
    let (office_name, team_name) = (named(&office), named(&team));
    from.store.set_project_parent(&team, Some(&office)).unwrap();
    let to = harness();
    let url = serve(to.app.clone()).await;
    let go = |id: String| {
        let (app, url) = (from.app.clone(), url.clone());
        async move {
            call(
                &app,
                "POST",
                &format!("/v1/projects/{id}:move"),
                Some(json!({"to": url, "token": "t", "wait_secs": 60})),
            )
            .await
        }
    };
    for (id, says) in [
        (&team, format!("{team_name} is a team in {office_name}")),
        (
            &office,
            format!("{office_name} is the program office of {team_name}"),
        ),
    ] {
        let (status, body) = go(id.clone()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "in_group", "{body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(&says), "{message}");
        assert!(from.store.get_project(id).unwrap().archived_at.is_none());
        assert!(to.store.get_project(id).is_err());
    }

    // Out of the group, the team moves as any Project does.
    from.store.set_project_parent(&team, None).unwrap();
    let (status, body) = go(team.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["moved"].is_object(), "{body}");
}

#[tokio::test]
async fn a_group_moves_and_comes_back_whole() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not installed");
        return;
    }
    let from = harness();
    let to = harness();
    let (office, lake, engine, old) = tokio::join!(
        ready_named(&from, "Tempo"),
        ready_named(&from, "Lake writes"),
        ready_named(&from, "Engine"),
        ready_named(&from, "Old team"),
    );
    let solo = ready_named(&from, "Selah").await;
    for team in [&lake, &engine, &old] {
        from.store.set_project_parent(team, Some(&office)).unwrap();
    }
    from.store.set_project_archived(&old, true).unwrap();
    let url = serve(to.app.clone()).await;
    let file = |app: Router, pid: String, title: &'static str| async move {
        let uri = format!("/v1/projects/{pid}/issues");
        let (status, i) = call(&app, "POST", &uri, Some(json!({"title": title}))).await;
        assert_eq!(status, StatusCode::CREATED, "{i}");
        i["id"].as_str().unwrap().to_string()
    };
    let ready = |app: Router, pid: String, issue: String| async move {
        let (_, list) = call(&app, "GET", &format!("/v1/projects/{pid}/issues"), None).await;
        let i = list
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == issue.as_str());
        i.unwrap_or_else(|| panic!("no {issue} in {list}"))["ready"] == true
    };
    let reconcile = |h: &Harness| {
        let beads = Beads::new(Some(bd().into()), "http://127.0.0.1:7380".into());
        let issues = quarkd::issues::Issues::new(
            Arc::new(beads),
            h.store.clone(),
            h.home.path().to_path_buf(),
        );
        let store = h.store.clone();
        async move { quarkd::cross_links::reconcile(&issues, &store, None).await }
    };
    let waiting = file(from.app.clone(), lake.clone(), "Write through the engine").await;
    let blocker = file(from.app.clone(), engine.clone(), "Ship the engine API").await;
    let outside = file(from.app.clone(), solo.clone(), "Elsewhere").await;
    for (on, issue) in [(&engine, &blocker), (&solo, &outside)] {
        let (status, l) = call(
            &from.app,
            "POST",
            &format!("/v1/projects/{lake}/links"),
            Some(json!({"issue_id": waiting, "depends_on_project": on, "depends_on_issue": issue})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{l}");
    }

    // The preview, asked of a team, covers the whole group and says which
    // links stay behind.
    let uri = format!("/v1/projects/{lake}/export?group=true&dry_run=true");
    let (status, preview) = call(&from.app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["targets"].as_array().unwrap().len(), 4, "{preview}");
    assert_eq!(preview["links"].as_array().unwrap().len(), 1, "{preview}");
    let checks = preview["checks"].as_array().unwrap();
    let left = checks
        .iter()
        .find(|c| c["code"] == "linked_outside")
        .unwrap();
    assert!(
        left["message"].as_str().unwrap().contains("Selah"),
        "{left}"
    );

    let go = |action: &'static str, pid: String| {
        let (app, url) = (from.app.clone(), url.clone());
        async move {
            call(
                &app,
                "POST",
                &format!("/v1/projects/{pid}:{action}"),
                Some(json!({"to": url, "token": "t", "wait_secs": 60, "group": true})),
            )
            .await
        }
    };
    let archived = |h: &Harness, id: &str| h.store.get_project(id).unwrap().archived_at.is_some();
    // They stop the move until they are removed, which leaves a note.
    let (status, body) = go("move", lake.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "preflight", "{body}");
    let uri = format!("/v1/projects/{office}/links/outside");
    let (status, removed) = call(&from.app, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(removed.as_array().unwrap().len(), 1, "{removed}");
    let uri = format!("/v1/projects/{lake}/issues/{waiting}");
    let (_, issue) = call(&from.app, "GET", &uri, None).await;
    assert!(
        issue
            .to_string()
            .contains(&format!("waited for {outside} in Selah")),
        "{issue}"
    );
    let (status, report) = go("move", lake.clone()).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["moved"]["group"], office.as_str(), "{report}");
    for id in [&office, &lake, &engine, &old] {
        assert!(archived(&from, id));
        assert_eq!(archived(&to, id), *id == old, "{id}");
    }
    assert!(!archived(&from, &solo));
    for team in [&lake, &engine, &old] {
        let t = to.store.get_project(team).unwrap();
        assert_eq!(t.parent_id.as_deref(), Some(office.as_str()));
    }

    // There, the issue is held again once the links are checked.
    assert_eq!(to.store.open_project_links().unwrap().len(), 1);
    assert_eq!(reconcile(&to).await, 0);
    assert!(!ready(to.app.clone(), lake.clone(), waiting.clone()).await);

    // The blocker closes and a team joins there; all of it comes back.
    let (status, _) = call(
        &to.app,
        "PATCH",
        &format!("/v1/projects/{engine}/issues/{blocker}"),
        Some(json!({"close": "Shipped"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reconcile(&to).await, 1);
    let new = ready_named(&to, "New team").await;
    to.store.set_project_parent(&new, Some(&office)).unwrap();
    let (status, report) = go("return", engine.clone()).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    for id in [&office, &lake, &engine, &new, &old] {
        assert_eq!(archived(&from, id), *id == old, "{id}");
        assert!(archived(&to, id));
    }
    let n = from.store.get_project(&new).unwrap();
    assert_eq!(n.parent_id.as_deref(), Some(office.as_str()));
    assert_eq!(reconcile(&from).await, 1);
    assert!(ready(from.app.clone(), lake.clone(), waiting.clone()).await);

    // A blocker that closes there is open again after an undo, and still
    // holds the issue when the group moves once more.
    let second = file(from.app.clone(), engine.clone(), "Tune the engine").await;
    let (status, l) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{lake}/links"),
        Some(
            json!({"issue_id": waiting, "depends_on_project": engine, "depends_on_issue": second}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{l}");
    let (status, report) = go("move", office.clone()).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let uri = format!("/v1/projects/{engine}/issues/{second}");
    let (status, _) = call(&to.app, "PATCH", &uri, Some(json!({"close": "Tuned"}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reconcile(&to).await, 1);
    assert!(ready(to.app.clone(), lake.clone(), waiting.clone()).await);
    let (status, m) = go("unmove", office.clone()).await;
    assert_eq!(status, StatusCode::OK, "{m}");

    // Moving again wakes the copies there, and undo leaves them archived.
    let (status, report) = go("move", office.clone()).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert!(report["moved"].is_object(), "{report}");
    assert!(!archived(&to, &lake) && archived(&to, &old));
    assert_eq!(reconcile(&to).await, 0);
    assert!(!ready(to.app.clone(), lake.clone(), waiting.clone()).await);
    let (status, m) = go("unmove", lake.clone()).await;
    assert_eq!(status, StatusCode::OK, "{m}");
    assert!(m["returned_at"].is_string(), "{m}");
    for id in [&office, &lake, &engine, &new, &old] {
        assert_eq!(archived(&from, id), *id == old, "{id}");
        assert!(archived(&to, id));
    }
}

/// A Project with a Beads database, named `name`.
async fn ready_named(h: &Harness, name: &str) -> String {
    let (status, created) = call(
        &h.app,
        "POST",
        "/v1/projects",
        Some(json!({"name": name, "goal": "g", "agent_config": {"harness": "claude-code"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        let (_, p) = call(&h.app, "GET", &format!("/v1/projects/{id}"), None).await;
        if p["status"] == "ready" {
            beads_ready(h, &id).await;
            return id;
        }
        assert_ne!(p["status"], "failed", "{p}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("Project {id} still provisioning");
}

#[tokio::test]
async fn an_issue_waits_for_another_projects_until_it_closes() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not installed");
        return;
    }
    let h = harness();
    let lake = ready_named(&h, "Lake writes").await;
    let engine = ready_named(&h, "Engine").await;
    let file = |pid: String, title: &'static str| {
        let app = h.app.clone();
        async move {
            let (status, i) = call(
                &app,
                "POST",
                &format!("/v1/projects/{pid}/issues"),
                Some(json!({"title": title})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{i}");
            i["id"].as_str().unwrap().to_string()
        }
    };
    let waiting = file(lake.clone(), "Write through the new engine").await;
    let blocker = file(engine.clone(), "Ship the engine API").await;
    let ready = |pid: String| {
        let app = h.app.clone();
        async move {
            let (_, list) = call(&app, "GET", &format!("/v1/projects/{pid}/issues"), None).await;
            list.as_array()
                .unwrap()
                .iter()
                .filter(|i| i["ready"] == true && i["issue_type"] != "gate")
                .map(|i| i["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };
    assert!(ready(lake.clone()).await.contains(&waiting));

    // Lake writes' issue now waits for Engine's: a gate holds it.
    let (status, link) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{lake}/links"),
        Some(
            json!({"issue_id": waiting, "depends_on_project": engine, "depends_on_issue": blocker}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{link}");
    assert!(link["gate_id"].is_string(), "{link}");
    assert!(!ready(lake.clone()).await.contains(&waiting));
    let (_, from_engine) = call(&h.app, "GET", &format!("/v1/projects/{engine}/links"), None).await;
    assert_eq!(
        from_engine[0]["issue_title"], "Write through the new engine",
        "{from_engine}"
    );
    assert_eq!(from_engine[0]["depends_on_title"], "Ship the engine API");

    // Nothing changes while the blocker is open.
    let issues = quarkd::issues::Issues::new(
        Arc::new(Beads::new(
            Some(bd().into()),
            "http://127.0.0.1:7380".into(),
        )),
        h.store.clone(),
        h.home.path().to_path_buf(),
    );
    assert_eq!(
        quarkd::cross_links::reconcile(&issues, &h.store, None).await,
        0
    );

    // A link that came with a split is held once, however many look at it.
    let after = file(lake.clone(), "Read through the new engine").await;
    h.store
        .add_project_link(&lake, &after, &engine, &blocker, "blocks")
        .unwrap();
    tokio::join!(
        quarkd::cross_links::reconcile(&issues, &h.store, None),
        quarkd::cross_links::reconcile(&issues, &h.store, None),
    );
    let gates = || {
        let (app, uri) = (h.app.clone(), format!("/v1/projects/{lake}/issues"));
        async move {
            let (_, list) = call(&app, "GET", &uri, None).await;
            list.as_array()
                .unwrap()
                .iter()
                .filter(|i| i["issue_type"] == "gate" && i["status"] != "closed")
                .map(|i| i["title"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(gates().await.len(), 2, "{:?}", gates().await);
    assert!(!ready(lake.clone()).await.contains(&after));
    // Quark once made two for a link; the other goes with the first.
    let twin = format!("--title={}", gates().await[0]);
    bd_in(&h, &lake, &["gate", "create", "--blocks", &after, &twin]);
    // One for another blocker stays, though its title names this one too.
    let other = format!("--title=Waits for Engine: other-1 After {blocker} ships");
    bd_in(&h, &lake, &["gate", "create", "--blocks", &after, &other]);
    assert_eq!(gates().await.len(), 4);

    // Engine closes it: the links resolve and the issues are ready again.
    let (status, _) = call(
        &h.app,
        "PATCH",
        &format!("/v1/projects/{engine}/issues/{blocker}"),
        Some(json!({"close": "Shipped"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        quarkd::cross_links::reconcile(&issues, &h.store, None).await,
        2
    );
    let left = gates().await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].contains("other-1"), "{left:?}");
    assert!(ready(lake.clone()).await.contains(&waiting));
    assert!(!ready(lake.clone()).await.contains(&after));
    let (_, links) = call(&h.app, "GET", &format!("/v1/projects/{lake}/links"), None).await;
    assert!(links[0]["resolved_at"].is_string(), "{links}");

    h.store
        .remove_project_link(&quarkd::store::LinkKey {
            project_id: lake.clone(),
            issue_id: after,
            depends_on_project: engine.clone(),
            depends_on_issue: blocker.clone(),
        })
        .unwrap();

    // A closed blocker cannot be linked, and a link can be removed.
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{lake}/links"),
        Some(
            json!({"issue_id": waiting, "depends_on_project": engine, "depends_on_issue": blocker}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &h.app,
        "DELETE",
        &format!("/v1/projects/{lake}/links?issue_id={waiting}&depends_on_project={engine}&depends_on_issue={blocker}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, links) = call(&h.app, "GET", &format!("/v1/projects/{lake}/links"), None).await;
    assert_eq!(links, json!([]));
}

#[tokio::test]
async fn a_coordinator_is_asked_to_link_what_its_issue_names() {
    if !installed() {
        eprintln!("skipped: bd and dolt are not installed");
        return;
    }
    let h = harness();
    let access = ready_named(&h, "Agent Access").await;
    let engine = ready_named(&h, "Engine").await;
    let office = ready_named(&h, "Tempo").await;
    let issues = quarkd::issues::Issues::new(
        Arc::new(Beads::new(
            Some(bd().into()),
            "http://127.0.0.1:7380".into(),
        )),
        h.store.clone(),
        h.home.path().to_path_buf(),
    );
    let run = |pid: String, tool: &'static str, args: Value| {
        let issues = &issues;
        async move {
            let call = quark_coordinator::ToolCall::parse(tool, &args).unwrap();
            quarkd::coordinator_issues::run(issues, &pid, &call)
                .await
                .unwrap()
        }
    };
    let filed = |said: &str| {
        said["Filed ".len()..]
            .split(':')
            .next()
            .unwrap()
            .to_string()
    };

    let said = run(
        engine.clone(),
        "create_issue",
        json!({"title": "Serve the gateway"}),
    )
    .await
    .unwrap();
    let blocker = filed(&said);
    let needs =
        json!({"title": "Sign agents in", "description": format!("Needs Engine's {blocker}.")});

    // Not in one group: nothing to say, and nothing to read.
    let said = run(access.clone(), "create_issue", needs).await.unwrap();
    assert!(!said.contains("Not linked"), "{said}");
    let waiting = filed(&said);
    let theirs = json!({"project": "Engine", "filter": "open"});
    assert!(run(access.clone(), "issues", theirs.clone()).await.is_err());

    for team in [&access, &engine] {
        h.store.set_project_parent(team, Some(&office)).unwrap();
    }
    let list = run(access.clone(), "issues", theirs).await.unwrap();
    assert!(list.contains("Serve the gateway"), "{list}");
    let one = json!({"id": format!("Engine:{blocker}")});
    let one = run(access.clone(), "issue", one).await.unwrap();
    assert!(one.contains("Serve the gateway"), "{one}");

    // Reading it, or writing the other's id on it, asks for the link.
    let link = format!("[\"Engine:{blocker}\"]");
    let said = run(access.clone(), "issue", json!({"id": waiting}))
        .await
        .unwrap();
    assert!(
        said.contains("Not linked") && said.contains(&link),
        "{said}"
    );
    let comment = json!({"id": waiting, "comment": format!("Still on {blocker}")});
    let said = run(access.clone(), "update_issue", comment.clone())
        .await
        .unwrap();
    assert!(said.contains(&link), "{said}");

    // Linked, it is not asked again, from either side.
    let said = run(
        access.clone(),
        "update_issue",
        json!({"id": waiting, "blocked_by": [format!("Engine:{blocker}")]}),
    )
    .await
    .unwrap();
    assert!(said.contains("stays out of the ready list"), "{said}");
    let said = run(access.clone(), "update_issue", comment).await.unwrap();
    assert!(!said.contains("Not linked"), "{said}");
    let back = json!({"id": blocker, "comment": format!("{waiting} waits for this")});
    let said = run(engine.clone(), "update_issue", back).await.unwrap();
    assert!(!said.contains("Not linked"), "{said}");
}

#[tokio::test]
async fn a_project_moves_as_its_teams_and_the_move_can_be_undone() {
    let from = harness();
    let pid = ready_project(&from).await;
    let to = harness();
    let url = serve(to.app.clone()).await;

    // No plan yet.
    let (status, _) = call(
        &from.app,
        "GET",
        &format!("/v1/projects/{pid}/split-plan"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let ws = from
        .store
        .get_project(&pid)
        .unwrap()
        .workspace_path
        .unwrap();
    for (team, goal) in [("engine", "Build the engine"), ("lake", "Write the lake")] {
        let dir = std::path::Path::new(&ws).join("export/teams").join(team);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("project.yaml"),
            format!("name: Tempo {team}\ngoal: {goal}\n"),
        )
        .unwrap();
    }
    let (status, plan) = call(
        &from.app,
        "GET",
        &format!("/v1/projects/{pid}/split-plan"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let names: Vec<&str> = plan["spec"]["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Tempo engine", "Tempo lake", "Program office"],
        "{plan}"
    );
    assert_eq!(plan["spec"]["parent"], "Program office");

    let (status, report) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:move"),
        Some(json!({"to": url, "token": "short-lived", "wait_secs": 60, "split": plan["spec"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let made = report["moved"]["targets"].as_array().unwrap();
    assert_eq!(made.len(), 3, "{report}");

    // Frozen here; there, the teams belong to the program office.
    assert!(from.store.get_project(&pid).unwrap().archived_at.is_some());
    let there = to.store.list_all_projects().unwrap();
    let office = there.iter().find(|p| p.name == "Program office").unwrap();
    for team in ["Tempo engine", "Tempo lake"] {
        let t = there.iter().find(|p| p.name == team).unwrap();
        assert_eq!(t.parent_id.as_deref(), Some(office.id.as_str()), "{team}");
        assert!(t.archived_at.is_none());
    }

    // No one copy to bring back.
    let (status, body) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:return"),
        Some(json!({"token": "t"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "split_move", "{body}");

    // Undo archives every Project the split made there.
    let (status, back) = call(
        &from.app,
        "POST",
        &format!("/v1/projects/{pid}:unmove"),
        Some(json!({"token": "short-lived"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert!(from.store.get_project(&pid).unwrap().archived_at.is_none());
    for p in to.store.list_all_projects().unwrap() {
        assert!(p.archived_at.is_some(), "{} is still live there", p.name);
    }
}

#[tokio::test]
async fn a_split_plan_is_refused_where_it_cannot_work() {
    let h = harness();
    let pid = ready_project(&h).await;
    let uri = format!("/v1/projects/{pid}/split");
    let (status, _) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let refused = |spec: Value, why: &'static str| {
        let (app, uri) = (h.app.clone(), uri.clone());
        async move {
            let (status, body) = call(&app, "PUT", &uri, Some(json!({"spec": spec}))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(body.to_string().contains(why), "{body}");
        }
    };
    refused(json!({"targets": []}), "at least one").await;
    refused(
        json!({"targets": [{"name": "Lake", "rest": true}]}),
        "keeps the rest",
    )
    .await;
    refused(
        json!({"targets": [{"name": "Lake", "decisions": ["d-1"]}]}),
        "decisions and memory proposals stay",
    )
    .await;
    refused(
        json!({"targets": [{"name": "Lake", "repos": ["nope"]}]}),
        "no repo",
    )
    .await;
    let office = ready_project(&h).await;
    h.store.set_project_parent(&pid, Some(&office)).unwrap();
    refused(json!({"targets": [{"name": "Lake"}]}), "is a team already").await;
}

#[tokio::test]
async fn a_split_plan_is_shared_and_previewed_where_the_project_lives() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    beads_ready(&h, &pid).await;
    let dir = quarkd::beads::dir_of(h.home.path(), &pid);
    let run = |args: &[&str]| {
        let out = std::process::Command::new(bd())
            .args(args)
            .current_dir(&dir)
            .env("BD_NON_INTERACTIVE", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let engine = run(&[
        "create",
        "Ship the engine",
        "--labels",
        "engine",
        "--silent",
    ]);
    let stays = run(&["create", "Plan the quarter", "--silent"]);
    let later = run(&["create", "Review the quarter", "--silent"]);
    run(&["dep", "add", &engine, &stays]);
    run(&["dep", "add", &later, &engine]);
    // About this machine, which the team stays on.
    run(&["remember", "--key", "cache", "--", "The cache is in ~/lake"]);

    let uri = format!("/v1/projects/{pid}/split");
    let spec = json!({"targets": [
        {"name": "Engine", "labels": ["engine"], "memories": ["cache"]}
    ]});
    let (status, saved) = call(&h.app, "PUT", &uri, Some(json!({"spec": spec}))).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["revision"], 1, "{saved}");
    assert_eq!(saved["state"], "proposed", "{saved}");

    let preview = format!("{uri}/preview");
    let (status, m) = call(&h.app, "GET", &preview, None).await;
    assert_eq!(status, StatusCode::OK, "{m}");
    assert_eq!(m["targets"][0]["counts"]["issues"], 1, "{m}");
    assert_eq!(m["targets"][0]["counts"]["memories"], 1, "{m}");
    assert_eq!(m["left_behind"]["issues"], 2, "{m}");
    // Dependencies cut both ways: Engine's on the office, the office's on it.
    let links = m["links"].as_array().unwrap();
    let cut = |issue: &String, on: &String| {
        links
            .iter()
            .find(|l| l["issue"] == issue.as_str() && l["depends_on"] == on.as_str())
            .unwrap_or_else(|| panic!("no {issue} -> {on} in {m}"))
    };
    assert_eq!(links.len(), 2, "{m}");
    assert_eq!(
        cut(&engine, &stays)["depends_on_target"],
        Value::Null,
        "{m}"
    );
    assert_eq!(cut(&later, &engine)["target"], "", "{m}");
    assert_eq!(cut(&later, &engine)["depends_on_target"], "engine", "{m}");
    assert!(m.get("checks").is_none(), "{m}");
    // Every item, and the team that takes it.
    let item = |m: &Value, id: &str| {
        let items = m["items"].as_array().unwrap();
        items.iter().find(|i| i["id"] == id).unwrap().clone()
    };
    assert_eq!(m["items"].as_array().unwrap().len(), 4, "{m}");
    assert_eq!(
        item(&m, &engine),
        json!({"kind": "issue", "id": engine, "title": "Ship the engine",
               "target": "engine", "labels": ["engine"]})
    );
    assert!(item(&m, &stays).get("target").is_none(), "{m}");
    assert_eq!(item(&m, "cache")["title"], "The cache is in ~/lake", "{m}");
    assert_eq!(item(&m, "cache")["target"], "engine", "{m}");

    // A worker on an issue holds it here.
    h.store.link_task_issue(&pid, "fm-1", &engine).unwrap();
    let (_, m) = call(&h.app, "GET", &preview, None).await;
    assert_eq!(m["checks"][0]["code"], "issue_in_work", "{m}");
    assert_eq!(m["checks"][0]["level"], "block", "{m}");
    assert_eq!(item(&m, &engine)["in_work"], true, "{m}");

    // An edit against the plan as it was is refused; one against the plan
    // as it is goes through.
    let (status, _) = call(&h.app, "PUT", &uri, Some(json!({"spec": spec}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let spec = json!({"targets": [{"name": "Engine", "issues": [engine]}]});
    let edit = json!({"spec": spec, "revision": 1});
    let (status, saved) = call(&h.app, "PUT", &uri, Some(edit)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, read) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(read, saved);

    let (status, _) = raw(&h.app, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_project_splits_where_it_lives_and_the_split_can_be_undone() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let h = harness();
    let (pid, solo) = tokio::join!(ready_project(&h), ready_named(&h, "Selah"));
    let design = add_artifact(&h.app, &pid, "design.md").await;
    let plan = add_artifact(&h.app, &pid, "plan.md").await;
    beads_ready(&h, &pid).await;
    beads_ready(&h, &solo).await;
    let run_in = |p: &str, args: &[&str]| {
        let out = std::process::Command::new(bd())
            .args(args)
            .current_dir(quarkd::beads::dir_of(h.home.path(), p))
            .env("BD_NON_INTERACTIVE", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let run = |args: &[&str]| run_in(&pid, args);
    // Engine takes an epic and its child, Lake an issue that waits for the
    // child; one that stays waits for the child too, and so does another
    // Project's.
    let epic = run(&[
        "create", "Engine", "--type", "epic", "-l", "engine", "--silent",
    ]);
    let api = run(&[
        "create",
        "Ship the API",
        "--parent",
        &epic,
        "-l",
        "engine",
        "--silent",
    ]);
    let lake = run(&["create", "Write through it", "-l", "lake", "--silent"]);
    let stays = run(&["create", "Announce it", "--silent"]);
    let done = run(&["create", "Pick a name", "-l", "engine", "--silent"]);
    run(&["close", &done]);
    run(&["update", &lake, "--status", "in_progress"]);
    run(&["dep", "add", &lake, &api]);
    run(&["dep", "add", &stays, &api]);
    run(&[
        "remember",
        "--key",
        "engine-port",
        "--",
        "It is on localhost",
    ]);
    run(&["remember", "--key", "tone", "--", "Write plainly"]);
    let other = run_in(&solo, &["create", "Use the API", "--silent"]);
    let (status, l) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{solo}/links"),
        Some(json!({"issue_id": other, "depends_on_project": pid, "depends_on_issue": api})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{l}");

    // The issues that are not gates, by id: status and whether it is ready.
    let board = |p: String| {
        let app = h.app.clone();
        async move {
            let (_, list) = call(&app, "GET", &format!("/v1/projects/{p}/issues"), None).await;
            list.as_array()
                .unwrap()
                .iter()
                .filter(|i| i["issue_type"] != "gate")
                .map(|i| {
                    (
                        i["id"].as_str().unwrap().to_string(),
                        (
                            i["status"].as_str().unwrap().to_string(),
                            i["ready"] == true,
                        ),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        }
    };
    let library = |p: String| {
        let app = h.app.clone();
        async move {
            let (_, l) = call(&app, "GET", &format!("/v1/projects/{p}/artifacts"), None).await;
            let l = l.as_array().or(l["artifacts"].as_array()).unwrap().clone();
            l.iter()
                .map(|a| a["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };
    let before = board(pid.clone()).await;

    let uri = format!("/v1/projects/{pid}/split");
    let spec = json!({"targets": [
        {"name": "Engine", "labels": ["engine"], "memories": ["engine-port"], "artifacts": [design]},
        {"name": "Lake", "issues": [lake], "instructions": "# Lake\n"}
    ]});
    let (status, body) = call(&h.app, "PUT", &uri, Some(json!({"spec": spec}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let split = format!("/v1/projects/{pid}:split");
    let undo = format!("/v1/projects/{pid}:unsplit");
    let (status, _) = call(&h.app, "POST", &undo, Some(json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&h.app, "POST", &split, Some(json!({"revision": 9}))).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, r) = call(&h.app, "POST", &split, Some(json!({"revision": 1}))).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["split"]["state"], "applied", "{r}");
    let team = |r: &Value, i: usize| {
        r["split"]["teams"][i]["project_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (engine, lakes) = (team(&r, 0), team(&r, 1));
    for t in [&engine, &lakes] {
        let p = h.store.get_project(t).unwrap();
        assert_eq!(p.parent_id.as_deref(), Some(pid.as_str()));
    }

    // Each issue is open in one Project, and waits as it did before.
    let office = board(pid.clone()).await;
    for i in [&epic, &api, &lake] {
        assert_eq!(office[i].0, "closed", "{office:?}");
    }
    assert_eq!(office[&stays], ("open".to_string(), false));
    let shown = run(&["show", &api, "--json"]);
    assert!(shown.contains("Moved to Engine"), "{shown}");
    let there = board(engine.clone()).await;
    assert_eq!(there.len(), 3, "{there:?}");
    assert_eq!(there[&api], ("open".to_string(), true), "{there:?}");
    let there = board(lakes.clone()).await;
    assert_eq!(there[&lake], ("in_progress".to_string(), false));
    assert_eq!(
        board(solo.clone()).await[&other],
        ("open".to_string(), false)
    );
    let mut waits: Vec<_> = h
        .store
        .list_project_links(&engine)
        .unwrap()
        .into_iter()
        .filter(|l| l.kind == "blocks")
        .map(|l| {
            (
                l.project_id,
                l.issue_id,
                l.depends_on_issue,
                l.gate_id.is_some(),
            )
        })
        .collect();
    waits.sort();
    let mut want = vec![
        (pid.clone(), stays.clone(), api.clone(), true),
        (lakes.clone(), lake.clone(), api.clone(), true),
        (solo.clone(), other.clone(), api.clone(), true),
    ];
    want.sort();
    assert_eq!(waits, want);
    // So do its memories and library files.
    assert!(!run(&["memories", "--json"]).contains("engine-port"));
    assert!(run(&["memories", "--json"]).contains("tone"));
    assert!(run_in(&engine, &["memories", "--json"]).contains("engine-port"));
    assert_eq!(library(pid.clone()).await, vec![plan.clone()]);
    assert_eq!(library(engine.clone()).await, vec![design.clone()]);
    let bare = h
        .store
        .get_project(&pid)
        .unwrap()
        .project_repo_path
        .unwrap();
    let files = || {
        git_out(
            bare.as_ref(),
            &["ls-tree", "-r", "--name-only", "main", "library/"],
        )
    };
    assert!(!files().contains("design"), "{}", files());

    // It is applied once, and its plan is closed to edits.
    let (status, _) = call(&h.app, "POST", &split, Some(json!({"revision": 1}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let edit = json!({"spec": spec, "revision": 1});
    let (status, _) = call(&h.app, "PUT", &uri, Some(edit)).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Work in a team since stops the undo until it is let go.
    let since = format!("{uri}/undo");
    let (status, left) = call(&h.app, "GET", &since, None).await;
    assert_eq!(status, StatusCode::OK, "{left}");
    assert_eq!(left, json!({"since": [], "at_work": []}));
    run_in(&engine, &["create", "Version the API", "--silent"]);
    let (_, left) = call(&h.app, "GET", &since, None).await;
    assert_eq!(left["since"][0]["project_id"], engine.as_str(), "{left}");
    assert_eq!(left["since"][0]["issues"], 1, "{left}");
    let (status, body) = call(&h.app, "POST", &undo, Some(json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("work_since"), "{body}");
    assert!(body.to_string().contains("1 issues"), "{body}");
    let (status, body) = call(&h.app, "POST", &undo, Some(json!({"discard_work": true}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "proposed", "{body}");
    assert_eq!(body["revision"], 2, "{body}");
    assert_eq!(board(pid.clone()).await, before);
    assert!(run(&["memories", "--json"]).contains("engine-port"));
    let mut back = library(pid.clone()).await;
    back.sort();
    let mut both = vec![design.clone(), plan.clone()];
    both.sort();
    assert_eq!(back, both);
    assert!(files().contains("design"), "{}", files());
    for t in [&engine, &lakes] {
        let p = h.store.get_project(t).unwrap();
        assert!(p.archived_at.is_some() && p.parent_id.is_none(), "{p:?}");
    }
    // The other Project waits for this one's issue again.
    let links = h.store.list_project_links(&solo).unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].depends_on_project, pid);
    assert_eq!(
        board(solo.clone()).await[&other],
        ("open".to_string(), false)
    );

    // Applied again, it makes new teams.
    let (status, r) = call(&h.app, "POST", &split, Some(json!({"revision": 2}))).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["split"]["state"], "applied", "{r}");
    assert_ne!(team(&r, 0), engine);
    assert_eq!(library(team(&r, 0)).await, vec![design]);
}

#[tokio::test]
async fn a_split_that_stops_part_way_goes_on() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    beads_ready(&h, &pid).await;
    let uri = format!("/v1/projects/{pid}/issues");
    let new = json!({"title": "Ship the engine", "labels": ["engine"]});
    let (status, i) = call(&h.app, "POST", &uri, Some(new)).await;
    assert_eq!(status, StatusCode::CREATED, "{i}");
    let issue = i["id"].as_str().unwrap().to_string();
    let plan = format!("/v1/projects/{pid}/split");
    let spec = json!({"targets": [{"name": "Engine", "labels": ["engine"]}]});
    let (status, body) = call(&h.app, "PUT", &plan, Some(json!({"spec": spec}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The team is not set up in no time, so the Project keeps everything.
    let split = format!("/v1/projects/{pid}:split");
    let go = |wait: u64| {
        let body = json!({"revision": 1, "wait_secs": wait});
        call(&h.app, "POST", &split, Some(body))
    };
    let (status, r) = go(0).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["split"]["state"], "applying", "{r}");
    let team = r["split"]["teams"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_string();
    let state = |i: String| {
        let (app, uri) = (h.app.clone(), format!("{uri}/{i}"));
        async move { call(&app, "GET", &uri, None).await.1["status"].clone() }
    };
    assert_eq!(state(issue.clone()).await, "open");
    assert_eq!(
        h.store.issue_leaving(&pid, &issue).unwrap().as_deref(),
        Some("Engine")
    );
    let (status, _) = raw(&h.app, "DELETE", &plan, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Applying it again finishes the same team.
    let (status, r) = go(120).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["split"]["state"], "applied", "{r}");
    assert_eq!(r["split"]["teams"][0]["project_id"], team.as_str(), "{r}");
    assert_eq!(state(issue.clone()).await, "closed");
    let there = format!("/v1/projects/{team}/issues/{issue}");
    let (_, moved) = call(&h.app, "GET", &there, None).await;
    assert_eq!(moved["status"], "open", "{moved}");
    assert_eq!(h.store.issue_leaving(&pid, &issue).unwrap(), None);
}

/// The issue above can go while a child stays, or goes to another team.
#[tokio::test]
async fn a_split_can_part_an_issue_from_its_children() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    beads_ready(&h, &pid).await;
    let run = |args: &[&str]| bd_in(&h, &pid, args);
    let make = |title: &str, more: &[&str]| {
        let mut args = vec!["create", title, "--silent", "--no-inherit-labels"];
        args.extend(more);
        run(&args)
    };
    let top = make("Lake", &["--type", "epic", "-l", "lake"]);
    let epic = make(
        "Writes",
        &["--type", "epic", "-l", "lake", "--parent", &top],
    );
    let goes = make("Append", &["-l", "lake", "--parent", &epic]);
    let stays = make("Agree the format", &["--parent", &epic]);
    let other = make("Read it back", &["-l", "engine", "--parent", &epic]);

    let plan = format!("/v1/projects/{pid}/split");
    let spec = json!({"targets": [
        {"name": "Lake", "labels": ["lake"]}, {"name": "Engine", "labels": ["engine"]}
    ]});
    let (status, body) = call(&h.app, "PUT", &plan, Some(json!({"spec": spec}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, preview) = call(&h.app, "GET", &format!("{plan}/preview"), None).await;
    let said = preview["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code"] == "family_apart")
        .unwrap_or_else(|| panic!("{preview}"));
    assert_eq!(said["level"], "warn");
    let said = said["message"].as_str().unwrap();
    assert!(said.starts_with("2 issues are parted"), "{said}");
    assert!(
        said.contains(&format!("{stays} \u{201c}Agree the format\u{201d} stays")),
        "{said}"
    );
    assert!(said.contains("goes to Engine"), "{said}");

    let body = json!({"revision": 1, "wait_secs": 120});
    let split = format!("/v1/projects/{pid}:split");
    let (status, r) = call(&h.app, "POST", &split, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["split"]["state"], "applied", "{r}");
    let here = board(&h, &pid).await;
    for i in [&top, &epic, &goes, &other] {
        assert_eq!(here[i].0, "closed", "{i}");
    }
    assert_eq!(here[&stays], ("open".into(), true));
    let team = |n: usize| r["split"]["teams"][n]["project_id"].as_str().unwrap();
    let lake = board(&h, team(0)).await;
    for i in [&top, &epic, &goes] {
        assert_eq!(lake[i].0, "open", "{i}");
    }
    assert_eq!(board(&h, team(1)).await[&other], ("open".into(), true));

    let (status, r) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{pid}:unsplit"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let back = board(&h, &pid).await;
    for i in [&top, &epic, &goes, &stays, &other] {
        assert_eq!(back[i].0, "open", "{i}");
    }
}

/// Runs `bd` in the Beads database of Project `p`.
fn bd_in(h: &Harness, p: &str, args: &[&str]) -> String {
    let out = std::process::Command::new(bd())
        .args(args)
        .current_dir(quarkd::beads::dir_of(h.home.path(), p))
        .env("BD_NON_INTERACTIVE", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The Project's issues that are not gates or decisions, by id: status and
/// whether it is ready.
async fn board(h: &Harness, p: &str) -> BTreeMap<String, (String, bool)> {
    let (_, list) = call(&h.app, "GET", &format!("/v1/projects/{p}/issues"), None).await;
    list.as_array()
        .unwrap()
        .iter()
        .filter(|i| i["issue_type"] != "gate" && i["issue_type"] != "decision")
        .map(|i| {
            (
                i["id"].as_str().unwrap().to_string(),
                (
                    i["status"].as_str().unwrap().to_string(),
                    i["ready"] == true,
                ),
            )
        })
        .collect()
}

/// The Project's library: slug and version of each file, by id.
async fn shelf(h: &Harness, p: &str) -> BTreeMap<String, (String, i64)> {
    let (_, l) = call(&h.app, "GET", &format!("/v1/projects/{p}/artifacts"), None).await;
    let l = l.as_array().or(l["artifacts"].as_array()).unwrap().clone();
    l.iter()
        .map(|a| {
            (
                a["id"].as_str().unwrap().to_string(),
                (
                    a["slug"].as_str().unwrap().to_string(),
                    a["current_version"].as_i64().unwrap(),
                ),
            )
        })
        .collect()
}

/// Open links that hold an issue: waiting Project and issue, blocking
/// Project and issue.
fn waits(h: &Harness, p: &str) -> Vec<(String, String, String, String)> {
    let mut all: Vec<_> = h
        .store
        .list_project_links(p)
        .unwrap()
        .into_iter()
        .filter(|l| l.kind == "blocks" && l.resolved_at.is_none())
        .map(|l| {
            assert!(l.gate_id.is_some(), "{l:?}");
            (
                l.project_id,
                l.issue_id,
                l.depends_on_project,
                l.depends_on_issue,
            )
        })
        .collect();
    all.sort();
    all
}

fn status(s: &str, ready: bool) -> (String, bool) {
    (s.to_string(), ready)
}

fn check_codes(v: &Value) -> Vec<&str> {
    v["checks"]
        .as_array()
        .map(|c| c.iter().map(|c| c["code"].as_str().unwrap()).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_transfer_plan_is_refused_where_it_cannot_work() {
    let h = harness();
    let pid = ready_project(&h).await;
    let to = ready_project(&h).await;
    let uri = format!("/v1/projects/{pid}/transfer");
    let (status, _) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for (spec, why) in [
        (json!({"to": pid, "merge": true}), "another Project"),
        (json!({"to": "prj_none", "merge": true}), "no Project"),
        (json!({"to": to}), "something to hand over"),
        (
            json!({"to": to, "merge": true, "issues": ["t-1"]}),
            "takes everything",
        ),
        (json!({"to": to, "issues": ["t-1"]}), "t-1"),
        (json!({"to": to, "artifacts": ["nothing"]}), "nothing"),
    ] {
        let body = json!({ "spec": spec });
        let (status, body) = call(&h.app, "PUT", &uri, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains(why), "{why}: {body}");
    }

    // A program office cannot be merged away from its teams, nor a Project
    // with an open question.
    let team = ready_project(&h).await;
    h.store.set_project_parent(&team, Some(&pid)).unwrap();
    seed_decisions_and_proposals(&h, &pid);
    let merge = json!({"spec": {"to": to, "merge": true}});
    let (status, body) = call(&h.app, "PUT", &uri, Some(merge)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, seen) = call(&h.app, "GET", &format!("{uri}/preview"), None).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    let codes = check_codes(&seen);
    assert!(codes.contains(&"has_teams"), "{seen}");
    assert!(codes.contains(&"decision_open"), "{seen}");
    let go = format!("/v1/projects/{pid}:transfer");
    let (status, body) = call(&h.app, "POST", &go, Some(json!({"revision": 1}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("transfer_blocked"), "{body}");
    let undo = format!("/v1/projects/{pid}:untransfer");
    let (status, body) = call(&h.app, "POST", &undo, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, _) = raw(&h.app, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn work_goes_to_another_project_and_comes_back_with_what_was_done() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let h = harness();
    let (pid, to) = tokio::join!(ready_project(&h), ready_project(&h));
    let design = add_artifact(&h.app, &pid, "design.md").await;
    let plan = add_artifact(&h.app, &pid, "plan.md").await;
    let theirs = add_artifact(&h.app, &to, "design.md").await;
    seed_decisions_and_proposals(&h, &pid);
    beads_ready(&h, &pid).await;
    beads_ready(&h, &to).await;
    let run = |args: &[&str]| bd_in(&h, &pid, args);
    let there = |args: &[&str]| bd_in(&h, &to, args);
    // The epic and its child go; one that goes waits for one that stays,
    // one that stays waits for one that goes.
    let epic = run(&["create", "Lake", "--type", "epic", "-l", "lake", "--silent"]);
    let child = run(&[
        "create", "Write", "--parent", &epic, "-l", "lake", "--silent",
    ]);
    let done = run(&["create", "Pick a name", "-l", "lake", "--silent"]);
    run(&["close", &done]);
    let schema = run(&["create", "Fix the schema", "--silent"]);
    let announce = run(&["create", "Announce it", "--silent"]);
    run(&["dep", "add", &child, &schema]);
    run(&["dep", "add", &announce, &child]);
    // And one in each waits for the other's already.
    let read = there(&["create", "Read", "--silent"]);
    let after = run(&["create", "Compact", "-l", "lake", "--silent"]);
    for (p, issue, on, blocker) in [(&to, &read, &pid, &child), (&pid, &after, &to, &read)] {
        let (status, l) = call(
            &h.app,
            "POST",
            &format!("/v1/projects/{p}/links"),
            Some(json!({"issue_id": issue, "depends_on_project": on, "depends_on_issue": blocker})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{l}");
    }
    run(&["remember", "--key", "port", "--", "Lake is on 7400"]);
    run(&["remember", "--key", "tone", "--", "Write plainly"]);
    run(&["remember", "--key", "same", "--", "Both know this"]);
    there(&["remember", "--key", "port", "--", "Ours is on 9000"]);
    there(&["remember", "--key", "same", "--", "Both know this"]);
    let before = (
        board(&h, &pid).await,
        shelf(&h, &pid).await,
        waits(&h, &pid),
    );
    let answered = h
        .store
        .list_project_decisions(Some(&pid), None)
        .unwrap()
        .into_iter()
        .find(|d| d.answer.is_some())
        .unwrap();

    let uri = format!("/v1/projects/{pid}/transfer");
    let spec = json!({"spec": {
        "to": to, "labels": ["lake"], "memories": ["port", "same"],
        "artifacts": ["design", plan], "decisions": [answered.id]
    }});
    let (code, body) = call(&h.app, "PUT", &uri, Some(spec)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let (_, seen) = call(&h.app, "GET", &format!("{uri}/preview"), None).await;
    assert_eq!(seen["targets"][0]["counts"]["issues"], 4, "{seen}");
    assert_eq!(seen["joined"].as_array().unwrap().len(), 2, "{seen}");
    let codes = check_codes(&seen);
    assert_eq!(codes, vec!["memory_renamed", "file_renamed"], "{seen}");
    let item = |id: &str| {
        let items = seen["items"].as_array().unwrap();
        items.iter().find(|i| i["id"] == id).unwrap().clone()
    };
    assert_eq!(item("port")["arrives_as"], "port-from-tempo-portability");
    assert_eq!(item("same")["known_there"], true, "{seen}");
    assert_eq!(item(&design)["arrives_as"], "design-from-tempo-portability");
    assert!(item(&plan).get("arrives_as").is_none(), "{seen}");
    let named = format!("D-{} ", answered.number);
    let title = item(&answered.id)["title"].as_str().unwrap().to_string();
    assert!(title.starts_with(&named), "{title}");

    let go = format!("/v1/projects/{pid}:transfer");
    let (code, body) = call(&h.app, "POST", &go, Some(json!({"revision": 1}))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "applied", "{body}");

    // Each issue is open in one Project and waits as it did.
    let here = board(&h, &pid).await;
    for i in [&epic, &child, &after] {
        assert_eq!(here[i].0, "closed", "{here:?}");
    }
    assert_eq!(here[&announce], status("open", false));
    assert_eq!(here[&schema], status("open", true));
    assert!(run(&["show", &child, "--json"]).contains("Moved to Tempo"));
    let now = board(&h, &to).await;
    assert_eq!(now[&child], status("open", false), "{now:?}");
    assert_eq!(now[&done].0, "closed");
    assert_eq!(now[&read], status("open", false));
    assert_eq!(now[&after], status("open", false));
    let mut want = vec![
        (pid.clone(), announce.clone(), to.clone(), child.clone()),
        (to.clone(), child.clone(), pid.clone(), schema.clone()),
    ];
    want.sort();
    assert_eq!(waits(&h, &pid), want);
    assert!(there(&["show", &read, "--json"]).contains(&child));

    // Memories: the same one is not doubled, the other gets its own key.
    let memories = there(&["memories", "--json"]);
    assert!(memories.contains("Ours is on 9000"), "{memories}");
    assert!(
        memories.contains("port-from-tempo-portability"),
        "{memories}"
    );
    let left = run(&["memories", "--json"]);
    assert!(
        !left.contains("7400") && !left.contains("same") && left.contains("tone"),
        "{left}"
    );
    // Library files: the one whose name is taken has a new one.
    let files = shelf(&h, &to).await;
    assert_eq!(files[&plan], ("plan".to_string(), 1), "{files:?}");
    assert_eq!(files[&theirs].0, "design");
    assert_eq!(files[&design].0, "design-from-tempo-portability");
    assert!(shelf(&h, &pid).await.is_empty());
    let read_plan = format!("/v1/projects/{to}/artifacts/{plan}");
    let (code, body) = call(&h.app, "GET", &read_plan, None).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    // The decision is in both logs.
    let copy = |p: &str| {
        h.store
            .list_project_decisions(Some(p), None)
            .unwrap()
            .into_iter()
            .filter(|d| d.question == answered.question)
            .collect::<Vec<_>>()
    };
    assert_eq!(copy(&pid).len(), 1);
    assert_eq!(copy(&to)[0].answer, answered.answer);

    // Work done there since comes back too.
    there(&["close", &epic, "--force"]);
    there(&["update", &child, "--title", "Write in batches"]);
    let key = "port-from-tempo-portability";
    there(&["remember", "--key", key, "--", "Lake is on 7500"]);
    let (_, left) = call(&h.app, "GET", &format!("{uri}/undo"), None).await;
    assert_eq!(left["blocked"], json!([]), "{left}");
    assert_eq!(left["changed"].as_array().unwrap().len(), 2, "{left}");
    // This Project wrote a memory under the old name meanwhile.
    run(&["remember", "--key", "port", "--", "Ask before you bind one"]);
    let undo = format!("/v1/projects/{pid}:untransfer");
    let (code, body) = call(&h.app, "POST", &undo, None).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "proposed", "{body}");
    let back = board(&h, &pid).await;
    let mut want = before.0.clone();
    want.insert(epic.clone(), status("closed", false));
    assert_eq!(back, want);
    assert!(run(&["show", &child, "--json"]).contains("Write in batches"));
    assert_eq!(waits(&h, &pid), before.2);
    let ids = |s: &BTreeMap<String, (String, i64)>| {
        s.iter()
            .map(|(id, (slug, _))| (id.clone(), slug.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&shelf(&h, &pid).await), ids(&before.1));
    assert_eq!(ids(&shelf(&h, &to).await).len(), 1);
    let left = run(&["memories", "--json"]);
    assert!(
        left.contains("7500") && left.contains("same") && left.contains("Ask before you bind"),
        "{left}"
    );
    let memories = there(&["memories", "--json"]);
    assert!(
        memories.contains("Ours is on 9000") && memories.contains("same"),
        "{memories}"
    );
    assert!(!memories.contains("7500"), "{memories}");
    assert!(copy(&to).is_empty());
    let now = board(&h, &to).await;
    assert_eq!(now[&child].0, "closed", "{now:?}");
    assert_eq!(now[&read], status("open", false), "{now:?}");

    // It can go again, over the closed copies.
    let (code, body) = call(&h.app, "POST", &go, Some(json!({"revision": 2}))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(board(&h, &to).await[&child], status("open", false));
}

#[tokio::test]
async fn a_team_merges_back_into_its_office() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let h = harness();
    let pid = ready_project(&h).await;
    let design = add_artifact(&h.app, &pid, "design.md").await;
    beads_ready(&h, &pid).await;
    let run = |args: &[&str]| bd_in(&h, &pid, args);
    let api = run(&["create", "Ship the API", "-l", "engine", "--silent"]);
    let announce = run(&["create", "Announce it", "--silent"]);
    run(&["dep", "add", &announce, &api]);
    let spec = json!({"spec": {"targets": [
        {"name": "Engine", "labels": ["engine"], "artifacts": [design]}
    ]}});
    let split = format!("/v1/projects/{pid}/split");
    let (code, body) = call(&h.app, "PUT", &split, Some(spec)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let go = format!("/v1/projects/{pid}:split");
    let (code, r) = call(&h.app, "POST", &go, Some(json!({"revision": 1}))).await;
    assert_eq!(code, StatusCode::OK, "{r}");
    let engine = r["split"]["teams"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_string();
    // The team works on: a new issue, a closed one, an answered decision.
    let new = bd_in(&h, &engine, &["create", "Version it", "--silent"]);
    seed_decisions_and_proposals(&h, &engine);
    let open = h
        .store
        .list_project_decisions(Some(&engine), None)
        .unwrap()
        .into_iter()
        .find(|d| d.answer.is_none())
        .unwrap();
    h.store
        .answer_decision(&open.id, "Gateway team", "matt")
        .unwrap();

    // And a repo of its own.
    let own = json!({"url": "https://github.com/acme/tempo-engine.git"});
    let repos = format!("/v1/projects/{engine}/repos");
    let (code, body) = call(&h.app, "POST", &repos, Some(own)).await;
    assert_eq!(code, StatusCode::OK, "{body}");

    let uri = format!("/v1/projects/{engine}/transfer");
    let spec = json!({"spec": {"to": pid, "merge": true}});
    let (code, body) = call(&h.app, "PUT", &uri, Some(spec)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let (_, seen) = call(&h.app, "GET", &format!("{uri}/preview"), None).await;
    let codes = check_codes(&seen);
    assert_eq!(codes, vec!["repos_added", "settings_stay"], "{seen}");
    let merge = format!("/v1/projects/{engine}:transfer");
    let (code, body) = call(&h.app, "POST", &merge, Some(json!({"revision": 1}))).await;
    assert_eq!(code, StatusCode::OK, "{body}");

    // One Project again: the same issues, waiting on each other as before.
    let archived = |p: &str| h.store.get_project(p).unwrap().archived_at.is_some();
    assert!(archived(&engine) && !archived(&pid));
    let names = || -> Vec<String> {
        let repos = h.store.get_project(&pid).unwrap().repos;
        repos.into_iter().filter_map(|r| r.name).collect()
    };
    assert_eq!(names(), vec!["tempo-api", "tempo-engine"]);
    let now = board(&h, &pid).await;
    assert_eq!(now[&api], status("open", true), "{now:?}");
    assert_eq!(now[&new], status("open", true), "{now:?}");
    assert_eq!(now[&announce], status("open", false), "{now:?}");
    assert!(waits(&h, &pid).is_empty());
    let files = shelf(&h, &pid).await;
    assert_eq!(files[&design], ("design".to_string(), 1), "{files:?}");
    let open = |p: &str| {
        h.store
            .list_memory_proposals(p, None)
            .unwrap()
            .iter()
            .filter(|p| p.state.is_open())
            .count()
    };
    let log = |p: &str| h.store.list_project_decisions(Some(p), None).unwrap().len();
    assert_eq!((open(&pid), log(&pid)), (1, 2));

    // Undone, the team is back with its work.
    let undo = format!("/v1/projects/{engine}:untransfer");
    let (code, body) = call(&h.app, "POST", &undo, None).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(!archived(&engine));
    let team = board(&h, &engine).await;
    assert_eq!(team[&api], status("open", true), "{team:?}");
    assert_eq!(team[&new], status("open", true), "{team:?}");
    let now = board(&h, &pid).await;
    assert_eq!(now[&api].0, "closed", "{now:?}");
    assert_eq!(now[&announce], status("open", false), "{now:?}");
    assert_eq!(
        waits(&h, &pid),
        vec![(pid.clone(), announce, engine.clone(), api)]
    );
    assert_eq!((open(&pid), log(&pid)), (0, 0));
    assert_eq!((open(&engine), log(&engine)), (1, 2));
    assert!(shelf(&h, &engine).await.contains_key(&design));
}

#[tokio::test]
async fn work_handed_on_comes_back_in_turn() {
    if !installed() {
        eprintln!("skipping: bd or dolt is not installed");
        return;
    }
    let h = harness();
    let (a, b, c) = tokio::join!(ready_project(&h), ready_project(&h), ready_project(&h));
    for p in [&a, &b, &c] {
        beads_ready(&h, p).await;
    }
    let issue = bd_in(&h, &a, &["create", "Ship it", "--silent"]);
    let hand = |from: String, to: String| {
        let (app, issue) = (h.app.clone(), issue.clone());
        async move {
            let uri = format!("/v1/projects/{from}/transfer");
            let spec = json!({"spec": {"to": to, "issues": [issue]}});
            let (code, body) = call(&app, "PUT", &uri, Some(spec)).await;
            assert_eq!(code, StatusCode::OK, "{body}");
            let go = format!("/v1/projects/{from}:transfer");
            let (code, body) = call(&app, "POST", &go, Some(json!({"revision": 1}))).await;
            assert_eq!(code, StatusCode::OK, "{body}");
        }
    };
    hand(a.clone(), b.clone()).await;
    hand(b.clone(), c.clone()).await;
    let undo = |p: &str| {
        let uri = format!("/v1/projects/{p}:untransfer");
        let app = h.app.clone();
        async move { call(&app, "POST", &uri, None).await }
    };
    let (code, body) = undo(&a).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("undo that first"), "{body}");
    for p in [&b, &a] {
        let (code, body) = undo(p).await;
        assert_eq!(code, StatusCode::OK, "{body}");
    }
    assert_eq!(board(&h, &a).await[&issue], status("open", true));
    for p in [&b, &c] {
        assert_eq!(board(&h, p).await[&issue].0, "closed");
    }

    // A file and a memory handed on hold it back as well.
    let file = add_artifact(&h.app, &a, "notes.md").await;
    bd_in(&h, &a, &["remember", "--key", "port", "--", "On 7400"]);
    let hand = |from: String, to: String, base: i64| {
        let (app, file) = (h.app.clone(), file.clone());
        async move {
            let spec = json!({"to": to, "artifacts": [file], "memories": ["port"]});
            let body = json!({"spec": spec, "revision": base});
            let uri = format!("/v1/projects/{from}/transfer");
            let (code, body) = call(&app, "PUT", &uri, Some(body)).await;
            assert_eq!(code, StatusCode::OK, "{body}");
            let go = format!("/v1/projects/{from}:transfer");
            let rev = json!({"revision": body["revision"]});
            let (code, body) = call(&app, "POST", &go, Some(rev)).await;
            assert_eq!(code, StatusCode::OK, "{body}");
        }
    };
    hand(a.clone(), b.clone(), 2).await;
    hand(b.clone(), c.clone(), 2).await;
    let (code, body) = undo(&a).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    let why = "1 memory, 1 library file went on to";
    assert!(body.to_string().contains(why), "{body}");
    for p in [&b, &a] {
        let (code, body) = undo(p).await;
        assert_eq!(code, StatusCode::OK, "{body}");
    }
    assert!(shelf(&h, &a).await.contains_key(&file));
    assert!(bd_in(&h, &a, &["memories", "--json"]).contains("On 7400"));

    // One that cannot finish keeps its place: the Project that takes the
    // file has a change of its own in the way, not committed.
    let uri = format!("/v1/projects/{a}/transfer");
    let spec = json!({"spec": {"to": c, "issues": [issue], "artifacts": [file]}, "revision": 4});
    let (code, body) = call(&h.app, "PUT", &uri, Some(spec)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let root = h.store.get_project(&c).unwrap().workspace_path.unwrap();
    let stray = std::path::Path::new(&root).join("project/library/notes");
    std::fs::create_dir_all(&stray).unwrap();
    let meta = "artifact.yaml";
    std::fs::write(stray.join(meta), "mine").unwrap();
    let go = format!("/v1/projects/{a}:transfer");
    let (code, body) = call(&h.app, "POST", &go, Some(json!({"revision": 5}))).await;
    assert_ne!(code, StatusCode::OK, "{body}");
    let (_, t) = call(&h.app, "GET", &uri, None).await;
    assert_eq!(t["state"], "applying", "{t}");
    assert!(t.get("running").is_none(), "{t}");
    // Nothing has left yet.
    assert_eq!(board(&h, &a).await[&issue], status("open", true));
    assert_eq!(
        h.store.issue_transferring(&a, &issue).unwrap().as_deref(),
        Some("Tempo: Portability")
    );
    std::fs::remove_dir_all(&stray).unwrap();
    let (code, body) = call(&h.app, "POST", &go, Some(json!({"revision": 5}))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(board(&h, &a).await[&issue].0, "closed");
    assert_eq!(board(&h, &c).await[&issue], status("open", true));
    assert!(shelf(&h, &c).await.contains_key(&file));

    // Nor does it take the file from where it went on to once that transfer
    // is past undoing.
    bd_in(&h, &c, &["remember", "--key", "port", "--", "On 7600"]);
    hand(c.clone(), b.clone(), 0).await;
    let uri = format!("/v1/projects/{c}/transfer");
    let next = json!({"spec": {"to": b, "memories": ["port"]}, "revision": 1});
    bd_in(&h, &c, &["remember", "--key", "port", "--", "On 7700"]);
    let (code, body) = call(&h.app, "PUT", &uri, Some(next)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let (code, body) = undo(&a).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(shelf(&h, &b).await.contains_key(&file));
}
