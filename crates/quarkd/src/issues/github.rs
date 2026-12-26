//! GitHub Issues as a Project's issue tracker: one repository's issues are
//! the Project's issues, read and written through GitHub's REST API.
//!
//! - Ids are `<repo>#<number>` (`quark#42`), as people write them.
//! - GitHub has open and closed only, so Quark's other statuses are labels:
//!   `in progress`, `blocked`, `deferred`. Priority is a `P0`…`P4` label
//!   (none reads as P2). The type is the issue's GitHub issue type when the
//!   organization has them, else GitHub's `bug` or `enhancement` (feature),
//!   or `epic` or `chore`; a task has no label. See [`super::labels`],
//!   which also reads the forms earlier builds wrote.
//! - "Waits for" is GitHub's issue dependencies (blocked by); a parent is
//!   GitHub's sub-issues. GitHub has no plain "related" link, so relating
//!   two issues comments on the issue.
//! - Writes go as the token's user. An agent's text ends with the
//!   co-author footer ([`Authorship::sign`]), so both the person and the
//!   agent are on the record.
//!
//! The token is the Project's GitHub token (Keychain, quark#350), else
//! `GITHUB_TOKEN`, else `gh auth token`. `QUARK_GITHUB_API` points at
//! another API (GitHub Enterprise, tests).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use quark_systems::{
    DraftIssue, Issue, IssueComment, IssueDetail, IssueLinkKind, IssuePatch, IssueProviderKind,
    IssueRef, IssueRelabelReport, RelabeledIssue, RelatedIssue,
};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};

use super::labels::{
    self, github_type_label, priority_label, priority_of, status_label, status_of, type_of,
};
use super::{Authorship, IssueError, IssueProvider};

/// How long a listed repository's issues are served from memory.
const LIST_TTL: Duration = Duration::from_secs(30);
/// Closed issues listed: those closed in the last this many days.
const CLOSED_DAYS: i64 = 30;
/// Most pages of 100 read per list.
const MAX_PAGES: u32 = 10;
const TIMEOUT: Duration = Duration::from_secs(30);

/// Each repository's last listing, by `owner/repo`.
type Listings = HashMap<String, (Instant, Vec<Issue>)>;
static LISTED: LazyLock<Mutex<Listings>> = LazyLock::new(Default::default);

fn forget_listing(api: &str, repo: &str) {
    LISTED.lock().unwrap().remove(&listing_key(api, repo));
}

fn listing_key(api: &str, repo: &str) -> String {
    format!("{api} {}", repo.to_ascii_lowercase())
}

/// Where the token comes from, so tests can give one.
#[async_trait]
pub trait TokenSource: Send + Sync {
    async fn token(&self) -> Option<String>;
    /// Whether the token is a GitHub App installation's (a Quark Cluster's
    /// core uses its org's). GitHub reports such a token's repository
    /// `permissions` as a person's with read only, whatever the app may do,
    /// so [`GithubIssues::check`] doesn't go by them.
    async fn installation(&self) -> bool {
        false
    }
}

pub struct GithubIssues {
    api: String,
    /// `owner/repo`.
    repository: String,
    tokens: Arc<dyn TokenSource>,
    http: reqwest::Client,
}

/// The API base: `QUARK_GITHUB_API`, else github.com's.
pub fn api_base() -> String {
    std::env::var("QUARK_GITHUB_API")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .unwrap_or_else(|| "https://api.github.com".into())
}

impl GithubIssues {
    pub fn new(api: String, repository: String, tokens: Arc<dyn TokenSource>) -> Self {
        Self {
            api,
            repository,
            tokens,
            http: super::trust::with_extra_roots(reqwest::Client::builder())
                .timeout(TIMEOUT)
                .user_agent("quarkd")
                .build()
                .unwrap_or_default(),
        }
    }

    fn name(&self) -> &str {
        self.repository
            .rsplit_once('/')
            .map_or(&self.repository, |(_, r)| r)
    }

