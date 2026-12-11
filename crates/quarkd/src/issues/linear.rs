//! Linear as a Project's issue tracker: one Linear team's issues are the
//! Project's issues, read and written through Linear's GraphQL API.
//!
//! - Ids are Linear identifiers (`ENG-12`), as people write them.
//! - Status follows the workflow state's type: triage, backlog and
//!   unstarted are `open`, started is `in_progress`, completed and canceled
//!   are `closed`. Moving an issue picks the team's first state of that
//!   type, or the state the Project's mapping names. `blocked` and
//!   `deferred` are `status:blocked` and `status:deferred` labels.
//! - Priority: Urgent, High, Medium, Low for P0…P3; P4 is No priority.
//! - Linear has no issue types, so the type is a label: Bug, Feature,
//!   epic, chore; none reads as a task.
//! - "Waits for" is a blocks relation; a parent is the issue's parent;
//!   related is a related relation. Descriptions are Markdown.
//! - Writes go as the API key's owner (the accountable person). An agent's
//!   text ends with the co-author footer.
//!
//! The key is the Project's Linear key (Keychain), else `LINEAR_API_KEY`.
//! `QUARK_LINEAR_API` points at another endpoint (tests).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_systems::{
    DraftIssue, Issue, IssueComment, IssueDetail, IssueLinkKind, IssuePatch, IssueProviderKind,
    IssueRef, LinearTracker, RelatedIssue,
};
use reqwest::StatusCode;
use serde_json::{json, Value};

use super::github::TokenSource;
use super::{Authorship, IssueError, IssueProvider};

const LIST_TTL: Duration = Duration::from_secs(30);
const CLOSED_DAYS: i64 = 30;
const MAX_PAGES: u32 = 10;
const TIMEOUT: Duration = Duration::from_secs(30);

const STATUS_PREFIX: &str = "status:";
const LABEL_STATUSES: &[(&str, &str)] = &[
    ("blocked", "status:blocked"),
    ("deferred", "status:deferred"),
];
/// Quark types as labels; a task has none.
const TYPES: &[(&str, &str)] = &[
    ("bug", "Bug"),
    ("feature", "Feature"),
    ("epic", "epic"),
    ("chore", "chore"),
];

const STATE: &str = "state { id name type }";
const REF: &str = "id identifier title state { id name type }";

fn issue_fields() -> String {
    format!(
        "id identifier title description priority url createdAt updatedAt completedAt canceledAt {STATE} \
         labels {{ nodes {{ id name }} }} assignee {{ name }} creator {{ name }} parent {{ {REF} }} \
         relations {{ nodes {{ id type relatedIssue {{ {REF} }} }} }} \
         inverseRelations {{ nodes {{ id type issue {{ {REF} }} }} }}"
    )
}

type Listings = HashMap<String, (Instant, Vec<Issue>)>;
static LISTED: LazyLock<Mutex<Listings>> = LazyLock::new(Default::default);

/// The API endpoint: `QUARK_LINEAR_API`, else Linear's.
pub fn api_base() -> String {
    std::env::var("QUARK_LINEAR_API")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .map(|u| u.trim().to_string())
        .unwrap_or_else(|| "https://api.linear.app/graphql".into())
}

pub struct LinearIssues {
    api: String,
    team: String,
    statuses: BTreeMap<String, String>,
    tokens: Arc<dyn TokenSource>,
    http: reqwest::Client,
}

impl LinearIssues {
    pub fn new(api: String, t: &LinearTracker, tokens: Arc<dyn TokenSource>) -> Self {
        Self {
            api,
            team: t.team.trim().to_ascii_uppercase(),
            statuses: t.statuses.clone(),
            tokens,
            http: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent("quarkd")
                .build()
                .unwrap_or_default(),
        }
    }

    fn listing_key(&self) -> String {
        format!("{} {}", self.api, self.team)
    }

    fn forget_listing(&self) {
        LISTED.lock().unwrap().remove(&self.listing_key());
    }

