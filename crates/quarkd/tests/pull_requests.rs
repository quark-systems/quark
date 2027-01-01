//! The PR center end to end over the stub engine and stub forge.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::{
    Check, CheckStatus, CreateProject, DiffSide, EventType, MergeMethod, Mergeability, PrComment,
    PrCommentKind, PrFileSide, ProjectStatus, PullRequestState, RepoSource, Review, ReviewDecision,
    ReviewState, TaskKind, TaskMessage, TaskMessageStatus, TaskState,
};
use quarkd::api::{self, AppState};
use quarkd::chat::RecordingInput;
use quarkd::engine::{EngineTask, FleetSnapshot, LocalWork, StubEngine, StubWrite};
use quarkd::forge::{ForgePr, StubForge};
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::pr_center::PrCenter;
use quarkd::provision::Layout;
use quarkd::store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

const URL: &str = "https://github.com/quark-systems/quark/pull/16";

struct Harness {
    _dir: tempfile::TempDir,
    app: Router,
    store: Arc<Store>,
    engine: Arc<StubEngine>,
    forge: Arc<StubForge>,
    center: PrCenter,
    project_id: String,
}

/// A ready Project with one repo and a workspace, and one task that opened
/// the pull request at [`URL`].
async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let engine = Arc::new(StubEngine::new());
    let forge = Arc::new(StubForge::new());
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        HostEnv::default(),
    ));
    let app = api::router(AppState {
        store: store.clone(),
        engine: engine.clone(),
        harnesses: harnesses.clone(),
        accounts: Arc::new(quarkd::accounts::Accounts::new(
            store.clone(),
            harnesses,
            Arc::new(quarkd::accounts::StubQuota::new()),
            &["CLAUDE_CONFIG_DIR"],
        )),
        sessions: quarkd::sessions::Sessions::disabled("not used in this test"),
        layout: Layout::new(dir.path().join("home")),
        chat: Arc::new(RecordingInput::new()),
        forge: forge.clone(),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: None,
        pushes: false,
    });
    let project = store
        .create_project(CreateProject {
            name: "Quark".into(),
            repos: vec![RepoSource {
                url: "https://github.com/quark-systems/quark.git".into(),
                name: Some("quark".into()),
            }],
            ..Default::default()
        })
        .unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    store
        .set_project_status(
            &project.id,
            ProjectStatus::Ready,
            None,
            Some(ws.to_str().unwrap()),
            None,
        )
        .unwrap();
    store
        .apply_snapshot(
            &project.id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    // No wait between standing approval's tries of one head, and no wait
    // before a hold is reported to the coordinator.
    let center = PrCenter::new(store.clone(), engine.clone(), forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    Harness {
        _dir: dir,
        app,
        store,
        engine,
        forge,
        center,
        project_id: project.id,
    }
}

fn forge_pr(state: PullRequestState, check: CheckStatus) -> ForgePr {
    ForgePr {
        title: "PR center".into(),
        body: String::new(),
        comments: None,
        reactions: None,
        thread_resolved: None,
        default_branch: None,
        author: Some("claude".into()),
        state,
        head_ref: Some("claude/pr-center".into()),
        base_ref: Some("main".into()),
        head_sha: Some("abc123".into()),
        mergeable: Mergeability::Mergeable,
        review_decision: ReviewDecision::None,
        additions: Some(10),
        deletions: Some(2),
        changed_files: Some(2),
        opened_at: Some("2026-10-02T16:00:00Z".into()),
        updated_at: Some("2026-10-02T16:10:00Z".into()),
        merged_at: None,
        closed_at: None,
        checks: vec![Check {
            name: "CI / test".into(),
            status: check,
            conclusion: None,
            details_url: Some("https://github.com/quark-systems/quark/actions/runs/1".into()),
            started_at: None,
            completed_at: None,
        }],
        reviews: vec![],
    }
}

#[tokio::test]
async fn merge_click_with_conflicting_fresh_read_does_not_reach_the_engine() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    // The stored record says mergeable; the fresh read says conflicting.
    let mut conflicting = forge_pr(PullRequestState::Open, CheckStatus::Success);
    conflicting.mergeable = Mergeability::Conflicting;
    h.forge.set(URL, conflicting);
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("try again shortly"));
    assert!(h.engine.writes().is_empty());
}

#[tokio::test]
async fn merge_click_under_a_rate_limit_answers_in_plain_words() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    h.forge.set_rate_limited(URL, true);
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("GitHub is rate limiting requests"),
        "{message}"
    );
    assert!(!message.contains("sign-in"), "{message}");
    assert!(h.engine.writes().is_empty());
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

fn event_types(store: &Store) -> Vec<EventType> {
    store
        .events_after(0, 1000)
        .unwrap()
        .into_iter()
        .map(|e| e.event_type)
        .collect()
}

