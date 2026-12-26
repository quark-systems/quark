//! Side chats: a separate conversation with the coordinator that answers
//! through its own harness session, and hands back to the coordinator only
//! through briefs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use quark_systems::{CreateProject, SideChatRole};
use quarkd::api::{self, AppState};
use quarkd::chat::RecordingInput;
use quarkd::engine::StubEngine;
use quarkd::harness::{HarnessRegistry, HostEnv};
use quarkd::provision::Layout;
use quarkd::side_chats::{AskReply, AskRequest, Asker, SideChats};
use quarkd::store::Store;
use serde_json::{json, Value};
use tower::ServiceExt;

/// Answers from a script and records what it was asked.
#[derive(Default)]
struct Scripted {
    asked: Mutex<Vec<AskRequest>>,
}

#[async_trait]
impl Asker for Scripted {
    async fn ask(&self, req: AskRequest) -> Result<AskReply, String> {
        let text = if req.system.contains("drafting issues") {
            "One issue.\n<quark-issues>{\"issues\":[{\"key\":\"1\",\"title\":\"Fix the Safari export button\",\"issue_type\":\"bug\",\"priority\":1,\"labels\":[],\"description\":\"Safari drops the click\",\"blocked_by\":[]}],\"related\":[]}</quark-issues>".to_string()
        } else if req.prompt.contains("<quark-brief>") {
            "<quark-brief>{\"intent\":\"do\",\"ask\":\"Fix the export button\",\"because\":[\"Safari drops the click\"],\"sources\":[{\"kind\":\"worker\",\"id\":\"t1\",\"title\":\"Export\"}]}</quark-brief>".to_string()
        } else {
            "It is Safari [1].\n<quark-meta>{\"title\":\"Safari export\",\"sources\":[{\"kind\":\"worker\",\"id\":\"t1\",\"title\":\"Export\"}],\"follow_ups\":[\"Since when?\"],\"suggestions\":[{\"action\":\"send_to_coordinator\",\"text\":\"Ask the coordinator to fix it\"}]}</quark-meta>".to_string()
        };
        self.asked.lock().unwrap().push(req);
        Ok(AskReply {
            text,
            session: Some("sess-1".into()),
        })
    }
}

struct H {
    app: Router,
    store: Arc<Store>,
    asker: Arc<Scripted>,
    chat: Arc<RecordingInput>,
    pid: String,
    _home: tempfile::TempDir,
}

