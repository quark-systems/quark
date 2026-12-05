//! Artifacts: documents, pages, diagrams, images, data and files the
//! coordinator, a worker or the user added to a Project's library. Every
//! change is a new version.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// What an artifact holds, which picks its viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryKind {
    /// Markdown.
    Doc,
    /// One self-contained HTML file, shown in a sandboxed frame.
    Page,
    /// Mermaid or SVG.
    Diagram,
    /// PNG, JPEG, GIF or WebP.
    Image,
    /// CSV or a JSON array, shown as a table.
    Data,
    /// Anything else: a zip, a video, a log, a PDF.
    File,
}

impl LibraryKind {
    pub const ALL: [LibraryKind; 6] = [
        LibraryKind::Doc,
        LibraryKind::Page,
        LibraryKind::Diagram,
        LibraryKind::Image,
        LibraryKind::Data,
        LibraryKind::File,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            LibraryKind::Doc => "doc",
            LibraryKind::Page => "page",
            LibraryKind::Diagram => "diagram",
            LibraryKind::Image => "image",
            LibraryKind::Data => "data",
            LibraryKind::File => "file",
        }
    }

    pub fn parse(s: &str) -> Option<LibraryKind> {
        let s = s.trim().to_ascii_lowercase();
        LibraryKind::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// An artifact in a Project's library, at its current version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Artifact {
    /// `art_…`, kept in the artifact's `artifact.yaml`.
    pub id: String,
    pub project_id: String,
    /// Its folder under the Project repo's `library/`; publishing to the
    /// same slug makes a new version.
    pub slug: String,
    pub title: String,
    pub kind: LibraryKind,
    /// One line on what it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// `coordinator`, `task:<task id>` or `user`.
    pub created_by: String,
    /// The task whose worker made it, when a worker did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The current version's number (the first is 1).
    pub current_version: i64,
    /// The current version's file name, e.g. `plan.md`.
    pub file_name: String,
    /// The current version's MIME type.
    pub mime: String,
    /// The current version's size in bytes.
    pub bytes: i64,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One version of an artifact: one commit to the Project repo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArtifactVersion {
    pub artifact_id: String,
    /// 1 for the first.
    pub n: i64,
    /// Path in the Project repo, e.g. `library/migration-plan/plan.md`.
    pub path: String,
    pub bytes: i64,
    /// SHA-256 of the content, hex.
    pub sha256: String,
    pub mime: String,
    /// What changed, in a line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// `coordinator`, `task:<task id>` or `user`.
    pub created_by: String,
    /// The Project repo commit holding it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Kept through Git LFS.
    #[serde(default)]
    pub lfs: bool,
    pub created_at: String,
}

/// Payload of `artifact.published` (a new artifact) and `artifact.updated`
/// (a new version, or a rename, pin or archive).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArtifactChanged {
    pub artifact: Artifact,
    /// The version that was added, when one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<ArtifactVersion>,
}

/// Rename, pin, archive or summarize an artifact. Absent fields stay.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UpdateArtifact {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
    /// `true` archives it, `false` brings it back.
    #[serde(default)]
    pub archived: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip() {
        for k in LibraryKind::ALL {
            assert_eq!(LibraryKind::parse(k.as_str()), Some(k));
            assert_eq!(
                serde_json::to_string(&k).unwrap(),
                format!("\"{}\"", k.as_str())
            );
        }
        assert_eq!(LibraryKind::parse(" Doc "), Some(LibraryKind::Doc));
        assert_eq!(LibraryKind::parse("canvas"), None);
    }
}

/// Where the library's pages load: a loopback origin apart from the API's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtifactSandbox {
    /// `http://127.0.0.1:<port>`; null when the sandbox is not running, and
    /// pages show as static documents. A page's version `n` is at
    /// `<origin>/<project id>/<artifact id>/<n>`.
    pub origin: Option<String>,
}