#[tokio::test]
async fn lists_pull_requests_with_checks_and_reviews() {
    let h = harness().await;
    // Before the forge answers, the pull request is listed with the error.
    h.center.refresh().await;
    let (status, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["number"], 16);
    assert_eq!(list[0]["repo"], "quark-systems/quark");
    assert!(list[0]["sync_error"]
        .as_str()
        .unwrap()
        .contains("no pull request"));

    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Pending));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests?state=open", None).await;
    let pr = &list[0];
    assert_eq!(pr["title"], "PR center");
    assert_eq!(pr["checks_state"], "pending");
    assert_eq!(pr["checks"][0]["name"], "CI / test");
    assert_eq!(pr["sync_error"], Value::Null);
    assert_eq!(pr["evidence"], Value::Null);
    let task_id = pr["task_id"].as_str().unwrap().to_string();
    assert_eq!(
        h.store
            .get_task(&task_id)
            .unwrap()
            .pull_request_url
            .as_deref(),
        Some(URL)
    );

    let (_, other) = call(&h.app, "GET", "/v1/pull-requests?project_id=prj_none", None).await;
    assert_eq!(other, json!([]));
    let (_, merged) = call(&h.app, "GET", "/v1/pull-requests?state=merged", None).await;
    assert_eq!(merged, json!([]));

    let id = pr["id"].as_str().unwrap();
    let (status, one) = call(&h.app, "GET", &format!("/v1/pull-requests/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["id"], id);
    let (status, _) = call(&h.app, "GET", "/v1/pull-requests/pr_nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let types = event_types(&h.store);
    assert!(types.contains(&EventType::PrUpdated));
    assert!(types.contains(&EventType::CheckUpdated));
}

#[tokio::test]
async fn the_body_and_conversation_sync_from_the_forge_live() {
    let h = harness().await;
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.body = "## What\nResync slow clients.".into();
    pr.reviews = vec![Review {
        id: "PRR_1".into(),
        author: Some("rev".into()),
        state: ReviewState::ChangesRequested,
        body: "One thing.".into(),
        submitted_at: Some("2026-10-02T16:20:00Z".into()),
        commit: Some("abc123".into()),
    }];
    let comment = |id: &str, body: &str| PrComment {
        id: id.into(),
        kind: PrCommentKind::Conversation,
        author: Some("matt".into()),
        body: body.into(),
        created_at: Some("2026-10-02T16:15:00Z".into()),
        updated_at: Some("2026-10-02T16:15:00Z".into()),
        url: None,
        review_id: None,
        path: None,
        line: None,
        original_line: None,
        side: None,
        commit: None,
        in_reply_to: None,
    };
    let line = PrComment {
        id: "RC_1".into(),
        kind: PrCommentKind::Inline,
        review_id: Some("PRR_1".into()),
        path: Some("src/a.rs".into()),
        line: Some(3),
        original_line: Some(3),
        side: Some(DiffSide::New),
        created_at: Some("2026-10-02T16:20:00Z".into()),
        ..comment("RC_1", "Rename this.")
    };
    pr.comments = Some(vec![comment("IC_1", "Nice."), line]);
    h.forge.set(URL, pr.clone());
    h.center.refresh().await;

    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    assert_eq!(list[0]["body"], "## What\nResync slow clients.");
    let (status, conv) = call(
        &h.app,
        "GET",
        &format!("/v1/pull-requests/{id}/comments"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entries = conv["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["kind"], "comment");
    assert_eq!(entries[0]["comment"]["body"], "Nice.");
    assert_eq!(entries[1]["kind"], "review");
    assert_eq!(entries[1]["review"]["state"], "changes_requested");
    assert_eq!(entries[1]["threads"][0]["path"], "src/a.rs");
    assert_eq!(entries[1]["threads"][0]["line"], 3);
    assert_eq!(
        entries[1]["threads"][0]["comments"][0]["body"],
        "Rename this."
    );
    let types = event_types(&h.store);
    assert_eq!(
        types
            .iter()
            .filter(|t| **t == EventType::CommentUpdated)
            .count(),
        2
    );

    // An edit and a deletion each stream; an unchanged read emits nothing.
    let mut edited = pr.clone();
    edited.comments = Some(vec![PrComment {
        updated_at: Some("2026-10-02T17:00:00Z".into()),
        ..comment("IC_1", "Nice, thanks.")
    }]);
    h.forge.set(URL, edited);
    h.center.refresh().await;
    h.center.refresh().await;
    let comment_events: Vec<_> = h
        .store
        .events_after(0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type == EventType::CommentUpdated)
        .collect();
    assert_eq!(comment_events.len(), 4);
    assert_eq!(comment_events[2].payload["deleted"], true);
    assert_eq!(comment_events[2].payload["comment"]["id"], "RC_1");
    assert_eq!(
        comment_events[3].payload["comment"]["body"],
        "Nice, thanks."
    );

    // A read that could not get the comments keeps the recorded ones.
    let mut unread = pr.clone();
    unread.comments = None;
    h.forge.set(URL, unread);
    h.center.refresh().await;
    let (_, conv) = call(
        &h.app,
        "GET",
        &format!("/v1/pull-requests/{id}/comments"),
        None,
    )
    .await;
    assert_eq!(conv["entries"][0]["comment"]["body"], "Nice, thanks.");

    let (status, _) = call(&h.app, "GET", "/v1/pull-requests/pr_nope/comments", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_changed_files_bytes_are_served_for_either_side() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.forge.set_diff(
        URL,
        "diff --git a/img/logo.png b/img/logo.png\nindex 1..2 100644\n\
         Binary files a/img/logo.png and b/img/logo.png differ\n\
         diff --git a/big.gif b/big.gif\nnew file mode 100644\nBinary files /dev/null and b/big.gif differ\n\
         diff --git a/data.bin b/data.bin\nBinary files a/data.bin and b/data.bin differ\n",
    );
    h.forge
        .set_file(URL, "img/logo.png", PrFileSide::Head, b"\x89PNG-new");
    h.forge
        .set_file(URL, "img/logo.png", PrFileSide::Base, b"\x89PNG-old");
    h.forge.set_file(
        URL,
        "big.gif",
        PrFileSide::Head,
        &vec![0u8; quarkd::api::pull_requests::MAX_FILE_BYTES + 1],
    );
    h.forge
        .set_file(URL, "data.bin", PrFileSide::Head, b"\x00\x01");
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();

    let get = |q: String| {
        let app = h.app.clone();
        let id = id.clone();
        async move {
            let req = Request::builder()
                .uri(format!("/v1/pull-requests/{id}/files?{q}"))
                .body(Body::empty())
                .unwrap();
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let headers = res.headers().clone();
            let body = res.into_body().collect().await.unwrap().to_bytes();
            (status, headers, body)
        }
    };
    let (status, headers, body) = get("path=img/logo.png".into()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["content-security-policy"], "sandbox");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(&body[..], b"\x89PNG-new");
    let (_, _, body) = get("path=img/logo.png&side=base".into()).await;
    assert_eq!(&body[..], b"\x89PNG-old");

    // Not an image: an attachment.
    let (status, headers, _) = get("path=data.bin".into()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert!(headers["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("attachment"));

    // Over the cap, missing on that side, unchanged, or not a repository path.
    let (status, _, body) = get("path=big.gif".into()).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(String::from_utf8_lossy(&body).contains("too_large"));
    let (status, _, _) = get("path=big.gif&side=base".into()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = get("path=src/other.png".into()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for bad in [
        "path=../img/logo.png",
        "path=/etc/passwd",
        "path=",
        "path=img//logo.png",
    ] {
        let (status, _, _) = get(bad.into()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn diff_whole_and_per_file() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.forge.set_diff(
        URL,
        "diff --git a/a.rs b/a.rs\n+a\ndiff --git a/b.rs b/b.rs\n+b\n",
    );
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap();

    let (status, d) = call(&h.app, "GET", &format!("/v1/pull-requests/{id}/diff"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(d["patch"].as_str().unwrap().contains("b.rs"));
    assert_eq!(d["truncated"], false);

    let (_, d) = call(
        &h.app,
        "GET",
        &format!("/v1/pull-requests/{id}/diff?path=b.rs"),
        None,
    )
    .await;
    assert_eq!(d["patch"], "diff --git a/b.rs b/b.rs\n+b\n");
    assert_eq!(d["path"], "b.rs");

    let (status, _) = call(
        &h.app,
        "GET",
        &format!("/v1/pull-requests/{id}/diff?path=c.rs"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn conflicts_are_listed_only_for_a_conflicting_pr_with_a_clone() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    let path = format!("/v1/pull-requests/{id}/conflicts");

    // Mergeable: nothing to list, and no git runs.
    let (status, c) = call(&h.app, "GET", &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(c["files"], serde_json::json!([]));
    assert!(c["unknown_reason"].is_null());

    // Conflicting, but the Project has no clone of the repo: it says why.
    let mut conflict = forge_pr(PullRequestState::Open, CheckStatus::Success);
    conflict.mergeable = Mergeability::Conflicting;
    h.forge.set(URL, conflict);
    h.center.refresh().await;
    let (status, c) = call(&h.app, "GET", &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(c["files"], serde_json::json!([]));
    assert!(
        c["unknown_reason"]
            .as_str()
            .unwrap()
            .contains("no local clone"),
        "{c}"
    );

    let (status, _) = call(&h.app, "GET", "/v1/pull-requests/nope/conflicts", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_persons_merge_click_carries_the_recheck_setting() {
    // A person's Merge click goes through pr_center::merge, which reads
    // the Project's setting fresh: `same_files` applies there too, not
    // only to standing approval.
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    h.store
        .update_project(
            &h.project_id,
            quark_systems::UpdateProject {
                merge_recheck: Some(quark_systems::MergeRecheck::SameFiles),
                merge_recheck_exempt: Some(vec!["CHANGELOG.md".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::MergePullRequest {
            task_id: "ship-pr-center".into(),
            url: URL.into(),
            method: None,
            recheck: quark_systems::MergeRecheck::SameFiles,
            exempt: vec!["CHANGELOG.md".into()],
        }]
    );
}

#[tokio::test]
async fn comments_reach_the_owning_worker() {
    let h = harness().await;
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap();

    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}/comments"),
        Some(json!({"text": "Use a constant here.", "path": "src/a.rs", "line": 12})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let writes = h.engine.writes();
    let StubWrite::Message { task_id, text } = &writes[0] else {
        panic!("expected a message, got {writes:?}");
    };
    assert_eq!(task_id, "ship-pr-center");
    assert!(text.starts_with(&format!(
        "Review comment on your pull request {URL} on src/a.rs line 12:"
    )));
    assert!(text.contains("Use a constant here."));

    for bad in [
        json!({"text": "  "}),
        json!({"text": "x", "line": 3}),
        json!({"text": "x", "path": "a.rs", "line": 0}),
    ] {
        let (status, _) = call(
            &h.app,
            "POST",
            &format!("/v1/pull-requests/{id}/comments"),
            Some(bad.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(h.engine.writes().len(), 1);
}

#[tokio::test]
async fn merge_goes_through_the_engine_and_reads_back() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();

    // A refusal from the engine is a 409 with its reasons.
    h.engine
        .fail_writes(Some("checks are not green at head abc123"));
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "merge_refused");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not green"));
    h.engine.fail_writes(None);

    // So is the guarded merge's own refusal, whether or not it ends on its own.
    for retry in [false, true] {
        h.engine
            .refuse_merges(Some(("its checks are still running", retry)));
        let (status, body) = call(
            &h.app,
            "POST",
            &format!("/v1/pull-requests/{id}:merge"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "merge_refused");
        assert_eq!(
            body["error"]["message"],
            "merge refused: its checks are still running"
        );
    }
    h.engine.refuse_merges(None);

    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    let (status, pr) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        Some(json!({"method": "rebase"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pr}");
    assert_eq!(pr["state"], "merged");
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::MergePullRequest {
            task_id: "ship-pr-center".into(),
            url: URL.into(),
            method: Some(MergeMethod::Rebase),
            recheck: quark_systems::MergeRecheck::Always,
            exempt: quark_systems::default_merge_recheck_exempt(),
        }]
    );

    // Merging again is refused before the engine runs.
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "merge_refused");
    assert_eq!(h.engine.writes().len(), 1);

    // A merged pull request is not closed.
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:close"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "close_refused");
    assert!(h.forge.closed().is_empty());

    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:rebase"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Any open pull request can be closed from Quark, and a task left with
/// only closed pull requests fails, which tells its coordinator, instead
/// of staying in review for good.
#[tokio::test]
async fn a_closed_pull_request_fails_a_task_left_with_nothing_to_land() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    let closed = |h: &Harness| {
        h.engine
            .writes()
            .into_iter()
            .filter(|w| matches!(w, StubWrite::PullRequestsClosed { .. }))
            .collect::<Vec<_>>()
    };
    assert!(closed(&h).is_empty());

    let (status, pr) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:close"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pr}");
    assert_eq!(pr["state"], "closed");
    assert_eq!(h.forge.closed(), vec![URL.to_string()]);

    h.center.refresh().await;
    assert_eq!(
        closed(&h),
        vec![StubWrite::PullRequestsClosed {
            task_id: "ship-pr-center".into(),
            urls: vec![URL.into()],
        }]
    );
}

#[tokio::test]
async fn workers_hear_of_conflicts_and_failed_checks_once_per_head() {
    let h = harness().await;
    let told = |h: &Harness| -> Vec<String> {
        h.engine
            .writes()
            .into_iter()
            .filter_map(|w| match w {
                StubWrite::Message { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    };

    let mut conflict = forge_pr(PullRequestState::Open, CheckStatus::Success);
    conflict.mergeable = Mergeability::Conflicting;
    h.forge.set(URL, conflict.clone());
    h.center.refresh().await;
    h.center.refresh().await;
    let texts = told(&h);
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains("merge conflicts with main"), "{texts:?}");

    // A send that fails is tried again; a new head is a new problem.
    let mut red = forge_pr(PullRequestState::Open, CheckStatus::Failure);
    red.head_sha = Some("def456".into());
    h.forge.set(URL, red.clone());
    h.engine.fail_writes(Some("worker is busy"));
    h.center.refresh().await;
    h.engine.fail_writes(None);
    h.center.refresh().await;
    h.center.refresh().await;
    let texts = told(&h);
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts[1].starts_with("Checks failed"), "{texts:?}");

    // A draft is still being worked on.
    red.head_sha = Some("0ff".into());
    h.forge.set(
        URL,
        ForgePr {
            state: PullRequestState::Draft,
            ..red
        },
    );
    h.center.refresh().await;
    assert_eq!(told(&h).len(), 2);
}

#[tokio::test]
async fn standing_approval_merges_green_pull_requests_once_per_head() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert!(h.engine.writes().is_empty(), "off by default");

    let (status, project) = call(
        &h.app,
        "PATCH",
        &format!("/v1/projects/{}", h.project_id),
        Some(json!({"standing_approval": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{project}");
    assert_eq!(project["standing_approval"], true);
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::StandingApproval {
            repos: vec!["quark".into()],
            on: true,
        }]
    );

    // The merge is refused (say, a hold); it is not retried on the same head.
    h.engine
        .refuse_merges(Some(("held for the captain", false)));
    h.center.refresh().await;
    h.center.refresh().await;
    h.engine.refuse_merges(None);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(h.engine.writes().len(), 1);

    // A new head is tried again.
    let mut moved = forge_pr(PullRequestState::Open, CheckStatus::Success);
    moved.head_sha = Some("def456".into());
    h.forge.set(URL, moved);
    h.center.refresh().await;
    let writes = h.engine.writes();
    assert_eq!(writes.len(), 2);
    assert!(matches!(
        &writes[1],
        StubWrite::MergePullRequest { method: None, .. }
    ));

    // A stale head is tried again: main moved during the merge.
    let mut stale = forge_pr(PullRequestState::Open, CheckStatus::Success);
    stale.head_sha = Some("5a1e".into());
    h.forge.set(URL, stale);
    h.engine.refuse_merges(Some((
        "stale head 5a1e: rebase onto main, verify the rebased head, then merge",
        true,
    )));
    h.center.refresh().await;
    h.engine.refuse_merges(None);
    h.center.refresh().await;
    assert_eq!(h.engine.writes().len(), 3);

    // A red pull request is never merged, and its worker hears of it.
    let mut red = forge_pr(PullRequestState::Open, CheckStatus::Failure);
    red.head_sha = Some("0ff".into());
    h.forge.set(URL, red);
    h.center.refresh().await;
    let writes = h.engine.writes();
    assert_eq!(writes.len(), 4);
    assert!(matches!(&writes[3], StubWrite::Message { .. }));

    // Turning it off reaches the engine too.
    let (status, _) = call(
        &h.app,
        "PATCH",
        &format!("/v1/projects/{}", h.project_id),
        Some(json!({"standing_approval": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        h.engine.writes()[4],
        StubWrite::StandingApproval {
            repos: vec!["quark".into()],
            on: false,
        }
    );
}

/// What the PR center logged on this thread, as level and message.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<(tracing::Level, String)>>>);

thread_local! {
    /// The capture this thread's events go to, while one is running.
    static CAPTURE: std::cell::RefCell<Option<Logs>> = const { std::cell::RefCell::new(None) };
}

/// Stops a capture when dropped.
struct CaptureGuard;

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURE.with(|c| c.borrow_mut().take());
    }
}

/// Forwards events to this thread's capture. It is the global subscriber, installed
/// once: a per-test `set_default` raced other tests registering the same callsite
/// with no subscriber, which cached the callsite as never enabled, so a capture
/// would sometimes see nothing.
struct Forward;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Forward {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if let Some(logs) = CAPTURE.with(|c| c.borrow().clone()) {
            logs.on_event(event);
        }
    }
}

impl Logs {
    /// Start capturing this thread's events; the guard stops it.
    fn capture() -> (Self, CaptureGuard) {
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            use tracing_subscriber::layer::SubscriberExt;
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Forward))
                .expect("no other global subscriber in this test binary");
        });
        let logs = Self::default();
        CAPTURE.with(|c| *c.borrow_mut() = Some(logs.clone()));
        (logs, CaptureGuard)
    }

    /// Messages logged at `level` so far.
    fn at(&self, level: tracing::Level) -> Vec<String> {
        let all = self.0.lock().unwrap();
        all.iter()
            .filter(|(l, _)| *l == level)
            .map(|(_, m)| m.clone())
            .collect()
    }

    fn on_event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        if event.metadata().target() != "quarkd::pr_center" {
            return;
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0
            .lock()
            .unwrap()
            .push((*event.metadata().level(), message.0));
    }
}

const NOT_DONE: &str = "standing approval merge not done yet; it will be tried again";
const KEEPS_ENDING: &str = "standing approval merge keeps ending without a merge";
const REFUSED: &str = "standing approval merge refused";

/// A harness whose Project has standing approval on and whose pull request
/// is open and green.
async fn approved() -> Harness {
    let h = harness().await;
    h.store
        .update_project(
            &h.project_id,
            quark_systems::UpdateProject {
                standing_approval: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h
}

fn steer(id: &str, text: &str, status: TaskMessageStatus) -> TaskMessage {
    steer_at(id, text, status, None)
}

fn steer_at(id: &str, text: &str, status: TaskMessageStatus, sent_at: Option<&str>) -> TaskMessage {
    TaskMessage {
        id: id.into(),
        text: text.into(),
        status,
        sent_at: sent_at.map(Into::into),
        delivered_at: None,
        read_at: None,
        answered_at: None,
    }
}

fn held_reasons(h: &Harness) -> Vec<String> {
    h.engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::MergeHeld { reason, .. } => Some(reason),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn standing_approval_is_held_for_an_unanswered_message_until_answered() {
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Your pull request lacks the essential fix for the empty cart.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("essential fix"), "{held:?}");

    // A second pass does not tell the coordinator again.
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);

    // Answered: the merge goes ahead.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Your pull request lacks the essential fix for the empty cart.",
            TaskMessageStatus::Answered,
        )],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

#[tokio::test]
async fn standing_approval_is_held_for_an_open_question_until_answered() {
    let h = approved().await;
    h.engine
        .set_open_decisions("ship-pr-center", vec!["form:frm_1".into()]);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("form:frm_1"), "{held:?}");

    // Answered: the merge goes ahead.
    h.engine.set_open_decisions("ship-pr-center", vec![]);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

#[tokio::test]
async fn two_open_forms_hold_a_merge_until_the_last_is_answered() {
    let h = approved().await;
    h.engine.set_open_decisions(
        "ship-pr-center",
        vec!["form:frm_1".into(), "form:frm_2".into()],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(
        held[0].contains("form:frm_1") && held[0].contains("form:frm_2"),
        "{held:?}"
    );
    // One answered: the other still holds.
    h.engine
        .set_open_decisions("ship-pr-center", vec!["form:frm_2".into()]);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    h.engine.set_open_decisions("ship-pr-center", vec![]);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

#[tokio::test]
async fn an_open_question_does_not_hold_a_merge_when_the_worker_is_gone() {
    let h = approved().await;
    h.engine
        .set_open_decisions("ship-pr-center", vec!["form:frm_1".into()]);
    h.engine.set_worker_can_answer("ship-pr-center", false);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "a question left open by a gone worker must not hold for ever: {:?}",
        h.engine.writes()
    );
}

#[tokio::test]
async fn a_message_handed_to_a_replacement_worker_holds_until_it_answers() {
    // The supervisor re-delivers an unanswered message to a replacement
    // worker, so it shows as Delivered (or Read) to the new generation,
    // not Answered: the merge waits for the new worker, then goes ahead.
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing the first worker missed.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    assert_eq!(held_reasons(&h).len(), 1, "{:?}", held_reasons(&h));
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing the first worker missed.",
            TaskMessageStatus::Read,
        )],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing the first worker missed.",
            TaskMessageStatus::Answered,
        )],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

#[tokio::test]
async fn standing_approval_is_held_for_local_commits_past_the_head() {
    let h = approved().await;
    h.engine
        .set_local_commits("ship-pr-center", vec!["Fix the empty cart".into()]);
    h.center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("Fix the empty cart"), "{held:?}");

    h.engine.set_local_commits("ship-pr-center", Vec::new());
    h.center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .any(|w| matches!(w, StubWrite::MergePullRequest { .. })));
}

#[tokio::test]
async fn an_automatic_checks_message_does_not_hold_a_green_merge() {
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            &format!("Checks failed on your pull request {URL}. Read the failures, fix them."),
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    assert!(held_reasons(&h).is_empty());
}

#[tokio::test]
async fn a_persons_merge_click_is_not_held_by_an_unanswered_message() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing.",
            TaskMessageStatus::Delivered,
        )],
    );
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(h
        .engine
        .writes()
        .iter()
        .any(|w| matches!(w, StubWrite::MergePullRequest { .. })));
}

#[tokio::test]
async fn a_merge_that_lands_anyway_names_the_message_and_commits_left() {
    let h = harness().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Your pull request lacks the essential fix.",
            TaskMessageStatus::Read,
        )],
    );
    h.engine
        .set_local_commits("ship-pr-center", vec!["Fix the empty cart".into()]);
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let left = h
        .engine
        .writes()
        .into_iter()
        .find_map(|w| match w {
            StubWrite::PullRequestMerged { left, .. } => Some(left),
            _ => None,
        })
        .expect("merge handed to the engine");
    assert!(left.iter().any(|l| l.contains("essential fix")), "{left:?}");
    assert!(
        left.iter().any(|l| l.contains("Fix the empty cart")),
        "{left:?}"
    );

    // The store projection keeps the task open too, not just the engine.
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn an_unknown_local_work_check_holds_instead_of_assuming_nothing() {
    let h = approved().await;
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            unknown: true,
            ..Default::default()
        },
    );
    h.center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("could not be told"), "{held:?}");
}

#[tokio::test]
async fn a_host_that_cannot_be_asked_holds_then_tells_once_and_merges() {
    let h = approved().await;
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    // A center that still waits: the host-unasked hold holds, and
    // nothing is told yet.
    let waiting = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::from_secs(60 * 60));
    waiting.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
    assert!(held_reasons(&h).is_empty());
    // The report limit passes: told once that the check was not
    // made, and the merge goes on.
    let past = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    past.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("could not be asked"), "{held:?}");
    // Told once: a further pass merges without telling again.
    past.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn a_warm_answer_merges_at_once_when_the_host_is_asleep() {
    let h = approved().await;
    // Checks not green yet: the refresh asks the host and keeps a
    // clean answer, but does not merge.
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Pending));
    h.center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
    // The host goes to sleep, then checks turn green: the kept
    // answer merges at once, with no report.
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    assert!(held_reasons(&h).is_empty());
}

#[tokio::test]
async fn a_draft_warms_the_host_before_it_is_marked_ready() {
    let h = approved().await;
    // A draft: the refresh asks the host and keeps a clean answer.
    h.forge
        .set(URL, forge_pr(PullRequestState::Draft, CheckStatus::Pending));
    h.center.refresh().await;
    // Marked ready after the host went to sleep: the kept answer
    // merges at once.
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    assert!(held_reasons(&h).is_empty());
}

#[tokio::test]
async fn one_pull_request_brings_one_host_unasked_report() {
    let h = approved().await;
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    // The bounded wait tells once and the merge goes on.
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    assert!(h
        .engine
        .writes()
        .iter()
        .any(|w| matches!(w, StubWrite::MergePullRequest { .. })));
    // The pull request lands with leftovers: the leftovers check
    // finds the host unasked again, but does not report a second
    // time and does not keep the task open.
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn a_failed_telling_waits_for_the_next_pass_instead_of_merging() {
    let h = approved().await;
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    h.engine.fail_writes(Some("coordinator unreachable"));
    h.center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
    assert!(held_reasons(&h).is_empty());
    h.engine.fail_writes(None);
    h.center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .any(|w| matches!(w, StubWrite::MergePullRequest { .. })));
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn a_host_unasked_report_survives_a_restart() {
    let h = approved().await;
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    // A fresh PR center over the same store: the host report is
    // not told again, and the leftovers finish at once.
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
}

#[tokio::test]
async fn host_unasked_leftovers_are_not_said_while_another_pull_request_is_open() {
    const OPEN: &str = "https://github.com/quark-systems/quark/pull/17";
    let h = harness().await;
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
                    pull_request_urls: vec![URL.into(), OPEN.into()],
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    h.forge.set(
        OPEN,
        forge_pr(PullRequestState::Draft, CheckStatus::Success),
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    h.center.refresh().await;
    // The merged pull request is told with no leftovers, and the
    // task stays open for the other one.
    assert_eq!(merged_writes(&h), vec![Vec::<String>::new()]);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    // Leftovers recorded before the sibling opened are not said
    // about while it is open.
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let pr_id = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["url"].as_str() == Some(URL))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    h.store.mark_merge_left(&pr_id, "a local commit").unwrap();
    h.center.refresh().await;
    assert!(held_reasons(&h).is_empty());
    assert_eq!(h.store.leftovers_ids().unwrap(), vec![pr_id]);
}

#[tokio::test]
async fn a_pre_feature_merge_with_leftovers_clears_without_a_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quark.db");
    let project_id = {
        let store = Arc::new(Store::open(&path).unwrap());
        let project = store
            .create_project(CreateProject {
                name: "Quark".into(),
                repos: vec![RepoSource {
                    url: "https://github.com/quark-systems/quark.git".into(),
                    name: Some("quark".into()),
                }],
                ..Default::default()
            })
            .unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        store
            .set_project_status(
                &project.id,
                ProjectStatus::Ready,
                None,
                Some(ws.to_str().unwrap()),
                None,
            )
            .unwrap();
        store
            .apply_snapshot(
                &project.id,
                &FleetSnapshot {
                    tasks: vec![EngineTask {
                        id: "ship-pr-center".into(),
                        title: "PR center".into(),
                        kind: Some(TaskKind::Ship),
                        state: TaskState::InReview,
                        state_note: None,
                        state_source: None,
                        harness: Some("claude".into()),
                        pull_request_url: Some(URL.into()),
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
                        warnings: Vec::new(),
                        session_ended: false,
                    }],
                },
            )
            .unwrap();
        let task_id = store.list_tasks(&project.id).unwrap()[0].id.clone();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO pull_requests (id, project_id, task_id, url, provider, repo, number,
                title, state, head_ref, base_ref, head_sha, mergeable, checks_state,
                review_decision, merged_at, synced_at, created_at, pre_feature_merged)
             VALUES ('pr_1', ?1, ?2, ?3, 'github', 'quark-systems/quark', 16,
                'PR center', 'merged', 'claude/pr-center', 'main', 'abc123', 'mergeable',
                'passing', 'none', '2026-10-02T17:00:00Z', '2026-10-02T17:00:00Z',
                '2026-10-02T16:00:00Z', 1)",
            rusqlite::params![project.id, task_id, URL],
        )
        .unwrap();
        project.id
    };
    let store = Arc::new(Store::open(&path).unwrap());
    let engine = Arc::new(StubEngine::new());
    engine.set_local_work_unasked("ship-pr-center", "abc123");
    store.mark_merge_left("pr_1", "a local commit").unwrap();
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    let forge = Arc::new(StubForge::new());
    forge.set(URL, merged);
    let center = PrCenter::new(store.clone(), engine.clone(), forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    // No report, leftovers cleared, task finishes.
    assert!(engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergeHeld { .. })));
    assert!(store.leftovers_ids().unwrap().is_empty());
    assert_eq!(
        store.list_tasks(&project_id).unwrap()[0].state,
        TaskState::Done
    );
}

#[tokio::test]
async fn host_unasked_leftovers_finish_after_the_report_limit() {
    let h = harness().await;
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("could not be asked"), "{held:?}");
}

/// Passes until nothing changes, then more, with a restart in between:
/// the merge is told with what was left once, and cleanly once.
async fn stays_settled(h: &Harness, task_id: &str) {
    h.center.refresh().await;
    h.center.refresh().await;
    let merges = merged_writes(h);
    let held = held_reasons(h);
    assert_eq!(
        merges.iter().filter(|left| !left.is_empty()).count(),
        1,
        "{merges:?}"
    );
    assert!(merges.last().unwrap().is_empty(), "{merges:?}");
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    for _ in 0..3 {
        h.center.refresh().await;
        center.refresh().await;
    }
    assert_eq!(merged_writes(h), merges);
    assert_eq!(held_reasons(h), held);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn a_host_that_never_answers_is_told_once_after_a_merge() {
    let h = harness().await;
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(held_reasons(&h).len(), 1);
    stays_settled(&h, &task_id).await;
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn a_host_unasked_before_the_merge_is_told_once_after_it() {
    let h = approved().await;
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    h.center.refresh().await;
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    stays_settled(&h, &task_id).await;
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn a_cancelled_task_on_a_host_that_never_answers_is_told_once() {
    let h = harness().await;
    let waiting = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::from_secs(60 * 60));
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    waiting.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    // Still within the wait: told what was left, and kept open.
    assert_eq!(h.store.leftovers_ids().unwrap().len(), 1);
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::Cancelled,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
                    pull_request_urls: vec![URL.into()],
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    assert_eq!(
        h.store.get_task(&task_id).unwrap().state,
        TaskState::Cancelled
    );
    waiting.refresh().await;
    waiting.refresh().await;
    let merges = merged_writes(&h);
    for _ in 0..3 {
        waiting.refresh().await;
    }
    assert_eq!(merged_writes(&h), merges);
    assert_eq!(
        merges.iter().filter(|left| !left.is_empty()).count(),
        1,
        "{merges:?}"
    );
    assert!(held_reasons(&h).is_empty());
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn uncommitted_changes_do_not_hold_but_are_mentioned() {
    let h = approved().await;
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            uncommitted: true,
            ..Default::default()
        },
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("uncommitted"), "{held:?}");
    // Mentioned once per head.
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn leftovers_clear_once_the_message_is_answered_and_commits_pushed() {
    let h = harness().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Your pull request lacks the essential fix.",
            TaskMessageStatus::Read,
        )],
    );
    h.engine
        .set_local_commits("ship-pr-center", vec!["Fix the empty cart".into()]);
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);

    // The worker answered and pushed the fix: the leftovers are made,
    // the flag clears and the task finishes.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Your pull request lacks the essential fix.",
            TaskMessageStatus::Answered,
        )],
    );
    h.engine.set_local_commits("ship-pr-center", Vec::new());
    h.center.refresh().await;
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    // The merge is told again, cleanly: the first telling had leftovers.
    let merges: Vec<_> = h
        .engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::PullRequestMerged { left, .. } => Some(left),
            _ => None,
        })
        .collect();
    assert_eq!(merges.len(), 2, "{merges:?}");
    assert!(!merges[0].is_empty() && merges[1].is_empty(), "{merges:?}");
}

