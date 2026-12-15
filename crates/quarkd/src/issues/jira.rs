//! Jira Cloud as a Project's issue tracker: one Jira project's issues are
//! the Project's issues, read and written through Jira's REST API v3.
//!
//! - Ids are Jira keys (`QRK-12`), as people write them.
//! - Status follows the issue's status category: To Do is `open`, In
//!   Progress is `in_progress`, Done is `closed`. Moving an issue picks a
//!   workflow transition into that category, or into the status the
//!   Project's mapping names. Quark's `blocked` and `deferred` have no
//!   category, so they are `blocked` and `deferred` labels.
//! - Priority is Jira's default scheme: Highest, High, Medium, Low, Lowest
//!   for P0…P4. Type: Bug, Story (feature), Epic, Task.
//! - "Waits for" is a Blocks link; a parent is the issue's parent; related
//!   is a Relates link.
//! - Bodies are Atlassian Document Format; Quark writes plain paragraphs
//!   and reads text back.
//! - Writes go as the account the API token belongs to (the accountable
//!   person). An agent's text ends with the co-author footer, and issues it
//!   creates carry a `quark.authorship` entity property naming both.
//!
//! The token is the Project's Jira token (Keychain), else `JIRA_API_TOKEN`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_systems::{
    DraftIssue, Issue, IssueComment, IssueDetail, IssueLinkKind, IssuePatch, IssueProviderKind,
    IssueRef, JiraTracker, RelatedIssue,
};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};

use super::github::TokenSource;
use super::{Authorship, IssueError, IssueProvider};

const LIST_TTL: Duration = Duration::from_secs(30);
/// Done issues listed: those resolved in the last this many days.
const CLOSED_DAYS: i64 = 30;
const MAX_PAGES: u32 = 10;
const TIMEOUT: Duration = Duration::from_secs(30);
const FIELDS: &str = "summary,status,priority,issuetype,labels,assignee,creator,reporter,created,updated,resolutiondate,issuelinks,description,parent";

/// Jira's default priority names, P0 first.
const PRIORITIES: [&str; 5] = ["Highest", "High", "Medium", "Low", "Lowest"];
const BLOCKS: &str = "Blocks";
const RELATES: &str = "Relates";
/// The entity property naming who wrote an issue.
pub const AUTHORSHIP_PROPERTY: &str = "quark.authorship";

type Listings = HashMap<String, (Instant, Vec<Issue>)>;
static LISTED: LazyLock<Mutex<Listings>> = LazyLock::new(Default::default);

/// A Jira site's host from its URL (`https://acme.atlassian.net/`), lowercased.
pub fn host_of(site: &str) -> Option<String> {
    let s = site.trim().to_ascii_lowercase();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(&s);
    let host = s.split(['/', '?', '#']).next().unwrap_or_default();
    (!host.is_empty()).then(|| host.to_string())
}

pub struct JiraIssues {
    site: String,
    project: String,
    email: String,
    statuses: BTreeMap<String, String>,
    tokens: Arc<dyn TokenSource>,
    http: reqwest::Client,
}

