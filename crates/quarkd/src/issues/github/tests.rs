//! The GitHub provider against a small in-memory GitHub.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::*;

#[derive(Default)]
struct Hub {
    /// Issues by number, as GitHub returns them.
    issues: BTreeMap<u64, Value>,
    comments: BTreeMap<u64, Vec<Value>>,
    /// number -> numbers it is blocked by.
    blocked_by: BTreeMap<u64, Vec<u64>>,
    /// parent number -> children.
    children: BTreeMap<u64, Vec<u64>>,
    tokens: Vec<String>,
}

type S = Arc<Mutex<Hub>>;

fn id_of(n: u64) -> u64 {
    1000 + n
}

fn number_of(id: u64) -> u64 {
    id - 1000
}

impl Hub {
    fn add(&mut self, title: &str, body: &str, labels: &[String]) -> Value {
        let n = self.issues.len() as u64 + 1;
        let v = json!({
            "id": id_of(n), "number": n, "title": title, "body": body, "state": "open",
            "labels": labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
            "assignees": [], "user": {"login": "matt"},
            "created_at": format!("2026-12-11T00:00:{n:02}Z"),
            "updated_at": format!("2026-12-11T00:00:{n:02}Z"),
            "closed_at": null,
            "html_url": format!("https://github.com/acme/app/issues/{n}"),
            "issue_dependencies_summary": {"blocked_by": 0, "total_blocked_by": 0, "blocking": 0, "total_blocking": 0}
        });
        self.issues.insert(n, v.clone());
        v
    }

    fn refresh(&mut self) {
        let open: Vec<u64> = self
            .issues
            .iter()
            .filter(|(_, v)| v["state"] == "open")
            .map(|(n, _)| *n)
            .collect();
        let deps = self.blocked_by.clone();
        for (n, v) in self.issues.iter_mut() {
            let all = deps.get(n).cloned().unwrap_or_default();
            let open_n = all.iter().filter(|b| open.contains(b)).count();
            v["issue_dependencies_summary"] = json!({"blocked_by": open_n, "total_blocked_by": all.len(), "blocking": 0, "total_blocking": 0});
        }
    }
}

fn token(s: &S, h: &HeaderMap) {
    let t = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    s.lock().unwrap().tokens.push(t);
}

fn issue_or_404(s: &S, n: u64) -> Result<Value, StatusCode> {
    s.lock()
        .unwrap()
        .issues
        .get(&n)
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)
}