fn harness() -> H {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let home = tempfile::tempdir().unwrap();
    let harnesses = Arc::new(HarnessRegistry::new(
        quarkd::harness::builtin(),
        HostEnv::default(),
    ));
    let asker = Arc::new(Scripted::default());
    let side = Arc::new(SideChats::new(
        store.clone(),
        home.path().to_path_buf(),
        asker.clone(),
    ));
    let pid = store
        .create_project(CreateProject {
            name: "P".into(),
            goal: None,
            workspace_path: Some("/w".into()),
            repos: vec![],
            agent_config: None,
            dispatch_preset: None,
            delivery: None,
        })
        .unwrap()
        .id;
    let chat = Arc::new(RecordingInput::new());
    let app = api::router(AppState {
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
        layout: Layout::new(home.path()),
        chat: chat.clone(),
        forge: Arc::new(quarkd::forge::StubForge::new()),
        events: quark_eventlog::SqliteEventLog::open(":memory:").unwrap(),
        triggers: None,
        compaction: Default::default(),
        beads: Default::default(),
        coordinator: None,
        side_chats: Some(side),
        pushes: false,
    });
    H {
        app,
        store,
        asker,
        chat,
        pid,
        _home: home,
    }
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

/// The chat once it stopped answering.
async fn answered(h: &H, id: &str) -> Value {
    for _ in 0..100 {
        let (_, d) = call(&h.app, "GET", &format!("/v1/side-chats/{id}"), None).await;
        if d["chat"]["state"] != "busy" {
            return d;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the side chat never answered");
}

#[tokio::test]
async fn a_side_chat_answers_with_sources_then_briefs_the_coordinator() {
    let h = harness();
    let (status, chat) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{}/side-chats", h.pid),
        Some(json!({
            "text": "Why does export fail?\nmore detail",
            "anchor": {"kind": "worker", "id": "t1", "title": "Export"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{chat}");
    assert_eq!(chat["title"], "Why does export fail?");
    let id = chat["id"].as_str().unwrap().to_string();

    let d = answered(&h, &id).await;
    assert_eq!(d["chat"]["state"], "idle", "{d}");
    assert_eq!(d["chat"]["harness"], "claude-code");
    assert_eq!(d["chat"]["model"], "sonnet", "a smaller model by default");
    let msgs = d["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["text"], "It is Safari [1].");
    assert_eq!(msgs[1]["sources"][0]["id"], "t1");
    assert_eq!(msgs[1]["follow_ups"][0], "Since when?");
    assert_eq!(msgs[1]["suggestions"][0]["action"], "send_to_coordinator");
    {
        let asked = h.asker.asked.lock().unwrap();
        assert!(asked[0].session.is_none());
        assert!(asked[0].prompt.contains("## Workers"), "seeded");
        assert!(asked[0].prompt.contains("about: worker t1"));
    }

    // The second turn resumes the session, unseeded.
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/side-chats/{id}/messages"),
        Some(json!({"text": "Since when?"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    answered(&h, &id).await;
    {
        let asked = h.asker.asked.lock().unwrap();
        assert_eq!(asked[1].session.as_deref(), Some("sess-1"));
        assert_eq!(asked[1].prompt, "Since when?");
    }

    // Draft, edit and send a brief: Do this queues a coordinator message.
    let (status, b) = call(&h.app, "POST", &format!("/v1/side-chats/{id}/briefs"), None).await;
    assert_eq!(status, StatusCode::CREATED, "{b}");
    assert_eq!(b["state"], "draft");
    assert_eq!(b["ask"], "Fix the export button");
    let bid = b["id"].as_str().unwrap();
    let (status, sent) = call(
        &h.app,
        "POST",
        &format!("/v1/side-chats/{id}/briefs/{bid}:send"),
        Some(json!({"intent": "do", "ask": "Fix the Safari export button", "because": ["Safari drops the click"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["state"], "queued");
    let queued = h.store.coordinator_outbox(&h.pid).unwrap();
    assert_eq!(queued.len(), 1);
    assert!(queued[0]
        .text
        .contains(&format!("Brief from side chat {id}")));
    assert!(queued[0].text.contains("Ask: Fix the Safari export button"));
    assert!(
        !queued[0].text.contains("It is Safari"),
        "never the transcript"
    );

    // Withdrawn before delivery, the message never goes.
    let (status, w) = call(
        &h.app,
        "POST",
        &format!("/v1/side-chats/{id}/briefs/{bid}:withdraw"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{w}");
    assert_eq!(w["state"], "withdrawn");

    // The coordinator never got it, so the next brief is a whole one.
    let (_, b2) = call(&h.app, "POST", &format!("/v1/side-chats/{id}/briefs"), None).await;
    assert_eq!(b2["update"], false);

    // Archived chats leave the list.
    call(
        &h.app,
        "PATCH",
        &format!("/v1/side-chats/{id}"),
        Some(json!({"archived": true})),
    )
    .await;
    let (_, list) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{}/side-chats", h.pid),
        None,
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn a_message_to_the_coordinator_carries_attached_briefs() {
    let h = harness();
    let (_, chat) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{}/side-chats", h.pid),
        Some(json!({"text": "Why does export fail?"})),
    )
    .await;
    let id = chat["id"].as_str().unwrap().to_string();
    let d = answered(&h, &id).await;
    assert_eq!(d["chat"]["brief_sent_at"], Value::Null);
    assert_eq!(d["chat"]["answers_since_brief"], 1);
    let (_, b) = call(&h.app, "POST", &format!("/v1/side-chats/{id}/briefs"), None).await;
    let bid = b["id"].as_str().unwrap().to_string();

    // The person's text first, then the draft as they edited it.
    let messages = format!("/v1/coordinators/{}/messages", h.pid);
    let (status, m) = call(
        &h.app,
        "POST",
        &messages,
        Some(json!({"text": "Start on this", "briefs": [
            {"chat_id": id, "brief_id": bid, "ask": "Fix Safari export", "because": ["It drops the click", " "]}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{m}");
    let sent = h.chat.sent().last().unwrap().1.clone();
    assert!(
        sent.starts_with(&format!("Start on this\n\nBrief from side chat {id}")),
        "{sent}"
    );
    assert!(sent.contains(
        "[For context]\nAsk: Fix Safari export\nBecause:\n- It drops the click\nSources:"
    ));
    assert!(!sent.contains("It is Safari"), "never the transcript");

    // The draft counts as sent, so the chat is up to date until it answers again.
    let (_, d) = call(&h.app, "GET", &format!("/v1/side-chats/{id}"), None).await;
    assert_eq!(d["briefs"][0]["state"], "delivered", "{d}");
    assert_eq!(d["briefs"][0]["ask"], "Fix Safari export");
    assert!(d["chat"]["brief_sent_at"].is_string());
    assert_eq!(d["chat"]["answers_since_brief"], 0);

    // Sent before, it goes again as it was, even with nothing typed.
    let again = json!({"text": "", "briefs": [{"chat_id": id, "brief_id": bid, "ask": "Changed"}]});
    let (status, m) = call(&h.app, "POST", &messages, Some(again)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{m}");
    let sent = h.chat.sent().last().unwrap().1.clone();
    assert!(sent.starts_with("Brief from side chat"), "{sent}");
    assert!(sent.contains("Ask: Fix Safari export"));

    // One drafted before the latest answer and sent after it leaves that answer untold.
    let (_, b) = call(&h.app, "POST", &format!("/v1/side-chats/{id}/briefs"), None).await;
    let late = b["id"].as_str().unwrap().to_string();
    h.store
        .add_side_chat_message(
            &id,
            SideChatRole::Assistant,
            "Firefox too",
            &Default::default(),
            None,
        )
        .unwrap();
    let send = json!({"text": "", "briefs": [{"chat_id": id, "brief_id": late}]});
    let (status, m) = call(&h.app, "POST", &messages, Some(send)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{m}");
    let (_, d) = call(&h.app, "GET", &format!("/v1/side-chats/{id}"), None).await;
    assert_eq!(d["chat"]["answers_since_brief"], 1, "{d}");

    // Only this Project's side chats, and never an empty message.
    let other = json!({"text": "x", "briefs": [{"chat_id": "sc_none", "brief_id": bid}]});
    let (status, _) = call(&h.app, "POST", &messages, Some(other)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&h.app, "POST", &messages, Some(json!({"text": " "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_decision_brief_needs_options_and_opens_a_decision() {
    let h = harness();
    let (_, chat) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{}/side-chats", h.pid),
        Some(json!({"text": "Which first?"})),
    )
    .await;
    let id = chat["id"].as_str().unwrap().to_string();
    answered(&h, &id).await;
    let (_, b) = call(&h.app, "POST", &format!("/v1/side-chats/{id}/briefs"), None).await;
    let bid = b["id"].as_str().unwrap();
    let url = format!("/v1/side-chats/{id}/briefs/{bid}:send");
    let (status, _) = call(
        &h.app,
        "POST",
        &url,
        Some(json!({"intent": "decide", "ask": "Which first?", "options": [{"label": "A"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, sent) = call(
        &h.app,
        "POST",
        &url,
        Some(json!({"intent": "decide", "ask": "Which first?", "options": [{"label": "A"}, {"label": "B", "consequence": "later"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["state"], "delivered");
    let d = h
        .store
        .get_decision(sent["decision_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(d.question, "Which first?");
    assert_eq!(d.brief.options.len(), 2);
    let (_, detail) = call(&h.app, "GET", &format!("/v1/side-chats/{id}"), None).await;
    let last = detail["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(last["role"], "status");
    assert!(last["text"]
        .as_str()
        .unwrap()
        .starts_with("Asked you as decision D-"));
}

#[tokio::test]
async fn the_coordinator_asks_a_side_chat_and_reports_back() {
    let h = harness();
    let asker = h.asker.clone();
    let side = SideChats::new(h.store.clone(), std::env::temp_dir(), asker);
    let chat = h
        .store
        .create_side_chat(&h.pid, "Export", None, None)
        .unwrap();
    let answer = side
        .ask_for_coordinator(&h.pid, &chat.id, "Which browser?")
        .await
        .unwrap();
    assert_eq!(answer, "It is Safari [1].");
    side.status(&h.pid, &chat.id, "Started a worker")
        .await
        .unwrap();
    assert!(side.status("other", &chat.id, "x").await.is_err());
    let msgs = h.store.side_chat_messages(&chat.id).unwrap();
    let roles: Vec<_> = msgs.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, vec!["coordinator", "assistant", "status"]);
}

#[tokio::test]
async fn an_untitled_side_chat_is_named_by_its_first_answer() {
    let h = harness();
    let (status, chat) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{}/side-chats", h.pid),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{chat}");
    assert_eq!(chat["title"], "New side chat");
    let id = chat["id"].as_str().unwrap().to_string();

    // No turn runs: the live answer stream ends at once.
    let res = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/v1/side-chats/{id}/live"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("event: done"));

    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/side-chats/{id}/messages"),
        Some(json!({"text": "Why does export fail?"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let d = answered(&h, &id).await;
    assert_eq!(d["chat"]["title"], "Safari export", "{d}");

    // A title the person gave is kept.
    let (status, _) = call(
        &h.app,
        "PATCH",
        &format!("/v1/side-chats/{id}"),
        Some(json!({"title": "Mine"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    call(
        &h.app,
        "POST",
        &format!("/v1/side-chats/{id}/messages"),
        Some(json!({"text": "Since when?"})),
    )
    .await;
    let d = answered(&h, &id).await;
    assert_eq!(d["chat"]["title"], "Mine");
}

#[tokio::test]
async fn issue_drafting_runs_in_a_side_chat_not_the_main_conversation() {
    let h = harness();
    let (status, d) = call(
        &h.app,
        "POST",
        &format!("/v1/projects/{}/issue-drafts", h.pid),
        Some(json!({"text": "Export fails in Safari"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    let id = d["id"].as_str().unwrap().to_string();
    let mut draft = d;
    for _ in 0..100 {
        if draft["waiting"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        draft = serde_json::to_value(h.store.get_issue_draft(&id).unwrap()).unwrap();
    }
    assert_eq!(draft["waiting"], false, "{draft}");
    assert_eq!(draft["issues"][0]["title"], "Fix the Safari export button");
    assert_eq!(draft["messages"][1]["text"], "One issue.");
    assert!(
        h.chat.sent().is_empty(),
        "nothing typed into the coordinator"
    );
    {
        let asked = h.asker.asked.lock().unwrap();
        assert!(asked[0].prompt.contains("Export fails in Safari"));
        assert!(asked[0].prompt.contains("# Open issues"));
    }
    // Its chat stays out of the Chats list.
    let (_, list) = call(
        &h.app,
        "GET",
        &format!("/v1/projects/{}/side-chats", h.pid),
        None,
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 0, "{list}");

    // A reply resumes the same chat.
    let (status, _) = call(
        &h.app,
        "POST",
        &format!("/v1/issue-drafts/{id}/messages"),
        Some(json!({"text": "Make it P0"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for _ in 0..100 {
        if h.asker.asked.lock().unwrap().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let asked = h.asker.asked.lock().unwrap();
    assert_eq!(asked[1].session.as_deref(), Some("sess-1"));
    assert!(asked[1]
        .prompt
        .starts_with("The person replied:\n\nMake it P0"));
    assert!(h.chat.sent().is_empty());
}
