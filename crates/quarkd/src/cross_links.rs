//! Issues that wait on an issue in another Project (quark#614, Phase 3).
//!
//! A link is recorded in `project_links` on this Quark, which holds both
//! Projects. When the waiting Project keeps its issues in Beads, a gate
//! titled after the blocker holds the issue out of `bd ready`, so its
//! coordinator and workers do not pick it up. [`reconcile`] checks each open
//! link's blocker in its own Project's tracker; once it is closed it
//! resolves the gate, marks the link resolved and leaves the waiting
//! Project's coordinator a note, which wakes it.
//!
//! Coordinators write a link as `<project>:<issue>` in `blocked_by` and
//! `unlink` (`update_issue`, `create_issue`), naming the other Project by
//! its id or its name; the app uses `POST`/`DELETE /v1/projects/{id}/links`.

use std::sync::Arc;
use std::time::Duration;

use quark_core::ProjectId;
use quark_systems::{Project, ProjectLink};

use crate::issues::{IssueError, Issues};
use crate::store::{LinkKey, Store};

/// How often [`run`] checks open links' blockers.
pub const INTERVAL: Duration = Duration::from_secs(30);

/// The dependency type a cross-Project link records.
pub const KIND: &str = "blocks";

/// Whether `r` names an issue in another Project (`<project>:<issue>`).
pub fn is_cross(r: &str) -> bool {
    r.trim().contains(':')
}

/// The live Project `who` names, by id, else by name (ignoring case).
pub fn find(store: &Store, who: &str) -> Result<Project, IssueError> {
    let projects = store
        .list_projects()
        .map_err(|e| IssueError::Failed(e.to_string()))?;
    let live = projects.into_iter().filter(|p| p.archived_at.is_none());
    let found: Vec<Project> = match live.clone().find(|p| p.id == who) {
        Some(p) => vec![p],
        None => live.filter(|p| p.name.eq_ignore_ascii_case(who)).collect(),
    };
    match found.as_slice() {
        [p] => Ok(p.clone()),
        [] => Err(IssueError::NotFound(format!(
            "no Project here is called {who:?}"
        ))),
        _ => Err(IssueError::Invalid(format!(
            "more than one Project is called {who:?}; name it by its id"
        ))),
    }
}

/// The Project and issue `r` (`<project>:<issue>`) names, finding the
/// Project by id, else by name (ignoring case). It must be live and not
/// `me`.
pub fn resolve(store: &Store, me: &str, r: &str) -> Result<(Project, String), IssueError> {
    let (who, issue) = r
        .trim()
        .split_once(':')
        .map(|(p, i)| (p.trim(), i.trim()))
        .filter(|(p, i)| !p.is_empty() && !i.is_empty())
        .ok_or_else(|| {
            IssueError::Invalid(format!(
                "{r:?} is not <project>:<issue>, such as Engine:eng-12"
            ))
        })?;
    let project = find(store, who)?;
    if project.id == me {
        return Err(IssueError::Invalid(format!(
            "{r:?} is in this Project; name the issue alone"
        )));
    }
    Ok((project, issue.to_string()))
}

/// Records that `issue` in `waiting` waits for `blocker_issue` in
/// `blocker`, and holds it with a gate when `waiting` keeps its issues in
/// Beads. Both issues must exist, and the blocker must still be open.
pub async fn link(
    issues: &Issues,
    store: &Store,
    waiting: &str,
    issue: &str,
    blocker: &Project,
    blocker_issue: &str,
) -> Result<ProjectLink, IssueError> {
    issues.provider(waiting).get(issue).await?;
    let other = issues.provider(&blocker.id).get(blocker_issue).await?;
    if other.issue.status == "closed" {
        return Err(IssueError::Invalid(format!(
            "{}:{blocker_issue} is already closed",
            blocker.name
        )));
    }
    let key = LinkKey {
        project_id: waiting.to_string(),
        issue_id: issue.to_string(),
        depends_on_project: blocker.id.clone(),
        depends_on_issue: blocker_issue.to_string(),
    };
    let failed = |e: crate::store::StoreError| IssueError::Failed(e.to_string());
    store
        .add_project_link(waiting, issue, &blocker.id, blocker_issue, KIND)
        .map_err(failed)?;
    let current = store.get_project_link(&key).map_err(failed)?;
    if current.as_ref().is_some_and(|l| l.gate_id.is_none()) {
        hold(issues, store, &key, blocker, &other.issue.title).await?;
    }
    store
        .get_project_link(&key)
        .map_err(failed)?
        .ok_or_else(|| IssueError::Failed("the link was not kept".into()))
}