impl JiraIssues {
    pub fn new(t: &JiraTracker, tokens: Arc<dyn TokenSource>) -> Self {
        Self {
            site: t.site.trim().trim_end_matches('/').to_string(),
            project: t.project.trim().to_ascii_uppercase(),
            email: t.email.trim().to_string(),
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
        format!("{} {}", self.site, self.project)
    }

    fn forget_listing(&self) {
        LISTED.lock().unwrap().remove(&self.listing_key());
    }

    /// The key an id names in this project: `QRK-12`, `qrk-12` or `12`.
    fn key(&self, id: &str) -> Result<String, IssueError> {
        let id = id.trim();
        let n = match id.rsplit_once('-') {
            Some((p, n)) if p.eq_ignore_ascii_case(&self.project) => n,
            Some(_) => {
                return Err(IssueError::NotFound(format!(
                    "{id} is not an issue in the Jira project {}",
                    self.project
                )))
            }
            None => id,
        };
        match n.parse::<u64>() {
            Ok(n) if n > 0 => Ok(format!("{}-{n}", self.project)),
            _ => Err(IssueError::Invalid(format!(
                "{id:?} is not a Jira issue key, as {}-12",
                self.project
            ))),
        }
    }

    fn browse(&self, key: &str) -> String {
        format!("{}/browse/{key}", self.site)
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, IssueError> {
        let token = self.tokens.token().await.ok_or_else(|| {
            IssueError::Unavailable(
                "no Jira token: add the Project's Jira API token in its Settings, or set JIRA_API_TOKEN".into(),
            )
        })?;
        let url = format!("{}{path}", self.site);
        let mut req = self
            .http
            .request(method, &url)
            .basic_auth(&self.email, Some(token))
            .header("Accept", "application/json");
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req
            .send()
            .await
            .map_err(|e| IssueError::Unavailable(format!("Jira could not be reached: {e}")))?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if status.is_success() {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text)
                .map_err(|e| IssueError::Failed(format!("Jira answered unreadably: {e}")));
        }
        let message = error_message(&text);
        Err(match status {
            StatusCode::UNAUTHORIZED => IssueError::Unavailable(format!(
                "Jira refused the token for {}: {message}",
                self.email
            )),
            StatusCode::FORBIDDEN => IssueError::Unavailable(format!(
                "{} may not do that in {}: {message}",
                self.email, self.project
            )),
            StatusCode::NOT_FOUND => IssueError::NotFound(format!("not found in Jira: {message}")),
            StatusCode::BAD_REQUEST => IssueError::Invalid(format!("Jira: {message}")),
            _ => IssueError::Failed(format!("Jira answered {status}: {message}")),
        })
    }

    async fn raw(&self, key: &str, fields: &str) -> Result<Value, IssueError> {
        self.call(
            Method::GET,
            &format!("/rest/api/3/issue/{key}?fields={fields}"),
            None,
        )
        .await
    }

    /// Every issue `jql` finds, with Quark's fields.
    async fn search(&self, jql: &str) -> Result<Vec<Value>, IssueError> {
        let mut out = Vec::new();
        let mut next: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut q = vec![
                ("jql", jql.to_string()),
                ("fields", FIELDS.to_string()),
                ("maxResults", "100".to_string()),
            ];
            if let Some(t) = &next {
                q.push(("nextPageToken", t.clone()));
            }
            let query: String = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(&q)
                .finish();
            let v = self
                .call(
                    Method::GET,
                    &format!("/rest/api/3/search/jql?{query}"),
                    None,
                )
                .await?;
            out.extend(v["issues"].as_array().cloned().unwrap_or_default());
            next = v["nextPageToken"].as_str().map(str::to_string);
            if next.is_none() || v["isLast"] == json!(true) {
                break;
            }
        }
        Ok(out)
    }

    /// Quark's status for an issue's fields.
    fn status_of(&self, f: &Value) -> String {
        let category = f["status"]["statusCategory"]["key"]
            .as_str()
            .unwrap_or("new");
        if category == "done" {
            return "closed".into();
        }
        let labels = labels_of(f);
        if let Some(s) = labels.iter().find_map(|n| super::labels::held_status(n)) {
            return s.to_string();
        }
        let name = f["status"]["name"].as_str().unwrap_or_default();
        if let Some((s, _)) = self
            .statuses
            .iter()
            .find(|(_, v)| v.eq_ignore_ascii_case(name))
        {
            return s.clone();
        }
        if category == "indeterminate" {
            "in_progress".into()
        } else {
            "open".into()
        }
    }

    fn reference(&self, i: &Value) -> IssueRef {
        let f = &i["fields"];
        IssueRef {
            id: i["key"].as_str().unwrap_or_default().to_string(),
            title: f["summary"].as_str().unwrap_or_default().to_string(),
            status: self.status_of(f),
            issue_type: type_of(f),
        }
    }

