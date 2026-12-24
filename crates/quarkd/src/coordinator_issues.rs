//! The coordinator's issue tools (`issues`, `issue`, `create_issue`,
//! `update_issue`), answered through the Project's issue provider
//! ([`crate::issues`]), so the coordinator works the same whether the
//! Project's issues are in Beads or in an external tracker. Writes are
//! recorded as the coordinator's on the Project owner's behalf.

use quark_coordinator::ToolCall;
use quark_core::{CoreError, Result};
use quark_systems::{Issue, IssueDetail, IssueLinkKind, IssuePatch, IssueRef, NewIssue};

use crate::cross_links;
use crate::issues::{create_one, IssueError, Issues};
use crate::link_prompt;

/// Most issues `issues` lists in one answer.
const MAX_LISTED: usize = 200;

fn core(e: IssueError) -> CoreError {
    match e {
        IssueError::NotFound(m) => CoreError::NotFound(m),
        IssueError::Invalid(m) => CoreError::Invalid(m),
        other => CoreError::Backend(other.to_string()),
    }
}

/// Answers one of the issue tools; `None` for any other call.
pub async fn run(issues: &Issues, project_id: &str, call: &ToolCall) -> Option<Result<String>> {
    let provider = issues.provider(project_id);
    let out = match call {
        ToolCall::Issues { filter, q, project } => {
            let provider = match project {
                Some(who) => match link_prompt::in_group(issues.store(), project_id, who) {
                    Ok(p) => issues.provider(&p.id),
                    Err(e) => return Some(Err(core(e))),
                },
                None => provider,
            };
            provider
                .list()
                .await
                .map(|all| list(&all, filter.as_deref().unwrap_or("ready"), q.as_deref()))
                .map_err(core)
        }
        ToolCall::Issue { id } => read(issues, project_id, id.trim()).await.map_err(core),
        ToolCall::CreateIssue {
            title,
            description,
            issue_type,
            priority,
            labels,
            blocked_by,
            parent,
        } => {
            let (cross, local): (Vec<String>, Vec<String>) = blocked_by
                .iter()
                .cloned()
                .partition(|b| cross_links::is_cross(b));
            let new = NewIssue {
                title: title.clone(),
                description: description.clone().unwrap_or_default(),
                issue_type: issue_type.clone(),
                priority: *priority,
                labels: labels.clone(),
                blocked_by: local,
                parent: parent.clone(),
            };
            if let Err(e) = crate::beads::validate_drafts(&[crate::issues::draft_of(&new)]) {
                return Some(Err(CoreError::Invalid(e)));
            }
            match create_one(provider.as_ref(), &new, &issues.coordinator(project_id)).await {
                Err(e) => Err(core(e)),
                Ok(id) => {
                    let mut out = format!("Filed {id}: {}.", title.trim());
                    for b in &cross {
                        match link_across(issues, project_id, &id, b).await {
                            Ok(said) => out.push_str(&format!(" {said}.")),
                            Err(e) => out.push_str(&format!(" It was not linked to {b}: {e}")),
                        }
                    }
                    let text = format!("{title}\n{}", new.description);
                    out.push_str(&link_prompt::for_issue(issues, project_id, &id, &text).await);
                    Ok(out)
                }
            }
        }
        ToolCall::UpdateIssue {
            id,
            title,
            description,
            priority,
            add_labels,
            remove_labels,
            status,
            close,
            comment,
            blocked_by,
            unlink,
        } => {
            let id = id.trim();
            let patch = IssuePatch {
                title: title.clone(),
                description: description.clone(),
                priority: *priority,
                add_labels: add_labels.clone(),
                remove_labels: remove_labels.clone(),
                status: status.clone(),
                close: close.clone(),
                comment: comment.clone(),
            };
            update(issues, project_id, id, &patch, blocked_by, unlink).await
        }
        _ => return None,
    };
    Some(out)
}

/// The `issue` answer: one of this Project's, or `<project>:<issue>` in
/// another of its group.
async fn read(
    issues: &Issues,
    project_id: &str,
    id: &str,
) -> std::result::Result<String, IssueError> {
    if let Some((who, issue)) = id.split_once(':') {
        let other = link_prompt::in_group(issues.store(), project_id, who)?;
        let d = issues.provider(&other.id).get(issue.trim()).await?;
        return Ok(detail(&d) + &across(issues, &other.id, issue.trim()));
    }
    let d = issues.provider(project_id).get(id).await?;
    let mut out = detail(&d) + &across(issues, project_id, id);
    if d.issue.status != "closed" {
        out.push_str(&link_prompt::for_issue(issues, project_id, id, &detail(&d)).await);
    }
    Ok(out)
}