/// One [`hold`] at a time: a split's own [`reconcile`] and the one on a
/// timer would otherwise both find a link without a gate and make one.
static HOLDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Holds `key`'s issue with a gate named after its blocker, when its
/// Project keeps its issues in Beads and no gate holds it yet.
async fn hold(
    issues: &Issues,
    store: &Store,
    key: &LinkKey,
    blocker: &Project,
    blocker_title: &str,
) -> Result<(), IssueError> {
    let _one = HOLDING.lock().await;
    let link = store
        .get_project_link(key)
        .map_err(|e| IssueError::Failed(e.to_string()))?;
    if link.is_none_or(|l| l.gate_id.is_some()) {
        return Ok(());
    }
    let blocker_issue = &key.depends_on_issue;
    let title = format!(
        "Waits for {}: {blocker_issue} {}",
        blocker.name,
        blocker_title.trim()
    );
    let reason = format!(
        "Quark closes this gate when {blocker_issue} in {} closes.",
        blocker.name
    );
    if let Some(gate) = issues
        .gate(&key.project_id, &key.issue_id, &title, &reason)
        .await?
    {
        store
            .set_project_link_gate(key, &gate)
            .map_err(|e| IssueError::Failed(e.to_string()))?;
    }
    Ok(())
}

/// Resolves the gate of `link`, and any twin of it that no link records:
/// Quark once made two for some links, alike to the letter.
async fn release(
    issues: &Issues,
    store: &Store,
    link: &ProjectLink,
    gate: &str,
) -> Result<(), IssueError> {
    let list = issues.provider(&link.project_id).list().await?;
    issues.resolve_gate(&link.project_id, gate).await?;
    let find = |id: &str| list.iter().find(|i| i.id == id);
    let (Some(held), Some(gate)) = (find(&link.issue_id), find(gate)) else {
        return Ok(());
    };
    let recorded = store
        .list_project_links(&link.project_id)
        .map_err(|e| IssueError::Failed(e.to_string()))?;
    for twin in list.iter().filter(|i| {
        i.issue_type == "gate"
            && i.status != "closed"
            && i.id != gate.id
            && i.title == gate.title
            && held.blocked_by.contains(&i.id)
            && !recorded.iter().any(|l| l.gate_id.as_ref() == Some(&i.id))
    }) {
        issues.resolve_gate(&link.project_id, &twin.id).await?;
    }
    Ok(())
}

/// Forgets the link from `issue` in `waiting` to `blocker_issue` in
/// `blocker`, resolving its gate if it still holds the issue. Returns
/// whether there was one.
pub async fn unlink(issues: &Issues, store: &Store, key: &LinkKey) -> Result<bool, IssueError> {
    let failed = |e: crate::store::StoreError| IssueError::Failed(e.to_string());
    let Some(link) = store.get_project_link(key).map_err(failed)? else {
        return Ok(false);
    };
    if let (Some(gate), None) = (&link.gate_id, &link.resolved_at) {
        release(issues, store, &link, gate).await?;
    }
    store.remove_project_link(key).map_err(failed)
}

/// Moves the link `from` to `to`, when its issues went to other Projects:
/// its gate is resolved and [`reconcile`] makes the new one. A link that
/// would now be inside one Project is dropped.
pub async fn repoint(
    issues: &Issues,
    store: &Store,
    from: &ProjectLink,
    to: &LinkKey,
) -> Result<(), IssueError> {
    let failed = |e: crate::store::StoreError| IssueError::Failed(e.to_string());
    if to.project_id != to.depends_on_project {
        // The new link first, so the dependency is never lost.
        let new = store
            .add_project_link(
                &to.project_id,
                &to.issue_id,
                &to.depends_on_project,
                &to.depends_on_issue,
                &from.kind,
            )
            .map_err(failed)?;
        if new && from.resolved_at.is_some() {
            store.resolve_project_link(to).map_err(failed)?;
        }
    }
    unlink(issues, store, &LinkKey::from(from)).await?;
    Ok(())
}