    /// The issues `i` waits for (Blocks links where it is the blocked one).
    fn blockers<'a>(&self, i: &'a Value) -> Vec<&'a Value> {
        links(i)
            .filter(|l| l["type"]["name"].as_str() == Some(BLOCKS))
            .filter_map(|l| l.get("inwardIssue"))
            .collect()
    }

    fn to_issue(&self, i: &Value) -> Issue {
        let f = &i["fields"];
        let key = i["key"].as_str().unwrap_or_default().to_string();
        let status = self.status_of(f);
        let closed = status == "closed";
        let blockers = self.blockers(i);
        let open_blockers = blockers
            .iter()
            .filter(|b| b["fields"]["status"]["statusCategory"]["key"] != "done")
            .count();
        let blocked = !closed && (open_blockers > 0 || status == "blocked");
        Issue {
            id: key.clone(),
            title: f["summary"].as_str().unwrap_or_default().to_string(),
            description: text_of(&f["description"]),
            ready: status == "open" && !blocked,
            blocked,
            priority: priority_of(f),
            issue_type: type_of(f),
            labels: labels_of(f)
                .into_iter()
                .filter(|l| super::labels::status_of(l).is_none())
                .collect(),
            assignee: f["assignee"]["displayName"].as_str().map(str::to_string),
            owner: None,
            created_by: f["creator"]["displayName"]
                .as_str()
                .or_else(|| f["reporter"]["displayName"].as_str())
                .map(str::to_string),
            created_at: f["created"].as_str().unwrap_or_default().to_string(),
            updated_at: f["updated"].as_str().unwrap_or_default().to_string(),
            closed_at: if closed {
                f["resolutiondate"].as_str().map(str::to_string)
            } else {
                None
            },
            external_ref: Some(self.browse(&key)),
            blocked_by: blockers
                .iter()
                .filter_map(|b| b["key"].as_str().map(str::to_string))
                .collect(),
            status,
        }
    }

    /// Moves the issue into the Jira status for Quark's `status` (`open`,
    /// `in_progress` or `closed`), when it is not there already.
    async fn transition(&self, key: &str, fields: &Value, status: &str) -> Result<(), IssueError> {
        let category = match status {
            "closed" => "done",
            "in_progress" => "indeterminate",
            _ => "new",
        };
        let named = self.statuses.get(status);
        let now = fields["status"]["name"].as_str().unwrap_or_default();
        let now_category = fields["status"]["statusCategory"]["key"]
            .as_str()
            .unwrap_or_default();
        let there = match named {
            Some(n) => n.eq_ignore_ascii_case(now),
            None => now_category == category,
        };
        if there {
            return Ok(());
        }
        let v = self
            .call(
                Method::GET,
                &format!("/rest/api/3/issue/{key}/transitions"),
                None,
            )
            .await?;
        let all = v["transitions"].as_array().cloned().unwrap_or_default();
        let pick = all.iter().find(|t| match named {
            Some(n) => t["to"]["name"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(n)),
            None => t["to"]["statusCategory"]["key"] == category,
        });
        let Some(t) = pick else {
            let want = named.cloned().unwrap_or_else(|| {
                match category {
                    "done" => "Done",
                    "indeterminate" => "In Progress",
                    _ => "To Do",
                }
                .to_string()
            });
            return Err(IssueError::Invalid(format!(
                "{key}'s workflow has no transition from {now} to a {want} status; name the Jira status for {status} in the Project's issue tracking"
            )));
        };
        self.call(
            Method::POST,
            &format!("/rest/api/3/issue/{key}/transitions"),
            Some(json!({ "transition": { "id": t["id"] } })),
        )
        .await?;
        Ok(())
    }

    async fn comment(&self, key: &str, text: &str) -> Result<(), IssueError> {
        self.call(
            Method::POST,
            &format!("/rest/api/3/issue/{key}/comment"),
            Some(json!({ "body": adf(text) })),
        )
        .await?;
        Ok(())
    }

    async fn add_link(&self, kind: &str, blocked: &str, blocker: &str) -> Result<(), IssueError> {
        // The inward issue is the one doing it ("blocks"); the outward one
        // reads "is blocked by" it.
        self.call(
            Method::POST,
            "/rest/api/3/issueLink",
            Some(json!({
                "type": { "name": kind },
                "inwardIssue": { "key": blocker },
                "outwardIssue": { "key": blocked },
            })),
        )
        .await?;
        Ok(())
    }

    /// Creates one issue, falling back to the project's defaults when it
    /// has no such priority or issue type.
    async fn create_raw(&self, d: &DraftIssue, by: &Authorship) -> Result<String, IssueError> {
        let mut fields = json!({
            "project": { "key": self.project },
            "summary": d.title.trim(),
            "issuetype": { "name": issue_type_name(&d.issue_type) },
            "description": adf(&by.sign(&d.description)),
            "labels": jira_labels(&d.labels),
        });
        if d.priority != 2 {
            fields["priority"] = json!({ "name": PRIORITIES[usize::from(d.priority.min(4))] });
        }
        for _ in 0..3 {
            match self
                .call(
                    Method::POST,
                    "/rest/api/3/issue",
                    Some(json!({ "fields": fields })),
                )
                .await
            {
                Ok(v) => {
                    return v["key"].as_str().map(str::to_string).ok_or_else(|| {
                        IssueError::Failed("Jira gave no key for the new issue".into())
                    })
                }
                Err(IssueError::Invalid(m)) => {
                    let lower = m.to_ascii_lowercase();
                    let obj = fields.as_object_mut().expect("fields is an object");
                    if lower.contains("priority") && obj.remove("priority").is_some() {
                        continue;
                    }
                    if (lower.contains("issuetype") || lower.contains("issue type"))
                        && obj["issuetype"]["name"] != "Task"
                    {
                        obj.insert("issuetype".into(), json!({ "name": "Task" }));
                        continue;
                    }
                    return Err(IssueError::Invalid(m));
                }
                Err(e) => return Err(e),
            }
        }
        Err(IssueError::Invalid(
            "Jira refused the new issue's fields".into(),
        ))
    }

    /// Whether the token works and may change the project's issues.
    pub async fn check(&self) -> Result<String, IssueError> {
        self.call(Method::GET, "/rest/api/3/myself", None).await?;
        let p = self
            .call(
                Method::GET,
                &format!("/rest/api/3/project/{}", self.project),
                None,
            )
            .await
            .map_err(|e| match e {
                IssueError::NotFound(_) => IssueError::NotFound(format!(
                    "no Jira project {} on {} that {} can see",
                    self.project, self.site, self.email
                )),
                e => e,
            })?;
        let perms = self
            .call(
                Method::GET,
                &format!(
                    "/rest/api/3/mypermissions?projectKey={}&permissions=CREATE_ISSUES,EDIT_ISSUES,TRANSITION_ISSUES,LINK_ISSUES,ADD_COMMENTS",
                    self.project
                ),
                None,
            )
            .await?;
        let missing: Vec<&str> = [
            "CREATE_ISSUES",
            "EDIT_ISSUES",
            "TRANSITION_ISSUES",
            "LINK_ISSUES",
            "ADD_COMMENTS",
        ]
        .into_iter()
        .filter(|k| perms["permissions"][k]["havePermission"] != json!(true))
        .collect();
        if !missing.is_empty() {
            return Err(IssueError::Unavailable(format!(
                "{} can see {} but lacks {} there",
                self.email,
                self.project,
                missing.join(", ").to_lowercase().replace('_', " ")
            )));
        }
        let name = p["name"].as_str().unwrap_or(&self.project);
        Ok(format!(
            "Quark can read and write the issues in {name} ({}) as {}.",
            self.project, self.email
        ))
    }
}

