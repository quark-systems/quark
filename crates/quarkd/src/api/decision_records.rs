//! Records a Project's decisions in its external tracker, when its issue
//! tracking says `decisions: record`.
//!
//! Each decision opened while recording is on gets one issue labelled
//! `decision` with the brief and options; the issues the decision blocks
//! wait for it there. Once the decision is answered in Quark the record
//! gets the answer as a comment and closes. One way only: nothing done to
//! the record in the tracker answers the decision.
//!
//! [`reconcile`] is idempotent (`decision_records` remembers each record)
//! and runs beside the Beads mirror in [`super::decision_beads`].

use quark_systems::{
    Decision, DecisionState, DraftIssue, IssueDecisions, IssueLinkKind, IssuePatch,
};

use super::beads::issues;
use super::{db, AppState};
use crate::beads::{answer_note, record_description, record_title};
use crate::issues::decided::DECISION_LABEL;
use crate::issues::IssueError;

/// Brings the Project's decision records in line with its decisions.
/// Does nothing unless it records decisions in an external tracker.
pub async fn reconcile(state: &AppState, project_id: &str) -> Result<(), IssueError> {
    let issues = issues(state);
    let tracking = issues.tracking(project_id);
    if tracking.is_builtin() || tracking.decisions != IssueDecisions::Record {
        return Ok(());
    }
    let pid = project_id.to_string();
    let decisions: Vec<Decision> = db(state, move |s| s.list_decisions(None))
        .await
        .map_err(|e| IssueError::Invalid(e.message().to_string()))?
        .into_iter()
        .filter(|d| d.project_id == pid)
        .collect();
    let records = state.store.decision_records(project_id)?;
    let provider = issues.provider_for(project_id, &tracking);
    let by = issues.engine(project_id);
    let mut wrote = false;
    for d in &decisions {
        match records.get(&d.id) {
            // Only open ones: turning recording on doesn't file the past.
            None if d.state == DecisionState::Open => {
                let draft = DraftIssue {
                    key: "record".into(),
                    title: record_title(d),
                    issue_type: "task".into(),
                    priority: 2,
                    labels: vec![DECISION_LABEL.into()],
                    description: record_description(d),
                    blocked_by: Vec::new(),
                };
                let made = provider.create(&[draft], &by).await?;
                let Some(id) = made.get("record").cloned() else {
                    continue;
                };
                state.store.add_decision_record(project_id, &d.id, &id)?;
                wrote = true;
                for b in &d.brief.blocks {
                    // Blocks may also name pull requests or tasks.
                    if let Err(e) = provider.link(b.trim(), IssueLinkKind::BlockedBy, &id).await {
                        tracing::debug!(decision = %d.id, blocks = %b, error = %e, "not an issue the record can block");
                    }
                }
            }
            Some(r) if !r.closed && d.state != DecisionState::Open => {
                let patch = IssuePatch {
                    comment: Some(answer_note(d)),
                    close: Some(format!("Decision D-{} answered in Quark", d.number)),
                    ..Default::default()
                };
                match provider.update(&r.issue_id, &patch, &by).await {
                    Ok(()) => {}
                    // Deleted in the tracker: nothing left to close.
                    Err(IssueError::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
                state.store.close_decision_record(&d.id)?;
                wrote = true;
            }
            _ => {}
        }
    }
    if wrote {
        super::issue_hooks::announce(state, project_id);
    }
    Ok(())
}
