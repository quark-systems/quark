//! Decisions in a Project whose issues live in an external tracker.
//!
//! There a decision can't add a Beads dependency to the issues it blocks,
//! so [`Decided`] folds the Project's open decisions into what the tracker
//! says: an issue an open decision blocks (its brief's `blocks`) is
//! blocked, not ready. A decision's record in the tracker (an issue
//! labelled `decision`) reads as a `decision`, never ready work.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use quark_systems::{
    DecisionState, DraftIssue, Issue, IssueDetail, IssueLinkKind, IssuePatch, IssueProviderKind,
};

use super::{Authorship, IssueError, IssueProvider};
use crate::store::Store;

/// The label a decision's record carries in the tracker.
pub const DECISION_LABEL: &str = "decision";

pub struct Decided {
    pub inner: Box<dyn IssueProvider>,
    pub store: Arc<Store>,
    pub project_id: String,
}

impl Decided {
    /// Issue ids the Project's open decisions block.
    fn waiting(&self) -> HashSet<String> {
        let decisions = match self.store.list_decisions(Some(DecisionState::Open)) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(project = %self.project_id, error = %e, "reading open decisions failed");
                return HashSet::new();
            }
        };
        decisions
            .into_iter()
            .filter(|d| d.project_id == self.project_id)
            .flat_map(|d| d.brief.blocks)
            .map(|b| b.trim().to_string())
            .collect()
    }
}

/// Marks a record as a decision and holds back what an open decision blocks.
pub fn fold(i: &mut Issue, waiting: &HashSet<String>) {
    if i.labels
        .iter()
        .any(|l| l.eq_ignore_ascii_case(DECISION_LABEL))
    {
        i.issue_type = DECISION_LABEL.into();
        i.ready = false;
    }
    if i.status != "closed" && waiting.contains(&i.id) {
        i.ready = false;
        i.blocked = true;
    }
}

#[async_trait]
impl IssueProvider for Decided {
    fn kind(&self) -> IssueProviderKind {
        self.inner.kind()
    }

    async fn list(&self) -> Result<Vec<Issue>, IssueError> {
        let mut list = self.inner.list().await?;
        let waiting = self.waiting();
        for i in &mut list {
            fold(i, &waiting);
        }
        Ok(list)
    }

    async fn get(&self, id: &str) -> Result<IssueDetail, IssueError> {
        let mut d = self.inner.get(id).await?;
        fold(&mut d.issue, &self.waiting());
        Ok(d)
    }

    async fn status(&self, id: &str) -> Result<String, IssueError> {
        self.inner.status(id).await
    }

    async fn open_children(&self, id: &str) -> Result<Vec<String>, IssueError> {
        self.inner.open_children(id).await
    }

    async fn create(
        &self,
        drafts: &[DraftIssue],
        by: &Authorship,
    ) -> Result<BTreeMap<String, String>, IssueError> {
        self.inner.create(drafts, by).await
    }

    async fn update(
        &self,
        id: &str,
        patch: &IssuePatch,
        by: &Authorship,
    ) -> Result<(), IssueError> {
        self.inner.update(id, patch, by).await
    }

    async fn link(&self, id: &str, kind: IssueLinkKind, to: &str) -> Result<(), IssueError> {
        self.inner.link(id, kind, to).await
    }

    async fn unlink(&self, id: &str, to: &str) -> Result<(), IssueError> {
        self.inner.unlink(id, to).await
    }

    fn forget(&self) {
        self.inner.forget()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: &str, labels: &[&str]) -> Issue {
        Issue {
            id: id.into(),
            title: id.into(),
            description: String::new(),
            status: "open".into(),
            priority: 2,
            issue_type: "task".into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            assignee: None,
            owner: None,
            created_by: None,
            created_at: String::new(),
            updated_at: String::new(),
            closed_at: None,
            external_ref: None,
            blocked_by: Vec::new(),
            ready: true,
            blocked: false,
        }
    }

    #[test]
    fn records_and_what_decisions_block_are_not_ready() {
        let waiting: HashSet<String> = ["app#2".to_string()].into();
        let mut record = issue("app#1", &["Decision"]);
        fold(&mut record, &waiting);
        assert_eq!(record.issue_type, "decision");
        assert!(!record.ready);
        let mut held = issue("app#2", &[]);
        fold(&mut held, &waiting);
        assert!(!held.ready && held.blocked);
        let mut free = issue("app#3", &[]);
        fold(&mut free, &waiting);
        assert!(free.ready && !free.blocked);
    }
}