/// Jira's error text: `errorMessages` and field `errors`.
fn error_message(text: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return text.chars().take(300).collect();
    };
    let mut parts: Vec<String> = v["errorMessages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.as_str().map(str::to_string))
        .collect();
    if let Some(o) = v["errors"].as_object() {
        for (k, m) in o {
            parts.push(format!("{k}: {}", m.as_str().unwrap_or_default()));
        }
    }
    if parts.is_empty() {
        v["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| text.chars().take(300).collect())
    } else {
        parts.join("; ")
    }
}

fn links(i: &Value) -> impl Iterator<Item = &Value> {
    i["fields"]["issuelinks"].as_array().into_iter().flatten()
}

fn labels_of(f: &Value) -> Vec<String> {
    f["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(str::to_string))
        .collect()
}

fn priority_of(f: &Value) -> u8 {
    let name = f["priority"]["name"].as_str().unwrap_or_default();
    PRIORITIES
        .iter()
        .position(|p| p.eq_ignore_ascii_case(name))
        .map(|p| p as u8)
        .or_else(|| {
            name.strip_prefix(['P', 'p'])
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|n| *n <= 4)
        })
        .unwrap_or(2)
}

fn type_of(f: &Value) -> String {
    let name = f["issuetype"]["name"]
        .as_str()
        .unwrap_or("task")
        .to_ascii_lowercase();
    match name.as_str() {
        "story" => "feature".into(),
        "sub-task" | "subtask" => "task".into(),
        _ => name,
    }
}

fn issue_type_name(t: &str) -> &'static str {
    match t {
        "bug" => "Bug",
        "feature" => "Story",
        "epic" => "Epic",
        _ => "Task",
    }
}

