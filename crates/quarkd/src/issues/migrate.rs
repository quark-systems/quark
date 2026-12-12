//! A one-time move of a Project's open issues to another tracker, after
//! which the Project keeps its issues there.
//!
//! - Built in → external: each open bead is created in the tracker, the
//!   bead records the new issue's URL (`external_ref`) and is closed with
//!   "Moved to <url>".
//! - External → built in: each open tracker issue becomes a bead whose
//!   `external_ref` is the tracker issue's URL. The tracker issue is left
//!   open unless `close_source` is set.
//! - External → another external tracker is refused: move to built in
//!   first.
//!
//! Decisions and gates never move: they stay in Beads in every mode.
//!
//! Sources close children before parents, since Beads refuses to close a
//! parent whose children are open.
//!
//! A move can be run again after a failure. The URL is recorded right
//! after each issue is created, so a second run finds the issues it made
//! (equal `external_ref` on both sides) and only links them. Issues the
//! old per-repo GitHub sync mirrored are found the same way.

use std::collections::{BTreeMap, HashMap};

use quark_systems::{
    DraftIssue, Issue, IssueLinkKind, IssueMigration, IssueMigrationReport, IssuePatch, MovedIssue,
};

use super::{IssueError, IssueProvider, Issues};

/// Statuses kept by a move; others read as `open`.
const KEPT_STATUSES: &[&str] = &["in_progress", "blocked", "deferred"];

/// Whether a move takes the issue: open work, not a decision or gate.
pub fn moves(i: &Issue) -> bool {
    i.status != "closed" && i.issue_type != "decision" && i.issue_type != "gate"
}