    /// The identifier an id names in this team: `ENG-12`, `eng-12` or `12`.
    fn key(&self, id: &str) -> Result<String, IssueError> {
        let id = id.trim();
        let n = match id.rsplit_once('-') {
            Some((p, n)) if p.eq_ignore_ascii_case(&self.team) => n,
            Some(_) => {
                return Err(IssueError::NotFound(format!(
                    "{id} is not an issue in the Linear team {}",
                    self.team
                )))
            }
            None => id,
        };
        match n.parse::<u64>() {
            Ok(n) if n > 0 => Ok(format!("{}-{n}", self.team)),
            _ => Err(IssueError::Invalid(format!(
                "{id:?} is not a Linear issue id, as {}-12",
                self.team
            ))),
        }
    }

    /// Runs a GraphQL operation; returns its `data`.
    async fn gql(&self, query: &str, variables: Value) -> Result<Value, IssueError> {
        let key = self.tokens.token().await.ok_or_else(|| {
            IssueError::Unavailable(
                "no Linear API key: add the Project's Linear key in its Settings, or set LINEAR_API_KEY".into(),
            )
        })?;
        // A personal API key goes as it is; an OAuth token as a bearer.
        let auth = if key.starts_with("lin_oauth_") {
            format!("Bearer {key}")
        } else {
            key
        };
        let res = self
            .http
            .post(&self.api)
            .header("Authorization", auth)
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .map_err(|e| IssueError::Unavailable(format!("Linear could not be reached: {e}")))?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let errors: Vec<String> = v["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                e["extensions"]["userPresentableMessage"]
                    .as_str()
                    .or_else(|| e["message"].as_str())
                    .unwrap_or("unknown error")
                    .to_string()
            })
            .collect();
        if status == StatusCode::UNAUTHORIZED
            || errors
                .iter()
                .any(|e| e.to_ascii_lowercase().contains("authenticat"))
        {
            return Err(IssueError::Unavailable(format!(
                "Linear refused the API key: {}",
                errors.join("; ")
            )));
        }
        if !errors.is_empty() {
            let msg = errors.join("; ");
            let lower = msg.to_ascii_lowercase();
            return Err(if lower.contains("not found") {
                IssueError::NotFound(format!("not found in Linear: {msg}"))
            } else if status == StatusCode::BAD_REQUEST || lower.contains("argument validation") {
                IssueError::Invalid(format!("Linear: {msg}"))
            } else {
                IssueError::Failed(format!("Linear: {msg}"))
            });
        }
        if !status.is_success() {
            return Err(IssueError::Failed(format!(
                "Linear answered {status}: {}",
                text.chars().take(300).collect::<String>()
            )));
        }
        Ok(v["data"].clone())
    }

    /// The team's id and name.
    async fn team(&self) -> Result<(String, String), IssueError> {
        let d = self
            .gql(
                "query($key: String!) { teams(filter: { key: { eq: $key } }) { nodes { id name key } } }",
                json!({ "key": self.team }),
            )
            .await?;
        let t = &d["teams"]["nodes"][0];
        match t["id"].as_str() {
            Some(id) => Ok((
                id.to_string(),
                t["name"].as_str().unwrap_or_default().to_string(),
            )),
            None => Err(IssueError::NotFound(format!(
                "no Linear team {} that the API key can see",
                self.team
            ))),
        }
    }

    async fn raw(&self, key: &str) -> Result<Value, IssueError> {
        let q = format!(
            "query($id: String!) {{ issue(id: $id) {{ {} }} }}",
            issue_fields()
        );
        let d = self.gql(&q, json!({ "id": key })).await?;
        if d["issue"].is_null() {
            return Err(IssueError::NotFound(format!("no Linear issue {key}")));
        }
        Ok(d["issue"].clone())
    }

    fn status_of(&self, i: &Value) -> String {
        let ty = i["state"]["type"].as_str().unwrap_or("unstarted");
        if matches!(ty, "completed" | "canceled") {
            return "closed".into();
        }
        let labels = labels_of(i);
        if let Some((s, _)) = LABEL_STATUSES
            .iter()
            .find(|(_, l)| labels.iter().any(|n| n.eq_ignore_ascii_case(l)))
        {
            return s.to_string();
        }
        let name = i["state"]["name"].as_str().unwrap_or_default();
        if let Some((s, _)) = self
            .statuses
            .iter()
            .find(|(_, v)| v.eq_ignore_ascii_case(name))
        {
            return s.clone();
        }
        if ty == "started" {
            "in_progress".into()
        } else {
            "open".into()
        }
    }

    fn reference(&self, i: &Value) -> IssueRef {
        IssueRef {
            id: i["identifier"].as_str().unwrap_or_default().to_string(),
            title: i["title"].as_str().unwrap_or_default().to_string(),
            status: self.status_of(i),
            issue_type: String::new(),
        }
    }

    /// The issues `i` waits for: those with a blocks relation to it.
    fn blockers<'a>(&self, i: &'a Value) -> Vec<&'a Value> {
        nodes(&i["inverseRelations"])
            .filter(|r| r["type"] == "blocks")
            .map(|r| &r["issue"])
            .collect()
    }

    fn to_issue(&self, i: &Value) -> Issue {
        let status = self.status_of(i);
        let closed = status == "closed";
        let blockers = self.blockers(i);
        let open_blockers = blockers
            .iter()
            .filter(|b| !matches!(b["state"]["type"].as_str(), Some("completed" | "canceled")))
            .count();
        let blocked = !closed && (open_blockers > 0 || status == "blocked");
        let labels = labels_of(i);
        Issue {
            id: i["identifier"].as_str().unwrap_or_default().to_string(),
            title: i["title"].as_str().unwrap_or_default().to_string(),
            description: i["description"].as_str().unwrap_or_default().to_string(),
            ready: status == "open" && !blocked,
            blocked,
            priority: priority_of(i["priority"].as_u64().unwrap_or(0)),
            issue_type: type_of(&labels),
            labels: labels.into_iter().filter(|l| !is_quark_label(l)).collect(),
            assignee: i["assignee"]["name"].as_str().map(str::to_string),
            owner: None,
            created_by: i["creator"]["name"].as_str().map(str::to_string),
            created_at: i["createdAt"].as_str().unwrap_or_default().to_string(),
            updated_at: i["updatedAt"].as_str().unwrap_or_default().to_string(),
            closed_at: if closed {
                i["completedAt"]
                    .as_str()
                    .or_else(|| i["canceledAt"].as_str())
                    .map(str::to_string)
            } else {
                None
            },
            external_ref: i["url"].as_str().map(str::to_string),
            blocked_by: blockers
                .iter()
                .filter_map(|b| b["identifier"].as_str().map(str::to_string))
                .collect(),
            status,
        }
    }

    /// The team's label ids by name (lowercased), its own and the
    /// workspace's.
    async fn labels(&self, team_id: &str) -> Result<HashMap<String, String>, IssueError> {
        let d = self
            .gql(
                "query($team: ID!) { issueLabels(first: 250, filter: { or: [{ team: { id: { eq: $team } } }, { team: { null: true } }] }) { nodes { id name } } }",
                json!({ "team": team_id }),
            )
            .await?;
        Ok(nodes(&d["issueLabels"])
            .filter_map(|l| {
                Some((
                    l["name"].as_str()?.to_ascii_lowercase(),
                    l["id"].as_str()?.to_string(),
                ))
            })
            .collect())
    }

    /// Label ids for `names`, creating team labels that don't exist yet.
    async fn label_ids(&self, team_id: &str, names: &[String]) -> Result<Vec<String>, IssueError> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut known = self.labels(team_id).await?;
        let mut out = Vec::new();
        for n in names {
            let id = match known.get(&n.to_ascii_lowercase()) {
                Some(id) => id.clone(),
                None => {
                    let d = self
                        .gql(
                            "mutation($input: IssueLabelCreateInput!) { issueLabelCreate(input: $input) { success issueLabel { id name } } }",
                            json!({ "input": { "name": n, "teamId": team_id } }),
                        )
                        .await?;
                    let id = d["issueLabelCreate"]["issueLabel"]["id"]
                        .as_str()
                        .ok_or_else(|| {
                            IssueError::Failed(format!("Linear did not create the label {n}"))
                        })?
                        .to_string();
                    known.insert(n.to_ascii_lowercase(), id.clone());
                    id
                }
            };
            if !out.contains(&id) {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// The team's workflow state for Quark's `status`.
    async fn state_for(&self, team_id: &str, status: &str) -> Result<String, IssueError> {
        let d = self
            .gql(
                "query($team: ID!) { workflowStates(first: 100, filter: { team: { id: { eq: $team } } }) { nodes { id name type position } } }",
                json!({ "team": team_id }),
            )
            .await?;
        let mut states: Vec<&Value> = nodes(&d["workflowStates"]).collect();
        states.sort_by(|a, b| {
            a["position"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&b["position"].as_f64().unwrap_or(0.0))
        });
        let pick = match self.statuses.get(status) {
            Some(name) => states.iter().find(|s| {
                s["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
            }),
            None => {
                let types: &[&str] = match status {
                    "closed" => &["completed"],
                    "in_progress" => &["started"],
                    _ => &["unstarted", "backlog"],
                };
                types
                    .iter()
                    .find_map(|t| states.iter().find(|s| s["type"] == *t))
            }
        };
        pick.and_then(|s| s["id"].as_str().map(str::to_string))
            .ok_or_else(|| {
                IssueError::Invalid(format!(
                    "the Linear team {} has no state for {status}; name it in the Project's issue tracking",
                    self.team
                ))
            })
    }

    async fn update_raw(&self, id: &str, input: Value) -> Result<(), IssueError> {
        self.gql(
            "mutation($id: String!, $input: IssueUpdateInput!) { issueUpdate(id: $id, input: $input) { success } }",
            json!({ "id": id, "input": input }),
        )
        .await?;
        Ok(())
    }

    async fn comment(&self, issue_id: &str, body: &str) -> Result<(), IssueError> {
        self.gql(
            "mutation($input: CommentCreateInput!) { commentCreate(input: $input) { success } }",
            json!({ "input": { "issueId": issue_id, "body": body } }),
        )
        .await?;
        Ok(())
    }

    async fn relate(&self, issue: &str, related: &str, kind: &str) -> Result<(), IssueError> {
        self.gql(
            "mutation($input: IssueRelationCreateInput!) { issueRelationCreate(input: $input) { success } }",
            json!({ "input": { "issueId": issue, "relatedIssueId": related, "type": kind } }),
        )
        .await?;
        Ok(())
    }

    /// Whether the key works and sees the team.
    pub async fn check(&self) -> Result<String, IssueError> {
        let d = self.gql("query { viewer { name } }", json!({})).await?;
        let who = d["viewer"]["name"]
            .as_str()
            .unwrap_or("the key's owner")
            .to_string();
        let (_, name) = self.team().await?;
        Ok(format!(
            "Quark can read and write the issues in {name} ({}) as {who}.",
            self.team
        ))
    }
}

fn nodes(v: &Value) -> impl Iterator<Item = &Value> {
    v["nodes"].as_array().into_iter().flatten()
}

fn labels_of(i: &Value) -> Vec<String> {
    nodes(&i["labels"])
        .filter_map(|l| l["name"].as_str().map(str::to_string))
        .collect()
}

fn is_quark_label(n: &str) -> bool {
    n.to_ascii_lowercase().starts_with(STATUS_PREFIX)
        || TYPES.iter().any(|(_, l)| n.eq_ignore_ascii_case(l))
}

fn type_of(labels: &[String]) -> String {
    TYPES
        .iter()
        .find(|(_, l)| labels.iter().any(|n| n.eq_ignore_ascii_case(l)))
        .map_or("task", |(t, _)| t)
        .to_string()
}

/// Linear's priority (0 none, 1 urgent … 4 low) as Quark's P0…P4.
fn priority_of(p: u64) -> u8 {
    match p {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        _ => 4,
    }
}

/// Quark's P0…P4 as Linear's priority.
fn linear_priority(p: u8) -> u8 {
    match p {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 4,
        _ => 0,
    }
}

/// The labels a new or changed issue carries: its own, its type's and its
/// status label.
fn wanted_labels(current: &[String], patch: &IssuePatch, issue_type: Option<&str>) -> Vec<String> {
    let mut set: BTreeSet<String> = current.iter().cloned().collect();
    for l in &patch.remove_labels {
        set.retain(|x| !x.eq_ignore_ascii_case(l.trim()));
    }
    for l in &patch.add_labels {
        set.insert(l.trim().to_string());
    }
    if let Some(t) = issue_type {
        if let Some((_, l)) = TYPES.iter().find(|(k, _)| *k == t) {
            set.insert(l.to_string());
        }
    }
    if patch.status.is_some() || patch.close.is_some() {
        set.retain(|x| !x.to_ascii_lowercase().starts_with(STATUS_PREFIX));
    }
    if let Some(s) = &patch.status {
        if let Some((_, l)) = LABEL_STATUSES.iter().find(|(k, _)| k == s) {
            set.insert(l.to_string());
        }
    }
    set.into_iter().filter(|l| !l.is_empty()).collect()
}

#[async_trait]
impl IssueProvider for LinearIssues {
    fn forget(&self) {
        self.forget_listing();
    }

    fn kind(&self) -> IssueProviderKind {
        IssueProviderKind::Linear
    }

    async fn list(&self) -> Result<Vec<Issue>, IssueError> {
        if let Some((at, issues)) = LISTED.lock().unwrap().get(&self.listing_key()) {
            if at.elapsed() < LIST_TTL {
                return Ok(issues.clone());
            }
        }
        let since = (time::OffsetDateTime::now_utc() - time::Duration::days(CLOSED_DAYS))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        let q = format!(
            "query($team: String!, $since: DateTimeOrDuration!, $after: String) {{ issues(first: 100, after: $after, filter: {{ team: {{ key: {{ eq: $team }} }}, or: [{{ state: {{ type: {{ nin: [\"completed\", \"canceled\"] }} }} }}, {{ completedAt: {{ gt: $since }} }}, {{ canceledAt: {{ gt: $since }} }}] }}) {{ nodes {{ {} }} pageInfo {{ hasNextPage endCursor }} }} }}",
            issue_fields()
        );
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let d = self
                .gql(
                    &q,
                    json!({ "team": self.team, "since": since, "after": after }),
                )
                .await?;
            out.extend(nodes(&d["issues"]).map(|i| self.to_issue(i)));
            if d["issues"]["pageInfo"]["hasNextPage"] != json!(true) {
                break;
            }
            after = d["issues"]["pageInfo"]["endCursor"]
                .as_str()
                .map(str::to_string);
        }
        out.sort_by(|a, b| {
            (a.status == "closed")
                .cmp(&(b.status == "closed"))
                .then(a.priority.cmp(&b.priority))
                .then(b.updated_at.cmp(&a.updated_at))
        });
        LISTED
            .lock()
            .unwrap()
            .insert(self.listing_key(), (Instant::now(), out.clone()));
        Ok(out)
    }

    async fn get(&self, id: &str) -> Result<IssueDetail, IssueError> {
        let key = self.key(id)?;
        let q = format!(
            "query($id: String!) {{ issue(id: $id) {{ {} children {{ nodes {{ {REF} }} }} comments {{ nodes {{ body createdAt user {{ name }} }} }} }} }}",
            issue_fields()
        );
        let d = self.gql(&q, json!({ "id": key })).await?;
        let i = &d["issue"];
        if i.is_null() {
            return Err(IssueError::NotFound(format!("no Linear issue {key}")));
        }
        let mut related = Vec::new();
        if i["parent"].is_object() {
            related.push(RelatedIssue {
                issue: self.reference(&i["parent"]),
                kind: "parent".into(),
            });
        }
        for c in nodes(&i["children"]) {
            related.push(RelatedIssue {
                issue: self.reference(c),
                kind: "child".into(),
            });
        }
        let mut blocks_issues = Vec::new();
        for r in nodes(&i["relations"]) {
            match r["type"].as_str() {
                Some("blocks") => blocks_issues.push(self.reference(&r["relatedIssue"])),
                Some(kind) => related.push(RelatedIssue {
                    issue: self.reference(&r["relatedIssue"]),
                    kind: kind.to_string(),
                }),
                None => {}
            }
        }
        for r in nodes(&i["inverseRelations"]).filter(|r| r["type"] != "blocks") {
            related.push(RelatedIssue {
                issue: self.reference(&r["issue"]),
                kind: r["type"].as_str().unwrap_or("related").to_string(),
            });
        }
        let mut comments: Vec<IssueComment> = nodes(&i["comments"])
            .map(|c| IssueComment {
                author: c["user"]["name"].as_str().unwrap_or_default().to_string(),
                text: c["body"].as_str().unwrap_or_default().to_string(),
                created_at: c["createdAt"].as_str().unwrap_or_default().to_string(),
            })
            .collect();
        comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(IssueDetail {
            issue: self.to_issue(i),
            notes: None,
            design: None,
            acceptance_criteria: None,
            blocked_by_issues: self.blockers(i).iter().map(|b| self.reference(b)).collect(),
            blocks_issues,
            related_issues: related,
            comments,
        })
    }

    async fn status(&self, id: &str) -> Result<String, IssueError> {
        let key = self.key(id)?;
        Ok(self.status_of(&self.raw(&key).await?))
    }

    async fn create(
        &self,
        drafts: &[DraftIssue],
        by: &Authorship,
    ) -> Result<BTreeMap<String, String>, IssueError> {
        let (team_id, _) = self.team().await?;
        // Linear identifier and UUID of each new issue, by draft key.
        let mut made: BTreeMap<String, (String, String)> = BTreeMap::new();
        for d in drafts {
            let labels = wanted_labels(&d.labels, &IssuePatch::default(), Some(&d.issue_type));
            let label_ids = self.label_ids(&team_id, &labels).await?;
            let mut input = json!({
                "teamId": team_id,
                "title": d.title.trim(),
                "description": by.sign(&d.description),
                "labelIds": label_ids,
            });
            input["priority"] = json!(linear_priority(d.priority));
            let r = self
                .gql(
                    "mutation($input: IssueCreateInput!) { issueCreate(input: $input) { success issue { id identifier } } }",
                    json!({ "input": input }),
                )
                .await?;
            let i = &r["issueCreate"]["issue"];
            match (i["identifier"].as_str(), i["id"].as_str()) {
                (Some(k), Some(u)) => {
                    made.insert(d.key.clone(), (k.to_string(), u.to_string()));
                }
                _ => {
                    return Err(IssueError::Failed(
                        "Linear gave no id for the new issue".into(),
                    ))
                }
            }
        }
        for d in drafts {
            let (_, me) = &made[&d.key];
            let mut blockers = BTreeSet::new();
            for b in &d.blocked_by {
                blockers.insert(match made.get(b) {
                    Some((_, u)) => u.clone(),
                    None => {
                        let key = self.key(b)?;
                        self.raw(&key).await?["id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string()
                    }
                });
            }
            for b in blockers {
                self.relate(&b, me, "blocks").await?;
            }
        }
        self.forget_listing();
        Ok(made.into_iter().map(|(k, (id, _))| (k, id)).collect())
    }

    async fn update(
        &self,
        id: &str,
        patch: &IssuePatch,
        by: &Authorship,
    ) -> Result<(), IssueError> {
        let key = self.key(id)?;
        let i = self.raw(&key).await?;
        let uuid = i["id"].as_str().unwrap_or_default().to_string();
        let mut input = serde_json::Map::new();
        if let Some(t) = &patch.title {
            input.insert("title".into(), json!(t.trim()));
        }
        if let Some(d) = &patch.description {
            input.insert("description".into(), json!(d));
        }
        if let Some(p) = patch.priority {
            input.insert("priority".into(), json!(linear_priority(p)));
        }
        let current = labels_of(&i);
        let labels = wanted_labels(&current, patch, None);
        let mut sorted = current.clone();
        sorted.sort();
        let team_id = if labels != sorted || patch.status.is_some() || patch.close.is_some() {
            Some(self.team().await?.0)
        } else {
            None
        };
        if labels != sorted {
            let ids = self
                .label_ids(team_id.as_deref().unwrap_or_default(), &labels)
                .await?;
            input.insert("labelIds".into(), json!(ids));
        }
        let closed_now = matches!(i["state"]["type"].as_str(), Some("completed" | "canceled"));
        let target = match patch.status.as_deref() {
            Some("in_progress") => Some("in_progress"),
            Some("blocked" | "deferred") if closed_now => Some("open"),
            Some("blocked" | "deferred") => None,
            Some(_) => Some("open"),
            None => None,
        };
        if let (Some(t), Some(team)) = (target, &team_id) {
            if self.status_of(&i) != t || closed_now {
                input.insert("stateId".into(), json!(self.state_for(team, t).await?));
            }
        }
        if !input.is_empty() {
            self.update_raw(&uuid, Value::Object(input)).await?;
        }
        if let Some(c) = &patch.comment {
            self.comment(&uuid, &by.sign(c)).await?;
        }
        if let (Some(reason), Some(team)) = (&patch.close, &team_id) {
            self.comment(&uuid, &by.sign(&format!("Closed: {}", reason.trim())))
                .await?;
            let state = self.state_for(team, "closed").await?;
            self.update_raw(&uuid, json!({ "stateId": state })).await?;
        }
        self.forget_listing();
        Ok(())
    }

    async fn link(&self, id: &str, kind: IssueLinkKind, to: &str) -> Result<(), IssueError> {
        let key = self.key(id)?;
        let other = self.key(to)?;
        if key == other {
            return Err(IssueError::Invalid("an issue cannot link to itself".into()));
        }
        let me = self.raw(&key).await?;
        let them = self.raw(&other).await?;
        let (me, them) = (
            me["id"].as_str().unwrap_or_default().to_string(),
            them["id"].as_str().unwrap_or_default().to_string(),
        );
        match kind {
            IssueLinkKind::BlockedBy => self.relate(&them, &me, "blocks").await?,
            IssueLinkKind::Related => self.relate(&me, &them, "related").await?,
            IssueLinkKind::Parent => self.update_raw(&me, json!({ "parentId": them })).await?,
        }
        self.forget_listing();
        Ok(())
    }

    async fn unlink(&self, id: &str, to: &str) -> Result<(), IssueError> {
        let key = self.key(id)?;
        let other = self.key(to)?;
        let i = self.raw(&key).await?;
        let relation = nodes(&i["relations"])
            .find(|r| r["relatedIssue"]["identifier"].as_str() == Some(other.as_str()))
            .or_else(|| {
                nodes(&i["inverseRelations"])
                    .find(|r| r["issue"]["identifier"].as_str() == Some(other.as_str()))
            });
        if let Some(r) = relation {
            self.gql(
                "mutation($id: String!) { issueRelationDelete(id: $id) { success } }",
                json!({ "id": r["id"] }),
            )
            .await?;
        } else if i["parent"]["identifier"].as_str() == Some(other.as_str()) {
            let uuid = i["id"].as_str().unwrap_or_default().to_string();
            self.update_raw(&uuid, json!({ "parentId": null })).await?;
        } else {
            return Err(IssueError::NotFound(format!(
                "{key} is not linked to {other}"
            )));
        }
        self.forget_listing();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