/// Jira labels have no spaces.
fn jira_labels(labels: &[String]) -> Vec<String> {
    labels
        .iter()
        .map(|l| l.trim().replace(char::is_whitespace, "-"))
        .filter(|l| !l.is_empty())
        .collect()
}

/// The issue's labels after the patch, with its status label.
fn patched_labels(current: &[String], patch: &IssuePatch) -> Vec<String> {
    let mut set: BTreeSet<String> = current.iter().cloned().collect();
    for l in &patch.remove_labels {
        set.retain(|x| !x.eq_ignore_ascii_case(l.trim()));
    }
    for l in jira_labels(&patch.add_labels) {
        set.insert(l);
    }
    if patch.status.is_some() || patch.close.is_some() {
        set.retain(|x| super::labels::status_of(x).is_none());
    }
    if let Some(s) = &patch.status {
        if let Some(l) = super::labels::held_status_label(s) {
            set.insert(l.to_string());
        }
    }
    set.into_iter().collect()
}

/// Plain text as an Atlassian document: a paragraph per blank-line block,
/// line breaks kept.
pub fn adf(text: &str) -> Value {
    let content: Vec<Value> = text
        .replace("\r\n", "\n")
        .split("\n\n")
        .map(|p| p.trim_matches('\n'))
        .filter(|p| !p.trim().is_empty())
        .map(|p| {
            let mut nodes = Vec::new();
            for (i, line) in p.split('\n').enumerate() {
                if i > 0 {
                    nodes.push(json!({ "type": "hardBreak" }));
                }
                if !line.is_empty() {
                    nodes.push(json!({ "type": "text", "text": line }));
                }
            }
            json!({ "type": "paragraph", "content": nodes })
        })
        .collect();
    json!({ "type": "doc", "version": 1, "content": content })
}

/// An Atlassian document's text: blocks separated by blank lines, list
/// items as `- ` lines.
pub fn text_of(doc: &Value) -> String {
    fn inline(v: &Value, out: &mut String) {
        match v["type"].as_str() {
            Some("text") => out.push_str(v["text"].as_str().unwrap_or_default()),
            Some("hardBreak") => out.push('\n'),
            Some("mention") | Some("emoji") => {
                out.push_str(v["attrs"]["text"].as_str().unwrap_or_default())
            }
            Some("inlineCard") => out.push_str(v["attrs"]["url"].as_str().unwrap_or_default()),
            _ => {
                for c in v["content"].as_array().into_iter().flatten() {
                    inline(c, out);
                }
            }
        }
    }
    fn blocks(v: &Value, prefix: &str, out: &mut Vec<String>) {
        for b in v["content"].as_array().into_iter().flatten() {
            match b["type"].as_str() {
                Some("bulletList") | Some("orderedList") => {
                    for item in b["content"].as_array().into_iter().flatten() {
                        let mut inner = Vec::new();
                        blocks(item, "", &mut inner);
                        out.push(format!("{prefix}- {}", inner.join("\n")));
                    }
                }
                Some("blockquote") => {
                    let mut inner = Vec::new();
                    blocks(b, "", &mut inner);
                    out.push(format!("> {}", inner.join("\n> ")));
                }
                Some("codeBlock") => {
                    let mut s = String::new();
                    inline(b, &mut s);
                    out.push(format!("```\n{s}\n```"));
                }
                Some("rule") => out.push("---".into()),
                _ => {
                    let mut s = String::new();
                    inline(b, &mut s);
                    if !s.is_empty() {
                        out.push(format!("{prefix}{s}"));
                    }
                }
            }
        }
    }
    if let Some(s) = doc.as_str() {
        return s.to_string();
    }
    let mut out = Vec::new();
    blocks(doc, "", &mut out);
    out.join("\n\n")
}