/// Holds the issue of each open link that has no gate yet, resolves every
/// open link whose blocker has closed, and tells each
/// waiting Project's coordinator through `channels`. Returns how many it
/// resolved. A blocker that cannot be read now is tried on the next pass.
pub async fn reconcile(
    issues: &Issues,
    store: &Store,
    channels: Option<&quark_triggers::Engine>,
) -> usize {
    let open = match store.open_project_links() {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(error = %e, "cross-project links not read");
            return 0;
        }
    };
    let mut resolved = 0;
    for link in open {
        let (Ok(waiting), Ok(blocker)) = (
            store.get_project(&link.project_id),
            store.get_project(&link.depends_on_project),
        ) else {
            continue;
        };
        let Ok(status) = issues
            .provider(&blocker.id)
            .status(&link.depends_on_issue)
            .await
        else {
            continue;
        };
        if status != "closed" {
            // A link that came with an import has no gate yet.
            if link.gate_id.is_none() && link.kind == KIND && waiting.archived_at.is_none() {
                let held = async {
                    let title = issues
                        .provider(&blocker.id)
                        .get(&link.depends_on_issue)
                        .await?
                        .issue
                        .title;
                    hold(issues, store, &LinkKey::from(&link), &blocker, &title).await
                };
                if let Err(e) = held.await {
                    tracing::warn!(project = %waiting.id, issue = %link.issue_id, error = %e, "issue not held for its blocker; trying again");
                }
            }
            continue;
        }
        if let Some(gate) = &link.gate_id {
            if let Err(e) = release(issues, store, &link, gate).await {
                tracing::warn!(project = %waiting.id, gate = %gate, error = %e, "cross-project gate not resolved; trying again");
                continue;
            }
        }
        match store.resolve_project_link(&LinkKey::from(&link)) {
            Ok(true) => resolved += 1,
            Ok(false) => continue,
            Err(e) => {
                tracing::warn!(error = %e, "cross-project link not marked resolved");
                continue;
            }
        }
        if let Some(channels) = channels {
            let note = quark_triggers::Inbound::note(
                blocker.name.clone(),
                format!(
                    "{}:{} closed, so {} no longer waits for it.",
                    blocker.name, link.depends_on_issue, link.issue_id
                ),
            );
            if let Err(e) = channels
                .receive(&ProjectId::new(waiting.id.clone()), note)
                .await
            {
                tracing::warn!(project = %waiting.id, error = %e, "coordinator not told a blocker closed");
            }
        }
    }
    resolved
}

/// [`reconcile`] every `interval`.
pub async fn run(
    issues: Issues,
    store: Arc<Store>,
    channels: Option<Arc<quark_triggers::Engine>>,
    interval: Duration,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        reconcile(&issues, &store, channels.as_deref()).await;
    }
}

#[cfg(test)]
mod tests {
    use quark_systems::CreateProject;

    use super::*;

    #[test]
    fn a_reference_names_another_project_by_name_or_id() {
        let store = Store::open_in_memory().unwrap();
        let mk = |name: &str| {
            store
                .create_project(CreateProject {
                    name: name.into(),
                    goal: None,
                    workspace_path: None,
                    repos: vec![],
                    agent_config: None,
                    dispatch_preset: None,
                    delivery: None,
                })
                .unwrap()
                .id
        };
        let (lake, engine) = (mk("Lake writes"), mk("Engine"));
        let (p, issue) = resolve(&store, &lake, "engine:eng-12").unwrap();
        assert_eq!((p.id.as_str(), issue.as_str()), (engine.as_str(), "eng-12"));
        let (p, _) = resolve(&store, &lake, &format!("{engine}:eng-12")).unwrap();
        assert_eq!(p.id, engine);
        assert!(matches!(
            resolve(&store, &lake, "Lake writes:l-1"),
            Err(IssueError::Invalid(_))
        ));
        assert!(matches!(
            resolve(&store, &lake, "Nope:n-1"),
            Err(IssueError::NotFound(_))
        ));
        assert!(matches!(
            resolve(&store, &lake, ":n-1"),
            Err(IssueError::Invalid(_))
        ));
        mk("Engine");
        assert!(matches!(
            resolve(&store, &lake, "Engine:e-1"),
            Err(IssueError::Invalid(_))
        ));
        assert!(is_cross("Engine:e-1") && !is_cross("e-1"));
    }
}
