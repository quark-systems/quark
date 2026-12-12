//! The Linear provider against a small in-memory Linear GraphQL API. It
//! answers by which operation the query names, as Quark sends them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use super::*;

/// (id, name, type, position)
const STATES: &[(&str, &str, &str, f64)] = &[
    ("s-backlog", "Backlog", "backlog", 0.0),
    ("s-todo", "Todo", "unstarted", 1.0),
    ("s-doing", "In Progress", "started", 2.0),
    ("s-review", "In Review", "started", 3.0),
    ("s-done", "Done", "completed", 4.0),
];

#[derive(Default)]
struct Linear {
    /// Issues by number, as stored.
    issues: BTreeMap<u64, Value>,
    /// (id, type, issue uuid, related uuid)
    relations: Vec<(String, String, String, String)>,
    labels: Vec<(String, String)>,
    comments: BTreeMap<String, Vec<Value>>,
    auth: Vec<String>,
    next: u64,
}

type S = Arc<Mutex<Linear>>;

fn uuid(n: u64) -> String {
    format!("u-{n}")
}

impl Linear {
    fn state(id: &str) -> Value {
        let (i, n, t, _) = STATES.iter().find(|s| s.0 == id).unwrap();
        json!({"id": i, "name": n, "type": t})
    }

    fn by_key(&self, key: &str) -> Option<u64> {
        let n: u64 = key.trim_start_matches("ENG-").parse().ok()?;
        self.issues.contains_key(&n).then_some(n)
    }

    fn by_uuid(&self, u: &str) -> Option<u64> {
        u.strip_prefix("u-")?.parse().ok()
    }

    fn reference(&self, u: &str) -> Value {
        let n = self.by_uuid(u).unwrap();
        let i = &self.issues[&n];
        json!({"id": u, "identifier": format!("ENG-{n}"), "title": i["title"], "state": i["state"]})
    }

    fn render(&self, n: u64) -> Value {
        let mut i = self.issues[&n].clone();
        let me = uuid(n);
        let rel: Vec<Value> = self
            .relations
            .iter()
            .filter(|r| r.2 == me)
            .map(|r| json!({"id": r.0, "type": r.1, "relatedIssue": self.reference(&r.3)}))
            .collect();
        let inv: Vec<Value> = self
            .relations
            .iter()
            .filter(|r| r.3 == me)
            .map(|r| json!({"id": r.0, "type": r.1, "issue": self.reference(&r.2)}))
            .collect();
        i["relations"] = json!({"nodes": rel});
        i["inverseRelations"] = json!({"nodes": inv});
        let labels: Vec<Value> = i["labelIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| {
                let (_, name) = self.labels.iter().find(|l| &l.0 == id).unwrap();
                json!({"id": id, "name": name})
            })
            .collect();
        i["labels"] = json!({"nodes": labels});
        i["parent"] = match i["parentId"].as_str() {
            Some(p) => self.reference(p),
            None => Value::Null,
        };
        let children: Vec<Value> = self
            .issues
            .iter()
            .filter(|(_, c)| c["parentId"].as_str() == Some(me.as_str()))
            .map(|(k, _)| self.reference(&uuid(*k)))
            .collect();
        i["children"] = json!({"nodes": children});
        i["comments"] = json!({"nodes": self.comments.get(&me).cloned().unwrap_or_default()});
        i
    }
}