async fn update(
    issues: &Issues,
    project_id: &str,
    id: &str,
    patch: &IssuePatch,
    blocked_by: &[String],
    unlink: &[String],
) -> Result<String> {
    let provider = issues.provider(project_id);
    let current = provider.get(id).await.map_err(core)?;
    if current.issue.issue_type == "decision" || current.issue.issue_type == "gate" {
        return Err(CoreError::Invalid(format!(
            "{id} is a decision, not an issue: only ask_user opens one and only the user answers it"
        )));
    }
    let mut did = Vec::new();
    for b in blocked_by {
        if cross_links::is_cross(b) {
            did.push(link_across(issues, project_id, id, b).await.map_err(core)?);
            continue;
        }
        provider
            .link(id, IssueLinkKind::BlockedBy, b.trim())
            .await
            .map_err(core)?;
        did.push(format!("it now waits for {}", b.trim()));
    }
    for b in unlink {
        if cross_links::is_cross(b) {
            let (other, issue) =
                cross_links::resolve(issues.store(), project_id, b).map_err(core)?;
            let key = crate::store::LinkKey {
                project_id: project_id.to_string(),
                issue_id: id.to_string(),
                depends_on_project: other.id.clone(),
                depends_on_issue: issue.clone(),
            };
            if !cross_links::unlink(issues, issues.store(), &key)
                .await
                .map_err(core)?
            {
                return Err(CoreError::NotFound(format!(
                    "{id} does not wait for {}:{issue}",
                    other.name
                )));
            }
            did.push(format!("unlinked {}:{issue}", other.name));
            continue;
        }
        provider.unlink(id, b.trim()).await.map_err(core)?;
        did.push(format!("unlinked {}", b.trim()));
    }
    // Closing last, so links and fields land on an open issue.
    if !patch.is_empty() {
        crate::beads::validate_patch(patch).map_err(CoreError::Invalid)?;
        provider
            .update(id, patch, &issues.coordinator(project_id))
            .await
            .map_err(core)?;
        if patch.close.is_some() {
            did.push("closed it".into());
        } else {
            did.push("updated it".into());
        }
    }
    let mut out = format!("{id}: {}.", did.join(", "));
    if patch.close.is_none() {
        let text = [&patch.title, &patch.description, &patch.comment]
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        out.push_str(&link_prompt::for_issue(issues, project_id, id, &text).await);
    }
    Ok(out)
}

/// `id`'s links to issues in other Projects, for `issue`: what it waits
/// for there and what there waits for it. Empty without any.
fn across(issues: &Issues, project_id: &str, id: &str) -> String {
    let Ok(links) = issues.store().list_project_links(project_id) else {
        return String::new();
    };
    let name = |pid: &str| {
        issues
            .store()
            .get_project(pid)
            .map(|p| p.name)
            .unwrap_or_else(|_| pid.to_string())
    };
    let state = |l: &quark_systems::ProjectLink| {
        if l.resolved_at.is_some() {
            " (closed)"
        } else {
            ""
        }
    };
    let waits: Vec<String> = links
        .iter()
        .filter(|l| l.project_id == project_id && l.issue_id == id)
        .map(|l| {
            format!(
                "{}:{}{}",
                name(&l.depends_on_project),
                l.depends_on_issue,
                state(l)
            )
        })
        .collect();
    let blocks: Vec<String> = links
        .iter()
        .filter(|l| l.depends_on_project == project_id && l.depends_on_issue == id)
        .map(|l| format!("{}:{}{}", name(&l.project_id), l.issue_id, state(l)))
        .collect();
    let mut out = String::new();
    if !waits.is_empty() {
        out.push_str(&format!(
            "\nWaits for, in other Projects: {}",
            waits.join(", ")
        ));
    }
    if !blocks.is_empty() {
        out.push_str(&format!(
            "\nOther Projects wait for it: {}",
            blocks.join(", ")
        ));
    }
    out
}

/// Makes `id` wait for `r` (`<project>:<issue>`) in another Project.
async fn link_across(
    issues: &Issues,
    project_id: &str,
    id: &str,
    r: &str,
) -> std::result::Result<String, IssueError> {
    let (other, issue) = cross_links::resolve(issues.store(), project_id, r)?;
    let link = cross_links::link(issues, issues.store(), project_id, id, &other, &issue).await?;
    Ok(if link.gate_id.is_some() {
        format!(
            "it now waits for {}:{issue}, and stays out of the ready list until that closes",
            other.name
        )
    } else {
        format!("it now waits for {}:{issue}", other.name)
    })
}

fn keep(filter: &str, i: &Issue) -> bool {
    let decision = i.issue_type == "decision" || i.issue_type == "gate";
    !decision
        && match filter {
            "ready" => i.ready,
            "in_progress" => i.status == "in_progress",
            "blocked" => i.blocked && i.status != "closed",
            "closed" => i.status == "closed",
            "open" => i.status != "closed",
            _ => true,
        }
}