impl Issues {
    /// Moves the Project's open issues to `m.to` and switches to it, or in a
    /// dry run says what that would do.
    pub async fn migrate(
        &self,
        project_id: &str,
        m: &IssueMigration,
    ) -> Result<IssueMigrationReport, IssueError> {
        let to = m.to.clone().normalized();
        to.validate().map_err(IssueError::Invalid)?;
        let from = self.tracking(project_id);
        if from.same_place(&to) {
            return Err(IssueError::Invalid(
                "the Project already keeps its issues there".into(),
            ));
        }
        if !from.is_builtin() && !to.is_builtin() {
            return Err(IssueError::Invalid(
                "move the issues to built-in tracking first, then to the other tracker".into(),
            ));
        }
        self.check(project_id, &to).await?;
        let source = self.provider_for(project_id, &from);
        let target = self.provider_for(project_id, &to);
        let open: Vec<Issue> = match source.list().await {
            Ok(all) => all.into_iter().filter(moves).collect(),
            Err(IssueError::Missing(_)) if from.is_builtin() => Vec::new(),
            Err(e) => return Err(e),
        };
        // Issues already in the target, by URL: made by an earlier run, an
        // earlier move the other way, or the old per-repo sync.
        let known: HashMap<String, Issue> = target
            .list()
            .await?
            .into_iter()
            .filter_map(|t| {
                t.external_ref
                    .clone()
                    .filter(|u| !u.is_empty())
                    .map(|u| (u, t))
            })
            .collect();

        let mut report = IssueMigrationReport {
            dry_run: m.dry_run,
            from: from.provider,
            to: to.provider,
            moved: Vec::new(),
            links: 0,
            tasks: 0,
            switched: false,
        };
        // Source id → target id, for every issue moved or found.
        let mut ids: BTreeMap<String, String> = BTreeMap::new();
        let mut created: Vec<&Issue> = Vec::new();
        // Found issues an earlier move closed, to open again.
        let mut reopen: Vec<(&Issue, String)> = Vec::new();
        for i in &open {
            let found = i
                .external_ref
                .as_deref()
                .filter(|u| !u.is_empty())
                .and_then(|u| known.get(u));
            if let Some(t) = found {
                ids.insert(i.id.clone(), t.id.clone());
                if t.status == "closed" {
                    reopen.push((i, t.id.clone()));
                }
            }
            report.moved.push(MovedIssue {
                from: i.id.clone(),
                to: found.map(|t| t.id.clone()),
                title: i.title.clone(),
                linked: found.is_some(),
            });
            if found.is_none() {
                created.push(i);
            }
        }
        if m.dry_run {
            report.links = created
                .iter()
                .map(|i| {
                    i.blocked_by
                        .iter()
                        .filter(|b| open.iter().any(|o| &o.id == *b))
                        .count()
                })
                .sum();
            report.tasks = self.store.count_task_issues(project_id, &ids_of(&open))?;
            return Ok(report);
        }

        let by = self.engine(project_id);
        for (i, t) in &reopen {
            target
                .update(
                    t,
                    &IssuePatch {
                        status: Some(kept_status(i)),
                        comment: Some(format!("Moved back from {}.", i.id)),
                        ..Default::default()
                    },
                    &by,
                )
                .await?;
        }
        for i in &created {
            let id = target.create(&[moved_draft(i)], &by).await?;
            let new_id = id.get("1").cloned().ok_or_else(|| {
                IssueError::Failed("the tracker gave no id for a moved issue".into())
            })?;
            self.record(project_id, &from, i, &*target, &new_id).await?;
            if KEPT_STATUSES.contains(&i.status.as_str()) {
                target
                    .update(
                        &new_id,
                        &IssuePatch {
                            status: Some(i.status.clone()),
                            ..Default::default()
                        },
                        &by,
                    )
                    .await?;
            }
            ids.insert(i.id.clone(), new_id.clone());
            if let Some(r) = report.moved.iter_mut().find(|r| r.from == i.id) {
                r.to = Some(new_id);
            }
        }

        // Links among the moved issues: "waits for", then parents.
        for i in &created {
            let id = &ids[&i.id];
            for b in &i.blocked_by {
                if let Some(t) = ids.get(b) {
                    target.link(id, IssueLinkKind::BlockedBy, t).await?;
                    report.links += 1;
                }
            }
            if let Ok(d) = source.get(&i.id).await {
                for p in d.related_issues.iter().filter(|r| r.kind == "parent") {
                    if let Some(t) = ids.get(&p.issue.id) {
                        target.link(id, IssueLinkKind::Parent, t).await?;
                        report.links += 1;
                    }
                }
            }
        }

        for (f, t) in &ids {
            report.tasks += self.store.move_task_issue(project_id, f, t)?;
        }

        // Close what was left behind, children before their parents: Beads
        // refuses to close an issue whose children are still open.
        if from.is_builtin() || m.close_source {
            let mut parents: HashMap<String, String> = HashMap::new();
            for f in ids.keys() {
                if let Ok(d) = source.get(f).await {
                    if let Some(p) = d.related_issues.iter().find(|r| r.kind == "parent") {
                        parents.insert(f.clone(), p.issue.id.clone());
                    }
                }
            }
            for (f, t) in close_order(&ids, &parents) {
                let url = target
                    .get(t)
                    .await
                    .ok()
                    .and_then(|d| d.issue.external_ref)
                    .unwrap_or_else(|| t.clone());
                source
                    .update(
                        f,
                        &IssuePatch {
                            close: Some(format!("Moved to {url}")),
                            ..Default::default()
                        },
                        &by,
                    )
                    .await?;
            }
        }

        self.store.set_issue_tracking(project_id, &to)?;
        report.switched = true;
        Ok(report)
    }

    /// Records where `moved` went, on the Beads side, so a second run finds
    /// it: the source bead's `external_ref` becomes the new issue's URL, or
    /// the new bead's `external_ref` the source issue's URL.
    async fn record(
        &self,
        project_id: &str,
        from: &quark_systems::IssueTracking,
        moved: &Issue,
        target: &dyn IssueProvider,
        new_id: &str,
    ) -> Result<(), IssueError> {
        let (bead, url) = if from.is_builtin() {
            let url = target.get(new_id).await?.issue.external_ref;
            (moved.id.as_str(), url)
        } else {
            (new_id, moved.external_ref.clone())
        };
        let Some(url) = url.filter(|u| !u.is_empty()) else {
            return Ok(());
        };
        self.beads
            .set_external_ref(&self.store, &self.home, project_id, bead, &url)
            .await?;
        Ok(())
    }
}

