//! Clean-up for secrets left behind by Projects deleted before
//! deletion removed their secrets. A leftover is a `project_secrets`
//! row whose Project has no row: archived, provisioning and moved
//! Projects still have one, so their secrets are never touched.
//!
//! Only a core with Quark Cloud runs this (off a Quark Cluster there
//! is no edge to remove a secret from). The first pass runs a minute
//! after start, so startup is not slowed. When nothing is left the
//! task ends; when a pass fails it backs off from an hour up to a
//! day, so an outage does not write an audit entry per attempt.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::api::{db, AppState};
use crate::project_secrets as ps;
use crate::store::ProjectSecretRow;

/// How long after start the first pass runs.
pub const FIRST_RUN: Duration = Duration::from_secs(60);
/// The shortest wait after a failed pass.
const FIRST_RETRY: Duration = Duration::from_secs(60 * 60);
/// The longest wait after a failed pass.
const MAX_RETRY: Duration = Duration::from_secs(24 * 60 * 60);

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// Rows removed.
    pub removed: usize,
    /// The list of leftovers could not be read.
    pub list_failed: bool,
    /// The edge could not be reached; the pass stopped at once.
    pub edge_failed: bool,
    /// A local value could not be removed; its row stays.
    pub local_failed: bool,
    /// A Project could not be asked about; its secret stays.
    pub read_failed: bool,
}

impl Pass {
    fn failed(&self) -> bool {
        self.list_failed || self.edge_failed || self.local_failed || self.read_failed
    }
}

/// What a Project-existence answer means for one secret.
#[derive(Debug, PartialEq, Eq)]
enum Existence {
    /// No Project: removing the secret is allowed.
    Absent,
    /// A Project exists: keep the secret.
    Present,
    /// The store could not be asked: keep the secret.
    Unknown,
}

fn decide(exists: Result<bool, ()>) -> Existence {
    match exists {
        Ok(true) => Existence::Present,
        Ok(false) => Existence::Absent,
        Err(()) => Existence::Unknown,
    }
}

pub struct OrphanSecrets {
    state: AppState,
    cloud: Arc<dyn ps::Cloud>,
    /// Secrets already reported (audit `failed` and a log line with
    /// ids) in this process. Later failures are counted only.
    reported: HashSet<String>,
    /// When each secret was last tried in this process. Tried
    /// secrets go after never-tried ones, longest-ago first, so
    /// one refused for good does not block the rest for good.
    last_tried: std::collections::HashMap<String, tokio::time::Instant>,
    /// Later failures in the current pass, for the count-only log.
    later_failures: usize,
}

impl OrphanSecrets {
    pub fn new(state: AppState, cloud: Arc<dyn ps::Cloud>) -> Self {
        Self {
            state,
            cloud,
            reported: HashSet::new(),
            last_tried: std::collections::HashMap::new(),
            later_failures: 0,
        }
    }

    pub async fn run(self) {
        tokio::time::sleep(FIRST_RUN).await;
        let mut retry = FIRST_RETRY;
        let mut this = self;
        loop {
            let pass = this.pass().await;
            if pass.failed() {
                tokio::time::sleep(retry).await;
                retry = retry.saturating_mul(2).min(MAX_RETRY);
                continue;
            }
            if pass.removed == 0 {
                return; // Nothing left over.
            }
            // Everything found was removed; confirm nothing remains
            // before ending, in case one appeared meanwhile. A read
            // error here is a failed pass, not "nothing left".
            match db(&this.state, |s| s.orphan_project_secrets()).await {
                Ok(rows) if rows.is_empty() => return,
                Ok(_) => {
                    tokio::time::sleep(retry).await;
                    retry = retry.saturating_mul(2).min(MAX_RETRY);
                }
                Err(e) => {
                    tracing::warn!(error = ?e, "could not confirm the orphaned secrets are gone");
                    tokio::time::sleep(retry).await;
                    retry = retry.saturating_mul(2).min(MAX_RETRY);
                }
            }
        }
    }