fn matches(q: Option<&str>, i: &Issue) -> bool {
    let Some(q) = q.map(str::trim).filter(|q| !q.is_empty()) else {
        return true;
    };
    let q = q.to_lowercase();
    i.id.to_lowercase() == q
        || i.title.to_lowercase().contains(&q)
        || i.description.to_lowercase().contains(&q)
        || i.labels.iter().any(|l| l.to_lowercase().contains(&q))
}

fn line(i: &Issue) -> String {
    let mut out = format!(
        "{} [{} P{} {}] {}",
        i.id, i.status, i.priority, i.issue_type, i.title
    );
    if !i.labels.is_empty() {
        out.push_str(&format!(" ({})", i.labels.join(", ")));
    }
    if i.blocked && !i.blocked_by.is_empty() {
        out.push_str(&format!(" waits for {}", i.blocked_by.join(", ")));
    }
    if let Some(r) = i.external_ref.as_deref().filter(|r| !r.is_empty()) {
        out.push_str(&format!(" <{r}>"));
    }
    out
}

/// The `issues` answer.
pub fn list(all: &[Issue], filter: &str, q: Option<&str>) -> String {
    let shown: Vec<&Issue> = all
        .iter()
        .filter(|i| keep(filter, i) && matches(q, i))
        .collect();
    if shown.is_empty() {
        return format!("No {} issues.", filter.replace('_', " "));
    }
    let mut out: Vec<String> = shown.iter().take(MAX_LISTED).map(|i| line(i)).collect();
    if shown.len() > MAX_LISTED {
        out.push(format!(
            "…and {} more; narrow with `q` or `filter`.",
            shown.len() - MAX_LISTED
        ));
    }
    out.join("\n")
}

fn refs(label: &str, r: &[IssueRef]) -> Option<String> {
    (!r.is_empty()).then(|| {
        format!(
            "{label}: {}",
            r.iter()
                .map(|r| format!("{} [{}] {}", r.id, r.status, r.title))
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
}

/// The `issue` answer.
pub fn detail(d: &IssueDetail) -> String {
    let i = &d.issue;
    let mut out = vec![line(i)];
    if !i.description.trim().is_empty() {
        out.push(String::new());
        out.push(i.description.trim().to_string());
    }
    for (label, text) in [
        ("Design", &d.design),
        ("Acceptance criteria", &d.acceptance_criteria),
        ("Notes", &d.notes),
    ] {
        if let Some(t) = text.as_deref().filter(|t| !t.trim().is_empty()) {
            out.push(String::new());
            out.push(format!("{label}: {}", t.trim()));
        }
    }
    let links: Vec<String> = [
        refs("Waits for", &d.blocked_by_issues),
        refs("Blocks", &d.blocks_issues),
        (!d.related_issues.is_empty()).then(|| {
            format!(
                "Linked: {}",
                d.related_issues
                    .iter()
                    .map(|r| format!("{} ({}) {}", r.issue.id, r.kind, r.issue.title))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !links.is_empty() {
        out.push(String::new());
        out.extend(links);
    }
    if let Some(a) = i.assignee.as_deref() {
        out.push(format!("Assignee: {a}"));
    }
    if !d.comments.is_empty() {
        out.push(String::new());
        out.push("Comments:".into());
        for c in &d.comments {
            out.push(format!(
                "- {} ({}): {}",
                c.author,
                c.created_at,
                c.text.trim()
            ));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: &str, status: &str, kind: &str) -> Issue {
        Issue {
            id: id.into(),
            title: format!("Title {id}"),
            description: String::new(),
            status: status.into(),
            priority: 2,
            issue_type: kind.into(),
            labels: vec![],
            assignee: None,
            owner: None,
            created_by: None,
            created_at: String::new(),
            updated_at: String::new(),
            closed_at: None,
            external_ref: None,
            blocked_by: vec![],
            ready: status == "open",
            blocked: false,
        }
    }

    #[test]
    fn issues_lists_ready_work_and_never_decisions() {
        let mut waiting = issue("qk-2", "open", "task");
        waiting.ready = false;
        waiting.blocked = true;
        waiting.blocked_by = vec!["qk-1".into()];
        let all = [
            issue("qk-1", "open", "bug"),
            waiting,
            issue("qk-3", "closed", "task"),
            issue("qk-4", "open", "decision"),
        ];
        assert_eq!(list(&all, "ready", None), "qk-1 [open P2 bug] Title qk-1");
        assert_eq!(
            list(&all, "blocked", None),
            "qk-2 [open P2 task] Title qk-2 waits for qk-1"
        );
        assert_eq!(list(&all, "all", None).lines().count(), 3);
        assert_eq!(list(&all, "open", Some("QK-2")).lines().count(), 1);
        assert_eq!(list(&all, "in_progress", None), "No in progress issues.");
    }
}