#[tokio::test]
async fn the_local_work_query_reaches_the_engine_from_pr_center() {
    let h = approved().await;
    h.store.record_pr_rebase(URL, "old-head", "abc123").unwrap();
    h.engine
        .set_local_commits("ship-pr-center", vec!["Fix the empty cart".into()]);
    h.center.refresh().await;
    let queries = h.engine.local_work_queries();
    assert!(
        queries.iter().any(|(task, head, q)| {
            task == "ship-pr-center"
                && head == "abc123"
                && q.rebased_from == vec!["old-head".to_string()]
                && q.base.as_deref() == Some("main")
        }),
        "{queries:?}"
    );
}

#[tokio::test]
async fn an_old_leftovers_record_naming_only_mains_commits_clears_with_no_report() {
    let h = harness().await;
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let (pr_id, task_id) = (
        list[0]["id"].as_str().unwrap().to_string(),
        list[0]["task_id"].as_str().unwrap().to_string(),
    );
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    let held_before = held_reasons(&h).len();
    // As an older build recorded it: only main's own commit, named as
    // if it were work left behind. The new build's check finds no
    // local commits (base commits are exempt), so it clears at once.
    h.store
        .mark_merge_left(
            &pr_id,
            "a local commit not on the pull request's head: Show when an OpenCode worker starts without Quark's tools (#807)",
        )
        .unwrap();
    assert_eq!(h.store.leftovers_ids().unwrap(), vec![pr_id]);
    h.center.refresh().await;
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(
        held_reasons(&h).len(),
        held_before,
        "no hold report to the coordinator"
    );
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn an_old_leftovers_record_naming_real_work_stays() {
    let h = harness().await;
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let pr_id = list[0]["id"].as_str().unwrap().to_string();
    h.store
        .mark_merge_left(
            &pr_id,
            "a local commit not on the pull request's head: fix the empty cart",
        )
        .unwrap();
    // The work is still there: the record must not clear.
    h.engine
        .set_local_commits("ship-pr-center", vec!["fix the empty cart".into()]);
    h.center.refresh().await;
    assert_eq!(h.store.leftovers_ids().unwrap(), vec![pr_id]);
}

fn merged_writes(h: &Harness) -> Vec<Vec<String>> {
    merged_writes_of(&h.engine)
}

fn merged_writes_of(engine: &StubEngine) -> Vec<Vec<String>> {
    engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::PullRequestMerged { left, .. } => Some(left),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_message_sent_after_the_merge_is_not_left_behind_by_it() {
    let h = harness().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer_at(
            "m1",
            "About the follow-up work.",
            TaskMessageStatus::Delivered,
            Some("2026-10-02T18:00:00Z"),
        )],
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    assert_eq!(merged_writes(&h), vec![Vec::<String>::new()]);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
}

#[tokio::test]
async fn a_real_leftover_is_reported_once_across_a_restart() {
    let h = harness().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer_at(
            "m1",
            "Your pull request lacks the essential fix.",
            TaskMessageStatus::Delivered,
            Some("2026-10-02T16:30:00Z"),
        )],
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    assert_eq!(merged_writes(&h).len(), 1);
    assert!(!merged_writes(&h)[0].is_empty());
    // A fresh PR center over the same store and engine must not tell again.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    assert_eq!(merged_writes(&h).len(), 1, "{:?}", merged_writes(&h));
}

#[tokio::test]
async fn an_upgrade_tells_a_running_task_once_it_lands_with_no_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quark.db");
    let project_id = {
        let store = Arc::new(Store::open(&path).unwrap());
        let project = store
            .create_project(CreateProject {
                name: "Quark".into(),
                repos: vec![RepoSource {
                    url: "https://github.com/quark-systems/quark.git".into(),
                    name: Some("quark".into()),
                }],
                ..Default::default()
            })
            .unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        store
            .set_project_status(
                &project.id,
                ProjectStatus::Ready,
                None,
                Some(ws.to_str().unwrap()),
                None,
            )
            .unwrap();
        store
            .apply_snapshot(
                &project.id,
                &FleetSnapshot {
                    tasks: vec![EngineTask {
                        id: "ship-pr-center".into(),
                        title: "PR center".into(),
                        kind: Some(TaskKind::Ship),
                        state: TaskState::Running,
                        state_note: None,
                        state_source: None,
                        harness: Some("claude".into()),
                        pull_request_url: Some(URL.into()),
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
                        warnings: Vec::new(),
                        session_ended: false,
                    }],
                },
            )
            .unwrap();
        let task_id = store.list_tasks(&project.id).unwrap()[0].id.clone();
        // The pull request merged before the hold rules existed.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO pull_requests (id, project_id, task_id, url, provider, repo, number,
                title, state, head_ref, base_ref, head_sha, mergeable, checks_state,
                review_decision, merged_at, synced_at, created_at)
             VALUES ('pr_1', ?1, ?2, ?3, 'github', 'quark-systems/quark', 16,
                'PR center', 'merged', 'claude/pr-center', 'main', 'abc123', 'mergeable',
                'passing', 'none', '2026-10-02T17:00:00Z', '2026-10-02T17:00:00Z',
                '2026-10-02T16:00:00Z')",
            rusqlite::params![project.id, task_id, URL],
        )
        .unwrap();
        conn.execute(
            "UPDATE pull_requests SET pre_feature_merged = 1 WHERE id = 'pr_1'",
            [],
        )
        .unwrap();
        // As a database from before migration 0084: merge_tells and
        // pre_feature_merged are present (0082 already ran), but no
        // host_unasked_tells, at version 83 (with 0083_task_warnings
        // present). The first Store::open migrated to the latest, so the
        // newer tables are dropped to make the upgrade run again.
        // 0097 adds attribution columns to projects/tasks: drop
        // them (and its tables) so the upgrade runs again too.
        let mut drop_cols = String::new();
        for table in ["projects", "tasks"] {
            for col in [
                "started_by_kind",
                "started_by_ref",
                "started_by_issuer",
                "started_by_subject",
                "started_by_name",
                "started_by_proof",
                "accountable_source",
                "accountable_issuer",
                "accountable_subject",
                "accountable_name",
                "accountable_proof",
                "provenance_device_id",
                "started_by_id",
                "accountable_id",
            ] {
                drop_cols.push_str(&format!("ALTER TABLE {table} DROP COLUMN {col};\n"));
            }
        }
        // 0100 adds a column to tasks: drop it so the upgrade runs again too.
        drop_cols.push_str("ALTER TABLE tasks DROP COLUMN process_only;\n");
        drop_cols.push_str(
            "DROP TABLE IF EXISTS pending_task_attribution;\nDROP TABLE IF EXISTS declared_person;
DROP TABLE IF EXISTS attribution_key;",
        );
        conn.execute_batch(&drop_cols).unwrap();
        conn.execute_batch(
            "DROP TABLE pairing_codes;
             DROP TABLE paired_devices;
             DROP TABLE devices;
             DROP TABLE host_unasked_tells;
             DROP TABLE leftovers_unknown_tells;
             DROP TABLE pr_merge_waits;
             DROP TABLE pr_merge_cooldowns;
             DROP TABLE pr_reactions;
             DROP TABLE pr_thread_resolved;
             DROP TABLE pr_merge_wait_reports;
             DROP TABLE pr_rebases;
             DROP TABLE pr_approved_heads;
             DROP TABLE pr_merge_requests;
             DROP TABLE pr_conflict_tells;
             DROP TABLE secret_audit;
             DROP TABLE audit_log;
             -- 0096 adds a column to preferences and a prune table:
             -- undo them so the upgrade runs again.
             ALTER TABLE preferences DROP COLUMN audit_log_retention_days;
             DROP TABLE IF EXISTS audit_log_prune;
             -- 0094 adds columns to these pre-83 tables: recreate them
             -- in their old shape so the upgrade runs again.
             DROP TABLE project_owners;
             CREATE TABLE project_owners (
                 project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
                 user_id     TEXT NOT NULL,
                 name        TEXT NOT NULL,
                 email       TEXT NOT NULL,
                 github      TEXT NOT NULL,
                 updated_at  TEXT NOT NULL
             );
             DROP TABLE account_owners;
             CREATE TABLE account_owners (
                 account_id  TEXT PRIMARY KEY,
                 user_id     TEXT NOT NULL,
                 name        TEXT NOT NULL
             );
             -- 0101 adds columns to memory_curation: undo them too.
             ALTER TABLE memory_curation DROP COLUMN edited_by;
             ALTER TABLE memory_curation DROP COLUMN revise_error;
             PRAGMA user_version = 83;",
        )
        .unwrap();
        // The telling 0082 seeded for a merged pull request of a
        // running task (migration 0082 already ran, so it does not
        // seed again here).
        conn.execute(
            "INSERT INTO merge_tells (pull_request_id, task_id, landed, told_at)
             VALUES ('pr_1', ?1, 0, '2026-10-02T17:00:00Z')",
            rusqlite::params![task_id],
        )
        .unwrap();
        project.id
    };
    let store = Arc::new(Store::open(&path).unwrap());
    let engine = Arc::new(StubEngine::new());
    engine.set_messages(
        "ship-pr-center",
        vec![steer_at(
            "m1",
            "Your pull request lacks the essential fix.",
            TaskMessageStatus::Delivered,
            Some("2026-10-02T16:30:00Z"),
        )],
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    let forge = Arc::new(StubForge::new());
    forge.set(URL, merged);
    let center = PrCenter::new(store.clone(), engine.clone(), forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    // Still running: the seeded telling stops the false report.
    engine.set_local_work_unasked("ship-pr-center", "abc123");
    center.refresh().await;
    assert!(merged_writes_of(&engine).is_empty());
    // The worker reports done: the task lands, and is told once, with
    // no leftovers named for a merge from before the feature.
    store
        .apply_snapshot(
            &project_id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    center.refresh().await;
    let writes: Vec<Vec<String>> = engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::PullRequestMerged { left, .. } => Some(left),
            _ => None,
        })
        .collect();
    assert_eq!(writes, vec![Vec::<String>::new()], "{writes:?}");
    // A merge from before the hold rules gives no host alarm,
    // even though the host could not be asked.
    assert!(engine.writes().iter().all(
        |w| !matches!(w, StubWrite::MergeHeld { reason, .. } if reason.contains("could not be asked"))
    ));
    assert!(store.leftovers_ids().unwrap().is_empty());
    assert_eq!(
        store.list_tasks(&project_id).unwrap()[0].state,
        TaskState::Done
    );
}

#[tokio::test]
async fn a_merged_pull_request_leaves_a_task_with_another_open_pull_request_alone() {
    const OPEN: &str = "https://github.com/quark-systems/quark/pull/17";
    let h = harness().await;
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
                    pull_request_urls: vec![URL.into(), OPEN.into()],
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    h.forge.set(
        OPEN,
        forge_pr(PullRequestState::Draft, CheckStatus::Success),
    );
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer_at(
            "m1",
            "About the open follow-up.",
            TaskMessageStatus::Delivered,
            Some("2026-10-02T16:30:00Z"),
        )],
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    // The coordinator hears of the merge at once, with no leftovers
    // named or recorded, and the task stays open for the other one.
    assert_eq!(merged_writes(&h), vec![Vec::<String>::new()]);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["url"].as_str() == Some(URL))
        .unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    // Once the other pull request lands too, both merges are told.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer_at(
            "m1",
            "About the open follow-up.",
            TaskMessageStatus::Answered,
            Some("2026-10-02T16:30:00Z"),
        )],
    );
    let mut landed = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    landed.merged_at = Some("2026-10-02T18:00:00Z".into());
    h.forge.set(OPEN, landed);
    h.center.refresh().await;
    // The first merge is told again now that the rest is out of the way,
    // and the second merge is told: the task finishes.
    assert_eq!(merged_writes(&h).len(), 3, "{:?}", merged_writes(&h));
    assert!(merged_writes(&h).iter().all(|left| left.is_empty()));
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn leftovers_clear_when_commits_land_through_a_follow_up_pull_request() {
    const FOLLOW_UP: &str = "https://github.com/quark-systems/quark/pull/17";
    let h = harness().await;
    // The task reports a second pull request, whose head carries the fix.
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
                    pull_request_urls: vec![URL.into(), FOLLOW_UP.into()],
                    terminal: None,
                    worktree: None,
                    worktree_at: None,
                    agent_session: None,
                    host: None,
                    unhealthy: None,
                    warnings: Vec::new(),
                    unanswered_since: None,
                    steer_working_since: None,
                    parked_at: None,
                    process_only: quark_systems::ProcessOnly::unknown(),
                    started_at: None,
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    let mut follow_up = forge_pr(PullRequestState::Open, CheckStatus::Success);
    follow_up.head_sha = Some("def456".into());
    let follow_up_open = follow_up.clone();
    h.forge.set(FOLLOW_UP, follow_up);
    // Still past the merged head, clean against the follow-up's head.
    h.engine
        .set_local_commits("ship-pr-center", vec!["Fix the empty cart".into()]);
    h.engine
        .set_local_work_for_head("ship-pr-center", "def456", LocalWork::default());
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["url"].as_str() == Some(URL))
        .unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    // The follow-up carries the commit, so no leftovers were recorded
    // for the merged pull request; once the follow-up itself lands,
    // the task finishes.
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    let mut landed_follow_up = follow_up_open;
    landed_follow_up.state = PullRequestState::Merged;
    landed_follow_up.merged_at = Some("2026-10-02T18:00:00Z".into());
    h.forge.set(FOLLOW_UP, landed_follow_up);
    h.center.refresh().await;
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn an_unanswered_message_does_not_hold_once_the_worker_cannot_answer() {
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.engine.set_worker_can_answer("ship-pr-center", false);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("never answered"), "{held:?}");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn standing_approval_is_held_while_the_worker_reports_working_after_done() {
    let h = approved().await;
    h.engine
        .set_worker_working_after_done("ship-pr-center", true);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("new round"), "{held:?}");

    // Done again: the merge goes ahead.
    h.engine
        .set_worker_working_after_done("ship-pr-center", false);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

fn read_message(id: &str, text: &str, sent_at: Option<&str>) -> TaskMessage {
    TaskMessage {
        id: id.into(),
        text: text.into(),
        status: TaskMessageStatus::Answered,
        sent_at: sent_at.map(str::to_string),
        delivered_at: None,
        read_at: None,
        answered_at: None,
    }
}

#[tokio::test]
async fn standing_approval_is_held_while_the_worker_read_a_message_without_a_closing_report() {
    let h = approved().await;
    h.engine.set_worker_read_unanswered(
        "ship-pr-center",
        vec![read_message("m1", "Fix the essential thing.", None)],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("Fix the essential thing"), "{held:?}");
    // A closing report (done) ends the hold.
    h.engine
        .set_worker_read_unanswered("ship-pr-center", Vec::new());
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

#[tokio::test]
async fn leftovers_stay_while_the_worker_read_a_message_without_a_closing_report() {
    let h = harness().await;
    h.engine.set_worker_read_unanswered(
        "ship-pr-center",
        vec![read_message("m1", "Fix the essential thing.", None)],
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(!h.store.leftovers_ids().unwrap().is_empty());
    h.engine
        .set_worker_read_unanswered("ship-pr-center", Vec::new());
    h.center.refresh().await;
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
}

#[tokio::test]
async fn an_automatic_read_message_does_not_hold_a_merge() {
    let h = approved().await;
    h.engine.set_worker_read_unanswered(
        "ship-pr-center",
        vec![read_message(
            "m1",
            &format!("Checks failed on your pull request {URL}"),
            None,
        )],
    );
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

#[tokio::test]
async fn a_read_message_sent_after_the_merge_does_not_keep_leftovers() {
    let h = harness().await;
    h.engine.set_worker_read_unanswered(
        "ship-pr-center",
        vec![read_message(
            "m1",
            "Fix the essential thing.",
            Some("2026-10-02T18:00:00Z"),
        )],
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
}

#[tokio::test]
async fn a_read_message_already_listed_as_unanswered_is_not_named_twice() {
    let h = approved().await;
    // Same message via messages() (unanswered) and read-unanswered.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.engine.set_worker_read_unanswered(
        "ship-pr-center",
        vec![read_message("m1", "Fix the essential thing.", None)],
    );
    h.center.refresh().await;
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("Fix the essential thing"), "{held:?}");
}

#[tokio::test]
async fn an_automatic_read_message_first_and_a_persons_second_holds_once() {
    let h = approved().await;
    h.engine.set_worker_read_unanswered(
        "ship-pr-center",
        vec![
            read_message(
                "m1",
                &format!("Checks failed on your pull request {URL}"),
                None,
            ),
            read_message("m2", "Fix the essential thing.", None),
        ],
    );
    h.center.refresh().await;
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("Fix the essential thing"), "{held:?}");
}

#[tokio::test]
async fn a_working_after_done_hold_ends_when_the_worker_cannot_answer() {
    let h = approved().await;
    h.engine
        .set_worker_working_after_done("ship-pr-center", true);
    h.engine.set_worker_can_answer("ship-pr-center", false);
    h.center.refresh().await;
    assert!(
        h.engine
            .writes()
            .iter()
            .any(|w| matches!(w, StubWrite::MergePullRequest { .. })),
        "{:?}",
        h.engine.writes()
    );
}

/// A person merging while the worker's new round is still
/// unfinished leaves the round behind: the task stays open until
/// the worker reports `done` again, and a worker that is gone no
/// longer keeps it open.
#[tokio::test]
async fn leftovers_stay_while_the_worker_round_is_unfinished_after_a_merge() {
    let h = harness().await;
    h.engine
        .set_worker_working_after_done("ship-pr-center", true);
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    // The steer is answered and no commit is left, but the round is
    // not done: the task stays open.
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(!h.store.leftovers_ids().unwrap().is_empty());

    // The worker reports `done` again: the leftovers clear and the
    // task finishes.
    h.engine
        .set_worker_working_after_done("ship-pr-center", false);
    h.center.refresh().await;
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
}

#[tokio::test]
async fn leftovers_clear_after_a_merge_when_the_round_worker_is_gone() {
    let h = harness().await;
    h.engine
        .set_worker_working_after_done("ship-pr-center", true);
    h.engine.set_worker_can_answer("ship-pr-center", false);
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
}

#[tokio::test]
async fn uncommitted_changes_never_keep_a_task_open_after_a_merge() {
    let h = harness().await;
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            uncommitted: true,
            ..Default::default()
        },
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_leftovers_finish_after_the_report_limit() {
    let h = harness().await;
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            unknown: true,
            ..Default::default()
        },
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    let held = held_reasons(&h);
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("could not be told"), "{held:?}");
}