async fn graphql(State(s): State<S>, h: HeaderMap, Json(b): Json<Value>) -> Json<Value> {
    let auth = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let q = b["query"].as_str().unwrap_or_default().to_string();
    let v = &b["variables"];
    let mut j = s.lock().unwrap();
    j.auth.push(auth.clone());
    if auth != "lin_api_key" {
        return Json(
            json!({"errors": [{"message": "Authentication required, not authenticated"}]}),
        );
    }
    let data = if q.contains("viewer") {
        json!({"viewer": {"name": "Matt"}})
    } else if q.contains("teams(") {
        let nodes = if v["key"] == "ENG" {
            json!([{"id": "t-eng", "name": "Engineering", "key": "ENG"}])
        } else {
            json!([])
        };
        json!({"teams": {"nodes": nodes}})
    } else if q.contains("issueLabelCreate") {
        let id = format!("l-{}", j.labels.len() + 1);
        let name = v["input"]["name"].as_str().unwrap().to_string();
        j.labels.push((id.clone(), name.clone()));
        json!({"issueLabelCreate": {"success": true, "issueLabel": {"id": id, "name": name}}})
    } else if q.contains("issueLabels(") {
        let nodes: Vec<Value> = j
            .labels
            .iter()
            .map(|(id, n)| json!({"id": id, "name": n}))
            .collect();
        json!({"issueLabels": {"nodes": nodes}})
    } else if q.contains("workflowStates(") {
        let nodes: Vec<Value> = STATES
            .iter()
            .rev()
            .map(|(i, n, t, p)| json!({"id": i, "name": n, "type": t, "position": p}))
            .collect();
        json!({"workflowStates": {"nodes": nodes}})
    } else if q.contains("issueCreate") {
        let input = &v["input"];
        j.next += 1;
        let n = j.next;
        j.issues.insert(
            n,
            json!({
                "id": uuid(n), "identifier": format!("ENG-{n}"), "title": input["title"],
                "description": input["description"], "priority": input["priority"],
                "labelIds": input["labelIds"], "state": Linear::state("s-todo"),
                "url": format!("https://linear.app/acme/issue/ENG-{n}"),
                "creator": {"name": "Matt"}, "assignee": null,
                "createdAt": format!("2026-12-11T00:00:0{n}.000Z"), "updatedAt": format!("2026-12-11T00:00:0{n}.000Z"),
                "completedAt": null, "canceledAt": null, "parentId": null,
            }),
        );
        json!({"issueCreate": {"success": true, "issue": {"id": uuid(n), "identifier": format!("ENG-{n}")}}})
    } else if q.contains("issueUpdate") {
        let n = j.by_uuid(v["id"].as_str().unwrap()).unwrap();
        let input = v["input"].as_object().unwrap().clone();
        let i = j.issues.get_mut(&n).unwrap();
        for (k, val) in input {
            if k == "stateId" {
                let st = Linear::state(val.as_str().unwrap());
                i["completedAt"] = if st["type"] == "completed" {
                    json!("2026-12-11T01:00:00.000Z")
                } else {
                    Value::Null
                };
                i["state"] = st;
            } else {
                i[k.as_str()] = val;
            }
        }
        json!({"issueUpdate": {"success": true}})
    } else if q.contains("commentCreate") {
        let input = &v["input"];
        let key = input["issueId"].as_str().unwrap().to_string();
        j.comments.entry(key).or_default().push(json!({
            "body": input["body"], "createdAt": "2026-12-11T02:00:00.000Z", "user": {"name": "Matt"}
        }));
        json!({"commentCreate": {"success": true}})
    } else if q.contains("issueRelationCreate") {
        let input = &v["input"];
        let id = format!("r-{}", j.relations.len() + 1);
        j.relations.push((
            id,
            input["type"].as_str().unwrap().into(),
            input["issueId"].as_str().unwrap().into(),
            input["relatedIssueId"].as_str().unwrap().into(),
        ));
        json!({"issueRelationCreate": {"success": true}})
    } else if q.contains("issueRelationDelete") {
        let id = v["id"].as_str().unwrap().to_string();
        j.relations.retain(|r| r.0 != id);
        json!({"issueRelationDelete": {"success": true}})
    } else if q.contains("issue(id:") {
        match j.by_key(v["id"].as_str().unwrap()) {
            Some(n) => json!({"issue": j.render(n)}),
            None => {
                return Json(
                    json!({"data": null, "errors": [{"message": "Entity not found: Issue"}]}),
                )
            }
        }
    } else if q.contains("issues(first") {
        assert_eq!(v["team"], "ENG");
        let nodes: Vec<Value> = j.issues.keys().map(|n| j.render(*n)).collect();
        json!({"issues": {"nodes": nodes, "pageInfo": {"hasNextPage": false, "endCursor": null}}})
    } else {
        panic!("unexpected query {q}");
    };
    Json(json!({ "data": data }))
}

