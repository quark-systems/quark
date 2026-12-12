//! The Jira provider against a small in-memory Jira.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::*;

const STATUSES: &[(&str, &str, &str)] = &[
    ("11", "To Do", "new"),
    ("21", "In Progress", "indeterminate"),
    ("41", "In Review", "indeterminate"),
    ("31", "Done", "done"),
];

#[derive(Default)]
struct Jira {
    /// Issues by number: their fields as stored.
    issues: BTreeMap<u64, Value>,
    /// (id, type, inward key, outward key)
    links: Vec<(u64, String, String, String)>,
    comments: BTreeMap<String, Vec<Value>>,
    properties: BTreeMap<String, Value>,
    /// Transition ids posted.
    moved: Vec<String>,
    auth: Vec<String>,
    next_link: u64,
}

type S = Arc<Mutex<Jira>>;

fn number(key: &str) -> u64 {
    key.trim_start_matches("QRK-").parse().unwrap_or(0)
}

fn bad(field: &str, msg: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"errorMessages": [], "errors": {field: msg}})),
    )
}

impl Jira {
    fn status(name: &str) -> Value {
        let (_, n, c) = STATUSES.iter().find(|(_, n, _)| *n == name).unwrap();
        json!({"name": n, "statusCategory": {"key": c}})
    }

    fn reference(&self, key: &str) -> Value {
        let f = &self.issues[&number(key)];
        json!({"key": key, "fields": {"summary": f["summary"], "status": f["status"], "issuetype": f["issuetype"]}})
    }

    fn render(&self, n: u64) -> Option<Value> {
        let key = format!("QRK-{n}");
        let mut f = self.issues.get(&n)?.clone();
        let mut links = Vec::new();
        for (id, t, inward, outward) in &self.links {
            let ty = json!({"name": t, "inward": "is blocked by", "outward": "blocks"});
            if *outward == key {
                links.push(json!({"id": id.to_string(), "type": ty, "inwardIssue": self.reference(inward)}));
            } else if *inward == key {
                links.push(json!({"id": id.to_string(), "type": ty, "outwardIssue": self.reference(outward)}));
            }
        }
        f["issuelinks"] = json!(links);
        if let Some(p) = f["parent"]["key"].as_str().map(str::to_string) {
            f["parent"] = self.reference(&p);
        }
        f["comment"] = json!({"comments": self.comments.get(&key).cloned().unwrap_or_default()});
        Some(json!({"id": (10000 + n).to_string(), "key": key, "fields": f}))
    }
}

fn auth(s: &S, h: &HeaderMap) -> Result<(), StatusCode> {
    let a = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    s.lock().unwrap().auth.push(a.clone());
    if a.starts_with("Basic ") {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn create(
    State(s): State<S>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)> {
    auth(&s, &h).map_err(|c| (c, Json(json!({}))))?;
    let f = &b["fields"];
    let t = f["issuetype"]["name"].as_str().unwrap_or_default();
    if !["Bug", "Task", "Story"].contains(&t) {
        return Err(bad("issuetype", "Specify a valid issue type"));
    }
    if let Some(p) = f["priority"]["name"].as_str() {
        if !PRIORITIES.contains(&p) {
            return Err(bad("priority", "Specify a valid priority"));
        }
    }
    let mut j = s.lock().unwrap();
    let n = j.issues.len() as u64 + 1;
    j.issues.insert(
        n,
        json!({
            "summary": f["summary"], "description": f["description"], "labels": f["labels"],
            "issuetype": {"name": t}, "priority": f.get("priority").cloned().unwrap_or(json!({"name": "Medium"})),
            "status": Jira::status("To Do"), "creator": {"displayName": "Matt"},
            "created": format!("2026-12-11T00:00:{n:02}.000+0000"), "updated": format!("2026-12-11T00:00:{n:02}.000+0000"),
            "resolutiondate": null,
        }),
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({"id": (10000 + n).to_string(), "key": format!("QRK-{n}")})),
    ))
}

async fn edit(State(s): State<S>, Path(key): Path<String>, Json(b): Json<Value>) -> StatusCode {
    let mut j = s.lock().unwrap();
    let Some(i) = j.issues.get_mut(&number(&key)) else {
        return StatusCode::NOT_FOUND;
    };
    if let Some(f) = b["fields"].as_object() {
        for (k, v) in f {
            i[k] = v.clone();
        }
    }
    if b["update"]["parent"][0]["set"]["none"] == json!(true) {
        i.as_object_mut().unwrap().remove("parent");
    }
    StatusCode::NO_CONTENT
}