#[tokio::test]
async fn unknown_leftovers_are_reported_once_ever() {
    let h = harness().await;
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            unknown: true,
            ..Default::default()
        },
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(held_reasons(&h).len(), 1);
    // The engine heard of the merge with leftovers, then once cleanly.
    let merges = merged_writes(&h);
    assert_eq!(merges.len(), 2, "{merges:?}");
    assert!(!merges[0].is_empty() && merges[1].is_empty(), "{merges:?}");
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    // More passes on the same center: no second report, no clean
    // telling again, no leftovers back.
    h.center.refresh().await;
    h.center.refresh().await;
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    assert_eq!(merged_writes(&h), merges);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    // A fresh PR center over the same store: still one report, ever.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    center.refresh().await;
    center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    assert_eq!(merged_writes(&h), merges);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn an_old_unknown_leftovers_entry_ends_with_one_last_report() {
    let h = harness().await;
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    // What today's version leaves in the database: leftovers recorded
    // as unknowable, told once with them, and nothing durable saying
    // the report went out.
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let pr_id = list[0]["id"].as_str().unwrap().to_string();
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    h.store
        .mark_merge_left(
            &pr_id,
            "whether the worker has unanswered messages or unpushed commits could not be told: waiting to check again",
        )
        .unwrap();
    // As in real databases: the telling with leftovers was recorded
    // as landed, before the leftovers were marked.
    h.store
        .mark_merge_told_for_task(&pr_id, &task_id, true)
        .unwrap();
    assert_eq!(h.store.leftovers_ids().unwrap(), vec![pr_id]);
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            unknown: true,
            ..Default::default()
        },
    );
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    // The engine gets its clean telling despite the landed row.
    let merges = merged_writes(&h);
    assert_eq!(merges.len(), 2, "{merges:?}");
    assert!(merges[1].is_empty(), "{merges:?}");
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    // And it stays ended across a restart.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    assert_eq!(merged_writes(&h), merges);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn a_failed_clean_telling_is_repeated_without_the_report() {
    let h = harness().await;
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let pr_id = list[0]["id"].as_str().unwrap().to_string();
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    h.store
        .mark_merge_left(
            &pr_id,
            "whether the worker has unanswered messages or unpushed commits could not be told: waiting to check again",
        )
        .unwrap();
    h.store
        .mark_merge_told_for_task(&pr_id, &task_id, true)
        .unwrap();
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            unknown: true,
            ..Default::default()
        },
    );
    // The clean telling fails: the task still finishes, the
    // leftovers are gone, and no telling is recorded.
    h.engine.fail_writes(Some("coordinator unreachable"));
    h.center.refresh().await;
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert_eq!(merged_writes(&h).len(), 1);
    // The next pass repeats only the clean telling, not the report.
    h.engine.fail_writes(None);
    h.center.refresh().await;
    let merges = merged_writes(&h);
    assert_eq!(merges.len(), 2, "{merges:?}");
    assert!(merges[1].is_empty(), "{merges:?}");
    assert_eq!(held_reasons(&h).len(), 0);
    // And a fresh center does not tell again.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    assert_eq!(merged_writes(&h), merges);
    assert_eq!(held_reasons(&h).len(), 0);
}

#[tokio::test]
async fn a_report_that_works_but_a_clean_telling_that_fails_is_repeated() {
    let h = harness().await;
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let pr_id = list[0]["id"].as_str().unwrap().to_string();
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    h.store
        .mark_merge_left(
            &pr_id,
            "whether the worker has unanswered messages or unpushed commits could not be told: waiting to check again",
        )
        .unwrap();
    h.store
        .mark_merge_told_for_task(&pr_id, &task_id, true)
        .unwrap();
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            unknown: true,
            ..Default::default()
        },
    );
    // The report works; only the clean telling fails. The task
    // still finishes and the leftovers stay cleared.
    h.engine.fail_next_clean_tell();
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    assert_eq!(merged_writes(&h).len(), 1);
    // The next pass repeats only the clean telling.
    h.center.refresh().await;
    let merges = merged_writes(&h);
    assert_eq!(merges.len(), 2, "{merges:?}");
    assert!(merges[1].is_empty(), "{merges:?}");
    assert_eq!(held_reasons(&h).len(), 1);
    // And a fresh center does not tell again.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    assert_eq!(merged_writes(&h), merges);
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn unknown_leftovers_are_still_looked_at_when_a_sibling_lands() {
    const OPEN: &str = "https://github.com/quark-systems/quark/pull/17";
    let h = harness().await;
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
                    pull_request_urls: vec![URL.into(), OPEN.into()],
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    let mut draft = forge_pr(PullRequestState::Draft, CheckStatus::Success);
    draft.head_sha = Some("def456".into());
    h.forge.set(OPEN, draft);
    h.engine.set_local_work(
        "ship-pr-center",
        LocalWork {
            unknown: true,
            ..Default::default()
        },
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    // While the sibling is open, the merge is told with no leftovers.
    assert_eq!(merged_writes(&h), vec![Vec::<String>::new()]);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["url"].as_str() == Some(URL))
        .unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
    // Once the sibling lands, the first merge is looked at again:
    // its leftovers are found unknowable, reported once, and told
    // cleanly.
    let mut landed = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    landed.head_sha = Some("def456".into());
    landed.merged_at = Some("2026-10-02T18:00:00Z".into());
    h.forge.set(OPEN, landed);
    h.center.refresh().await;
    let merges = merged_writes(&h);
    // Both merges were looked at and found unknowable, then told
    // cleanly: the first one was not skipped just because it was
    // told before the sibling landed.
    assert_eq!(
        merges.iter().filter(|left| !left.is_empty()).count(),
        2,
        "{merges:?}"
    );
    assert!(
        merges.last().is_some_and(|left| left.is_empty()),
        "{merges:?}"
    );
    assert_eq!(held_reasons(&h).len(), 2);
    assert!(h.store.leftovers_ids().unwrap().is_empty());
    assert_eq!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn a_host_unasked_open_pull_request_still_records_known_leftovers() {
    let h = approved().await;
    // The host could not be asked while the pull request was open,
    // and the coordinator was told once.
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    // It merges, and the worker has an unanswered message: the
    // leftover is recorded, told with leftovers, and holds the
    // task open, as the host report says nothing about it.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing.",
            TaskMessageStatus::Delivered,
        )],
    );
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let task_id = list[0]["task_id"].as_str().unwrap().to_string();
    assert_eq!(h.store.leftovers_ids().unwrap().len(), 1);
    let merges = merged_writes(&h);
    assert!(
        merges.last().is_some_and(|left| left
            .iter()
            .any(|reason| reason.contains("has not answered"))),
        "{merges:?}"
    );
    assert_ne!(h.store.get_task(&task_id).unwrap().state, TaskState::Done);
}

#[tokio::test]
async fn a_hold_survives_a_restart_of_the_pr_center() {
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Fix the essential thing.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
    // A fresh PR center over the same store and engine: the message is
    // still unanswered, so the merge is still held.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
}

/// The same pull request moved to `head`, its checks at `check`.
fn moved(head: &str, check: CheckStatus) -> ForgePr {
    let mut pr = forge_pr(PullRequestState::Open, check);
    pr.head_sha = Some(head.into());
    pr
}

#[tokio::test]
async fn a_rebased_head_merges_once_its_checks_pass_and_none_of_it_is_a_warning() {
    let h = approved().await;
    let (logs, _guard) = Logs::capture();

    // Main had moved: the merge pushed a rebased head and refused for now.
    h.engine.refuse_merges(Some((
        "abc123 did not contain main's tip, so it was rebased and pushed as def456; the gates \
         passed on it, so merge again once its checks pass",
        true,
    )));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(logs.at(tracing::Level::INFO).last().unwrap(), NOT_DONE);
    h.engine.refuse_merges(None);

    // The forge shows the rebased head, its checks running: nothing to try.
    h.forge.set(URL, moved("def456", CheckStatus::Pending));
    h.center.refresh().await;
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);

    // Its checks pass: the next pass merges it, with no one asking.
    h.forge.set(URL, moved("def456", CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 2);
    assert!(matches!(
        h.engine.writes().as_slice(),
        [StubWrite::MergePullRequest { .. }]
    ));
    assert_eq!(logs.at(tracing::Level::WARN), Vec::<String>::new());
    assert_eq!(logs.at(tracing::Level::ERROR), Vec::<String>::new());
}

#[tokio::test]
async fn a_failed_read_is_tried_again_and_reported_only_when_it_keeps_failing() {
    let h = approved().await;
    let (logs, _guard) = Logs::capture();

    // The forge did not answer the guard: nothing was decided about the head.
    h.engine.refuse_merges(Some((
        "could not read whether abc123 contains main's tip: gh api \
         repos/quark-systems/quark/compare/a...b: HTTP 502 (read 3 times)",
        true,
    )));
    h.center.refresh().await;
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 2, "the same head is tried again");
    assert_eq!(logs.at(tracing::Level::INFO).last().unwrap(), NOT_DONE);
    assert_eq!(logs.at(tracing::Level::WARN), Vec::<String>::new());

    // It keeps failing: from the third try on, that is trouble worth filing.
    h.center.refresh().await;
    assert_eq!(logs.at(tracing::Level::WARN), vec![KEEPS_ENDING]);

    // A read that failed before the guard ran is tried again too.
    h.engine.refuse_merges(None);
    h.engine
        .fail_writes(Some("gh api repos/quark-systems/quark/pulls/16: timed out"));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 4);
    h.engine.fail_writes(None);

    // The forge answers again: the head merges without the pull request moving.
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 5);
    assert!(matches!(
        h.engine.writes().as_slice(),
        [StubWrite::MergePullRequest { .. }]
    ));
}

#[tokio::test]
async fn a_lasting_refusal_is_a_warning_and_waits_for_the_pull_request_to_move() {
    let h = approved().await;
    let (logs, _guard) = Logs::capture();
    h.engine.refuse_merges(Some((
        "the gates did not pass on abc123: test: failed",
        false,
    )));
    h.center.refresh().await;
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(logs.at(tracing::Level::WARN), vec![REFUSED]);
}

#[tokio::test]
async fn a_head_is_not_tried_again_before_its_wait_is_over() {
    let h = approved().await;
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone());
    h.engine
        .refuse_merges(Some(("its checks are still running", true)));
    center.refresh().await;
    // A minute by default: the passes in between leave the head alone.
    center.refresh().await;
    center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn gate_evidence_and_artifacts() {
    use quark_systems::{
        ArtifactKind, Evidence, EvidenceArtifact, Gate, GateCase, GateKind, GateState,
    };
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("journeys")).unwrap();
    std::fs::write(dir.path().join("journeys/trace.zip"), b"PK-trace").unwrap();
    let artifact = |kind, path: &str| EvidenceArtifact {
        id: path.into(),
        kind,
        name: path.rsplit('/').next().unwrap().into(),
        content_type: "application/zip".into(),
        size_bytes: Some(8),
        url: String::new(),
    };
    let evidence = Evidence {
        head_sha: Some("abc123".into()),
        state: GateState::Failed,
        stale: false,
        started_at: None,
        completed_at: None,
        gates: vec![Gate {
            kind: GateKind::Journeys,
            state: GateState::Failed,
            summary: Some("1 of 1 failed".into()),
            started_at: None,
            completed_at: None,
            cases: vec![GateCase {
                name: "merge a PR".into(),
                state: GateState::Failed,
                duration_ms: Some(1200),
                message: Some("timed out".into()),
                artifacts: vec![
                    artifact(ArtifactKind::Trace, "journeys/trace.zip"),
                    artifact(ArtifactKind::Screenshot, "journeys/gone.png"),
                ],
            }],
        }],
    };
    h.engine
        .set_evidence("ship-pr-center", evidence, dir.path().to_path_buf());
    h.center.refresh().await;

    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let pr = &list[0];
    let e = &pr["evidence"];
    assert_eq!(e["state"], "failed");
    assert_eq!(e["stale"], false);
    assert_eq!(e["gates"][0]["kind"], "journeys");
    let trace = &e["gates"][0]["cases"][0]["artifacts"][0];
    assert_eq!(trace["kind"], "trace");
    let url = trace["url"].as_str().unwrap().to_string();
    assert!(url.starts_with(&format!(
        "/v1/pull-requests/{}/evidence/artifacts/",
        pr["id"].as_str().unwrap()
    )));

    let req = Request::builder().uri(&url).body(Body::empty()).unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "application/zip");
    assert_eq!(res.headers()["content-security-policy"], "sandbox");
    let body = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"PK-trace");

    // A listed file that is gone, and ids the evidence does not list.
    let gone = e["gates"][0]["cases"][0]["artifacts"][1]["url"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _) = call(&h.app, "GET", &gone, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let id = pr["id"].as_str().unwrap();
    let escape = quarkd::store::artifact_id("../../etc/passwd");
    let (status, _) = call(
        &h.app,
        "GET",
        &format!("/v1/pull-requests/{id}/evidence/artifacts/{escape}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Unchanged evidence emits nothing; a moved head marks it stale.
    let seq = h.store.last_seq().unwrap();
    h.center.refresh().await;
    assert_eq!(h.store.last_seq().unwrap(), seq);
    let mut moved = forge_pr(PullRequestState::Open, CheckStatus::Success);
    moved.head_sha = Some("def456".into());
    h.forge.set(URL, moved);
    h.center.refresh().await;
    let (_, one) = call(&h.app, "GET", &format!("/v1/pull-requests/{id}"), None).await;
    assert_eq!(one["evidence"]["stale"], true);
}

#[tokio::test]
async fn a_merged_pull_request_moves_its_task_to_done_live() {
    let h = harness().await;
    let mut rx = h.store.subscribe();
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;

    let task = &h.store.list_tasks(&h.project_id).unwrap()[0];
    assert_eq!(task.state, TaskState::Done);
    let mut changed = None;
    while let Ok(event) = rx.try_recv() {
        if event.event_type == EventType::TaskStateChanged {
            changed = Some(event);
        }
    }
    let changed = changed.expect("the board is told the task moved");
    assert_eq!(changed.payload["task"]["state"], "done");
    assert_eq!(changed.payload["previous_state"], "in_review");

    // The engine cleans the task up; the board keeps it done.
    h.store
        .apply_snapshot(&h.project_id, &FleetSnapshot { tasks: vec![] })
        .unwrap();
    assert_eq!(
        h.store.list_tasks(&h.project_id).unwrap()[0].state,
        TaskState::Done
    );
}

#[tokio::test]
async fn a_merge_made_outside_the_engine_is_handed_to_it_once() {
    let h = harness().await;
    let told = |h: &Harness| {
        h.engine
            .writes()
            .into_iter()
            .filter(|w| matches!(w, StubWrite::PullRequestMerged { .. }))
            .count()
    };
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(told(&h), 0);

    // Merged on GitHub: the engine is told, and a failed call is retried.
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.engine.fail_writes(Some("busy"));
    h.center.refresh().await;
    assert_eq!(told(&h), 0);
    h.engine.fail_writes(None);
    h.center.refresh().await;
    assert_eq!(
        h.engine.writes().last(),
        Some(&StubWrite::PullRequestMerged {
            task_id: "ship-pr-center".into(),
            url: URL.into(),
            left: Vec::new(),
        })
    );
    h.center.refresh().await;
    assert_eq!(told(&h), 1);
}

#[tokio::test]
async fn a_merge_is_handed_to_every_task_that_reported_the_pull_request() {
    let h = harness().await;
    let task = |id: &str| EngineTask {
        id: id.into(),
        title: id.into(),
        kind: Some(TaskKind::Ship),
        state: TaskState::InReview,
        state_note: None,
        state_source: None,
        harness: Some("kiro".into()),
        pull_request_url: Some(URL.into()),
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
        warnings: Vec::new(),
        session_ended: false,
    };
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    // A review and a rebase of the same pull request report it too.
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![task("ship-pr-center"), task("review-pr"), task("rebase-pr")],
            },
        )
        .unwrap();
    h.center.refresh().await;

    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    h.center.refresh().await;
    h.center.refresh().await;

    // Every one is done on the board, and the engine hears of the merge
    // once for each, so it stops each worker.
    for id in ["ship-pr-center", "review-pr", "rebase-pr"] {
        assert_eq!(task_state(&h, id), TaskState::Done, "{id}");
        assert_eq!(merges_told(&h, id), 1, "{id}");
    }
}

/// A coordinator transcript entry, as the transcript tap records it.
fn coordinator_entry(
    role: quark_systems::TranscriptRole,
    text: &str,
    call: &str,
) -> quark_systems::TranscriptEntry {
    quark_systems::TranscriptEntry {
        role,
        text: text.into(),
        tool_name: Some("Bash".into()),
        tool_call_id: Some(call.into()),
        is_error: false,
        truncated: false,
        ts: None,
        tool: None,
        turn_end: false,
        compaction: None,
    }
}