/// The moved issues, deepest first, so every child comes before its
/// parent (and its parent's parent).
fn close_order<'a>(
    ids: &'a BTreeMap<String, String>,
    parents: &HashMap<String, String>,
) -> Vec<(&'a String, &'a String)> {
    let depth = |id: &str| {
        let mut d = 0usize;
        let mut at = id;
        // Bounded, in case the tracker reports a cycle.
        while let Some(p) = parents.get(at) {
            d += 1;
            at = p;
            if d > 64 {
                break;
            }
        }
        d
    };
    let mut order: Vec<(&String, &String)> = ids.iter().collect();
    order.sort_by_key(|(f, _)| std::cmp::Reverse(depth(f)));
    order
}

/// The status a moved issue keeps in its new tracker.
fn kept_status(i: &Issue) -> String {
    if KEPT_STATUSES.contains(&i.status.as_str()) {
        i.status.clone()
    } else {
        "open".into()
    }
}

fn ids_of(issues: &[Issue]) -> Vec<String> {
    issues.iter().map(|i| i.id.clone()).collect()
}

/// The issue as a draft in its new tracker, saying where it came from.
fn moved_draft(i: &Issue) -> DraftIssue {
    // A tracker issue's id alone is ambiguous outside the tracker; a bead's
    // URL is where an old sync mirrored it, not where it came from.
    let origin = match i.external_ref.as_deref() {
        Some(u) if i.id.contains('#') && u.starts_with("http") => {
            format!("Moved from {} ({u}).", i.id)
        }
        _ => format!("Moved from {}.", i.id),
    };
    let description = if i.description.trim().is_empty() {
        origin
    } else {
        format!("{}\n\n{origin}", i.description.trim_end())
    };
    DraftIssue {
        key: "1".into(),
        title: i.title.trim().to_string(),
        issue_type: if i.issue_type.trim().is_empty() {
            "task".into()
        } else {
            i.issue_type.clone()
        },
        priority: i.priority.min(4),
        labels: i
            .labels
            .iter()
            .filter(|l| crate::beads::valid_label(l).is_ok())
            .cloned()
            .collect(),
        description,
        blocked_by: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_close_before_their_parents() {
        // Ids sort parents first, as Selah's did.
        let ids: BTreeMap<String, String> = ["s-1", "s-2", "s-3", "s-4", "s-5"]
            .iter()
            .map(|i| (i.to_string(), format!("app#{i}")))
            .collect();
        let parents: HashMap<String, String> = [("s-2", "s-1"), ("s-3", "s-2"), ("s-4", "s-1")]
            .iter()
            .map(|(c, p)| (c.to_string(), p.to_string()))
            .collect();
        let order: Vec<&str> = close_order(&ids, &parents)
            .into_iter()
            .map(|(f, _)| f.as_str())
            .collect();
        let at = |id: &str| order.iter().position(|o| *o == id).unwrap();
        assert!(at("s-3") < at("s-2") && at("s-2") < at("s-1"), "{order:?}");
        assert!(at("s-4") < at("s-1"), "{order:?}");
        assert_eq!(order.len(), 5);
    }

    fn issue(id: &str, status: &str, kind: &str) -> Issue {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": "Fix it", "description": "Body", "status": status,
            "priority": 1, "issue_type": kind, "labels": ["ui", "a,b"],
            "assignee": null, "owner": null, "created_by": null,
            "created_at": "2026-12-11T00:00:00Z", "updated_at": "2026-12-11T00:00:00Z",
            "closed_at": null, "external_ref": "https://github.com/o/quark/issues/4",
            "blocked_by": [], "ready": true, "blocked": false
        }))
        .unwrap()
    }

    #[test]
    fn only_open_work_moves() {
        assert!(moves(&issue("q-1", "open", "bug")));
        assert!(moves(&issue("q-1", "in_progress", "task")));
        assert!(!moves(&issue("q-1", "closed", "bug")));
        assert!(!moves(&issue("q-1", "open", "decision")));
        assert!(!moves(&issue("q-1", "open", "gate")));
    }

    #[test]
    fn a_moved_issue_says_where_it_came_from() {
        let d = moved_draft(&issue("quark#4", "open", "bug"));
        assert_eq!(
            d.description,
            "Body\n\nMoved from quark#4 (https://github.com/o/quark/issues/4)."
        );
        assert_eq!(d.labels, vec!["ui".to_string()]);
        assert_eq!(d.priority, 1);
        let d = moved_draft(&issue("q-7", "open", "bug"));
        assert_eq!(d.description, "Body\n\nMoved from q-7.");
    }
}