async fn transition(
    State(s): State<S>,
    Path(key): Path<String>,
    Json(b): Json<Value>,
) -> StatusCode {
    let mut j = s.lock().unwrap();
    let id = b["transition"]["id"].as_str().unwrap().to_string();
    let (_, name, cat) = STATUSES.iter().find(|(i, _, _)| *i == id).unwrap();
    let i = j.issues.get_mut(&number(&key)).unwrap();
    i["status"] = Jira::status(name);
    i["resolutiondate"] = if *cat == "done" {
        json!("2026-12-11T01:00:00.000+0000")
    } else {
        Value::Null
    };
    j.moved.push(id);
    StatusCode::NO_CONTENT
}

async fn search(State(s): State<S>, Query(q): Query<BTreeMap<String, String>>) -> Json<Value> {
    let j = s.lock().unwrap();
    let jql = q.get("jql").cloned().unwrap_or_default();
    let issues: Vec<Value> = j
        .issues
        .keys()
        .filter_map(|n| j.render(*n))
        .filter(|i| match jql.strip_prefix("parent = ") {
            Some(rest) => {
                let p = rest.split_whitespace().next().unwrap_or_default();
                i["fields"]["parent"]["key"].as_str() == Some(p)
            }
            None => jql.starts_with("project = \"QRK\""),
        })
        .collect();
    Json(json!({"issues": issues, "isLast": true}))
}

async fn jira() -> (String, S) {
    let s: S = Default::default();
    let app = Router::new()
        .route(
            "/rest/api/3/myself",
            get(|State(s): State<S>, h: HeaderMap| async move {
                auth(&s, &h).map(|_| Json(json!({"accountId": "a1"})))
            }),
        )
        .route(
            "/rest/api/3/project/{key}",
            get(|Path(key): Path<String>| async move {
                if key == "QRK" {
                    Ok(Json(json!({"key": "QRK", "name": "Quark"})))
                } else {
                    Err((
                        StatusCode::NOT_FOUND,
                        Json(json!({"errorMessages": [format!("No project could be found with key '{key}'.")]})),
                    ))
                }
            }),
        )
        .route(
            "/rest/api/3/mypermissions",
            get(|| async {
                let have = json!({"havePermission": true});
                Json(json!({"permissions": {
                    "CREATE_ISSUES": have, "EDIT_ISSUES": have, "TRANSITION_ISSUES": have,
                    "LINK_ISSUES": have, "ADD_COMMENTS": have
                }}))
            }),
        )
        .route("/rest/api/3/search/jql", get(search))
        .route("/rest/api/3/issue", post(create))
        .route(
            "/rest/api/3/issue/{key}",
            get(|State(s): State<S>, Path(key): Path<String>| async move {
                s.lock()
                    .unwrap()
                    .render(number(&key))
                    .map(Json)
                    .ok_or(StatusCode::NOT_FOUND)
            })
            .put(edit),
        )
        .route(
            "/rest/api/3/issue/{key}/transitions",
            get(|| async {
                let t: Vec<Value> = STATUSES
                    .iter()
                    .map(|(id, n, c)| json!({"id": id, "name": n, "to": {"name": n, "statusCategory": {"key": c}}}))
                    .collect();
                Json(json!({"transitions": t}))
            })
            .post(transition),
        )
        .route(
            "/rest/api/3/issue/{key}/comment",
            post(
                |State(s): State<S>, Path(key): Path<String>, Json(b): Json<Value>| async move {
                    s.lock().unwrap().comments.entry(key).or_default().push(json!({
                        "author": {"displayName": "Matt"}, "body": b["body"], "created": "2026-12-11T02:00:00.000+0000"
                    }));
                    StatusCode::CREATED
                },
            ),
        )
        .route(
            "/rest/api/3/issue/{key}/properties/{p}",
            put(
                |State(s): State<S>, Path((key, p)): Path<(String, String)>, Json(b): Json<Value>| async move {
                    s.lock().unwrap().properties.insert(format!("{key} {p}"), b);
                    StatusCode::CREATED
                },
            ),
        )
        .route(
            "/rest/api/3/issueLink",
            post(|State(s): State<S>, Json(b): Json<Value>| async move {
                let mut j = s.lock().unwrap();
                j.next_link += 1;
                let id = j.next_link;
                j.links.push((
                    id,
                    b["type"]["name"].as_str().unwrap().to_string(),
                    b["inwardIssue"]["key"].as_str().unwrap().to_string(),
                    b["outwardIssue"]["key"].as_str().unwrap().to_string(),
                ));
                StatusCode::CREATED
            }),
        )
        .route(
            "/rest/api/3/issueLink/{id}",
            delete(|State(s): State<S>, Path(id): Path<u64>| async move {
                s.lock().unwrap().links.retain(|l| l.0 != id);
                StatusCode::NO_CONTENT
            }),
        )
        .with_state(s.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), s)
}