#[tokio::test]
async fn a_pull_request_the_coordinator_opens_itself_is_tracked_and_its_merge_told_once() {
    use quark_systems::TranscriptRole::{ToolCall, ToolResult};
    use quarkd::store::TranscriptSource;
    let h = harness().await;
    let own = "https://github.com/quark-systems/proto/pull/4";
    let source = TranscriptSource::Coordinator {
        project_id: h.project_id.clone(),
    };
    // The call in one read of the log, its result in the next; a `gh pr
    // view` printing a URL is not an opening.
    h.store
        .apply_transcript(
            &h.project_id,
            &source,
            "/log.jsonl",
            10,
            &[
                coordinator_entry(
                    ToolCall,
                    r#"{"command":"git push -u origin x && gh pr create --base main --title t"}"#,
                    "c1",
                ),
                coordinator_entry(ToolCall, r#"{"command":"gh pr view 9"}"#, "c2"),
                coordinator_entry(
                    ToolResult,
                    "https://github.com/quark-systems/proto/pull/9",
                    "c2",
                ),
            ],
        )
        .unwrap();
    h.store
        .apply_transcript(
            &h.project_id,
            &source,
            "/log.jsonl",
            20,
            &[coordinator_entry(
                ToolResult,
                &format!("remote: \n{own}\n"),
                "c1",
            )],
        )
        .unwrap();
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let urls: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["url"].as_str().unwrap())
        .collect();
    assert!(urls.contains(&own), "{urls:?}");
    assert!(!urls.contains(&"https://github.com/quark-systems/proto/pull/9"));

    let told = |h: &Harness| {
        h.engine
            .writes()
            .into_iter()
            .filter(|w| matches!(w, StubWrite::CoordinatorPullRequestMerged { .. }))
            .count()
    };
    h.forge
        .set(own, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(told(&h), 0);

    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(own, merged);
    h.engine.fail_writes(Some("busy"));
    h.center.refresh().await;
    assert_eq!(told(&h), 0);
    h.engine.fail_writes(None);
    h.center.refresh().await;
    assert_eq!(
        h.engine.writes().last(),
        Some(&StubWrite::CoordinatorPullRequestMerged {
            project_id: h.project_id.clone(),
            url: own.into(),
        })
    );
    h.center.refresh().await;
    assert_eq!(told(&h), 1);
}

/// A pull request the coordinator opened itself merges from Quark through
/// the guarded merge too, and its merge is not told a second time.
#[tokio::test]
async fn a_pull_request_no_task_owns_merges_through_the_engine() {
    use quark_systems::TranscriptRole::{ToolCall, ToolResult};
    use quarkd::store::TranscriptSource;
    let h = harness().await;
    let own = "https://github.com/quark-systems/proto/pull/4";
    let source = TranscriptSource::Coordinator {
        project_id: h.project_id.clone(),
    };
    h.store
        .apply_transcript(
            &h.project_id,
            &source,
            "/log.jsonl",
            10,
            &[coordinator_entry(
                ToolCall,
                r#"{"command":"git push -u origin x && gh pr create --base main --title t"}"#,
                "c1",
            )],
        )
        .unwrap();
    h.store
        .apply_transcript(
            &h.project_id,
            &source,
            "/log.jsonl",
            20,
            &[coordinator_entry(
                ToolResult,
                &format!("remote: \n{own}\n"),
                "c1",
            )],
        )
        .unwrap();
    h.forge
        .set(own, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["url"] == own)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(own, merged);
    let (status, pr) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pr}");
    assert_eq!(pr["state"], "merged");
    assert_eq!(
        h.engine.writes(),
        vec![StubWrite::MergeUntaskedPullRequest {
            project_id: h.project_id.clone(),
            url: own.into(),
            method: None,
            recheck: quark_systems::MergeRecheck::Always,
            exempt: quark_systems::default_merge_recheck_exempt(),
        }]
    );
    h.center.refresh().await;
    assert!(!h
        .engine
        .writes()
        .iter()
        .any(|w| matches!(w, StubWrite::CoordinatorPullRequestMerged { .. })));
}

const PARENT: &str = "https://github.com/quark-systems/quark/pull/15";

/// The harness plus a second task whose pull request [`PARENT`] is the
/// branch `w1` into `main`, with [`URL`] stacked on it (base `w1`).
async fn stacked() -> Harness {
    let h = harness().await;
    let task = |id: &str, url: &str| EngineTask {
        id: id.into(),
        title: id.into(),
        kind: Some(TaskKind::Ship),
        state: TaskState::InReview,
        state_note: None,
        state_source: None,
        harness: Some("claude".into()),
        pull_request_url: Some(url.into()),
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
        warnings: Vec::new(),
        session_ended: false,
    };
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![task("ship-pr-center", URL), task("w1-stack", PARENT)],
            },
        )
        .unwrap();
    let mut child = forge_pr(PullRequestState::Open, CheckStatus::Success);
    child.base_ref = Some("w1".into());
    let mut parent = forge_pr(PullRequestState::Open, CheckStatus::Success);
    parent.head_ref = Some("w1".into());
    h.forge.set(URL, child);
    h.forge.set(PARENT, parent);
    h.forge.set_default_branch(URL, "main");
    h.forge.set_default_branch(PARENT, "main");
    h.center.refresh().await;
    h
}

fn merged_at(url: &str, h: &Harness, at: &str) {
    let mut pr = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    pr.merged_at = Some(at.into());
    if url == URL {
        pr.base_ref = Some("w1".into());
    } else {
        pr.head_ref = Some("w1".into());
    }
    h.forge.set(url, pr);
}

fn task_state(h: &Harness, engine_id: &str) -> TaskState {
    let tasks = h.store.list_tasks(&h.project_id).unwrap();
    let ids = h.store.task_ids_by_engine(&h.project_id).unwrap();
    tasks
        .into_iter()
        .find(|t| t.id == ids[engine_id])
        .unwrap()
        .state
}

fn merges_told(h: &Harness, engine_id: &str) -> usize {
    h.engine
        .writes()
        .into_iter()
        .filter(
            |w| matches!(w, StubWrite::PullRequestMerged { task_id, .. } if task_id == engine_id),
        )
        .count()
}

fn stranded_told(h: &Harness) -> Vec<StubWrite> {
    h.engine
        .writes()
        .into_iter()
        .filter(|w| matches!(w, StubWrite::PullRequestStranded { .. }))
        .collect()
}

#[tokio::test]
async fn a_stacked_pull_request_merged_after_its_base_s_did_not_land() {
    let h = stacked().await;
    // The base's pull request merges first; the stacked one lands on `w1`
    // ten seconds later, where nothing carries it to `main`.
    merged_at(PARENT, &h, "2026-10-02T17:00:00Z");
    h.center.refresh().await;
    merged_at(URL, &h, "2026-10-02T17:00:10Z");
    h.center.refresh().await;
    h.center.refresh().await;

    assert_eq!(task_state(&h, "w1-stack"), TaskState::Done);
    assert_eq!(merges_told(&h, "w1-stack"), 1);
    assert_eq!(task_state(&h, "ship-pr-center"), TaskState::InReview);
    assert_eq!(merges_told(&h, "ship-pr-center"), 0);
    assert_eq!(
        stranded_told(&h),
        vec![StubWrite::PullRequestStranded {
            task_id: Some("ship-pr-center".into()),
            url: URL.into(),
            base: "w1".into(),
            default_branch: "main".into(),
        }]
    );
}

#[tokio::test]
async fn a_stacked_pull_request_lands_when_its_base_s_merges_after_it() {
    let h = stacked().await;
    merged_at(URL, &h, "2026-10-02T17:00:00Z");
    h.center.refresh().await;
    // Merged into `w1` while `w1`'s own pull request is open: not landed,
    // and not stranded either.
    assert_eq!(task_state(&h, "ship-pr-center"), TaskState::InReview);
    assert_eq!(merges_told(&h, "ship-pr-center"), 0);
    assert!(stranded_told(&h).is_empty());

    merged_at(PARENT, &h, "2026-10-02T17:05:00Z");
    h.center.refresh().await;
    assert_eq!(task_state(&h, "ship-pr-center"), TaskState::Done);
    assert_eq!(merges_told(&h, "ship-pr-center"), 1);
    assert!(stranded_told(&h).is_empty());
}

#[tokio::test]
async fn a_pull_request_on_a_merged_base_is_flagged_and_not_merged() {
    let h = stacked().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let child = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["url"] == URL)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    merged_at(PARENT, &h, "2026-10-02T17:00:00Z");
    h.center.refresh().await;
    h.center.refresh().await;
    let told: Vec<String> = h
        .engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::Message { task_id, text } if task_id == "ship-pr-center" => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("targets w1"), "{}", told[0]);

    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{child}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "off_default_branch");
}

/// When the pull request below a stacked one closes unmerged, Quark does
/// not retarget the one above (Matt, 2026-12-03): its worker is not told
/// to, the coordinator is told once, and a merge says what to decide.
#[tokio::test]
async fn a_pull_request_on_a_closed_base_is_flagged_for_the_coordinator() {
    let h = stacked().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let child = list
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["url"] == URL)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut closed = forge_pr(PullRequestState::Closed, CheckStatus::Success);
    closed.head_ref = Some("w1".into());
    closed.closed_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(PARENT, closed);
    h.center.refresh().await;
    h.center.refresh().await;

    let writes = h.engine.writes();
    assert!(
        !writes.iter().any(
            |w| matches!(w, StubWrite::Message { task_id, .. } if task_id == "ship-pr-center")
        ),
        "{writes:?}"
    );
    let flagged: Vec<_> = writes
        .into_iter()
        .filter(|w| matches!(w, StubWrite::PullRequestBaseClosed { .. }))
        .collect();
    assert_eq!(
        flagged,
        vec![StubWrite::PullRequestBaseClosed {
            task_id: Some("ship-pr-center".into()),
            url: URL.into(),
            base: "w1".into(),
            below: PARENT.into(),
        }]
    );

    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{child}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "off_default_branch");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("closed without merging"), "{message}");
}

/// A repo switched to merge into any branch merges a pull request into the
/// branch it is based on, through the engine (quark#373). Off, the merge is
/// refused and says how to allow it; a repo with open pull requests into
/// other branches cannot be switched off.
#[tokio::test]
async fn a_repo_that_merges_into_any_branch_merges_there() {
    let h = harness().await;
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.base_ref = Some("integration/agentic-work".into());
    h.forge.set(URL, pr);
    h.forge.set_default_branch(URL, "main");
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    let merge = format!("/v1/pull-requests/{id}:merge");

    let (status, body) = call(&h.app, "POST", &merge, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "off_default_branch");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("targets integration/agentic-work, not main"),
        "{message}"
    );
    assert!(message.contains("merge into other branches"), "{message}");

    let project = format!("/v1/projects/{}", h.project_id);
    let (status, body) = call(
        &h.app,
        "PATCH",
        &project,
        Some(json!({"merge_targets": {"any_branch": ["not a path"]}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let on = json!({"merge_targets": {"any_branch": ["quark-systems/quark"]}});
    let (status, body) = call(&h.app, "PATCH", &project, Some(on)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["merge_targets"]["any_branch"][0],
        "quark-systems/quark"
    );
    let (_, repos) = call(&h.app, "GET", &format!("{project}/merge-targets"), None).await;
    assert_eq!(repos[0]["name"], "quark");
    assert_eq!(repos[0]["path"], "quark-systems/quark");
    assert_eq!(repos[0]["any_branch"], true);

    // Switching it off while the pull request is open is refused.
    let (status, body) = call(
        &h.app,
        "PATCH",
        &project,
        Some(json!({"merge_targets": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "targets_in_use");
    assert!(body["error"]["message"].as_str().unwrap().contains(URL));

    let (status, body) = call(&h.app, "POST", &merge, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(h
        .engine
        .writes()
        .iter()
        .any(|w| matches!(w, StubWrite::MergePullRequest { .. })));
}

/// A local folder's repo is listed by its clone's forge remote, with its
/// default branch.
#[tokio::test]
async fn a_local_folder_is_listed_by_its_remote() {
    let h = harness().await;
    let clone = h._dir.path().join("ws/repos/local");
    std::fs::create_dir_all(&clone).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "trunk"]);
    git(&["remote", "add", "origin", "git@github.com:acme/local.git"]);
    git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    let mut repos = h.store.get_project(&h.project_id).unwrap().repos;
    repos.push(RepoSource {
        url: "/Users/someone/src/local".into(),
        name: Some("local".into()),
    });
    h.store
        .set_project_repos(&h.project_id, repos, false)
        .unwrap();
    let (status, list) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{}/merge-targets", h.project_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let local = list
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "local")
        .unwrap();
    assert_eq!(local["path"], "acme/local");
    assert_eq!(local["default_branch"], "trunk");
    assert_eq!(local["any_branch"], false);
}

/// The harness's task in review on `URL` (merged) and a stray `#226`, as a
/// worker's bare number once left behind (quark#687).
const STRAY: &str = "https://github.com/quark-systems/quark/pull/226";

async fn with_stray() -> (Harness, FleetSnapshot) {
    let h = harness().await;
    let snap = FleetSnapshot {
        tasks: vec![EngineTask {
            id: "ship-pr-center".into(),
            title: "PR center".into(),
            kind: Some(TaskKind::Ship),
            state: TaskState::InReview,
            state_note: None,
            state_source: None,
            harness: Some("claude".into()),
            pull_request_url: Some(STRAY.into()),
            pull_request_urls: vec![URL.into(), STRAY.into()],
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
            warnings: Vec::new(),
            session_ended: false,
        }],
    };
    h.store.apply_snapshot(&h.project_id, &snap).unwrap();
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    (h, snap)
}

fn told_merged(h: &Harness) -> usize {
    h.engine
        .writes()
        .into_iter()
        .filter(|w| matches!(w, StubWrite::PullRequestMerged { .. }))
        .count()
}

#[tokio::test]
async fn a_pull_request_that_does_not_exist_stops_holding_its_task() {
    let (h, _) = with_stray().await;
    let state = || h.store.list_tasks(&h.project_id).unwrap()[0].state;
    let stray = || h.store.pull_request_by_url(&h.project_id, STRAY).unwrap();
    h.forge.set_missing(STRAY, true);

    // One read may only be the forge lagging behind a new pull request.
    h.center.refresh().await;
    assert_eq!(stray().state, PullRequestState::Open);
    assert!(!stray().missing);
    assert_eq!(state(), TaskState::InReview);
    assert_eq!(told_merged(&h), 1);

    h.center.refresh().await;
    assert_eq!(stray().state, PullRequestState::Closed);
    assert!(stray().missing);
    assert!(stray().sync_error.unwrap().contains("does not exist"));
    assert_eq!(state(), TaskState::Done);
    // The engine hears of the merge again, to finish its task too.
    assert_eq!(told_merged(&h), 2);
    h.center.refresh().await;
    assert_eq!(told_merged(&h), 2);

    // The number is given to a pull request later.
    h.forge.set_missing(STRAY, false);
    h.forge.set(
        STRAY,
        forge_pr(PullRequestState::Open, CheckStatus::Success),
    );
    h.center.refresh().await;
    assert_eq!(stray().state, PullRequestState::Open);
    assert!(!stray().missing);
}

#[tokio::test]
async fn a_failed_read_does_not_mark_a_pull_request_missing() {
    let (h, _) = with_stray().await;
    // The stub's answer for a URL it does not know is an ordinary failure.
    for _ in 0..3 {
        h.center.refresh().await;
    }
    let pr = h.store.pull_request_by_url(&h.project_id, STRAY).unwrap();
    assert_eq!(pr.state, PullRequestState::Open);
    assert!(!pr.missing);
}

#[tokio::test]
async fn a_stray_pull_request_is_removed_from_its_task_and_stays_out() {
    let (h, snap) = with_stray().await;
    h.center.refresh().await;
    let id = h
        .store
        .pull_request_by_url(&h.project_id, STRAY)
        .unwrap()
        .id;
    let path = format!("/v1/pull-requests/{id}");

    // The engine refuses: nothing is removed.
    h.engine.fail_writes(Some("busy"));
    let (status, _) = call(&h.app, "DELETE", &path, None).await;
    assert!(!status.is_success());
    assert!(h.store.get_pull_request(&id).is_ok());
    h.engine.fail_writes(None);

    let (status, _) = call(&h.app, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(h.engine.writes().contains(&StubWrite::RemovePullRequest {
        task_id: "ship-pr-center".into(),
        url: STRAY.into(),
    }));
    assert!(event_types(&h.store).contains(&EventType::PrRemoved));
    let task = &h.store.list_tasks(&h.project_id).unwrap()[0];
    assert_eq!(task.pull_request_url.as_deref(), Some(URL));
    let (status, _) = call(&h.app, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A snapshot read before the removal does not bring it back, and the
    // task is done with the pull request that landed.
    h.store.apply_snapshot(&h.project_id, &snap).unwrap();
    let task = &h.store.list_tasks(&h.project_id).unwrap()[0];
    assert_eq!(task.pull_request_url.as_deref(), Some(URL));
    h.center.refresh().await;
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["url"], URL);
    let task = &h.store.list_tasks(&h.project_id).unwrap()[0];
    assert_eq!(task.state, TaskState::Done);
    assert_eq!(told_merged(&h), 2);
}

async fn merge_wait_of(h: &Harness) -> Option<Value> {
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    list[0].get("merge_wait").cloned().filter(|v| !v.is_null())
}

#[tokio::test]
async fn a_refusal_stays_shown_over_three_passes_with_the_same_since() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.center.refresh().await;
    let first = merge_wait_of(&h).await.unwrap();
    assert_eq!(first["kind"], "refused");
    let since = first["since"].as_str().unwrap().to_string();
    let seq = h.store.last_seq().unwrap();
    h.center.refresh().await;
    h.center.refresh().await;
    let again = merge_wait_of(&h).await.unwrap();
    assert_eq!(again["kind"], "refused");
    assert_eq!(again["since"], since);
    // An unchanged wait sends no further event.
    assert_eq!(h.store.last_seq().unwrap(), seq);
}

#[tokio::test]
async fn each_hold_kind_appears_and_clears() {
    // Unanswered message.
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Please look again at this.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "unanswered_message"
    );
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Please look again at this.",
            TaskMessageStatus::Answered,
        )],
    );
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_none());

    // Unpushed commits.
    let h = approved().await;
    h.engine
        .set_local_commits("ship-pr-center", vec!["Fix the empty cart".into()]);
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "unpushed_commits");
    h.engine.set_local_commits("ship-pr-center", Vec::new());
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_none());

    // A check that could not be made.
    let h = approved().await;
    h.engine.set_local_work(
        "ship-pr-center",
        quarkd::engine::LocalWork {
            commits: vec![],
            uncommitted: false,
            unknown: true,
        },
    );
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "check_unknown");
    h.engine.set_local_work(
        "ship-pr-center",
        quarkd::engine::LocalWork {
            commits: vec![],
            uncommitted: false,
            unknown: false,
        },
    );
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_none());
}

#[tokio::test]
async fn a_conflict_clears_the_wait() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_some());
    let mut conflicting = forge_pr(PullRequestState::Open, CheckStatus::Success);
    conflicting.mergeable = Mergeability::Conflicting;
    h.forge.set(URL, conflicting);
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_none());
}

#[tokio::test]
async fn turning_merge_when_green_off_clears_the_wait_with_an_event() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_some());
    let seq = h.store.last_seq().unwrap();
    let (status, _) = call(
        &h.app,
        "PATCH",
        &format!("/v1/projects/{}", h.project_id),
        Some(json!({"standing_approval": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(merge_wait_of(&h).await.is_none());
    assert!(h.store.last_seq().unwrap() > seq);
}

#[tokio::test]
async fn a_rebase_wait_survives_the_new_head_and_its_running_checks() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "rebased and pushed",
        true,
        quark_verify::RefusalCause::RebasedWaiting("newhead".into()),
    )));
    h.center.refresh().await;
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "brought_up_to_date");
    assert_eq!(wait["head_sha"], "newhead");
    // The new head is read, checks still running: the wait stays.
    let mut moved = forge_pr(PullRequestState::Open, CheckStatus::Pending);
    moved.head_sha = Some("newhead".into());
    h.forge.set(URL, moved);
    h.center.refresh().await;
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "brought_up_to_date");
    assert_eq!(wait["head_sha"], "newhead");
}

