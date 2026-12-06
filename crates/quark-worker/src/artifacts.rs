//! Publishing to the Project's library.
//!
//! The MCP `artifact` tool hands quarkd a file in the worker's worktree;
//! quarkd copies it at call time (worktrees are reused and swept), commits
//! it to the Project repo's `library/` and answers with what it became. A
//! worker without MCP writes `artifact [path=docs/plan.md]: Migration plan`
//! to its status file instead ([`crate::file`]).

use async_trait::async_trait;
use quark_core::{ProjectId, Result, TaskId};

/// What the worker asked to publish.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtifactRequest {
    /// The file, relative to the worker's worktree.
    pub path: String,
    pub title: Option<String>,
    /// `doc`, `page`, `diagram`, `image`, `data` or `file`.
    pub kind: Option<String>,
    /// The artifact to add a version to; derived from the title when absent.
    pub slug: Option<String>,
    /// What changed, in a line.
    pub note: Option<String>,
    /// What it is, in a line.
    pub summary: Option<String>,
}

/// Publishes a worker's file. quarkd implements it over the Project repo.
#[async_trait]
pub trait ArtifactSink: Send + Sync {
    /// Publish `req` for `task` and say what it became, in a line.
    async fn publish(
        &self,
        project: &ProjectId,
        task: &TaskId,
        req: ArtifactRequest,
    ) -> Result<String>;

    /// Mark comment `id` on one of the Project's artifacts addressed by
    /// `task`'s worker, saying what was done.
    async fn resolve_comment(
        &self,
        _project: &ProjectId,
        _task: &TaskId,
        _id: &str,
        _note: Option<String>,
    ) -> Result<String> {
        Err(quark_core::CoreError::Unsupported(
            "this Quark has no library comments".into(),
        ))
    }
}