async fn linear() -> (String, S) {
    let s: S = Default::default();
    let app = Router::new()
        .route("/graphql", post(graphql))
        .with_state(s.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/graphql"), s)
}

struct Tok(Option<&'static str>);

#[async_trait]
impl TokenSource for Tok {
    async fn token(&self) -> Option<String> {
        self.0.map(str::to_string)
    }
}

fn tracker(team: &str) -> LinearTracker {
    LinearTracker {
        team: team.into(),
        statuses: Default::default(),
    }
}

fn provider(api: &str, t: &LinearTracker) -> LinearIssues {
    LinearIssues::new(api.into(), t, Arc::new(Tok(Some("lin_api_key"))))
}

fn draft(key: &str, title: &str, kind: &str, priority: u8, blocked_by: &[&str]) -> DraftIssue {
    DraftIssue {
        key: key.into(),
        title: title.into(),
        issue_type: kind.into(),
        priority,
        labels: vec!["ui".into()],
        description: "Do the thing.".into(),
        blocked_by: blocked_by.iter().map(|b| b.to_string()).collect(),
    }
}

fn agent() -> Authorship {
    Authorship {
        human: Some("Matt".into()),
        agent: Some("Quark coordinator (codex)".into()),
    }
}

#[tokio::test]
async fn the_key_and_team_are_checked() {
    let (api, s) = linear().await;
    let ok = provider(&api, &tracker("eng")).check().await.unwrap();
    assert_eq!(
        ok,
        "Quark can read and write the issues in Engineering (ENG) as Matt."
    );
    assert!(matches!(
        provider(&api, &tracker("OPS")).check().await,
        Err(IssueError::NotFound(_))
    ));
    let wrong = LinearIssues::new(api.clone(), &tracker("ENG"), Arc::new(Tok(Some("nope"))));
    assert!(matches!(
        wrong.check().await,
        Err(IssueError::Unavailable(_))
    ));
    let none = LinearIssues::new(api, &tracker("ENG"), Arc::new(Tok(None)));
    assert!(matches!(
        none.check().await,
        Err(IssueError::Unavailable(_))
    ));
    // A personal key goes without "Bearer".
    assert_eq!(s.lock().unwrap().auth[0], "lin_api_key");
}

#[tokio::test]
async fn issues_are_filed_moved_linked_and_closed_in_linear() {
    let (api, s) = linear().await;
    let p = provider(&api, &tracker("ENG"));
    let made = p
        .create(
            &[
                draft("1", "Schema", "bug", 0, &[]),
                draft("2", "Screen", "task", 4, &["1"]),
            ],
            &agent(),
        )
        .await
        .unwrap();
    assert_eq!((made["1"].as_str(), made["2"].as_str()), ("ENG-1", "ENG-2"));
    {
        let j = s.lock().unwrap();
        assert_eq!(j.issues[&1]["priority"], 1);
        assert_eq!(j.issues[&2]["priority"], 0);
        let names: Vec<&str> = j.labels.iter().map(|l| l.1.as_str()).collect();
        assert_eq!(names, ["Bug", "ui"]);
        assert!(j.issues[&1]["description"]
            .as_str()
            .unwrap()
            .contains("Quark coordinator (codex)"));
        assert_eq!(
            j.relations,
            vec![(
                "r-1".to_string(),
                "blocks".into(),
                "u-1".into(),
                "u-2".into()
            )]
        );
    }

    let list = p.list().await.unwrap();
    let by = |id: &str| list.iter().find(|i| i.id == id).unwrap().clone();
    let (one, two) = (by("ENG-1"), by("ENG-2"));
    assert_eq!(
        (one.issue_type.as_str(), one.priority, one.ready),
        ("bug", 0, true)
    );
    assert_eq!(one.labels, vec!["ui".to_string()]);
    assert_eq!((two.issue_type.as_str(), two.priority), ("task", 4));
    assert_eq!(two.blocked_by, vec!["ENG-1".to_string()]);
    assert!(two.blocked);
    assert_eq!(
        one.external_ref.as_deref(),
        Some("https://linear.app/acme/issue/ENG-1")
    );
    assert_eq!(p.get("eng-1").await.unwrap().blocks_issues[0].id, "ENG-2");

    let by_agent = agent();
    let start = IssuePatch {
        status: Some("in_progress".into()),
        priority: Some(1),
        ..Default::default()
    };
    p.update("ENG-1", &start, &by_agent).await.unwrap();
    assert_eq!(p.status("ENG-1").await.unwrap(), "in_progress");
    assert_eq!(s.lock().unwrap().issues[&1]["state"]["id"], "s-doing");
    assert_eq!(s.lock().unwrap().issues[&1]["priority"], 2);
    let hold = IssuePatch {
        status: Some("deferred".into()),
        ..Default::default()
    };
    p.update("ENG-1", &hold, &by_agent).await.unwrap();
    assert_eq!(p.status("ENG-1").await.unwrap(), "deferred");

    let close = IssuePatch {
        close: Some("Landed in PR 9".into()),
        ..Default::default()
    };
    p.update("ENG-1", &close, &by_agent).await.unwrap();
    assert_eq!(p.status("ENG-1").await.unwrap(), "closed");
    let one = p.get("ENG-1").await.unwrap();
    assert!(one.comments[0].text.starts_with("Closed: Landed in PR 9"));
    assert!(one
        .issue
        .labels
        .iter()
        .all(|l| crate::issues::labels::status_of(l).is_none()));
    let two = p
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.id == "ENG-2")
        .unwrap();
    assert!(!two.blocked && two.ready, "{two:?}");

    p.link("ENG-2", IssueLinkKind::Parent, "ENG-1")
        .await
        .unwrap();
    p.link("ENG-2", IssueLinkKind::Related, "ENG-1")
        .await
        .unwrap();
    let d = p.get("ENG-1").await.unwrap();
    assert!(d
        .related_issues
        .iter()
        .any(|r| r.kind == "child" && r.issue.id == "ENG-2"));
    assert!(d
        .related_issues
        .iter()
        .any(|r| r.kind == "related" && r.issue.id == "ENG-2"));
    p.unlink("ENG-2", "ENG-1").await.unwrap();
    p.unlink("ENG-2", "ENG-1").await.unwrap();
    p.unlink("ENG-2", "ENG-1").await.unwrap();
    let d = p.get("ENG-2").await.unwrap();
    assert!(
        d.related_issues.is_empty() && d.blocked_by_issues.is_empty(),
        "{d:?}"
    );
    assert!(matches!(
        p.unlink("ENG-2", "ENG-1").await,
        Err(IssueError::NotFound(_))
    ));
    assert!(matches!(
        p.get("ENG-99").await,
        Err(IssueError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_mapped_status_names_the_state() {
    let (api, s) = linear().await;
    let mut t = tracker("ENG");
    t.statuses.insert("in_progress".into(), "In Review".into());
    let p = provider(&api, &t);
    p.create(
        &[draft("1", "Schema", "task", 2, &[])],
        &Authorship::default(),
    )
    .await
    .unwrap();
    assert_eq!(s.lock().unwrap().issues[&1]["priority"], 3);
    let start = IssuePatch {
        status: Some("in_progress".into()),
        ..Default::default()
    };
    p.update("ENG-1", &start, &Authorship::default())
        .await
        .unwrap();
    assert_eq!(s.lock().unwrap().issues[&1]["state"]["id"], "s-review");
    assert_eq!(p.status("ENG-1").await.unwrap(), "in_progress");
}

#[test]
fn ids_belong_to_the_team() {
    let p = LinearIssues::new("http://x".into(), &tracker("ENG"), Arc::new(Tok(None)));
    assert_eq!(p.key("eng-3").unwrap(), "ENG-3");
    assert_eq!(p.key("3").unwrap(), "ENG-3");
    assert!(matches!(p.key("OPS-3"), Err(IssueError::NotFound(_))));
    assert!(matches!(p.key("ENG-x"), Err(IssueError::Invalid(_))));
    assert_eq!((priority_of(1), priority_of(0), priority_of(3)), (0, 4, 2));
    assert_eq!(
        (linear_priority(0), linear_priority(4), linear_priority(2)),
        (1, 0, 3)
    );
}