#[tokio::test]
async fn a_restart_with_a_reported_hold_does_not_report_a_second_message() {
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer("m1", "First message.", TaskMessageStatus::Delivered)],
    );
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    // A fresh PR center over the same store: no second report.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    // A second message on the same head: still no second report.
    h.engine.set_messages(
        "ship-pr-center",
        vec![
            steer("m1", "First message.", TaskMessageStatus::Delivered),
            steer("m2", "Second message.", TaskMessageStatus::Delivered),
        ],
    );
    center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn nothing_is_recorded_without_merge_when_green() {
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_none());
}

#[tokio::test]
async fn a_host_unasked_wait_appears_and_clears() {
    let h = approved().await;
    // A long report limit, so the wait is shown instead of letting go.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::from_secs(60 * 60));
    h.engine.set_local_work_unasked("ship-pr-center", "abc123");
    center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "host_unasked");
    assert!(h
        .engine
        .writes()
        .iter()
        .all(|w| !matches!(w, StubWrite::MergePullRequest { .. })));
    // A new head the host can be asked about: the wait clears.
    let mut moved = forge_pr(PullRequestState::Open, CheckStatus::Success);
    moved.head_sha = Some("def456".into());
    h.forge.set(URL, moved);
    center.refresh().await;
    assert!(merge_wait_of(&h).await.is_none());
}

#[tokio::test]
async fn a_rate_limit_does_not_replace_a_refusal_and_it_shows_again() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.center.refresh().await;
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "refused");
    let since = wait["since"].as_str().unwrap().to_string();
    let limited = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO)
        .limiting_until(Some(std::time::Instant::now() + Duration::from_secs(60)));
    limited.refresh().await;
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(
        wait["kind"], "refused",
        "the limit must not replace the refusal"
    );
    assert_eq!(wait["since"], since);
    h.center.refresh().await;
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "refused");
    assert_eq!(wait["since"], since);
}

#[tokio::test]
async fn a_rate_limit_between_hold_reports_gives_one_report_in_total() {
    let h = approved().await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Please look again.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    let since = merge_wait_of(&h).await.unwrap()["since"]
        .as_str()
        .unwrap()
        .to_string();
    let limited = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO)
        .limiting_until(Some(std::time::Instant::now() + Duration::from_secs(60)));
    limited.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "rate_limited");
    h.center.refresh().await;
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "unanswered_message");
    // The hold's start is the one before the limit, not a new one.
    assert_eq!(wait["since"], since);
    assert_eq!(held_reasons(&h).len(), 1);
}

#[tokio::test]
async fn a_brought_up_to_date_wait_keeps_at_the_new_head_and_drops_elsewhere() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "rebased and pushed",
        true,
        quark_verify::RefusalCause::RebasedWaiting("newhead".into()),
    )));
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "brought_up_to_date"
    );
    // At the new commit, checks pending: kept.
    let mut moved = forge_pr(PullRequestState::Open, CheckStatus::Pending);
    moved.head_sha = Some("newhead".into());
    h.forge.set(URL, moved.clone());
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "brought_up_to_date"
    );
    // At the new commit, no checks yet: kept.
    moved.checks = vec![];
    h.forge.set(URL, moved);
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "brought_up_to_date"
    );
    // Any other commit: gone.
    let mut other = forge_pr(PullRequestState::Open, CheckStatus::Pending);
    other.head_sha = Some("workerpush".into());
    h.forge.set(URL, other);
    h.center.refresh().await;
    assert!(merge_wait_of(&h).await.is_none());
}

#[tokio::test]
async fn a_brought_up_to_date_wait_keeps_while_still_at_the_old_commit() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "rebased and pushed",
        true,
        quark_verify::RefusalCause::RebasedWaiting("newhead".into()),
    )));
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "brought_up_to_date"
    );
    // The forge still shows the old commit: kept.
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "brought_up_to_date"
    );
}

#[tokio::test]
async fn a_main_failing_refusal_is_tried_again_until_it_merges() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "main is red",
        false,
        quark_verify::RefusalCause::MainFailing,
    )));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "main_failing");
    assert!(
        wait["text"].as_str().unwrap().contains("try again"),
        "{}",
        wait["text"]
    );
    let since = wait["since"].as_str().unwrap().to_string();
    // Still red: a repeat asks only how the base stands, and does not
    // spend a merge try; the wait keeps its start.
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(h.engine.base_clear_asks(), 1);
    assert_eq!(merge_wait_of(&h).await.unwrap()["since"], since);
    // The base stands clear: the head is tried again by itself, keeping
    // the wait's start while the try still finds it failing.
    h.engine.set_base_clear(true);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 2);
    assert_eq!(merge_wait_of(&h).await.unwrap()["since"], since);
    // Main is green again: the same head merges and the wait goes.
    h.engine.refuse_merges_with_cause(None);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 3);
    assert!(merge_wait_of(&h).await.is_none());
}

#[tokio::test]
async fn a_main_failing_wait_survives_a_restart_and_is_tried_again() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "main is red",
        false,
        quark_verify::RefusalCause::MainFailing,
    )));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    let since = merge_wait_of(&h).await.unwrap()["since"]
        .as_str()
        .unwrap()
        .to_string();
    // A fresh PR center over the same store: the wait and its start are
    // kept, and the repeat goes through the base question, whatever the
    // wait's age: still red, no merge try is spent.
    let center = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(h.engine.base_clear_asks(), 1);
    // The base stands clear: the head is tried again.
    h.engine.set_base_clear(true);
    center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 2);
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "main_failing");
    assert_eq!(wait["since"], since);
}

#[tokio::test]
async fn a_refusal_other_than_a_failing_base_is_not_tried_again() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "its checks failed",
        false,
        quark_verify::RefusalCause::ChecksFailed(vec!["CI / test".into()]),
    )));
    h.center.refresh().await;
    h.center.refresh().await;
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "refused");
}

#[tokio::test]
async fn a_refusal_survives_a_temporary_hold_and_shows_again() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.center.refresh().await;
    let since = merge_wait_of(&h).await.unwrap()["since"]
        .as_str()
        .unwrap()
        .to_string();
    // A temporary hold overwrites the refusal while it lasts.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Please look again.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "unanswered_message"
    );
    // The hold clears: the refusal comes back instead of vanishing,
    // and the head is not tried again.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Please look again.",
            TaskMessageStatus::Answered,
        )],
    );
    h.center.refresh().await;
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "refused");
    // Restored as it was: the age counts from the original refusal.
    assert_eq!(wait["since"], since);
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn a_rate_limit_is_shown_for_a_pull_request_whose_sync_failed() {
    let h = approved().await;
    let limited = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO)
        .limiting_until(Some(std::time::Instant::now() + Duration::from_secs(60)));
    // First pass syncs the pull request in without merging (limited).
    limited.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 0);
    h.forge.set_rate_limited(URL, true);
    limited.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "rate_limited",
        "a failed sync must not hide the rate-limit wait"
    );
    assert_eq!(h.engine.merge_attempts(), 0);
}

#[tokio::test]
async fn two_pull_requests_waiting_on_a_failing_base_merge_one_after_another() {
    const SECOND: &str = "https://github.com/quark-systems/quark/pull/17";
    let h = harness().await;
    h.store
        .update_project(
            &h.project_id,
            quark_systems::UpdateProject {
                standing_approval: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let task = |id: &str, url: &str| EngineTask {
        id: id.into(),
        title: id.into(),
        kind: Some(TaskKind::Ship),
        state: TaskState::InReview,
        state_note: None,
        state_source: None,
        harness: Some("claude".into()),
        pull_request_url: Some(url.into()),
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
        warnings: Vec::new(),
        session_ended: false,
    };
    h.store
        .apply_snapshot(
            &h.project_id,
            &FleetSnapshot {
                tasks: vec![task("ship-pr-center", URL), task("ship-second", SECOND)],
            },
        )
        .unwrap();
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.forge.set(
        SECOND,
        forge_pr(PullRequestState::Open, CheckStatus::Success),
    );
    h.engine.refuse_merges_with_cause(Some((
        "main is red",
        false,
        quark_verify::RefusalCause::MainFailing,
    )));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 2);
    // Still red: one question for both, and no merge try is spent.
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 2);
    assert_eq!(h.engine.base_clear_asks(), 1);
    // The base passes: both merge, one after another in the same pass,
    // after one more question.
    h.engine.set_base_clear(true);
    h.engine.refuse_merges_with_cause(None);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 4);
    assert_eq!(h.engine.base_clear_asks(), 2);
    let writes = h.engine.writes();
    let merges = writes
        .iter()
        .filter(|w| matches!(w, StubWrite::MergePullRequest { .. }))
        .count();
    assert_eq!(merges, 2);
}

#[tokio::test]
async fn a_main_failing_head_still_asks_after_a_hold_replaces_its_wait() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "main is red",
        false,
        quark_verify::RefusalCause::MainFailing,
    )));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "main_failing");
    // A hold replaces the stored wait.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Please look again at this.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "unanswered_message"
    );
    // The hold ends, main still red: no merge try is spent, the base
    // question decides, and the wait is shown again.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Please look again at this.",
            TaskMessageStatus::Answered,
        )],
    );
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(h.engine.base_clear_asks(), 1);
    let wait = merge_wait_of(&h).await.unwrap();
    assert_eq!(wait["kind"], "main_failing");
    assert!(wait["text"].as_str().unwrap().contains("try again"));
}

fn set_cooldown(h: &Harness, minutes: u32, reviewer: Option<&str>) {
    h.store
        .update_project(
            &h.project_id,
            quark_systems::UpdateProject {
                merge_cooldown_minutes: Some(minutes),
                merge_cooldown_reviewer: reviewer.map(str::to_string),
                ..Default::default()
            },
        )
        .unwrap();
}

fn center_at(h: &Harness, at: time::OffsetDateTime) -> PrCenter {
    PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone()).now_for_tests(move || at)
}

#[tokio::test]
async fn cooldown_holds_a_green_pull_request_until_it_runs_out() {
    let h = approved().await;
    set_cooldown(&h, 5, None);
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "cooldown");
    assert_eq!(h.engine.merge_attempts(), 0);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn cooldown_off_by_default_merges_at_once() {
    let h = approved().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn named_reviewers_review_ends_the_cooldown_early() {
    let h = approved().await;
    set_cooldown(&h, 5, Some("chatgpt-codex-connector"));
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![Review {
        id: "r1".into(),
        author: Some("chatgpt-codex-connector".into()),
        state: ReviewState::Approved,
        body: String::new(),
        submitted_at: None,
        commit: Some("abc123".into()),
    }];
    h.forge.set(URL, pr);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn named_reviewers_thumbs_up_ends_the_cooldown_early() {
    let h = approved().await;
    set_cooldown(&h, 5, Some("chatgpt-codex-connector"));
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reactions = Some(vec![quarkd::forge::PrReaction {
        user: "chatgpt-codex-connector[bot]".into(),
        content: "+1".into(),
        created_at: Some("2999-01-01T00:00:00Z".into()),
    }]);
    h.forge.set(URL, pr);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn a_silent_reviewer_never_blocks_beyond_the_cooldown() {
    let h = approved().await;
    set_cooldown(&h, 5, Some("chatgpt-codex-connector"));
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "cooldown");
    assert_eq!(h.engine.merge_attempts(), 0);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn an_unanswered_review_comment_holds_past_the_cooldown_and_reaches_the_worker() {
    let h = approved().await;
    set_cooldown(&h, 5, None);
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![Review {
        id: "r1".into(),
        author: Some("matt".into()),
        state: ReviewState::Commented,
        body: "Please fix the empty cart message.".into(),
        submitted_at: None,
        commit: Some("abc123".into()),
    }];
    h.forge.set(URL, pr);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "review_unanswered"
    );
    assert_eq!(h.engine.merge_attempts(), 0);
    let told: Vec<String> = h
        .engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::Message { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert!(
        told.iter()
            .any(|t| t.contains("commented on your pull request")),
        "{told:?}"
    );
    // A new push answers the review: the epoch restarts and the
    // cooldown runs again, then the merge goes through.
    let mut pushed = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pushed.head_sha = Some("def456".into());
    h.forge.set(URL, pushed);
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn a_quarkd_restart_neither_loses_nor_restarts_the_cooldown() {
    let h = approved().await;
    set_cooldown(&h, 5, None);
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "cooldown");
    let fresh = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone());
    fresh.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "cooldown");
    assert_eq!(h.engine.merge_attempts(), 0);
}

#[tokio::test]
async fn a_persons_merge_click_is_not_held_by_the_cooldown() {
    let h = harness().await;
    h.store
        .update_project(
            &h.project_id,
            quark_systems::UpdateProject {
                standing_approval: Some(true),
                merge_cooldown_minutes: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 0);
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    let id = list[0]["id"].as_str().unwrap().to_string();
    let mut merged = forge_pr(PullRequestState::Merged, CheckStatus::Success);
    merged.merged_at = Some("2026-10-02T17:00:00Z".into());
    h.forge.set(URL, merged);
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.engine.merge_attempts(), 1);
}

fn inline_comment(id: &str, author: &str, review_id: &str, in_reply_to: Option<&str>) -> PrComment {
    PrComment {
        id: id.into(),
        kind: PrCommentKind::Inline,
        author: Some(author.into()),
        body: "A finding.".into(),
        created_at: Some("2026-10-02T16:20:00Z".into()),
        updated_at: None,
        url: None,
        review_id: Some(review_id.into()),
        path: Some("src/lib.rs".into()),
        line: Some(10),
        original_line: Some(10),
        side: Some(DiffSide::New),
        commit: Some("abc123".into()),
        in_reply_to: in_reply_to.map(str::to_string),
    }
}

fn codex_review_pr() -> ForgePr {
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![Review {
        id: "r1".into(),
        author: Some("chatgpt-codex-connector[bot]".into()),
        state: ReviewState::Commented,
        body: "One finding: the empty cart message is stale.".into(),
        submitted_at: None,
        commit: Some("abc123".into()),
    }];
    pr.comments = Some(vec![inline_comment(
        "c1",
        "chatgpt-codex-connector[bot]",
        "r1",
        None,
    )]);
    pr
}

#[tokio::test]
async fn codex_findings_hold_until_the_worker_answers_a_thread() {
    let h = approved().await;
    set_cooldown(&h, 5, Some("chatgpt-codex-connector"));
    h.forge.set(URL, codex_review_pr());
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "review_unanswered"
    );
    assert_eq!(h.engine.merge_attempts(), 0);
    // The worker is told about the review, as review comments are today.
    let told: Vec<String> = h
        .engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::Message { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert!(
        told.iter()
            .any(|t| t.contains("commented on your pull request")),
        "{told:?}"
    );
    // The worker answers the thread from the account that opened the
    // pull request, and pushes nothing.
    let mut answered = codex_review_pr();
    answered.comments = Some(vec![
        inline_comment("c1", "chatgpt-codex-connector[bot]", "r1", None),
        inline_comment("c2", "claude", "r1", Some("c1")),
    ]);
    h.forge.set(URL, answered);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn a_resolved_thread_answers_the_review() {
    let h = approved().await;
    set_cooldown(&h, 5, None);
    let mut pr = codex_review_pr();
    pr.thread_resolved = Some(vec![quarkd::forge::ThreadResolved {
        thread_id: "c1".into(),
        resolved: true,
    }]);
    h.forge.set(URL, pr);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn a_review_without_threads_is_answered_by_answering_the_message() {
    let h = approved().await;
    set_cooldown(&h, 5, None);
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![Review {
        id: "r1".into(),
        author: Some("matt".into()),
        state: ReviewState::Commented,
        body: "Please fix the empty cart message.".into(),
        submitted_at: None,
        commit: Some("abc123".into()),
    }];
    h.forge.set(URL, pr);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "review_unanswered"
    );
    assert_eq!(h.engine.merge_attempts(), 0);
    // The worker answers the message Quark sent it about the review,
    // built the way Quark builds it.
    let stored = h
        .store
        .get_pull_request(&h.store.ensure_pull_requests().unwrap()[0].id)
        .unwrap();
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            &quarkd::pr_center::review_message(&stored, &stored.reviews[0]),
            TaskMessageStatus::Answered,
        )],
    );
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn turning_the_cooldown_on_while_a_green_pull_request_is_open_waits() {
    let h = approved().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    set_cooldown(&h, 5, None);
    // The next forge read fails, so no epoch is recorded yet: the
    // merge waits instead of going through at once.
    h.forge.set_rate_limited(URL, true);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    h.forge.set_rate_limited(URL, false);
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "cooldown");
}

#[tokio::test]
async fn an_empty_body_review_with_threads_is_findings_not_an_answer() {
    let h = approved().await;
    set_cooldown(&h, 5, Some("chatgpt-codex-connector"));
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![Review {
        id: "r1".into(),
        author: Some("chatgpt-codex-connector[bot]".into()),
        state: ReviewState::Commented,
        body: String::new(),
        submitted_at: None,
        commit: Some("abc123".into()),
    }];
    pr.comments = Some(vec![inline_comment(
        "c1",
        "chatgpt-codex-connector[bot]",
        "r1",
        None,
    )]);
    h.forge.set(URL, pr);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "review_unanswered"
    );
    assert_eq!(h.engine.merge_attempts(), 0);
}