#[async_trait]
impl IssueProvider for JiraIssues {
    fn forget(&self) {
        self.forget_listing();
    }

    fn kind(&self) -> IssueProviderKind {
        IssueProviderKind::Jira
    }

    async fn list(&self) -> Result<Vec<Issue>, IssueError> {
        if let Some((at, issues)) = LISTED.lock().unwrap().get(&self.listing_key()) {
            if at.elapsed() < LIST_TTL {
                return Ok(issues.clone());
            }
        }
        let jql = format!(
            "project = \"{}\" AND (statusCategory != Done OR resolutiondate >= -{CLOSED_DAYS}d) ORDER BY updated DESC",
            self.project
        );
        let mut out: Vec<Issue> = self
            .search(&jql)
            .await?
            .iter()
            .map(|i| self.to_issue(i))
            .collect();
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
        let i = self.raw(&key, &format!("{FIELDS},comment")).await?;
        let f = &i["fields"];
        let mut related = Vec::new();
        if f["parent"].is_object() {
            related.push(RelatedIssue {
                issue: self.reference(&f["parent"]),
                kind: "parent".into(),
            });
        }
        let children = self
            .search(&format!("parent = {key} ORDER BY created ASC"))
            .await
            .unwrap_or_default();
        for c in &children {
            related.push(RelatedIssue {
                issue: self.reference(c),
                kind: "child".into(),
            });
        }
        let mut blocks_issues = Vec::new();
        for l in links(&i) {
            let name = l["type"]["name"].as_str().unwrap_or_default();
            let (other, inward) = match (l.get("inwardIssue"), l.get("outwardIssue")) {
                (Some(o), _) => (o, true),
                (_, Some(o)) => (o, false),
                _ => continue,
            };
            if name == BLOCKS {
                if !inward {
                    blocks_issues.push(self.reference(other));
                }
            } else {
                related.push(RelatedIssue {
                    issue: self.reference(other),
                    kind: if name == RELATES {
                        "related".into()
                    } else {
                        name.to_ascii_lowercase()
                    },
                });
            }
        }
        let issue = self.to_issue(&i);
        Ok(IssueDetail {
            notes: None,
            design: None,
            acceptance_criteria: None,
            blocked_by_issues: self
                .blockers(&i)
                .iter()
                .map(|b| self.reference(b))
                .collect(),
            blocks_issues,
            related_issues: related,
            comments: f["comment"]["comments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| IssueComment {
                    author: c["author"]["displayName"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    text: text_of(&c["body"]),
                    created_at: c["created"].as_str().unwrap_or_default().to_string(),
                })
                .collect(),
            issue,
        })
    }

    async fn status(&self, id: &str) -> Result<String, IssueError> {
        let key = self.key(id)?;
        let i = self.raw(&key, "status,labels").await?;
        Ok(self.status_of(&i["fields"]))
    }