    pub async fn pass(&mut self) -> Pass {
        let rows = match db(&self.state, |s| s.orphan_project_secrets()).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = ?e, "could not list orphaned project secrets");
                return Pass {
                    list_failed: true,
                    ..Pass::default()
                };
            }
        };
        // Never-tried secrets first; tried ones longest-ago first,
        // so one refused for good does not block the rest.
        let mut ordered: Vec<ProjectSecretRow> = rows;
        ordered.sort_by_key(|row| std::cmp::Reverse(self.last_tried.contains_key(&key(row))));
        ordered.sort_by_key(|row| self.last_tried.get(&key(row)).copied());
        let mut pass = Pass::default();
        self.later_failures = 0;
        for row in ordered {
            self.last_tried
                .insert(key(&row), tokio::time::Instant::now());
            match self.remove_one(&row).await {
                Removed::Done => pass.removed += 1,
                Removed::EdgeFailed => {
                    pass.edge_failed = true;
                    break; // The edge is unreachable: try no more rows.
                }
                Removed::LocalFailed => {
                    pass.local_failed = true;
                }
                Removed::ReadFailed => {
                    pass.read_failed = true;
                    break; // The store is unreadable: try no more rows.
                }
                Removed::Gone => {}
            }
        }
        if pass.failed() && pass.removed == 0 {
            tracing::warn!(
                count = self.later_failures,
                edge_failed = pass.edge_failed,
                local_failed = pass.local_failed,
                read_failed = pass.read_failed,
                "could not clean up secrets of deleted Projects"
            );
        } else if pass.removed > 0 {
            tracing::info!(
                removed = pass.removed,
                edge_failed = pass.edge_failed,
                local_failed = pass.local_failed,
                read_failed = pass.read_failed,
                "cleaned up secrets of deleted Projects"
            );
        }
        pass
    }

    async fn remove_one(&mut self, row: &ProjectSecretRow) -> Removed {
        // Check right before asking the edge, and only a clear
        // "not found" may lead to removal: any other error keeps
        // the secret and ends the pass.
        let pid = row.project_id.clone();
        let exists = db(&self.state, move |s| s.project_exists(&pid)).await;
        match decide(exists.map_err(|_| ())) {
            Existence::Present => return Removed::Gone,
            Existence::Unknown => {
                if !self
                    .report_failed(row, "could not ask whether the Project exists")
                    .await
                {
                    self.later_failures += 1;
                }
                return Removed::ReadFailed;
            }
            Existence::Absent => {}
        }
        if let Err(e) = self.cloud.remove(&row.project_id, &row.id).await {
            if !self
                .report_failed(row, &format!("Quark Cloud didn't remove the secret: {e:#}"))
                .await
            {
                self.later_failures += 1;
            }
            return Removed::EdgeFailed;
        }
        if row.mode == "value" {
            if let Err(e) = self
                .state
                .accounts
                .credentials()
                .secrets()
                .delete(&ps::service(&row.project_id, &row.id))
                .await
            {
                if !self
                    .report_failed(row, &format!("could not forget the secret's value: {e}"))
                    .await
                {
                    self.later_failures += 1;
                }
                return Removed::LocalFailed;
            }
        }
        // The row goes only if the Project still does not exist.
        let pid = row.project_id.clone();
        let sid = row.id.clone();
        let deleted = db(&self.state, move |s| {
            s.delete_project_secret_if_no_project(&pid, &sid)
        })
        .await;
        match deleted {
            Ok(true) => {
                self.record_done(row).await;
                Removed::Done
            }
            Ok(false) => Removed::Gone,
            Err(e) => {
                if !self
                    .report_failed(row, &format!("could not drop the secret's row: {e:?}"))
                    .await
                {
                    self.later_failures += 1;
                }
                Removed::LocalFailed
            }
        }
    }

    /// Whether this was the secret's first failure in this process.
    async fn report_failed(&mut self, row: &ProjectSecretRow, why: &str) -> bool {
        if self.reported.insert(key(row)) {
            tracing::warn!(project = %row.project_id, secret = %row.id, "{why}");
            let audit = crate::api::audit::AuditCall::new(None, None);
            audit
                .record_after(
                    &self.state,
                    audit.record(
                        "project_secret",
                        "delete_failed",
                        row.id.clone(),
                        Some(row.project_id.clone()),
                    ),
                )
                .await;
            true
        } else {
            false
        }
    }

    async fn record_done(&self, row: &ProjectSecretRow) {
        let audit = crate::api::audit::AuditCall::new(None, None);
        audit
            .record_after(
                &self.state,
                audit.record(
                    "project_secret",
                    "deleted",
                    row.id.clone(),
                    Some(row.project_id.clone()),
                ),
            )
            .await;
    }
}

fn key(row: &ProjectSecretRow) -> String {
    format!("{}/{}", row.project_id, row.id)
}

enum Removed {
    Done,
    EdgeFailed,
    LocalFailed,
    ReadFailed,
    Gone,
}

/// Spawns the clean-up when a Quark Cloud is configured. Without one
/// there is no edge, so nothing is spawned. Returns the task's
/// handle, for the caller to keep with its other tasks.
pub fn spawn(
    state: AppState,
    cloud: Option<Arc<dyn ps::Cloud>>,
) -> Option<tokio::task::JoinHandle<()>> {
    cloud.map(|cloud| tokio::spawn(OrphanSecrets::new(state, cloud).run()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clear_absent_allows_removal() {
        assert_eq!(decide(Ok(false)), Existence::Absent);
        assert_eq!(decide(Ok(true)), Existence::Present);
        assert_eq!(decide(Err(())), Existence::Unknown);
    }
}