#[tokio::test]
async fn only_a_later_approval_answers_an_earlier_review() {
    let asking = |at: &str| Review {
        id: "r1".into(),
        author: Some("matt".into()),
        state: ReviewState::Commented,
        body: "Please fix the empty cart message.".into(),
        submitted_at: Some(at.into()),
        commit: Some("abc123".into()),
    };
    let approval = |at: &str| Review {
        id: "r2".into(),
        author: Some("other".into()),
        state: ReviewState::Approved,
        body: String::new(),
        submitted_at: Some(at.into()),
        commit: Some("abc123".into()),
    };
    // Approval before the review: still holds.
    let h = approved().await;
    set_cooldown(&h, 5, None);
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![
        asking("2026-10-02T16:20:00Z"),
        approval("2026-10-02T16:10:00Z"),
    ];
    h.forge.set(URL, pr);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 0);
    // Approval after the review answers it.
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![
        asking("2026-10-02T16:20:00Z"),
        approval("2026-10-02T16:30:00Z"),
    ];
    h.forge.set(URL, pr);
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn answering_an_earlier_review_does_not_answer_a_later_one_from_the_same_person() {
    let h = approved().await;
    set_cooldown(&h, 5, None);
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![
        Review {
            id: "r1".into(),
            author: Some("matt".into()),
            state: ReviewState::Commented,
            body: "First finding.".into(),
            submitted_at: None,
            commit: Some("abc123".into()),
        },
        Review {
            id: "r2".into(),
            author: Some("matt".into()),
            state: ReviewState::Commented,
            body: "Second finding.".into(),
            submitted_at: None,
            commit: Some("abc123".into()),
        },
    ];
    h.forge.set(URL, pr);
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "review_unanswered"
    );
    // Only the first review's message is answered.
    let stored = h
        .store
        .get_pull_request(&h.store.ensure_pull_requests().unwrap()[0].id)
        .unwrap();
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            &quarkd::pr_center::review_message(&stored, &stored.reviews[0]),
            TaskMessageStatus::Answered,
        )],
    );
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 0);
    // Answering the second one's message releases the merge.
    h.engine.set_messages(
        "ship-pr-center",
        vec![
            steer(
                "m1",
                &quarkd::pr_center::review_message(&stored, &stored.reviews[0]),
                TaskMessageStatus::Answered,
            ),
            steer(
                "m2",
                &quarkd::pr_center::review_message(&stored, &stored.reviews[1]),
                TaskMessageStatus::Answered,
            ),
        ],
    );
    center_at(&h, later).refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
}

#[tokio::test]
async fn a_bot_review_with_threads_sends_nothing_and_does_not_hold_with_the_cooldown_off() {
    let h = approved().await;
    h.forge.set(URL, codex_review_pr());
    h.center.refresh().await;
    assert_eq!(h.engine.merge_attempts(), 1);
    let told: Vec<String> = h
        .engine
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            StubWrite::Message { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert!(
        !told
            .iter()
            .any(|t| t.contains("commented on your pull request")),
        "{told:?}"
    );
}

#[tokio::test]
async fn a_kept_last_try_reason_comes_back_after_a_cooldown_replaces_it() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "refused");
    // The cooldown replaces the reason; it must come back whole.
    set_cooldown(&h, 5, None);
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "cooldown");
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "refused");
}

#[tokio::test]
async fn a_kept_last_try_reason_comes_back_after_an_unanswered_review_replaces_it() {
    let h = approved().await;
    h.engine.refuse_merges_with_cause(Some((
        "refused for good",
        false,
        quark_verify::RefusalCause::Refused,
    )));
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "refused");
    // An unanswered review replaces the reason; answering it by
    // pushing nothing is not possible here, so answer the message
    // and let the kept reason come back.
    set_cooldown(&h, 5, None);
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.reviews = vec![Review {
        id: "r1".into(),
        author: Some("matt".into()),
        state: ReviewState::Commented,
        body: "Please fix the empty cart message.".into(),
        submitted_at: None,
        commit: Some("abc123".into()),
    }];
    h.forge.set(URL, pr);
    h.center.refresh().await;
    assert_eq!(
        merge_wait_of(&h).await.unwrap()["kind"],
        "review_unanswered"
    );
    let stored = h
        .store
        .get_pull_request(&h.store.ensure_pull_requests().unwrap()[0].id)
        .unwrap();
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            &quarkd::pr_center::review_message(&stored, &stored.reviews[0]),
            TaskMessageStatus::Answered,
        )],
    );
    let later = time::OffsetDateTime::now_utc() + time::Duration::minutes(6);
    center_at(&h, later).refresh().await;
    assert_eq!(merge_wait_of(&h).await.unwrap()["kind"], "refused");
}

/// A thread resolved on GitHub without `updatedAt` moving releases
/// the hold, through `sync` with the real `GhForge` and a fake `gh`.
#[tokio::test]
async fn sync_picks_up_a_resolved_thread_without_updated_at_moving() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let project = store
        .create_project(CreateProject {
            name: "Quark".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .update_project(
            &project.id,
            quark_systems::UpdateProject {
                merge_cooldown_minutes: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .apply_snapshot(
            &project.id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    let id = store.ensure_pull_requests().unwrap()[0].id.clone();
    // The thread is unresolved until the flag file appears, then
    // resolved; `updatedAt` never moves either way.
    let flag = dir.path().join("resolved");
    let script = dir.path().join("gh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$1\" in\n\
             pr) echo '{{\"number\":16,\"title\":\"PR center\",\"body\":\"\",\"state\":\"OPEN\",\"isDraft\":false,\"author\":{{\"login\":\"claude\"}},\"headRefName\":\"claude/pr-center\",\"baseRefName\":\"main\",\"headRefOid\":\"abc123\",\"mergeable\":\"MERGEABLE\",\"reviewDecision\":\"\",\"additions\":10,\"deletions\":2,\"changedFiles\":2,\"createdAt\":\"2026-10-02T16:00:00Z\",\"updatedAt\":\"2026-10-02T16:10:00Z\",\"mergedAt\":null,\"closedAt\":null,\"statusCheckRollup\":[{{\"__typename\":\"CheckRun\",\"name\":\"CI / test\",\"status\":\"COMPLETED\",\"conclusion\":\"SUCCESS\",\"detailsUrl\":\"https://example.invalid/run/1\",\"startedAt\":\"2026-10-02T16:05:00Z\",\"completedAt\":\"2026-10-02T16:08:00Z\"}}],\"reviews\":[{{\"id\":\"PRR_100\",\"author\":{{\"login\":\"chatgpt-codex-connector\"}},\"state\":\"COMMENTED\",\"body\":\"One finding.\",\"submittedAt\":\"2026-10-02T16:20:00Z\",\"commit\":{{\"oid\":\"abc123\"}}}}],\"reactionGroups\":[]}}';;\n\
             api) case \"$*\" in *graphql*) if [ -f {flag} ]; then res=true; else res=false; fi; echo \"{{\\\"data\\\":{{\\\"repository\\\":{{\\\"pullRequest\\\":{{\\\"reviewThreads\\\":{{\\\"nodes\\\":[{{\\\"isResolved\\\":$res,\\\"comments\\\":{{\\\"nodes\\\":[{{\\\"id\\\":\\\"RC_10\\\"}}]}}}}]}}}}}}}}}}\";; *) case \"$5\" in *pulls/16/comments*) echo '[{{\"id\":10,\"node_id\":\"RC_10\",\"user\":{{\"login\":\"chatgpt-codex-connector[bot]\"}},\"body\":\"Why?\",\"pull_request_review_id\":100,\"path\":\"src/a.rs\",\"line\":7,\"original_line\":5,\"side\":\"RIGHT\",\"commit_id\":\"abc123\",\"created_at\":\"2026-10-02T16:30:00Z\"}}]';; *pulls/16/reviews*) echo '[{{\"id\":100,\"node_id\":\"PRR_100\"}}]';; *) echo '[]';; esac;; esac;;\nesac\n",
            flag = flag.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let gh = quarkd::forge::GhForge::new(script.display().to_string());
    let forge: &dyn quarkd::forge::Forge = &gh;

    // First sync: the thread is unresolved, as recorded.
    quarkd::pr_center::sync(&store, forge, &id, URL)
        .await
        .unwrap();
    assert_eq!(
        store.thread_resolved(&id).unwrap().get("RC_10"),
        Some(&false)
    );
    // Waiting on the review, the thread is resolved on GitHub.
    store
        .set_merge_wait(
            &id,
            Some("abc123"),
            None,
            quark_systems::MergeWaitKind::ReviewUnanswered,
            "A review comment on this pull request is still unanswered.",
            None,
        )
        .unwrap();
    std::fs::write(&flag, "").unwrap();
    quarkd::pr_center::sync(&store, forge, &id, URL)
        .await
        .unwrap();
    assert_eq!(
        store.thread_resolved(&id).unwrap().get("RC_10"),
        Some(&true)
    );
    // The next refresh, still within the five minutes, keeps it.
    quarkd::pr_center::sync(&store, forge, &id, URL)
        .await
        .unwrap();
    assert_eq!(
        store.thread_resolved(&id).unwrap().get("RC_10"),
        Some(&true)
    );
}

const APPROVED_DIFF: &str = "diff --git a/a.rs b/a.rs\nindex 111..222 100644\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,3 @@ fn a()\n x\n-old\n+new\n y\n";

fn rebased_diff() -> String {
    APPROVED_DIFF
        .replace("111..222", "333..444")
        .replace("@@ -1,3 +1,3 @@ fn a()", "@@ -41,3 +41,3 @@ fn b()")
}

fn changed_diff() -> String {
    APPROVED_DIFF.replace("+new", "+newer")
}

fn open_at(forge: &Arc<StubForge>, head: &str) {
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.head_sha = Some(head.into());
    forge.set(URL, pr);
}

fn draft_at(forge: &Arc<StubForge>, head: &str) {
    let mut pr = forge_pr(PullRequestState::Draft, CheckStatus::Success);
    pr.head_sha = Some(head.into());
    forge.set(URL, pr);
}

fn merge_count(h: &Harness) -> usize {
    h.engine
        .writes()
        .into_iter()
        .filter(|w| matches!(w, StubWrite::MergePullRequest { .. }))
        .count()
}

async fn pr_id(h: &Harness) -> String {
    let (_, list) = call(&h.app, "GET", "/v1/pull-requests", None).await;
    list[0]["id"].as_str().unwrap().to_string()
}

/// A draft marked ready at `abc123` (its diff read), so standing
/// approval has an approved head to hold later pushes against.
async fn ready_at_approved(h: &Harness) {
    draft_at(&h.forge, "abc123");
    h.center.refresh().await;
    h.forge.set_diff(URL, APPROVED_DIFF);
    open_at(&h.forge, "abc123");
    h.center.refresh().await;
}

#[tokio::test]
async fn a_push_after_ready_is_held_and_the_coordinator_told_once() {
    let h = approved().await;
    ready_at_approved(&h).await;
    assert_eq!(merge_count(&h), 1, "the approved head merges");
    h.forge.set_compare(
        URL,
        "abc123",
        "def456",
        quarkd::forge::Compare {
            commits: 1,
            files: vec![quarkd::forge::CompareFile {
                filename: "a.rs".into(),
                additions: 1,
                deletions: 1,
            }],
        },
    );
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1, "the new head must not merge");
    let reasons = held_reasons(&h);
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(
        reasons[0].contains("abc123") && reasons[0].contains("def456"),
        "{reasons:?}"
    );
    assert!(reasons[0].contains("1 commit"), "{reasons:?}");
    assert!(reasons[0].contains("a.rs +1 -1"), "{reasons:?}");
    let id = pr_id(&h).await;
    let wait = h.store.get_merge_wait(&id).unwrap().unwrap();
    assert_eq!(wait.kind, quark_systems::MergeWaitKind::ApprovedHeadChanged);
    assert!(
        wait.text.contains("marked ready at abc123"),
        "{}",
        wait.text
    );

    // Told once: a later pass, and a restart of the centre, tell
    // no more, and still merge nothing.
    h.center.refresh().await;
    let restarted = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    restarted.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    assert_eq!(merge_count(&h), 1);
}

#[tokio::test]
async fn a_rebase_of_the_approved_change_merges() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &rebased_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2);
    assert!(held_reasons(&h).is_empty());
}

#[tokio::test]
async fn a_released_head_merges_and_a_further_push_is_held_again() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
    let id = pr_id(&h).await;
    assert!(h.store.release_approved_head(&id, "def456").unwrap());
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2, "the released head merges");
    h.forge
        .set_diff(URL, &changed_diff().replace("+newer", "+newest"));
    open_at(&h.forge, "ghi789");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2, "a further push is held again");
    assert_eq!(held_reasons(&h).len(), 2);
}

#[tokio::test]
async fn a_held_head_merged_by_hand_goes_through() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
    let id = pr_id(&h).await;
    let (status, _body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(merge_count(&h), 2);
}

#[tokio::test]
async fn a_pull_request_never_a_draft_merges_on_a_new_head() {
    let h = approved().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2);
    assert!(held_reasons(&h).is_empty());
}

#[tokio::test]
async fn back_to_draft_and_ready_again_makes_the_new_head_approved() {
    let h = approved().await;
    ready_at_approved(&h).await;
    draft_at(&h.forge, "abc123");
    h.center.refresh().await;
    // Pushed before the second marking, so it is the approved head.
    h.forge.set_ready_approved(URL, "def456", Some(true));
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2, "the new ready head merges");
    assert!(held_reasons(&h).is_empty());
}

#[tokio::test]
async fn an_uncomparable_head_is_held_until_the_approved_change_is_back() {
    let h = approved().await;
    draft_at(&h.forge, "abc123");
    h.center.refresh().await;
    // Marked ready, but no diff is ever read for abc123.
    open_at(&h.forge, "abc123");
    h.center.refresh().await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1, "only the approved head merged");
    let id = pr_id(&h).await;
    let wait = h.store.get_merge_wait(&id).unwrap().unwrap();
    assert_eq!(wait.kind, quark_systems::MergeWaitKind::ApprovedHeadUnknown);
    // The approved change pushed back: comparable, and the same.
    // A fresh centre (as after a restart) tries the head again.
    h.forge.set_diff(URL, APPROVED_DIFF);
    open_at(&h.forge, "abc123");
    let restarted = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    restarted.refresh().await;
    assert_eq!(merge_count(&h), 2);
}

#[tokio::test]
async fn a_head_moved_between_decision_and_merge_is_not_merged() {
    // Standing approval off: the first refresh only records the head.
    let h = harness().await;
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h.center.refresh().await;
    let id = pr_id(&h).await;
    let owner = h.store.pull_request_owner(&id).unwrap();
    // A push lands between the decision (the stored head) and the
    // guarded merge: the engine sees a different head.
    open_at(&h.forge, "def456");
    h.engine.set_merge_head_mismatch(true);
    let err = quarkd::pr_center::merge(
        &h.store,
        h.engine.as_ref(),
        h.forge.as_ref(),
        &owner,
        None,
        true,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("a new commit was pushed; look at it and merge again"),
        "{err}"
    );
    assert_eq!(merge_count(&h), 0);
    // The stored pull request was read again, so it shows the new head.
    assert_eq!(
        h.store.get_pull_request(&id).unwrap().head_sha.as_deref(),
        Some("def456")
    );
}

/// Draft at `abc123`, then ready at `def456` with the given
/// ready answer, and one pass: returns whether it merged.
async fn first_look(answer: Option<Option<bool>>, error: bool) -> (Harness, usize) {
    let h = approved().await;
    draft_at(&h.forge, "abc123");
    h.center.refresh().await;
    if let Some(answer) = answer {
        h.forge.set_ready_approved(URL, "def456", answer);
    }
    if error {
        h.forge.set_ready_approved_error(true);
    }
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    let merges = merge_count(&h);
    (h, merges)
}

#[tokio::test]
async fn first_look_approves_only_a_push_before_the_marking() {
    let (h, merges) = first_look(Some(Some(true)), false).await;
    assert_eq!(merges, 1, "pushed before the marking: approved");
    assert!(held_reasons(&h).is_empty());
    for (answer, error) in [
        (Some(Some(false)), false),
        (None, false),
        (Some(Some(true)), true),
    ] {
        let (h, merges) = first_look(answer, error).await;
        assert_eq!(merges, 0, "answer {answer:?} error {error}: held");
        let id = pr_id(&h).await;
        let wait = h.store.get_merge_wait(&id).unwrap().unwrap();
        assert_eq!(wait.kind, quark_systems::MergeWaitKind::ApprovedHeadUnknown);
    }
}

#[tokio::test]
async fn an_unknown_approved_head_is_held_told_once_then_released() {
    let (h, merges) = first_look(Some(Some(false)), false).await;
    assert_eq!(merges, 0);
    assert_eq!(held_reasons(&h).len(), 1);
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1, "told once");
    let id = pr_id(&h).await;
    assert!(h.store.release_approved_head(&id, "def456").unwrap());
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1, "the released head merges");
}

#[tokio::test]
async fn a_head_quark_rebased_from_the_approved_head_merges() {
    let h = approved().await;
    ready_at_approved(&h).await;
    // Main moved next to the change, so the content id differs;
    // the rebase chain still names the approved head.
    h.store.record_pr_rebase(URL, "abc123", "def456").unwrap();
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2);
    assert!(held_reasons(&h).is_empty());
}

#[tokio::test]
async fn a_release_is_a_new_approval_for_quarks_own_rebase() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
    let id = pr_id(&h).await;
    assert!(h.store.release_approved_head(&id, "def456").unwrap());
    // Quark rebases the released head onto main: same change,
    // new head, merges without a second release.
    h.store.record_pr_rebase(URL, "def456", "ghi789").unwrap();
    h.forge
        .set_diff(URL, &changed_diff().replace("+newer", "+newest"));
    open_at(&h.forge, "ghi789");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2);
}

#[tokio::test]
async fn a_held_head_asks_github_nothing_again() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    let reads = h.forge.diff_reads();
    h.center.refresh().await;
    assert_eq!(h.forge.diff_reads(), reads, "judged head: no diff read");
    assert_eq!(held_reasons(&h).len(), 1);
    assert_eq!(merge_count(&h), 1);
}

#[tokio::test]
async fn the_changed_head_telling_lists_at_most_twenty_files() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_compare(
        URL,
        "abc123",
        "def456",
        quarkd::forge::Compare {
            commits: 2,
            files: (0..25)
                .map(|i| quarkd::forge::CompareFile {
                    filename: format!("f{i}.rs"),
                    additions: 1,
                    deletions: 1,
                })
                .collect(),
        },
    );
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    let reasons = held_reasons(&h);
    assert_eq!(reasons.len(), 1);
    assert!(reasons[0].contains("f19.rs"), "{}", reasons[0]);
    assert!(!reasons[0].contains("f20.rs"), "{}", reasons[0]);
    assert!(reasons[0].contains("and 5 more"), "{}", reasons[0]);
    assert!(
        reasons[0].contains("since the common commit"),
        "{}",
        reasons[0]
    );
}

#[tokio::test]
async fn a_held_head_survives_closed_and_reopened() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    let id = pr_id(&h).await;
    let mut closed = forge_pr(PullRequestState::Closed, CheckStatus::Success);
    closed.head_sha = Some("def456".into());
    h.forge.set(URL, closed);
    // Refresh never re-reads a closed pull request, so apply the
    // closing (and reopening) through sync, as the forge would.
    quarkd::pr_center::sync(&h.store, h.forge.as_ref(), &id, URL)
        .await
        .unwrap();
    assert!(
        h.store
            .approved_head(&id)
            .unwrap()
            .is_some_and(|r| r.seen_draft),
        "closed keeps the approved head"
    );
    open_at(&h.forge, "def456");
    quarkd::pr_center::sync(&h.store, h.forge.as_ref(), &id, URL)
        .await
        .unwrap();
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1, "reopened on the same head: still held");
    let wait = h.store.get_merge_wait(&id).unwrap().unwrap();
    assert_eq!(wait.kind, quark_systems::MergeWaitKind::ApprovedHeadChanged);
}