    /// `quark#42` for issue 42.
    fn key(&self, number: u64) -> String {
        format!("{}#{number}", self.name())
    }

    /// The issue number an id names in this repository. `#42` and `42`
    /// are taken too.
    fn number(&self, id: &str) -> Result<u64, IssueError> {
        let id = id.trim();
        let (repo, n) = match id.rsplit_once('#') {
            Some((r, n)) => (r, n),
            None => ("", id),
        };
        let repo_ok = repo.is_empty()
            || repo.eq_ignore_ascii_case(self.name())
            || repo.eq_ignore_ascii_case(&self.repository);
        match n.parse::<u64>() {
            Ok(n) if n > 0 && repo_ok => Ok(n),
            _ => Err(IssueError::NotFound(format!(
                "{id} is not an issue in {}; ids look like {}",
                self.repository,
                self.key(42)
            ))),
        }
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, IssueError> {
        let Some(token) = self.tokens.token().await else {
            let mut why = "no GitHub token: add the Project's GitHub token in its Settings, set GITHUB_TOKEN, or sign in with `gh auth login`".to_string();
            if let Some(help) = quark_gh::Gh::default().locked_out().await {
                why = format!("{why} ({help})");
            }
            return Err(IssueError::Unavailable(why));
        };
        let url = format!("{}{path}", self.api);
        let mut req = self
            .http
            .request(method, &url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req
            .send()
            .await
            .map_err(|e| IssueError::Unavailable(format!("GitHub could not be reached: {e}")))?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if status.is_success() {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text)
                .map_err(|e| IssueError::Failed(format!("GitHub answered unreadably: {e}")));
        }
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| text.chars().take(300).collect());
        Err(match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => IssueError::Unavailable(format!(
                "GitHub refused the token for {}: {message}",
                self.repository
            )),
            StatusCode::NOT_FOUND => {
                IssueError::NotFound(format!("not found on GitHub: {message}"))
            }
            StatusCode::GONE => IssueError::Unavailable(format!(
                "issues are turned off in {}: {message}",
                self.repository
            )),
            StatusCode::UNPROCESSABLE_ENTITY => IssueError::Invalid(format!("GitHub: {message}")),
            _ => IssueError::Failed(format!("GitHub answered {status}: {message}")),
        })
    }

    fn repo_path(&self, rest: &str) -> String {
        format!("/repos/{}{rest}", self.repository)
    }

    async fn raw(&self, number: u64) -> Result<GhIssue, IssueError> {
        let v = self
            .call(
                Method::GET,
                &self.repo_path(&format!("/issues/{number}")),
                None,
            )
            .await?;
        let i: GhIssue = from(v)?;
        if i.pull_request.is_some() {
            return Err(IssueError::NotFound(format!(
                "{} is a pull request, not an issue",
                self.key(number)
            )));
        }
        Ok(i)
    }

    async fn pages(&self, query: &str) -> Result<Vec<GhIssue>, IssueError> {
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let v = self
                .call(
                    Method::GET,
                    &self.repo_path(&format!("/issues?{query}&per_page=100&page={page}")),
                    None,
                )
                .await?;
            let batch: Vec<GhIssue> = from(v)?;
            let n = batch.len();
            out.extend(batch.into_iter().filter(|i| i.pull_request.is_none()));
            if n < 100 {
                break;
            }
        }
        Ok(out)
    }

    async fn deps(&self, number: u64, which: &str) -> Result<Vec<GhIssue>, IssueError> {
        let v = self
            .call(
                Method::GET,
                &self.repo_path(&format!(
                    "/issues/{number}/dependencies/{which}?per_page=100"
                )),
                None,
            )
            .await?;
        from(v)
    }

    fn to_issue(&self, i: &GhIssue, blocked_by: Vec<String>) -> Issue {
        let names: Vec<&str> = i.labels.iter().map(|l| l.name.as_str()).collect();
        let closed = i.state == "closed";
        let status = if closed {
            "closed".to_string()
        } else {
            names
                .iter()
                .find_map(|n| status_of(n))
                .unwrap_or("open")
                .to_string()
        };
        let priority = names.iter().find_map(|n| priority_of(n)).unwrap_or(2);
        let issue_type = i
            .issue_type
            .as_ref()
            .map(|t| t.name.to_lowercase())
            .or_else(|| names.iter().find_map(|n| type_of(n)).map(str::to_string))
            .unwrap_or_else(|| "task".into());
        let labels: Vec<String> = names
            .iter()
            .filter(|n| !labels::is_quark(n))
            .map(|n| n.to_string())
            .collect();
        let open_blockers = i
            .issue_dependencies_summary
            .as_ref()
            .map_or(0, |d| d.blocked_by);
        let blocked = !closed && (open_blockers > 0 || status == "blocked");
        Issue {
            id: self.key(i.number),
            title: i.title.clone(),
            description: i.body.clone().unwrap_or_default(),
            ready: status == "open" && !blocked,
            blocked,
            status,
            priority,
            issue_type,
            labels,
            assignee: i.assignees.first().map(|a| a.login.clone()),
            owner: None,
            created_by: i.user.as_ref().map(|u| u.login.clone()),
            created_at: i.created_at.clone(),
            updated_at: i.updated_at.clone(),
            closed_at: i.closed_at.clone(),
            external_ref: Some(i.html_url.clone()),
            blocked_by,
        }
    }

    fn reference(&self, i: &GhIssue) -> IssueRef {
        IssueRef {
            id: self.key(i.number),
            title: i.title.clone(),
            status: if i.state == "closed" {
                "closed".into()
            } else {
                "open".into()
            },
            issue_type: "task".into(),
        }
    }

    /// Labels for a new issue: its own, its type's and its priority's.
    fn new_labels(d: &DraftIssue) -> Vec<String> {
        let mut out: Vec<String> = d.labels.iter().map(|l| l.trim().to_string()).collect();
        if let Some(l) = github_type_label(&d.issue_type) {
            out.push(l.to_string());
        }
        if let Some(l) = priority_label(d.priority) {
            out.push(l);
        }
        out.sort();
        out.dedup();
        out
    }

    async fn add_blocker(&self, number: u64, blocker: u64) -> Result<(), IssueError> {
        let b = self.raw(blocker).await?;
        self.call(
            Method::POST,
            &self.repo_path(&format!("/issues/{number}/dependencies/blocked_by")),
            Some(json!({ "issue_id": b.id })),
        )
        .await?;
        Ok(())
    }

    /// Puts every issue's labels, open and closed, in Quark's current
    /// scheme ([`labels::github_relabel`]): GitHub's `bug` and
    /// `enhancement`, single-name status labels, `P0`…`P4`. Then deletes
    /// old-form labels (`type::feature`, `status:in-progress`, `task`…)
    /// from the repository, as no issue uses them any more.
    pub async fn relabel(&self, dry_run: bool) -> Result<IssueRelabelReport, IssueError> {
        let mut report = IssueRelabelReport {
            dry_run,
            issues: Vec::new(),
            labels_removed: Vec::new(),
        };
        let all = self.pages("state=all").await?;
        for i in &all {
            let from: Vec<String> = i.labels.iter().map(|l| l.name.clone()).collect();
            let Some(to) = labels::github_relabel(&from) else {
                continue;
            };
            if !dry_run {
                self.call(
                    Method::PATCH,
                    &self.repo_path(&format!("/issues/{}", i.number)),
                    Some(json!({ "labels": to })),
                )
                .await?;
            }
            report.issues.push(RelabeledIssue {
                id: self.key(i.number),
                title: i.title.clone(),
                from,
                to,
            });
        }
        let mut repo_labels: Vec<GhLabel> = Vec::new();
        for page in 1..=MAX_PAGES {
            let v = self
                .call(
                    Method::GET,
                    &self.repo_path(&format!("/labels?per_page=100&page={page}")),
                    None,
                )
                .await?;
            let batch: Vec<GhLabel> = from(v)?;
            let n = batch.len();
            repo_labels.extend(batch);
            if n < 100 {
                break;
            }
        }
        for l in repo_labels
            .iter()
            .filter(|l| labels::github_retired(&l.name))
        {
            if !dry_run {
                match self
                    .call(
                        Method::DELETE,
                        &self.repo_path(&format!("/labels/{}", path_segment(&l.name))),
                        None,
                    )
                    .await
                {
                    Ok(_) | Err(IssueError::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            report.labels_removed.push(l.name.clone());
        }
        if !dry_run {
            self.forget();
        }
        Ok(report)
    }

    /// The repository can be reached with the token and has issues on.
    pub async fn check(&self) -> Result<String, IssueError> {
        let v = self.call(Method::GET, &self.repo_path(""), None).await?;
        if v["has_issues"] == json!(false) {
            return Err(IssueError::Unavailable(format!(
                "issues are turned off in {}; turn them on in its GitHub settings",
                self.repository
            )));
        }
        let p = &v["permissions"];
        let can_write = [&p["triage"], &p["push"], &p["maintain"], &p["admin"]]
            .iter()
            .any(|x| **x == json!(true));
        if p.is_object() && !can_write && !self.tokens.installation().await {
            return Err(IssueError::Unavailable(format!(
                "the token can read {} but not change its issues; it needs triage or write access",
                self.repository
            )));
        }
        Ok(format!(
            "Quark can read and write the issues in {}.",
            self.repository
        ))
    }
}

/// The issue's labels after the patch: its own adds and removes, and the
/// status and priority labels it sets.
pub fn patched_labels(current: &[String], patch: &IssuePatch) -> Vec<String> {
    let mut set: BTreeSet<String> = current.iter().cloned().collect();
    for l in &patch.remove_labels {
        set.retain(|x| !x.eq_ignore_ascii_case(l.trim()));
    }
    for l in &patch.add_labels {
        set.insert(l.trim().to_string());
    }
    if let Some(s) = &patch.status {
        set.retain(|x| status_of(x).is_none());
        if let Some(l) = status_label(s) {
            set.insert(l.to_string());
        }
    }
    if patch.close.is_some() {
        set.retain(|x| status_of(x).is_none());
    }
    if let Some(p) = patch.priority {
        set.retain(|x| priority_of(x).is_none());
        if let Some(l) = priority_label(p) {
            set.insert(l);
        }
    }
    set.into_iter().collect()
}

/// `s` as one URL path segment.
fn path_segment(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn from<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, IssueError> {
    serde_json::from_value(v)
        .map_err(|e| IssueError::Failed(format!("GitHub answered unreadably: {e}")))
}

#[derive(Debug, Clone, Deserialize)]
struct GhUser {
    login: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GhLabel {
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GhType {
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GhDeps {
    #[serde(default)]
    blocked_by: u64,
    #[serde(default)]
    total_blocked_by: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct GhIssue {
    id: u64,
    number: u64,
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    labels: Vec<GhLabel>,
    #[serde(default)]
    assignees: Vec<GhUser>,
    #[serde(default)]
    user: Option<GhUser>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    closed_at: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    pull_request: Option<Value>,
    #[serde(default, rename = "type")]
    issue_type: Option<GhType>,
    #[serde(default)]
    issue_dependencies_summary: Option<GhDeps>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhComment {
    #[serde(default)]
    user: Option<GhUser>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    created_at: String,
}

#[async_trait]
impl IssueProvider for GithubIssues {
    fn forget(&self) {
        forget_listing(&self.api, &self.repository);
    }

    fn kind(&self) -> IssueProviderKind {
        IssueProviderKind::Github
    }

    async fn list(&self) -> Result<Vec<Issue>, IssueError> {
        let cache_key = listing_key(&self.api, &self.repository);
        if let Some((at, issues)) = LISTED.lock().unwrap().get(&cache_key) {
            if at.elapsed() < LIST_TTL {
                return Ok(issues.clone());
            }
        }
        let since = (time::OffsetDateTime::now_utc() - time::Duration::days(CLOSED_DAYS))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();
        let mut raw = self.pages("state=open&sort=updated").await?;
        raw.extend(
            self.pages(&format!("state=closed&sort=updated&since={since}"))
                .await?,
        );
        let mut out = Vec::with_capacity(raw.len());
        for i in &raw {
            let waits = i
                .issue_dependencies_summary
                .as_ref()
                .is_some_and(|d| d.total_blocked_by > 0);
            let blocked_by = if waits {
                self.deps(i.number, "blocked_by")
                    .await
                    .map(|b| b.iter().map(|b| self.key(b.number)).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            out.push(self.to_issue(i, blocked_by));
        }
        sort(&mut out);
        LISTED
            .lock()
            .unwrap()
            .insert(cache_key, (Instant::now(), out.clone()));
        Ok(out)
    }

    async fn get(&self, id: &str) -> Result<IssueDetail, IssueError> {
        let n = self.number(id)?;
        let i = self.raw(n).await?;
        let blockers = self.deps(n, "blocked_by").await.unwrap_or_default();
        let blocking = self.deps(n, "blocking").await.unwrap_or_default();
        let comments: Vec<GhComment> = from(
            self.call(
                Method::GET,
                &self.repo_path(&format!("/issues/{n}/comments?per_page=100")),
                None,
            )
            .await?,
        )?;
        let mut related = Vec::new();
        if let Ok(v) = self
            .call(
                Method::GET,
                &self.repo_path(&format!("/issues/{n}/parent")),
                None,
            )
            .await
        {
            if let Ok(p) = from::<GhIssue>(v) {
                related.push(RelatedIssue {
                    issue: self.reference(&p),
                    kind: "parent".into(),
                });
            }
        }
        if let Ok(v) = self
            .call(
                Method::GET,
                &self.repo_path(&format!("/issues/{n}/sub_issues?per_page=100")),
                None,
            )
            .await
        {
            for c in from::<Vec<GhIssue>>(v).unwrap_or_default() {
                related.push(RelatedIssue {
                    issue: self.reference(&c),
                    kind: "child".into(),
                });
            }
        }
        let issue = self.to_issue(&i, blockers.iter().map(|b| self.key(b.number)).collect());
        Ok(IssueDetail {
            issue,
            notes: None,
            design: None,
            acceptance_criteria: None,
            blocked_by_issues: blockers.iter().map(|b| self.reference(b)).collect(),
            blocks_issues: blocking.iter().map(|b| self.reference(b)).collect(),
            related_issues: related,
            comments: comments
                .into_iter()
                .map(|c| IssueComment {
                    author: c.user.map(|u| u.login).unwrap_or_default(),
                    text: c.body,
                    created_at: c.created_at,
                })
                .collect(),
        })
    }

    async fn status(&self, id: &str) -> Result<String, IssueError> {
        let n = self.number(id)?;
        let i = self.raw(n).await?;
        Ok(self.to_issue(&i, Vec::new()).status)
    }

    async fn create(
        &self,
        drafts: &[DraftIssue],
        by: &Authorship,
    ) -> Result<BTreeMap<String, String>, IssueError> {
        let mut made: BTreeMap<String, u64> = BTreeMap::new();
        for d in drafts {
            let v = self
                .call(
                    Method::POST,
                    &self.repo_path("/issues"),
                    Some(json!({
                        "title": d.title.trim(),
                        "body": by.sign(&d.description),
                        "labels": Self::new_labels(d),
                    })),
                )
                .await?;
            let i: GhIssue = from(v)?;
            made.insert(d.key.clone(), i.number);
        }
        for d in drafts {
            let n = made[&d.key];
            let mut blockers = BTreeSet::new();
            for b in &d.blocked_by {
                blockers.insert(match made.get(b) {
                    Some(m) => *m,
                    None => self.number(b)?,
                });
            }
            for blocker in blockers {
                self.add_blocker(n, blocker).await?;
            }
        }
        forget_listing(&self.api, &self.repository);
        Ok(made.into_iter().map(|(k, n)| (k, self.key(n))).collect())
    }

    async fn update(
        &self,
        id: &str,
        patch: &IssuePatch,
        by: &Authorship,
    ) -> Result<(), IssueError> {
        let n = self.number(id)?;
        let i = self.raw(n).await?;
        let current: Vec<String> = i.labels.iter().map(|l| l.name.clone()).collect();
        let labels = patched_labels(&current, patch);
        let mut body = serde_json::Map::new();
        if let Some(t) = &patch.title {
            body.insert("title".into(), json!(t.trim()));
        }
        if let Some(d) = &patch.description {
            body.insert("body".into(), json!(d));
        }
        let mut sorted = current.clone();
        sorted.sort();
        if labels != sorted {
            body.insert("labels".into(), json!(labels));
        }
        if patch.status.is_some() && i.state == "closed" {
            body.insert("state".into(), json!("open"));
        }
        if let Some(c) = &patch.comment {
            self.call(
                Method::POST,
                &self.repo_path(&format!("/issues/{n}/comments")),
                Some(json!({ "body": by.sign(c) })),
            )
            .await?;
        }
        if let Some(reason) = &patch.close {
            self.call(
                Method::POST,
                &self.repo_path(&format!("/issues/{n}/comments")),
                Some(json!({ "body": by.sign(&format!("Closed: {}", reason.trim())) })),
            )
            .await?;
            body.insert("state".into(), json!("closed"));
            body.insert("state_reason".into(), json!("completed"));
        }
        if !body.is_empty() {
            self.call(
                Method::PATCH,
                &self.repo_path(&format!("/issues/{n}")),
                Some(Value::Object(body)),
            )
            .await?;
        }
        forget_listing(&self.api, &self.repository);
        Ok(())
    }

    async fn link(&self, id: &str, kind: IssueLinkKind, to: &str) -> Result<(), IssueError> {
        let n = self.number(id)?;
        let m = self.number(to)?;
        if n == m {
            return Err(IssueError::Invalid("an issue cannot link to itself".into()));
        }
        match kind {
            IssueLinkKind::BlockedBy => self.add_blocker(n, m).await?,
            IssueLinkKind::Parent => {
                let child = self.raw(n).await?;
                self.call(
                    Method::POST,
                    &self.repo_path(&format!("/issues/{m}/sub_issues")),
                    Some(json!({ "sub_issue_id": child.id })),
                )
                .await?;
            }
            IssueLinkKind::Related => {
                self.call(
                    Method::POST,
                    &self.repo_path(&format!("/issues/{n}/comments")),
                    Some(json!({ "body": format!("Related: #{m}") })),
                )
                .await?;
            }
        }
        forget_listing(&self.api, &self.repository);
        Ok(())
    }

    async fn unlink(&self, id: &str, to: &str) -> Result<(), IssueError> {
        let n = self.number(id)?;
        let m = self.number(to)?;
        let other = self.raw(m).await?;
        let blockers = self.deps(n, "blocked_by").await?;
        if blockers.iter().any(|b| b.number == m) {
            self.call(
                Method::DELETE,
                &self.repo_path(&format!("/issues/{n}/dependencies/blocked_by/{}", other.id)),
                None,
            )
            .await?;
        } else {
            // Its parent, if `to` is that.
            let child = self.raw(n).await?;
            self.call(
                Method::DELETE,
                &self.repo_path(&format!("/issues/{m}/sub_issue")),
                Some(json!({ "sub_issue_id": child.id })),
            )
            .await?;
        }
        forget_listing(&self.api, &self.repository);
        Ok(())
    }
}

/// Open first, then by priority, newest first, as the built-in list.
fn sort(v: &mut [Issue]) {
    v.sort_by(|a, b| {
        (a.status == "closed")
            .cmp(&(b.status == "closed"))
            .then(a.priority.cmp(&b.priority))
            .then(b.updated_at.cmp(&a.updated_at))
    });
}

#[cfg(test)]
mod tests;