    async fn create(
        &self,
        drafts: &[DraftIssue],
        by: &Authorship,
    ) -> Result<BTreeMap<String, String>, IssueError> {
        let mut made: BTreeMap<String, String> = BTreeMap::new();
        for d in drafts {
            let key = self.create_raw(d, by).await?;
            if by.agent.is_some() {
                // Best effort: the footer already names both.
                let _ = self
                    .call(
                        Method::PUT,
                        &format!("/rest/api/3/issue/{key}/properties/{AUTHORSHIP_PROPERTY}"),
                        Some(json!({ "agent": by.agent, "human": by.human })),
                    )
                    .await;
            }
            made.insert(d.key.clone(), key);
        }
        for d in drafts {
            let key = &made[&d.key];
            let mut blockers = BTreeSet::new();
            for b in &d.blocked_by {
                blockers.insert(match made.get(b) {
                    Some(k) => k.clone(),
                    None => self.key(b)?,
                });
            }
            for b in blockers {
                self.add_link(BLOCKS, key, &b).await?;
            }
        }
        self.forget_listing();
        Ok(made)
    }

    async fn update(
        &self,
        id: &str,
        patch: &IssuePatch,
        by: &Authorship,
    ) -> Result<(), IssueError> {
        let key = self.key(id)?;
        let i = self.raw(&key, "status,labels").await?;
        let current = labels_of(&i["fields"]);
        let labels = patched_labels(&current, patch);
        let mut fields = serde_json::Map::new();
        if let Some(t) = &patch.title {
            fields.insert("summary".into(), json!(t.trim()));
        }
        if let Some(d) = &patch.description {
            fields.insert("description".into(), adf(d));
        }
        if let Some(p) = patch.priority {
            fields.insert(
                "priority".into(),
                json!({ "name": PRIORITIES[usize::from(p.min(4))] }),
            );
        }
        let mut sorted = current.clone();
        sorted.sort();
        if labels != sorted {
            fields.insert("labels".into(), json!(labels));
        }
        if !fields.is_empty() {
            self.call(
                Method::PUT,
                &format!("/rest/api/3/issue/{key}"),
                Some(json!({ "fields": fields })),
            )
            .await?;
        }
        if let Some(s) = &patch.status {
            // Blocked and deferred keep the issue's category, out of Done.
            let target = match s.as_str() {
                "in_progress" => "in_progress",
                "blocked" | "deferred" => {
                    if i["fields"]["status"]["statusCategory"]["key"] == "done" {
                        "open"
                    } else {
                        ""
                    }
                }
                _ => "open",
            };
            if !target.is_empty() {
                self.transition(&key, &i["fields"], target).await?;
            }
        }
        if let Some(c) = &patch.comment {
            self.comment(&key, &by.sign(c)).await?;
        }
        if let Some(reason) = &patch.close {
            self.comment(&key, &by.sign(&format!("Closed: {}", reason.trim())))
                .await?;
            self.transition(&key, &i["fields"], "closed").await?;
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
        match kind {
            IssueLinkKind::BlockedBy => self.add_link(BLOCKS, &key, &other).await?,
            IssueLinkKind::Related => self.add_link(RELATES, &key, &other).await?,
            IssueLinkKind::Parent => {
                self.call(
                    Method::PUT,
                    &format!("/rest/api/3/issue/{key}"),
                    Some(json!({ "fields": { "parent": { "key": other } } })),
                )
                .await?;
            }
        }
        self.forget_listing();
        Ok(())
    }

    async fn unlink(&self, id: &str, to: &str) -> Result<(), IssueError> {
        let key = self.key(id)?;
        let other = self.key(to)?;
        let i = self.raw(&key, "issuelinks,parent").await?;
        let link = links(&i).find(|l| {
            [&l["inwardIssue"]["key"], &l["outwardIssue"]["key"]]
                .iter()
                .any(|k| k.as_str() == Some(other.as_str()))
        });
        if let Some(l) = link {
            let link_id = l["id"].as_str().unwrap_or_default();
            self.call(
                Method::DELETE,
                &format!("/rest/api/3/issueLink/{link_id}"),
                None,
            )
            .await?;
        } else if i["fields"]["parent"]["key"].as_str() == Some(other.as_str()) {
            self.call(
                Method::PUT,
                &format!("/rest/api/3/issue/{key}"),
                Some(json!({ "update": { "parent": [{ "set": { "none": true } }] } })),
            )
            .await?;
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