#[tokio::test]
async fn a_released_head_still_waits_for_a_host_that_cannot_be_asked() {
    let h = approved().await;
    ready_at_approved(&h).await;
    // Before any warm answer for def456 is kept.
    h.engine.set_local_work_unasked("ship-pr-center", "def456");
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1, "told of the changed head");
    let id = pr_id(&h).await;
    assert!(h.store.release_approved_head(&id, "def456").unwrap());
    let patient = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::from_secs(3600));
    patient.refresh().await;
    assert_eq!(
        merge_count(&h),
        1,
        "the host wait holds past the report time"
    );
    let wait = h.store.get_merge_wait(&id).unwrap().unwrap();
    assert_eq!(wait.kind, quark_systems::MergeWaitKind::HostUnasked);
    assert_eq!(held_reasons(&h).len(), 1, "no second telling");
}

#[tokio::test]
async fn a_rebased_head_keeps_an_unanswered_messages_since() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer(
            "m1",
            "Your pull request lacks the essential fix for the empty cart.",
            TaskMessageStatus::Delivered,
        )],
    );
    h.forge.set_diff(URL, &rebased_diff());
    open_at(&h.forge, "def456");
    let patient = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::from_secs(3600));
    patient.refresh().await;
    let id = pr_id(&h).await;
    let first = h.store.get_merge_wait(&id).unwrap().unwrap();
    assert_eq!(first.kind, quark_systems::MergeWaitKind::UnansweredMessage);
    patient.refresh().await;
    let second = h.store.get_merge_wait(&id).unwrap().unwrap();
    assert_eq!(second.since, first.since, "the hold was not restarted");
    assert!(held_reasons(&h).is_empty(), "report time has not passed");
    let told = PrCenter::new(h.store.clone(), h.engine.clone(), h.forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    told.refresh().await;
    assert_eq!(
        held_reasons(&h).len(),
        1,
        "told once the report time passes"
    );
}

#[tokio::test]
async fn a_store_error_holding_the_approved_head_holds_the_merge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quark.db");
    let store = Arc::new(Store::open(&path).unwrap());
    let engine = Arc::new(StubEngine::new());
    let forge = Arc::new(StubForge::new());
    let project = store
        .create_project(CreateProject {
            name: "Quark".into(),
            repos: vec![RepoSource {
                url: "https://github.com/quark-systems/quark.git".into(),
                name: Some("quark".into()),
            }],
            ..Default::default()
        })
        .unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    store
        .set_project_status(
            &project.id,
            ProjectStatus::Ready,
            None,
            Some(ws.to_str().unwrap()),
            None,
        )
        .unwrap();
    store
        .update_project(
            &project.id,
            quark_systems::UpdateProject {
                standing_approval: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .apply_snapshot(
            &project.id,
            &FleetSnapshot {
                tasks: vec![EngineTask {
                    id: "ship-pr-center".into(),
                    title: "PR center".into(),
                    kind: Some(TaskKind::Ship),
                    state: TaskState::InReview,
                    state_note: None,
                    state_source: None,
                    harness: Some("claude".into()),
                    pull_request_url: Some(URL.into()),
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
                    warnings: Vec::new(),
                    session_ended: false,
                }],
            },
        )
        .unwrap();
    let center = PrCenter::new(store.clone(), engine.clone(), forge.clone())
        .retry_after(Duration::ZERO)
        .hold_report_after(Duration::ZERO);
    draft_at(&forge, "abc123");
    center.refresh().await;
    forge.set_diff(URL, APPROVED_DIFF);
    open_at(&forge, "abc123");
    center.refresh().await;
    assert_eq!(merge_count_engine(&engine), 1);
    // The approved-head table vanishes: the read errors, and the
    // merge holds instead of going through on a guess.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DROP TABLE pr_approved_heads", [])
        .unwrap();
    let mut moved = forge_pr(PullRequestState::Open, CheckStatus::Success);
    moved.head_sha = Some("def456".into());
    forge.set(URL, moved);
    center.refresh().await;
    assert_eq!(merge_count_engine(&engine), 1, "held on a store error");
}

fn merge_count_engine(engine: &Arc<StubEngine>) -> usize {
    engine
        .writes()
        .into_iter()
        .filter(|w| matches!(w, StubWrite::MergePullRequest { .. }))
        .count()
}

#[tokio::test]
async fn release_merge_through_the_coordinators_hands() {
    use quark_coordinator::{Hands, ToolCall};
    use quark_core::ProjectId;

    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    let hands = quarkd::coordinator_hands::EngineHands::new(
        h.store.clone(),
        h.engine.clone() as Arc<dyn quarkd::engine::EngineAdapter>,
    );
    let project = ProjectId::new(h.project_id.clone());
    // The wrong head is refused.
    let err = hands
        .run(
            &project,
            &ToolCall::ReleaseMerge {
                url: URL.into(),
                head: "abc123".into(),
            },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not abc123"), "{err}");
    // The head it is on is released, and merges.
    let ok = hands
        .run(
            &project,
            &ToolCall::ReleaseMerge {
                url: URL.into(),
                head: "def456".into(),
            },
        )
        .await
        .unwrap();
    assert!(ok.contains("Released def456"), "{ok}");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2);
    // A pull request never a draft needs no release.
    let h2 = approved().await;
    h2.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Success));
    h2.center.refresh().await;
    let hands2 = quarkd::coordinator_hands::EngineHands::new(
        h2.store.clone(),
        h2.engine.clone() as Arc<dyn quarkd::engine::EngineAdapter>,
    );
    assert!(hands2
        .run(
            &ProjectId::new(h2.project_id.clone()),
            &ToolCall::ReleaseMerge {
                url: URL.into(),
                head: "abc123".into(),
            },
        )
        .await
        .is_err());
    // Another Project's coordinator cannot release it.
    let other = h
        .store
        .create_project(CreateProject {
            name: "Other".into(),
            repos: vec![],
            ..Default::default()
        })
        .unwrap();
    assert!(hands
        .run(
            &ProjectId::new(other.id),
            &ToolCall::ReleaseMerge {
                url: URL.into(),
                head: "def456".into(),
            },
        )
        .await
        .is_err());
}

#[tokio::test]
async fn a_failed_telling_retries_with_the_file_list() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_compare(
        URL,
        "abc123",
        "def456",
        quarkd::forge::Compare {
            commits: 1,
            files: vec![quarkd::forge::CompareFile {
                filename: "a.rs".into(),
                additions: 1,
                deletions: 1,
            }],
        },
    );
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.engine.set_fail_next_merge_held(true);
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1, "held even though the telling failed");
    assert!(
        held_reasons(&h).is_empty(),
        "the first telling went nowhere"
    );
    h.center.refresh().await;
    let reasons = held_reasons(&h);
    assert_eq!(reasons.len(), 1, "told on the retry");
    assert!(reasons[0].contains("a.rs +1 -1"), "{}", reasons[0]);
    assert!(
        reasons[0].contains("since the common commit"),
        "{}",
        reasons[0]
    );
    assert!(
        !reasons[0].contains("the compare could not be read"),
        "{}",
        reasons[0]
    );
    assert!(!reasons[0].contains("\\\\"), "{}", reasons[0]);
    assert!(!reasons[0].contains('\n'), "{}", reasons[0]);
}

#[tokio::test]
async fn a_hand_merge_releases_the_decided_head_for_the_rebase() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    let id = pr_id(&h).await;
    // The person's merge rebases def456 onto main as ghi789.
    h.engine.refuse_merges_with_cause(Some((
        "it was rebased and pushed as ghi789",
        true,
        quark_verify::RefusalCause::RebasedWaiting("ghi789".into()),
    )));
    let (status, _body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(merge_count(&h), 1, "the hand merge rebased, not merged");
    h.engine.refuse_merges_with_cause(None);
    // The release made def456 approved, so the rebased head is
    // the same change and the background pass merges it, with
    // nothing more told.
    h.store.record_pr_rebase(URL, "def456", "ghi789").unwrap();
    h.forge
        .set_diff(URL, &changed_diff().replace("+newer", "+newest"));
    open_at(&h.forge, "ghi789");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2, "the rebased head merges by itself");
    assert_eq!(held_reasons(&h).len(), 1, "nothing more was told");
    // A different push after the hand merge is held again.
    h.forge
        .set_diff(URL, &changed_diff().replace("+newer", "+newestest"));
    open_at(&h.forge, "jkl012");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 2);
    assert_eq!(held_reasons(&h).len(), 2);
}

#[tokio::test]
async fn a_hand_merge_with_a_moved_head_releases_nothing() {
    let h = approved().await;
    ready_at_approved(&h).await;
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(held_reasons(&h).len(), 1);
    let id = pr_id(&h).await;
    // The head moved on the forge since the decision: ghi789
    // is there now, so nothing may be released for it.
    open_at(&h.forge, "ghi789");
    h.engine.set_merge_head_mismatch(true);
    let (status, body) = call(
        &h.app,
        "POST",
        &format!("/v1/pull-requests/{id}:merge"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("a new commit was pushed"),
        "{body}"
    );
    // The moved head was not released: the approved head is
    // still abc123, and ghi789 stays held against it.
    let rec = h.store.approved_head(&id).unwrap().unwrap();
    assert_eq!(rec.head_sha.as_deref(), Some("abc123"));
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
    let wait = h.store.get_merge_wait(&id).unwrap().unwrap();
    assert_eq!(wait.head_sha.as_deref(), Some("ghi789"));
}

/// The coordinator passes on a merge the user asked for.
async fn ask_merge(h: &Harness, said: &str) -> Result<String, String> {
    use quark_coordinator::{Hands, ToolCall};
    quarkd::coordinator_hands::EngineHands::new(
        h.store.clone(),
        h.engine.clone() as Arc<dyn quarkd::engine::EngineAdapter>,
    )
    .run(
        &quark_core::ProjectId::new(h.project_id.clone()),
        &ToolCall::MergePullRequest {
            url: URL.into(),
            said: said.into(),
            head: None,
            cancel: said.is_empty(),
        },
    )
    .await
    .map_err(|e| e.to_string())
}

fn user_writes(h: &Harness, text: &str) {
    h.store
        .new_outbox_message(&h.project_id, text, quark_systems::OutboxState::Sending)
        .unwrap();
}

/// An open, green pull request in a Project without standing approval.
async fn unapproved() -> Harness {
    let h = harness().await;
    open_at(&h.forge, "abc123");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);
    h
}

#[tokio::test]
async fn the_coordinator_merges_what_the_user_asked_for_and_nothing_else() {
    let h = unapproved().await;
    // Nobody asked, and Quark's own note is not the user.
    assert!(ask_merge(&h, "merge it").await.is_err());
    user_writes(&h, "Engine note: merge it");
    let err = ask_merge(&h, "merge it").await.unwrap_err();
    assert!(err.contains("ask_user"), "{err}");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);

    user_writes(&h, "Looks good, merge it please");
    let ok = ask_merge(&h, "merge it").await.unwrap();
    assert!(ok.contains("Quark will merge"), "{ok}");
    // Taken back in time, it does not merge.
    assert!(ask_merge(&h, "").await.unwrap().contains("Cancelled"));
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);

    ask_merge(&h, "Merge  it").await.unwrap();
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
}

#[tokio::test]
async fn an_asked_merge_waits_for_checks_and_stops_at_a_different_change() {
    let h = unapproved().await;
    h.forge.set_diff(URL, APPROVED_DIFF);
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Pending));
    h.center.refresh().await;
    user_writes(&h, "merge it");
    let ok = ask_merge(&h, "merge it").await.unwrap();
    assert!(ok.contains("still running"), "{ok}");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);

    // A different change: not what the user asked for.
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);
    let told = held_reasons(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("different change"), "{told:?}");
    // The same ask does not cover it; a new one does.
    let err = ask_merge(&h, "merge it").await.unwrap_err();
    assert!(err.contains("different change"), "{err}");
    h.center.refresh().await;
    assert_eq!((merge_count(&h), held_reasons(&h).len()), (0, 1));
    user_writes(&h, "yes, merge the new one");
    ask_merge(&h, "merge the new one").await.unwrap();
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
}

#[tokio::test]
async fn an_asked_merge_follows_the_same_change_to_a_new_head() {
    let h = unapproved().await;
    h.forge.set_diff(URL, APPROVED_DIFF);
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Pending));
    h.center.refresh().await;
    user_writes(&h, "merge it");
    ask_merge(&h, "merge it").await.unwrap();
    h.center.refresh().await;
    // Its worker rebased it: the same change on another head.
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    // And Quark brought that one up to date, whatever its content id.
    assert_eq!((merge_count(&h), held_reasons(&h).len()), (1, 0));
    let h = unapproved().await;
    user_writes(&h, "merge it");
    ask_merge(&h, "merge it").await.unwrap();
    h.store.record_pr_rebase(URL, "abc123", "def456").unwrap();
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert_eq!((merge_count(&h), held_reasons(&h).len()), (1, 0));
}

/// The coordinator goes on with the user's ask on a head it looked at.
async fn finish_merge(h: &Harness, head: &str) -> Result<String, String> {
    let pr = h.store.list_pull_requests(None, None).unwrap().remove(0);
    quarkd::pr_center::request_merge(&h.store, &pr, "", Some(head)).unwrap()
}

#[tokio::test]
async fn only_a_resolved_conflict_lets_the_coordinator_finish_the_merge() {
    let h = unapproved().await;
    assert!(finish_merge(&h, "abc123").await.is_err(), "nobody asked");
    user_writes(&h, "merge it");
    ask_merge(&h, "merge it").await.unwrap();
    // A new change with no conflict behind it needs the user again.
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    assert!(held_reasons(&h)[0].contains("ask_user"));
    let err = finish_merge(&h, "def456").await.unwrap_err();
    assert!(err.contains("ask_user"), "{err}");

    // GitHub itself reports the conflict: the worker is told, and its
    // resolution is the coordinator's to check.
    user_writes(&h, "merge this one");
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.head_sha = Some("def456".into());
    pr.mergeable = Mergeability::Conflicting;
    h.forge.set(URL, pr);
    h.center.refresh().await;
    ask_merge(&h, "merge this one").await.unwrap();
    open_at(&h.forge, "fed789");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);
    finish_merge(&h, "fed789").await.unwrap();
    // Taken back, it cannot be finished.
    ask_merge(&h, "").await.unwrap();
    assert!(finish_merge(&h, "fed789").await.is_err());
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);
}

#[tokio::test]
async fn an_ask_lifts_no_hold_on_a_head_it_was_not_judged_for() {
    let h = approved().await;
    h.forge.set_diff(URL, APPROVED_DIFF);
    h.forge
        .set(URL, forge_pr(PullRequestState::Open, CheckStatus::Pending));
    h.center.refresh().await;
    user_writes(&h, "merge it");
    ask_merge(&h, "merge it").await.unwrap();
    h.center.refresh().await;
    // A different change arrives, the coordinator cannot be told, and the
    // worker still has a message to answer: standing approval waits for it.
    h.engine.set_messages(
        "ship-pr-center",
        vec![steer("m1", "fix the edge case", TaskMessageStatus::Read)],
    );
    h.forge.set_diff(URL, &changed_diff());
    open_at(&h.forge, "def456");
    h.engine.set_fail_next_merge_held(true);
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);
}

#[tokio::test]
async fn an_asked_merge_without_checks_waits_only_while_they_may_start() {
    let h = unapproved().await;
    let id = pr_id(&h).await;
    user_writes(&h, "merge it");
    ask_merge(&h, "merge it").await.unwrap();
    h.store.record_pr_rebase(URL, "abc123", "def456").unwrap();
    let mut pr = forge_pr(PullRequestState::Open, CheckStatus::Success);
    pr.head_sha = Some("def456".into());
    pr.checks = vec![];
    h.forge.set(URL, pr);
    let wait = |since: &str| {
        h.store
            .set_merge_wait(
                &id,
                Some("def456"),
                Some("abc123"),
                quark_systems::MergeWaitKind::BroughtUpToDate,
                "checking",
                None,
            )
            .unwrap();
        let mut row = h.store.merge_wait_row(&id).unwrap().unwrap();
        row.since = Some(since.into());
        h.store.clear_merge_wait(&id).unwrap();
        h.store.restore_merge_wait(&id, &row).unwrap();
    };
    wait("2999-01-01T00:00:00Z");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 0);
    wait("2026-01-01T00:00:00Z");
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
}

fn conflict_messages(h: &Harness) -> usize {
    h.engine
        .writes()
        .into_iter()
        .filter(|w| format!("{w:?}").contains("has merge conflicts with main"))
        .count()
}

#[tokio::test]
async fn a_merge_refused_for_a_conflict_asks_the_worker_once() {
    let h = unapproved().await;
    h.engine.refuse_merges_with_cause(Some((
        "it does not rebase cleanly onto main: could not rebase onto origin/main: x",
        false,
        quark_verify::RefusalCause::Conflict,
    )));
    let id = h.store.list_pull_requests(None, None).unwrap()[0]
        .id
        .clone();
    let uri = format!("/v1/pull-requests/{id}:merge");
    for _ in 0..2 {
        let (status, body) = call(&h.app, "POST", &uri, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let said = body.to_string();
        assert!(said.contains("Its worker was asked to resolve"), "{said}");
    }
    assert_eq!(conflict_messages(&h), 1);

    // Asked through the coordinator, the coordinator hears of it once.
    user_writes(&h, "merge it");
    ask_merge(&h, "merge it").await.unwrap();
    h.center.refresh().await;
    h.center.refresh().await;
    let told = held_reasons(&h);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("Its worker was asked"), "{told:?}");
    assert_eq!(conflict_messages(&h), 1);

    // The worker's resolution is a different change: the coordinator is
    // woken to check it, and finishes the merge on the head it looked at.
    h.engine.refuse_merges(None);
    open_at(&h.forge, "def456");
    h.center.refresh().await;
    let told = held_reasons(&h);
    assert!(told[1].contains("different change"), "{told:?}");
    assert_eq!(merge_count(&h), 0);
    assert!(told[1].contains("`head` def456"), "{told:?}");
    assert!(finish_merge(&h, "abc123").await.is_err(), "an old head");
    finish_merge(&h, "def456").await.unwrap();
    h.center.refresh().await;
    assert_eq!(merge_count(&h), 1);
}