struct Tok(Option<&'static str>);

#[async_trait]
impl TokenSource for Tok {
    async fn token(&self) -> Option<String> {
        self.0.map(str::to_string)
    }
}

fn tracker(site: &str, project: &str) -> JiraTracker {
    JiraTracker {
        site: site.into(),
        project: project.into(),
        email: "matt@acme.io".into(),
        statuses: Default::default(),
    }
}

fn provider(site: &str) -> JiraIssues {
    JiraIssues::new(&tracker(site, "qrk"), Arc::new(Tok(Some("tok"))))
}

fn draft(key: &str, title: &str, kind: &str, blocked_by: &[&str]) -> DraftIssue {
    DraftIssue {
        key: key.into(),
        title: title.into(),
        issue_type: kind.into(),
        priority: if key == "1" { 0 } else { 2 },
        labels: vec!["needs design".into()],
        description: "Line one\nline two\n\nSecond paragraph".into(),
        blocked_by: blocked_by.iter().map(|b| b.to_string()).collect(),
    }
}

fn agent() -> Authorship {
    Authorship {
        human: Some("Matt".into()),
        agent: Some("Quark coordinator (claude-code)".into()),
    }
}

#[tokio::test]
async fn the_tracker_is_checked_before_use() {
    let (site, _) = jira().await;
    let ok = provider(&site).check().await.unwrap();
    assert!(ok.contains("Quark (QRK)"), "{ok}");
    let missing = JiraIssues::new(&tracker(&site, "NOPE"), Arc::new(Tok(Some("tok"))));
    assert!(matches!(
        missing.check().await,
        Err(IssueError::NotFound(_))
    ));
    let no_token = JiraIssues::new(&tracker(&site, "QRK"), Arc::new(Tok(None)));
    assert!(matches!(
        no_token.check().await,
        Err(IssueError::Unavailable(_))
    ));
}

#[tokio::test]
async fn issues_are_filed_moved_linked_and_closed_in_jira() {
    let (site, s) = jira().await;
    let p = provider(&site);
    let made = p
        .create(
            &[
                draft("1", "Schema", "feature", &[]),
                // Epic is not a type in this project: it becomes a Task.
                draft("2", "Screen", "epic", &["1"]),
            ],
            &agent(),
        )
        .await
        .unwrap();
    assert_eq!(made["1"], "QRK-1");
    assert_eq!(made["2"], "QRK-2");
    {
        let j = s.lock().unwrap();
        assert_eq!(j.issues[&1]["issuetype"]["name"], "Story");
        assert_eq!(j.issues[&2]["issuetype"]["name"], "Task");
        assert_eq!(j.issues[&1]["priority"]["name"], "Highest");
        assert_eq!(j.issues[&1]["labels"], json!(["needs-design"]));
        let body = text_of(&j.issues[&1]["description"]);
        assert!(
            body.starts_with("Line one\nline two\n\nSecond paragraph"),
            "{body}"
        );
        assert!(body.contains("Quark coordinator (claude-code)"), "{body}");
        assert_eq!(
            j.properties["QRK-1 quark.authorship"],
            json!({"agent": "Quark coordinator (claude-code)", "human": "Matt"})
        );
        assert_eq!(
            j.links,
            vec![(1, "Blocks".into(), "QRK-1".into(), "QRK-2".into())]
        );
        assert!(j.auth.iter().all(|a| a.starts_with("Basic ")));
    }

    let list = p.list().await.unwrap();
    let by = |id: &str| list.iter().find(|i| i.id == id).unwrap().clone();
    let (one, two) = (by("QRK-1"), by("QRK-2"));
    assert_eq!(
        (one.issue_type.as_str(), one.priority, one.ready),
        ("feature", 0, true)
    );
    assert_eq!(two.blocked_by, vec!["QRK-1".to_string()]);
    assert!(two.blocked && !two.ready);
    assert_eq!(
        one.external_ref.as_deref(),
        Some(format!("{site}/browse/QRK-1").as_str())
    );

    let d = p.get("qrk-2").await.unwrap();
    assert_eq!(d.blocked_by_issues[0].id, "QRK-1");
    assert_eq!(p.get("QRK-1").await.unwrap().blocks_issues[0].id, "QRK-2");

    let by_agent = agent();
    let start = IssuePatch {
        status: Some("in_progress".into()),
        ..Default::default()
    };
    p.update("QRK-1", &start, &by_agent).await.unwrap();
    assert_eq!(p.status("QRK-1").await.unwrap(), "in_progress");
    let hold = IssuePatch {
        status: Some("blocked".into()),
        ..Default::default()
    };
    p.update("QRK-1", &hold, &by_agent).await.unwrap();
    assert_eq!(p.status("QRK-1").await.unwrap(), "blocked");
    assert_eq!(
        s.lock().unwrap().issues[&1]["labels"],
        json!(["blocked", "needs-design"])
    );

    let close = IssuePatch {
        close: Some("Landed in PR 12".into()),
        ..Default::default()
    };
    p.update("QRK-1", &close, &by_agent).await.unwrap();
    assert_eq!(p.status("QRK-1").await.unwrap(), "closed");
    let one = p.get("QRK-1").await.unwrap();
    assert!(one.comments[0].text.starts_with("Closed: Landed in PR 12"));
    assert!(one
        .issue
        .labels
        .iter()
        .all(|l| crate::issues::labels::status_of(l).is_none()));
    assert_eq!(s.lock().unwrap().moved, vec!["21", "31"]);
    let two = p
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.id == "QRK-2")
        .unwrap();
    assert!(!two.blocked && two.ready, "{two:?}");

    // Parents and related links, then removing them.
    p.link("QRK-2", IssueLinkKind::Parent, "QRK-1")
        .await
        .unwrap();
    p.link("QRK-2", IssueLinkKind::Related, "QRK-1")
        .await
        .unwrap();
    let d = p.get("QRK-1").await.unwrap();
    assert!(d
        .related_issues
        .iter()
        .any(|r| r.kind == "child" && r.issue.id == "QRK-2"));
    assert!(d
        .related_issues
        .iter()
        .any(|r| r.kind == "related" && r.issue.id == "QRK-2"));
    p.unlink("QRK-2", "QRK-1").await.unwrap(); // the Blocks link
    p.unlink("QRK-2", "QRK-1").await.unwrap(); // the Relates link
    p.unlink("QRK-2", "QRK-1").await.unwrap(); // then the parent
    assert!(p.get("QRK-2").await.unwrap().related_issues.is_empty());
    assert!(matches!(
        p.unlink("QRK-2", "QRK-1").await,
        Err(IssueError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_mapped_status_names_the_transition() {
    let (site, s) = jira().await;
    let mut t = tracker(&site, "QRK");
    t.statuses.insert("in_progress".into(), "In Review".into());
    let p = JiraIssues::new(&t, Arc::new(Tok(Some("tok"))));
    p.create(&[draft("1", "Schema", "bug", &[])], &Authorship::default())
        .await
        .unwrap();
    let start = IssuePatch {
        status: Some("in_progress".into()),
        ..Default::default()
    };
    p.update("QRK-1", &start, &Authorship::default())
        .await
        .unwrap();
    assert_eq!(s.lock().unwrap().moved, vec!["41"]);
    assert_eq!(p.status("QRK-1").await.unwrap(), "in_progress");
    // A person's own issue carries no authorship property.
    assert!(s.lock().unwrap().properties.is_empty());
}

#[test]
fn keys_belong_to_the_project() {
    let p = JiraIssues::new(
        &tracker("https://acme.atlassian.net", "QRK"),
        Arc::new(Tok(None)),
    );
    assert_eq!(p.key("qrk-3").unwrap(), "QRK-3");
    assert_eq!(p.key("3").unwrap(), "QRK-3");
    assert!(matches!(p.key("ABC-3"), Err(IssueError::NotFound(_))));
    assert!(matches!(p.key("QRK-x"), Err(IssueError::Invalid(_))));
}

#[test]
fn documents_round_trip_as_text() {
    let text = "Para one\nwith a break\n\nPara two";
    assert_eq!(text_of(&adf(text)), text);
    assert_eq!(adf(""), json!({"type": "doc", "version": 1, "content": []}));
    let list = json!({"type": "doc", "version": 1, "content": [
        {"type": "heading", "content": [{"type": "text", "text": "Plan"}]},
        {"type": "bulletList", "content": [
            {"type": "listItem", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "one"}]}]},
            {"type": "listItem", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "two"}]}]}
        ]},
        {"type": "codeBlock", "content": [{"type": "text", "text": "cargo test"}]}
    ]});
    assert_eq!(
        text_of(&list),
        "Plan\n\n- one\n\n- two\n\n```\ncargo test\n```"
    );
    assert_eq!(text_of(&Value::Null), "");
}