async fn hub() -> (String, S) {
    let s: S = Default::default();
    let app = Router::new()
        .route(
            "/repos/acme/app",
            get(|State(s): State<S>, h: HeaderMap| async move {
                token(&s, &h);
                Json(json!({"has_issues": true, "permissions": {"pull": true, "triage": true}}))
            }),
        )
        .route(
            // How GitHub answers an installation token: a person's read-only permissions.
            "/repos/acme/readonly",
            get(|| async {
                Json(json!({"has_issues": true, "permissions": {"pull": true, "triage": false, "push": false}}))
            }),
        )
        .route(
            "/repos/acme/app/issues",
            get(
                |State(s): State<S>, h: HeaderMap, Query(q): Query<BTreeMap<String, String>>| async move {
                    token(&s, &h);
                    let mut hub = s.lock().unwrap();
                    hub.refresh();
                    if q.get("page").map(String::as_str) != Some("1") {
                        return Json(json!([]));
                    }
                    let state = q.get("state").cloned().unwrap_or_default();
                    let mut out: Vec<Value> = hub
                        .issues
                        .values()
                        .filter(|v| v["state"] == state.as_str())
                        .cloned()
                        .collect();
                    if state == "open" {
                        out.push(json!({"id": 1, "number": 99, "title": "A PR", "state": "open", "pull_request": {}}));
                    }
                    Json(json!(out))
                },
            )
            .post(|State(s): State<S>, h: HeaderMap, Json(b): Json<Value>| async move {
                token(&s, &h);
                let labels: Vec<String> = serde_json::from_value(b["labels"].clone()).unwrap_or_default();
                let v = s.lock().unwrap().add(
                    b["title"].as_str().unwrap(),
                    b["body"].as_str().unwrap_or_default(),
                    &labels,
                );
                (StatusCode::CREATED, Json(v))
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}",
            get(|State(s): State<S>, Path(n): Path<u64>| async move {
                s.lock().unwrap().refresh();
                issue_or_404(&s, n).map(Json)
            })
            .patch(|State(s): State<S>, Path(n): Path<u64>, Json(b): Json<Value>| async move {
                let mut hub = s.lock().unwrap();
                let v = hub.issues.get_mut(&n).ok_or(StatusCode::NOT_FOUND)?;
                for k in ["title", "body", "state", "state_reason"] {
                    if !b[k].is_null() {
                        v[k] = b[k].clone();
                    }
                }
                if let Some(ls) = b["labels"].as_array() {
                    v["labels"] = json!(ls.iter().map(|l| json!({"name": l})).collect::<Vec<_>>());
                }
                Ok::<_, StatusCode>(Json(v.clone()))
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/comments",
            get(|State(s): State<S>, Path(n): Path<u64>| async move {
                Json(json!(s.lock().unwrap().comments.get(&n).cloned().unwrap_or_default()))
            })
            .post(|State(s): State<S>, Path(n): Path<u64>, Json(b): Json<Value>| async move {
                let c = json!({"user": {"login": "matt"}, "body": b["body"], "created_at": "2026-12-11T01:00:00Z"});
                s.lock().unwrap().comments.entry(n).or_default().push(c.clone());
                (StatusCode::CREATED, Json(c))
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/dependencies/blocked_by",
            get(|State(s): State<S>, Path(n): Path<u64>| async move {
                let hub = s.lock().unwrap();
                let b = hub.blocked_by.get(&n).cloned().unwrap_or_default();
                Json(json!(b.iter().filter_map(|m| hub.issues.get(m).cloned()).collect::<Vec<_>>()))
            })
            .post(|State(s): State<S>, Path(n): Path<u64>, Json(b): Json<Value>| async move {
                let m = number_of(b["issue_id"].as_u64().unwrap());
                s.lock().unwrap().blocked_by.entry(n).or_default().push(m);
                StatusCode::CREATED
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/dependencies/blocked_by/{id}",
            delete(|State(s): State<S>, Path((n, id)): Path<(u64, u64)>| async move {
                let m = number_of(id);
                s.lock().unwrap().blocked_by.entry(n).or_default().retain(|x| *x != m);
                StatusCode::OK
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/dependencies/blocking",
            get(|State(s): State<S>, Path(n): Path<u64>| async move {
                let hub = s.lock().unwrap();
                let out: Vec<Value> = hub
                    .blocked_by
                    .iter()
                    .filter(|(_, bs)| bs.contains(&n))
                    .filter_map(|(m, _)| hub.issues.get(m).cloned())
                    .collect();
                Json(json!(out))
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/parent",
            get(|State(s): State<S>, Path(n): Path<u64>| async move {
                let hub = s.lock().unwrap();
                let p = hub
                    .children
                    .iter()
                    .find(|(_, cs)| cs.contains(&n))
                    .and_then(|(p, _)| hub.issues.get(p).cloned());
                p.map(Json).ok_or(StatusCode::NOT_FOUND)
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/sub_issues",
            get(|State(s): State<S>, Path(n): Path<u64>| async move {
                let hub = s.lock().unwrap();
                let cs = hub.children.get(&n).cloned().unwrap_or_default();
                Json(json!(cs.iter().filter_map(|c| hub.issues.get(c).cloned()).collect::<Vec<_>>()))
            })
            .post(|State(s): State<S>, Path(n): Path<u64>, Json(b): Json<Value>| async move {
                let c = number_of(b["sub_issue_id"].as_u64().unwrap());
                s.lock().unwrap().children.entry(n).or_default().push(c);
                StatusCode::CREATED
            }),
        )
        .route(
            "/repos/acme/app/issues/{n}/sub_issue",
            delete(|State(s): State<S>, Path(n): Path<u64>, Json(b): Json<Value>| async move {
                let c = number_of(b["sub_issue_id"].as_u64().unwrap());
                s.lock().unwrap().children.entry(n).or_default().retain(|x| *x != c);
                StatusCode::OK
            }),
        )
        .route(
            "/repos/acme/locked",
            get(|| async { (StatusCode::FORBIDDEN, Json(json!({"message": "Bad credentials"}))) }),
        )
        .with_state(s.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), s)
}

struct Fixed(Option<&'static str>);

#[async_trait]
impl TokenSource for Fixed {
    async fn token(&self) -> Option<String> {
        self.0.map(str::to_string)
    }
}

struct Installation;

#[async_trait]
impl TokenSource for Installation {
    async fn token(&self) -> Option<String> {
        Some("ghs_x".into())
    }
    async fn installation(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn read_only_permissions_refuse_a_persons_token_but_not_an_apps() {
    let (api, _) = hub().await;
    let person = provider(&api, "acme/readonly");
    assert!(
        matches!(person.check().await, Err(IssueError::Unavailable(ref m)) if m.contains("triage or write"))
    );
    let app = GithubIssues::new(api, "acme/readonly".into(), Arc::new(Installation));
    assert!(app.check().await.unwrap().contains("acme/readonly"));
}

fn provider(api: &str, repo: &str) -> GithubIssues {
    GithubIssues::new(api.into(), repo.into(), Arc::new(Fixed(Some("tok"))))
}

fn draft(key: &str, title: &str, blocked_by: &[&str]) -> DraftIssue {
    DraftIssue {
        key: key.into(),
        title: title.into(),
        issue_type: "task".into(),
        priority: 2,
        labels: vec![],
        description: String::new(),
        blocked_by: blocked_by.iter().map(|b| b.to_string()).collect(),
    }
}

#[tokio::test]
async fn issues_round_trip_through_github() {
    let (api, hub) = hub().await;
    let gh = provider(&api, "acme/app");
    let agent = Authorship {
        human: Some("Matt".into()),
        agent: Some("Quark coordinator (claude-code)".into()),
    };

    let mut bug = draft("a", "Login breaks", &[]);
    bug.issue_type = "bug".into();
    bug.priority = 1;
    bug.labels = vec!["ui".into()];
    bug.description = "Steps".into();
    let made = gh
        .create(
            &[
                draft("s", "Schema", &[]),
                bug,
                draft("c", "Cleanup", &["s", "app#1"]),
            ],
            &agent,
        )
        .await
        .unwrap();
    assert_eq!(made["s"], "app#1");
    assert_eq!(made["a"], "app#2");
    assert_eq!(made["c"], "app#3");
    assert!(hub.lock().unwrap().tokens.iter().all(|t| t == "Bearer tok"));

    let list = gh.list().await.unwrap();
    assert_eq!(list.len(), 3, "pull requests are not issues");
    let b = list.iter().find(|i| i.id == "app#2").unwrap();
    assert_eq!((b.issue_type.as_str(), b.priority), ("bug", 1));
    assert_eq!(b.labels, ["ui"]);
    assert!(b
        .description
        .ends_with("---\nCo-Authored-By: Quark coordinator (claude-code) · On behalf of: Matt"));
    let c = list.iter().find(|i| i.id == "app#3").unwrap();
    assert!(c.blocked && !c.ready);
    assert_eq!(c.blocked_by, ["app#1"]);
    assert_eq!(list[0].id, "app#2", "highest priority first");

    // Claiming, commenting and closing.
    let claim = IssuePatch {
        status: Some("in_progress".into()),
        ..Default::default()
    };
    gh.update("app#1", &claim, &Authorship::default())
        .await
        .unwrap();
    assert_eq!(gh.status("app#1").await.unwrap(), "in_progress");
    let done = IssuePatch {
        close: Some("Landed in #12".into()),
        ..Default::default()
    };
    gh.update("#1", &done, &agent).await.unwrap();
    let one = gh.get("app#1").await.unwrap();
    assert_eq!(one.issue.status, "closed");
    assert!(
        one.issue.labels.is_empty(),
        "the status label goes on close"
    );
    assert!(one.comments[0].text.starts_with("Closed: Landed in #12"));
    assert_eq!(one.blocks_issues[0].id, "app#3");
    let c = gh.get("app#3").await.unwrap();
    assert!(!c.issue.blocked, "its blocker closed");
    assert!(c.issue.ready);

    // Reopening by status, priority and labels.
    let back = IssuePatch {
        status: Some("open".into()),
        priority: Some(0),
        add_labels: vec!["web".into()],
        ..Default::default()
    };
    gh.update("app#1", &back, &Authorship::default())
        .await
        .unwrap();
    let one = gh.get("app#1").await.unwrap().issue;
    assert_eq!((one.status.as_str(), one.priority), ("open", 0));
    assert_eq!(one.labels, ["web"]);

    // Parent and unlinking.
    gh.link("app#3", IssueLinkKind::Parent, "app#2")
        .await
        .unwrap();
    let c = gh.get("app#3").await.unwrap();
    assert_eq!(c.related_issues[0].issue.id, "app#2");
    assert_eq!(c.related_issues[0].kind, "parent");
    assert_eq!(
        gh.get("app#2").await.unwrap().related_issues[0].kind,
        "child"
    );
    gh.unlink("app#3", "app#1").await.unwrap();
    assert!(gh.get("app#3").await.unwrap().blocked_by_issues.is_empty());
    gh.unlink("app#3", "app#2").await.unwrap();
    assert!(gh.get("app#3").await.unwrap().related_issues.is_empty());

    // Ids from elsewhere are not this repository's issues.
    for bad in ["other#1", "quark-e1c", "app#0", "app#x"] {
        assert!(
            matches!(gh.get(bad).await, Err(IssueError::NotFound(_))),
            "{bad}"
        );
    }
    assert!(matches!(
        gh.get("app#99").await,
        Err(IssueError::NotFound(_))
    ));
    assert!(gh.check().await.unwrap().contains("acme/app"));
}

#[tokio::test]
async fn a_refused_or_missing_token_is_unavailable() {
    let (api, _) = hub().await;
    let locked = provider(&api, "acme/locked");
    let e = locked.check().await.unwrap_err();
    assert!(
        matches!(e, IssueError::Unavailable(ref m) if m.contains("Bad credentials")),
        "{e}"
    );
    let none = GithubIssues::new(api, "acme/app".into(), Arc::new(Fixed(None)));
    assert!(matches!(none.list().await, Err(IssueError::Unavailable(_))));
}

#[test]
fn labels_carry_status_and_priority() {
    let cur = vec!["ui".to_string(), "status:blocked".into(), "P1".into()];
    let p = IssuePatch {
        status: Some("in_progress".into()),
        priority: Some(2),
        remove_labels: vec!["UI".into()],
        add_labels: vec!["web".into()],
        ..Default::default()
    };
    assert_eq!(patched_labels(&cur, &p), ["in progress", "web"]);
    let open = IssuePatch {
        status: Some("open".into()),
        priority: Some(4),
        ..Default::default()
    };
    assert_eq!(patched_labels(&cur, &open), ["P4", "ui"]);
}
