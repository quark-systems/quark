//! Publishing to the Project's library.
//!
//! The MCP `artifact` tool hands quarkd a file in the worker's worktree;
//! quarkd copies it at call time (worktrees are reused and swept), commits
//! it to the Project repo's `library/` and answers with what it became. A
//! worker without MCP writes `artifact [path=docs/plan.md]: Migration plan`
//! to its status file instead ([`crate::file`]); the supervisor has the file
//! kept ([`ArtifactSink::keep`]) as soon as it reads the line.

use std::path::Path;

use async_trait::async_trait;
use quark_core::{HostId, ProjectId, Result, TaskId};

/// Where an artifact's content is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactSource {
    /// A file, relative to the worker's worktree.
    Path(String),
    /// The text itself, and the file name to keep it under.
    Text { name: String, content: String },
}

impl Default for ArtifactSource {
    fn default() -> Self {
        Self::Path(String::new())
    }
}

/// What the worker asked to publish.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtifactRequest {
    /// The file, relative to the worker's worktree, or the text itself.
    pub source: ArtifactSource,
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

    /// The Project's library, one line per artifact, narrowed to the words
    /// `q` and to `kind`.
    async fn list(
        &self,
        _project: &ProjectId,
        _task: &TaskId,
        _q: Option<String>,
        _kind: Option<String>,
    ) -> Result<String> {
        Err(quark_core::CoreError::Unsupported(
            "this Quark has no library to read".into(),
        ))
    }

    /// Artifact `id` (or slug) as text, at `version` or its current one.
    async fn read(
        &self,
        _project: &ProjectId,
        _task: &TaskId,
        _id: &str,
        _version: Option<i64>,
    ) -> Result<String> {
        Err(quark_core::CoreError::Unsupported(
            "this Quark has no library to read".into(),
        ))
    }

    /// Keep a copy of the file an `artifact` status line names, until the
    /// line is published: the worktree (on worker host `host`, `None` for
    /// this machine) may be given back before then.
    async fn keep(
        &self,
        _project: &ProjectId,
        _task: &TaskId,
        _host: Option<&HostId>,
        _worktree: &Path,
        _path: &str,
    ) -> Result<()> {
        Ok(())
    }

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
