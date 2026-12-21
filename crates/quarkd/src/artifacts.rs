//! A Project's library: artifacts the coordinator, workers and the user
//! publish, kept in the Project repo's `library/` with every version in git.
//!
//! ```text
//! library/<slug>/artifact.yaml   id, title, kind, summary, who made it, the file
//! library/<slug>/<file>          the current version's content
//! ```
//!
//! Each version is one commit on `main` that writes the content (and
//! `artifact.yaml`), with trailers saying which version it is and who made
//! it, so the index in `quark.db` can be rebuilt from git alone
//! ([`reindex`]). Images, binary files and anything over [`LFS_BYTES`] go
//! through Git LFS: the commit holds a pointer, the bytes sit in the bare
//! repo's `lfs/objects`, and every version stays in history. Without
//! `git lfs` on the machine they go into git as they are.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use quark_core::{CoreError, HostId};
use quark_systems::{Artifact, ArtifactChanged, ArtifactVersion, LibraryKind};
use sha2::{Digest, Sha256};

use crate::project_repo::{self, FileChange, RepoError};
use crate::store::{PendingArtifact, Store, StoreError};
use crate::worker_files::WorkerFiles;

/// The Project repo directory that holds the library.
pub const LIBRARY_DIR: &str = "library";
/// The metadata file in each artifact's directory.
pub const META_FILE: &str = "artifact.yaml";
/// Largest version accepted, in bytes (the same as attachments).
pub const MAX_BYTES: usize = 25 * 1024 * 1024;
/// Versions larger than this go through Git LFS.
pub const LFS_BYTES: usize = 5 * 1024 * 1024;
/// Longest slug.
pub const MAX_SLUG: usize = 64;
/// Longest title, note or summary, in characters.
pub const MAX_LINE: usize = 200;

const SCHEMA: &str = "quark.artifact.v1";
const TRAILER_ID: &str = "Quark-Artifact";
const TRAILER_VERSION: &str = "Quark-Artifact-Version";
const TRAILER_BY: &str = "Quark-Artifact-By";
const TRAILER_NOTE: &str = "Quark-Artifact-Note";
const TRAILER_BYTES: &str = "Quark-Artifact-Bytes";
const TRAILER_SHA: &str = "Quark-Artifact-Sha256";

#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error("{0}")]
    Invalid(String),
    #[error("the Project has no Project repo to keep its library in")]
    NoProjectRepo,
    #[error("{0}")]
    NotFound(String),
    /// A new version based on one that is no longer current.
    #[error("{0}")]
    Stale(String),
    #[error("the Project repo: {0}")]
    Repo(#[from] RepoError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<ArtifactError> for quark_core::CoreError {
    fn from(e: ArtifactError) -> Self {
        use quark_core::CoreError;
        match e {
            ArtifactError::Invalid(m) | ArtifactError::Stale(m) => CoreError::Invalid(m),
            ArtifactError::NotFound(m) => CoreError::NotFound(m),
            ArtifactError::NoProjectRepo => CoreError::Invalid(e.to_string()),
            ArtifactError::Store(StoreError::NotFound) => {
                CoreError::NotFound("no such artifact".into())
            }
            other => CoreError::Backend(other.to_string()),
        }
    }
}

/// Who makes a version: `coordinator`, `user`, or a task's worker.
pub fn by_task(task_id: &str) -> String {
    format!("task:{task_id}")
}

/// A version to publish.
#[derive(Debug, Clone, Default)]
pub struct NewVersion {
    /// The artifact's slug; derived from the title or file name when absent.
    /// Publishing to a slug that exists makes a new version of it.
    pub slug: Option<String>,
    pub title: Option<String>,
    pub kind: Option<LibraryKind>,
    pub summary: Option<String>,
    /// What changed, in a line.
    pub note: Option<String>,
    /// `coordinator`, `user` or `task:<id>`.
    pub created_by: String,
    pub task_id: Option<String>,
    /// The file's name, e.g. `plan.md`; picks the kind when none is given.
    pub file_name: String,
    pub body: Vec<u8>,
    /// The version the change was made on; refused when it is not the
    /// current one.
    pub base: Option<i64>,
    /// The status line it came from.
    pub task_event_id: Option<i64>,
}

/// A slug from `s`: lowercase ASCII letters, digits and single dashes, at
/// most [`MAX_SLUG`] long; `None` when nothing is left.
pub fn slugify(s: &str) -> Option<String> {
    let mut slug = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= MAX_SLUG {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    (!slug.is_empty()).then_some(slug)
}

/// Whether `s` is a slug as [`slugify`] makes them.
pub fn valid_slug(s: &str) -> bool {
    slugify(s).as_deref() == Some(s)
}

fn extension(file_name: &str) -> String {
    Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// The kind a file reads as when its producer does not say.
pub fn infer_kind(file_name: &str, body: &[u8]) -> LibraryKind {
    match extension(file_name).as_str() {
        "md" | "markdown" => LibraryKind::Doc,
        "html" | "htm" => LibraryKind::Page,
        "mmd" | "mermaid" | "svg" => LibraryKind::Diagram,
        "png" | "jpg" | "jpeg" | "gif" | "webp" => LibraryKind::Image,
        "csv" | "tsv" => LibraryKind::Data,
        "json" => {
            let array = std::str::from_utf8(body)
                .map(|t| t.trim_start().starts_with('['))
                .unwrap_or(false);
            if array {
                LibraryKind::Data
            } else {
                LibraryKind::File
            }
        }
        _ => LibraryKind::File,
    }
}

/// The MIME type served for a file name.
pub fn mime_of(file_name: &str) -> &'static str {
    match extension(file_name).as_str() {
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "mmd" | "mermaid" => "text/vnd.mermaid; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "json" => "application/json",
        "txt" | "log" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// Whether a version is kept through Git LFS: images, binary files and
/// anything over [`LFS_BYTES`].
pub fn wants_lfs(kind: LibraryKind, body: &[u8]) -> bool {
    body.len() > LFS_BYTES
        || kind == LibraryKind::Image
        || (kind == LibraryKind::File && std::str::from_utf8(body).is_err())
}

/// A safe file name: the last path part, without control characters or
/// a leading dot, and never `artifact.yaml`.
pub fn clean_file_name(name: &str) -> Result<String, ArtifactError> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let ok = !base.is_empty()
        && base.len() <= 128
        && !base.starts_with('.')
        && base != META_FILE
        && !base.chars().any(|c| c.is_control() || c == ':');
    if ok {
        Ok(base.to_string())
    } else {
        Err(ArtifactError::Invalid(format!(
            "{name:?} is not a file name an artifact can have"
        )))
    }
}

/// One line of at most [`MAX_LINE`] characters, or an error naming `field`.
fn one_line(field: &str, s: Option<&str>) -> Result<Option<String>, ArtifactError> {
    let Some(s) = s.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.contains('\n') || s.chars().any(char::is_control) {
        return Err(ArtifactError::Invalid(format!("`{field}` is one line")));
    }
    if s.chars().count() > MAX_LINE {
        return Err(ArtifactError::Invalid(format!(
            "`{field}` is longer than {MAX_LINE} characters"
        )));
    }
    Ok(Some(s.to_string()))
}

/// A title for a file nobody named: a Markdown file's first heading, else
/// the file name without its extension.
fn default_title(file_name: &str, body: &[u8]) -> String {
    if matches!(extension(file_name).as_str(), "md" | "markdown") {
        if let Ok(text) = std::str::from_utf8(body) {
            if let Some(h) = text
                .lines()
                .find_map(|l| l.strip_prefix("# "))
                .map(str::trim)
                .filter(|h| !h.is_empty())
            {
                return h.chars().take(MAX_LINE).collect();
            }
        }
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let words = stem.replace(['-', '_'], " ");
    let mut c = words.trim().chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => "Untitled".into(),
    }
}

/// A YAML double-quoted scalar.
fn q(s: &str) -> String {
    serde_json::to_string(s).expect("strings serialize")
}

fn q_opt(s: Option<&str>) -> String {
    s.map_or_else(|| "null".into(), q)
}

/// What `artifact.yaml` says.
#[derive(Debug, Clone, PartialEq)]
struct Meta {
    id: String,
    title: String,
    kind: LibraryKind,
    summary: Option<String>,
    created_by: String,
    task_id: Option<String>,
    created_at: String,
    file: String,
}

fn render_meta(m: &Meta) -> String {
    format!(
        "schema: {}\nid: {}\ntitle: {}\nkind: {}\nsummary: {}\ncreated_by: {}\ntask: {}\ncreated_at: {}\nfile: {}\n",
        q(SCHEMA),
        q(&m.id),
        q(&m.title),
        q(m.kind.as_str()),
        q_opt(m.summary.as_deref()),
        q(&m.created_by),
        q_opt(m.task_id.as_deref()),
        q(&m.created_at),
        q(&m.file),
    )
}

fn parse_meta(body: &str) -> Option<Meta> {
    let mut get = std::collections::HashMap::new();
    for line in body.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            let parsed = serde_json::from_str::<Option<String>>(v)
                .ok()
                .flatten()
                .or_else(|| (!v.is_empty() && v != "null").then(|| v.to_string()));
            if let Some(v) = parsed {
                get.insert(k.trim().to_string(), v);
            }
        }
    }
    let id = get.remove("id")?;
    let file = get.remove("file")?;
    Some(Meta {
        id,
        title: get.remove("title").unwrap_or_else(|| file.clone()),
        kind: get
            .get("kind")
            .and_then(|k| LibraryKind::parse(k))
            .unwrap_or(LibraryKind::File),
        summary: get.remove("summary"),
        created_by: get.remove("created_by").unwrap_or_else(|| "user".into()),
        task_id: get.remove("task"),
        created_at: get.remove("created_at").unwrap_or_default(),
        file,
    })
}

/// The `.gitattributes` line that keeps `rel` in Git LFS.
fn lfs_line(rel: &str) -> String {
    // Spaces in a path are escaped as git's attribute patterns read them.
    format!(
        "/{} filter=lfs diff=lfs merge=lfs -text",
        rel.replace(' ', "[[:space:]]")
    )
}

fn sha256_hex(body: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(body);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Where the Project's library lives: its bare repo and checkout.
#[derive(Debug, Clone)]
pub struct RepoPaths {
    pub bare: PathBuf,
    pub checkout: PathBuf,
}

/// The Project's bare repo and checkout, or [`ArtifactError::NoProjectRepo`].
pub fn repo_paths(project: &quark_systems::Project) -> Result<RepoPaths, ArtifactError> {
    match (&project.project_repo_path, &project.workspace_path) {
        (Some(bare), Some(ws)) => Ok(RepoPaths {
            bare: PathBuf::from(bare),
            checkout: Path::new(ws).join("project"),
        }),
        _ => Err(ArtifactError::NoProjectRepo),
    }
}

/// Publish a version: commit it to the Project repo and record it in the
/// index, which emits `artifact.published` or `artifact.updated`. One
/// commit to a Project repo at a time ([`project_repo::COMMITTING`]).
/// Seconds within which an agent's republish amends its newest version.
pub const AMEND_SECS: i64 = 120;

/// Whether `then` is at most `secs` before `now` (both RFC 3339).
fn within(then: &str, now: &str, secs: i64) -> bool {
    let parse = |t: &str| {
        time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
    };
    match (parse(then), parse(now)) {
        (Some(a), Some(b)) => (b - a).whole_seconds() <= secs,
        _ => false,
    }
}

pub async fn publish(
    store: &Arc<Store>,
    project_id: &str,
    v: NewVersion,
) -> Result<ArtifactChanged, ArtifactError> {
    let _one = project_repo::COMMITTING.lock().await;
    let store = store.clone();
    let project_id = project_id.to_string();
    tokio::task::spawn_blocking(move || publish_blocking(&store, &project_id, v))
        .await
        .map_err(|e| ArtifactError::Invalid(format!("publishing stopped: {e}")))?
}

fn publish_blocking(
    store: &Store,
    project_id: &str,
    v: NewVersion,
) -> Result<ArtifactChanged, ArtifactError> {
    if v.body.len() > MAX_BYTES {
        return Err(ArtifactError::Invalid(format!(
            "the file is larger than {} MB",
            MAX_BYTES / (1024 * 1024)
        )));
    }
    let file_name = clean_file_name(&v.file_name)?;
    let title = one_line("title", v.title.as_deref())?;
    let summary = one_line("summary", v.summary.as_deref())?;
    let note = one_line("note", v.note.as_deref())?;
    let project = store.get_project(project_id)?;
    let paths = repo_paths(&project)?;

    let slug = match v.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if valid_slug(s) => s.to_string(),
        Some(s) => {
            return Err(ArtifactError::Invalid(format!(
                "slug {s:?} must be lowercase letters, digits and dashes, at most {MAX_SLUG} long, such as {:?}",
                slugify(s).unwrap_or_else(|| "migration-plan".into())
            )))
        }
        None => title
            .as_deref()
            .and_then(slugify)
            .or_else(|| {
                slugify(
                    Path::new(&file_name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&file_name),
                )
            })
            .unwrap_or_else(|| "artifact".into()),
    };
    let existing = match store.get_artifact(project_id, &slug) {
        Ok(a) => Some(a),
        Err(StoreError::NotFound) => None,
        Err(e) => return Err(e.into()),
    };
    if let (Some(base), Some(a)) = (v.base, &existing) {
        if base != a.current_version {
            return Err(ArtifactError::Stale(format!(
                "version {base} is not current: {} is at version {}",
                a.title, a.current_version
            )));
        }
    }
    let kind = v
        .kind
        .or(existing.as_ref().map(|a| a.kind))
        .unwrap_or_else(|| infer_kind(&file_name, &v.body));
    let now = crate::now_rfc3339();
    // An agent republishing within the amend window, with no note, replaces
    // its own newest version instead of adding one, so a page refreshed every
    // minute does not flood the history. People's edits, and versions with a
    // note saying what changed, always add a version.
    let amend = existing.as_ref().is_some_and(|a| {
        v.created_by != "user"
            && v.base.is_none()
            && note.is_none()
            && store
                .artifact_version(&a.id, a.current_version)
                .is_ok_and(|last| {
                    last.created_by == v.created_by && within(&last.created_at, &now, AMEND_SECS)
                })
    });
    let n = existing
        .as_ref()
        .map_or(1, |a| a.current_version + i64::from(!amend));
    let meta = Meta {
        id: existing
            .as_ref()
            .map(|a| a.id.clone())
            .unwrap_or_else(|| format!("art_{}", uuid::Uuid::now_v7().simple())),
        title: title
            .or(existing.as_ref().map(|a| a.title.clone()))
            .unwrap_or_else(|| default_title(&file_name, &v.body)),
        kind,
        summary: summary.or(existing.as_ref().and_then(|a| a.summary.clone())),
        created_by: existing
            .as_ref()
            .map(|a| a.created_by.clone())
            .unwrap_or_else(|| v.created_by.clone()),
        task_id: existing
            .as_ref()
            .map(|a| a.task_id.clone())
            .unwrap_or_else(|| v.task_id.clone()),
        created_at: existing
            .as_ref()
            .map(|a| a.created_at.clone())
            .unwrap_or_else(|| now.clone()),
        file: file_name.clone(),
    };

    let dir = format!("{LIBRARY_DIR}/{slug}");
    let rel = format!("{dir}/{file_name}");
    let mut changes = vec![
        FileChange {
            rel: rel.clone(),
            body: Some(v.body.clone()),
        },
        FileChange {
            rel: format!("{dir}/{META_FILE}"),
            body: Some(render_meta(&meta).into_bytes()),
        },
    ];
    if let Some(old) = existing.as_ref().filter(|a| a.file_name != file_name) {
        changes.push(FileChange {
            rel: format!("{dir}/{}", old.file_name),
            body: None,
        });
    }
    let lfs = wants_lfs(kind, &v.body) && {
        // The checkout must exist before LFS is set up in it.
        project_repo::update_checkout(&paths.bare, &paths.checkout)?;
        project_repo::ensure_lfs(&paths.checkout)
    };
    if lfs {
        let attrs = paths.checkout.join(".gitattributes");
        let mut text = std::fs::read_to_string(&attrs).unwrap_or_default();
        let line = lfs_line(&rel);
        if !text.lines().any(|l| l == line) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&line);
            text.push('\n');
            changes.push(FileChange {
                rel: ".gitattributes".into(),
                body: Some(text.into_bytes()),
            });
        }
    }
    let sha256 = sha256_hex(&v.body);
    let mut message = format!(
        "{} {} (v{n}{})\n\n",
        if n == 1 && !amend {
            "Publish"
        } else {
            "Update"
        },
        meta.title,
        if amend { ", amended" } else { "" }
    );
    if let Some(note) = &note {
        message.push_str(&format!("{note}\n\n"));
    }
    message.push_str(&format!(
        "{TRAILER_ID}: {}\n{TRAILER_VERSION}: {n}\n{TRAILER_BY}: {}\n{TRAILER_BYTES}: {}\n{TRAILER_SHA}: {sha256}\n",
        meta.id,
        v.created_by,
        v.body.len()
    ));
    if let Some(note) = &note {
        message.push_str(&format!("{TRAILER_NOTE}: {note}\n"));
    }
    let commit = project_repo::commit_files(&paths.bare, &paths.checkout, &changes, &message)?;
    let mime = mime_of(&file_name).to_string();
    let artifact = Artifact {
        id: meta.id.clone(),
        project_id: project_id.to_string(),
        slug,
        title: meta.title,
        kind,
        summary: meta.summary,
        created_by: meta.created_by,
        task_id: meta.task_id,
        current_version: n,
        file_name,
        mime: mime.clone(),
        bytes: v.body.len() as i64,
        pinned: existing.as_ref().is_some_and(|a| a.pinned),
        archived_at: None,
        created_at: meta.created_at,
        updated_at: now.clone(),
    };
    let version = ArtifactVersion {
        artifact_id: meta.id,
        n,
        path: rel,
        bytes: v.body.len() as i64,
        sha256,
        mime,
        note,
        created_by: v.created_by,
        commit,
        lfs,
        created_at: now,
    };
    let changed = store.record_artifact_version(&artifact, &version, v.task_event_id)?;
    if existing.as_ref().is_some_and(|a| a.archived_at.is_some()) {
        // A new version brings an archived artifact back.
        store.update_artifact(project_id, &artifact.id, None, None, None, Some(false))?;
    }
    Ok(changed)
}

/// Commit a new title or summary to the artifact's `artifact.yaml`, then
/// update the index.
pub async fn retitle(
    store: &Arc<Store>,
    project_id: &str,
    id: &str,
    title: Option<String>,
    summary: Option<String>,
) -> Result<Artifact, ArtifactError> {
    let title = one_line("title", title.as_deref())?;
    let summary = one_line("summary", summary.as_deref())?;
    let _one = project_repo::COMMITTING.lock().await;
    let store = store.clone();
    let (project_id, id) = (project_id.to_string(), id.to_string());
    tokio::task::spawn_blocking(move || {
        let a = store.get_artifact(&project_id, &id)?;
        let project = store.get_project(&project_id)?;
        let paths = repo_paths(&project)?;
        let meta = Meta {
            id: a.id.clone(),
            title: title.clone().unwrap_or_else(|| a.title.clone()),
            kind: a.kind,
            summary: summary.clone().or(a.summary.clone()),
            created_by: a.created_by.clone(),
            task_id: a.task_id.clone(),
            created_at: a.created_at.clone(),
            file: a.file_name.clone(),
        };
        project_repo::commit_files(
            &paths.bare,
            &paths.checkout,
            &[FileChange {
                rel: format!("{LIBRARY_DIR}/{}/{META_FILE}", a.slug),
                body: Some(render_meta(&meta).into_bytes()),
            }],
            &format!("Rename artifact {} to {}", a.slug, meta.title),
        )?;
        Ok(store.update_artifact(
            &project_id,
            &a.id,
            title.as_deref(),
            summary.as_deref().map(Some),
            None,
            None,
        )?)
    })
    .await
    .map_err(|e| ArtifactError::Invalid(format!("renaming stopped: {e}")))?
}

/// The bytes of one version, with LFS content fetched.
pub fn read_version(
    project: &quark_systems::Project,
    v: &ArtifactVersion,
) -> Result<Vec<u8>, ArtifactError> {
    let paths = repo_paths(project)?;
    let commit = v
        .commit
        .as_deref()
        .ok_or_else(|| ArtifactError::NotFound("the version has no commit".into()))?;
    let bytes = project_repo::read_object(
        &paths.bare,
        &paths.checkout,
        &format!("{commit}:{}", v.path),
    )?;
    if project_repo::is_lfs_pointer(&bytes) {
        return Ok(project_repo::lfs_smudge(&paths.checkout, &bytes)?);
    }
    Ok(bytes)
}

/// Reads a file a worker or the coordinator named, inside `root`: the path
/// is relative to `root` (or absolute inside it), and a symlink that leads
/// out of it is refused. Returns the file name and its bytes.
pub fn read_inside(root: &Path, path: &str) -> Result<(String, Vec<u8>), ArtifactError> {
    let path = path.trim();
    if path.is_empty() {
        return Err(ArtifactError::Invalid("`path` is required".into()));
    }
    let root = root
        .canonicalize()
        .map_err(|e| ArtifactError::Invalid(format!("{}: {e}", root.display())))?;
    let given = Path::new(path);
    let joined = if given.is_absolute() {
        given.to_path_buf()
    } else {
        root.join(given)
    };
    let real = joined
        .canonicalize()
        .map_err(|e| ArtifactError::Invalid(format!("{path}: {e}")))?;
    if !real.starts_with(&root) {
        return Err(ArtifactError::Invalid(format!(
            "{path} is outside your working directory ({})",
            root.display()
        )));
    }
    let meta =
        std::fs::metadata(&real).map_err(|e| ArtifactError::Invalid(format!("{path}: {e}")))?;
    if !meta.is_file() {
        return Err(ArtifactError::Invalid(format!("{path} is not a file")));
    }
    if meta.len() as usize > MAX_BYTES {
        return Err(ArtifactError::Invalid(format!(
            "{path} is larger than {} MB",
            MAX_BYTES / (1024 * 1024)
        )));
    }
    let body = std::fs::read(&real).map_err(|e| ArtifactError::Invalid(format!("{path}: {e}")))?;
    let name = real
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    Ok((name, body))
}

/// The value of `[name=value]` in a status line's head (before the colon).
pub fn tag<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    let head = raw.split_once(':').map_or(raw, |(h, _)| h);
    let open = format!("[{name}=");
    let start = head.find(&open)? + open.len();
    let len = head[start..].find(']')?;
    Some(head[start..start + len].trim()).filter(|v| !v.is_empty())
}

/// Every artifact the Project repo's `main` holds, with its versions, read
/// from `artifact.yaml` files and the commits that touched each one.
pub fn scan(
    bare: &Path,
    project_id: &str,
) -> Result<Vec<(Artifact, Vec<ArtifactVersion>)>, RepoError> {
    let git = |args: &[&str]| project_repo::git(Some(bare), args);
    let tree = format!("main:{LIBRARY_DIR}");
    if git(&["rev-parse", "--verify", "--quiet", &tree]).is_err() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for line in git(&["ls-tree", &tree])?.lines() {
        // `<mode> <type> <sha>\t<name>`
        let Some((info, slug)) = line.split_once('\t') else {
            continue;
        };
        if !info.contains(" tree ") || !valid_slug(slug) {
            continue;
        }
        let dir = format!("{LIBRARY_DIR}/{slug}");
        let Ok(body) = git(&["show", &format!("main:{dir}/{META_FILE}")]) else {
            continue;
        };
        let Some(meta) = parse_meta(&body) else {
            tracing::warn!(
                project = project_id,
                slug,
                "artifact.yaml without an id or file"
            );
            continue;
        };
        let versions = scan_versions(bare, &dir, &meta)?;
        let Some(current) = versions.last().cloned() else {
            continue;
        };
        out.push((
            Artifact {
                id: meta.id.clone(),
                project_id: project_id.to_string(),
                slug: slug.to_string(),
                title: meta.title,
                kind: meta.kind,
                summary: meta.summary,
                created_by: meta.created_by,
                task_id: meta.task_id,
                current_version: current.n,
                file_name: meta.file,
                mime: current.mime.clone(),
                bytes: current.bytes,
                pinned: false,
                archived_at: None,
                created_at: if meta.created_at.is_empty() {
                    versions[0].created_at.clone()
                } else {
                    meta.created_at
                },
                updated_at: current.created_at.clone(),
            },
            versions,
        ));
    }
    Ok(out)
}

/// The versions of the artifact in `dir`, oldest first: each commit that
/// changed its content file.
fn scan_versions(bare: &Path, dir: &str, meta: &Meta) -> Result<Vec<ArtifactVersion>, RepoError> {
    let log = project_repo::git(
        Some(bare),
        &[
            "-c",
            "core.quotePath=false",
            "log",
            "--reverse",
            "--name-only",
            "--format=%x1e%H%x1f%aI%x1f%(trailers:unfold,only)%x1f",
            "main",
            "--",
            dir,
        ],
    )?;
    let meta_path = format!("{dir}/{META_FILE}");
    let mut versions: Vec<ArtifactVersion> = Vec::new();
    for record in log.split('\x1e').filter(|r| !r.trim().is_empty()) {
        let mut parts = record.split('\x1f');
        let (sha, date, trailers, names) = (
            parts.next().unwrap_or("").trim(),
            parts.next().unwrap_or("").trim(),
            parts.next().unwrap_or(""),
            parts.next().unwrap_or(""),
        );
        let Some(path) = names
            .lines()
            .map(str::trim)
            .find(|n| n.starts_with(&format!("{dir}/")) && *n != meta_path)
        else {
            continue;
        };
        // A commit that removed the file is not a version.
        let object = format!("{sha}:{path}");
        let Ok(stored) = project_repo::read_object(bare, bare, &object) else {
            continue;
        };
        let trailer = |key: &str| {
            trailers.lines().find_map(|l| {
                l.strip_prefix(key)
                    .and_then(|r| r.strip_prefix(':'))
                    .map(|v| v.trim().to_string())
            })
        };
        let lfs = project_repo::is_lfs_pointer(&stored);
        let (bytes, sha256) = match (trailer(TRAILER_BYTES), trailer(TRAILER_SHA)) {
            (Some(b), Some(s)) if b.parse::<i64>().is_ok() => (b.parse().unwrap(), s),
            _ if lfs => {
                let text = String::from_utf8_lossy(&stored);
                let field = |k: &str| {
                    text.lines()
                        .find_map(|l| l.strip_prefix(k))
                        .map(|v| v.trim().to_string())
                };
                (
                    field("size ")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_default(),
                    field("oid sha256:").unwrap_or_default(),
                )
            }
            _ => (stored.len() as i64, sha256_hex(&stored)),
        };
        let file = path.rsplit('/').next().unwrap_or(path);
        // An amend commit carries the version it replaced.
        let amends = trailer(TRAILER_VERSION)
            .and_then(|v| v.parse::<i64>().ok())
            .is_some_and(|v| versions.last().is_some_and(|last| last.n == v));
        if amends {
            versions.pop();
        }
        versions.push(ArtifactVersion {
            artifact_id: meta.id.clone(),
            n: versions.len() as i64 + 1,
            path: path.to_string(),
            bytes,
            sha256,
            mime: mime_of(file).to_string(),
            note: trailer(TRAILER_NOTE),
            created_by: trailer(TRAILER_BY).unwrap_or_else(|| "user".into()),
            commit: Some(sha.to_string()),
            lfs,
            created_at: date.to_string(),
        });
    }
    Ok(versions)
}

/// Rebuilds every Project's library index from its repo. Run at start.
pub async fn reindex_all(store: Arc<Store>) {
    let projects = {
        let s = store.clone();
        match tokio::task::spawn_blocking(move || s.list_projects()).await {
            Ok(Ok(p)) => p,
            _ => return,
        }
    };
    for p in projects {
        let Some(bare) = p.project_repo_path.clone() else {
            continue;
        };
        let s = store.clone();
        let res = tokio::task::spawn_blocking(move || {
            let found = scan(Path::new(&bare), &p.id).map_err(|e| e.to_string())?;
            s.reindex_artifacts(&p.id, &found)
                .map_err(|e| e.to_string())
                .map(|()| (p.id, found.len()))
        })
        .await;
        match res {
            Ok(Ok((id, n))) if n > 0 => {
                tracing::info!(project = %id, artifacts = n, "library indexed")
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "indexing a library failed"),
            Err(e) => tracing::warn!(error = %e, "indexing a library stopped"),
        }
    }
}

/// One line for an agent: the artifact, its version and how to open it.
pub fn published_line(c: &ArtifactChanged) -> String {
    let a = &c.artifact;
    format!(
        "Published {} \"{}\" as {} version {} ({}, library/{}/{}).",
        a.kind.as_str(),
        a.title,
        a.slug,
        a.current_version,
        a.id,
        a.slug,
        a.file_name
    )
}

/// Workers' `artifact` tool: reads the file from the worker's worktree, on
/// this machine or its worker host, at call time (worktrees are reused and
/// swept) and publishes it.
pub struct WorkerArtifacts {
    pub store: Arc<Store>,
    pub files: WorkerFiles,
}

impl WorkerArtifacts {
    /// How the library names `task`'s worker ([`by_task`]).
    async fn author(
        &self,
        project: &quark_core::ProjectId,
        task: &quark_core::TaskId,
    ) -> quark_core::Result<String> {
        let (store, pid, engine_id) = (
            self.store.clone(),
            project.as_str().to_string(),
            task.as_str().to_string(),
        );
        let id = tokio::task::spawn_blocking(move || store.task_id_for_engine(&pid, &engine_id))
            .await
            .map_err(|e| quark_core::CoreError::Backend(e.to_string()))?
            .map_err(|e| quark_core::CoreError::Backend(e.to_string()))?
            .ok_or_else(|| quark_core::CoreError::NotFound(format!("no task {task}")))?;
        Ok(by_task(&id))
    }
}

#[async_trait::async_trait]
impl quark_worker::ArtifactSink for WorkerArtifacts {
    async fn publish(
        &self,
        project: &quark_core::ProjectId,
        task: &quark_core::TaskId,
        req: quark_worker::ArtifactRequest,
    ) -> quark_core::Result<String> {
        let (store, pid, engine_id) = (
            self.store.clone(),
            project.as_str().to_string(),
            task.as_str().to_string(),
        );
        let (task_id, tree, host) = tokio::task::spawn_blocking(move || {
            let id = store
                .task_id_for_engine(&pid, &engine_id)?
                .ok_or(StoreError::NotFound)?;
            let tree = store.task_worktree(&id)?;
            let host = store.task_host(&id)?.map(HostId::from);
            Ok::<_, StoreError>((id, tree, host))
        })
        .await
        .map_err(|e| quark_core::CoreError::Backend(e.to_string()))?
        .map_err(|e| quark_core::CoreError::NotFound(format!("task {task}: {e}")))?;
        let (name, body) = match req.source {
            quark_worker::ArtifactSource::Text { name, content } => (name, content.into_bytes()),
            quark_worker::ArtifactSource::Path(path) => {
                let tree = tree.ok_or_else(|| {
                    quark_core::CoreError::Invalid(
                        "your task has no working tree on record yet; try again in a moment".into(),
                    )
                })?;
                self.files
                    .read(host.as_ref(), Path::new(&tree), &path)
                    .await?
            }
        };
        let changed = publish(
            &self.store,
            project.as_str(),
            NewVersion {
                slug: req.slug,
                title: req.title,
                kind: match req.kind.as_deref() {
                    Some(k) => Some(LibraryKind::parse(k).ok_or_else(|| {
                        quark_core::CoreError::Invalid(format!(
                            "kind is doc, page, diagram, image, data or file, not {k:?}"
                        ))
                    })?),
                    None => None,
                },
                summary: req.summary,
                note: req.note,
                created_by: by_task(&task_id),
                task_id: Some(task_id),
                file_name: name,
                body,
                ..Default::default()
            },
        )
        .await?;
        Ok(published_line(&changed))
    }

    async fn list(
        &self,
        project: &quark_core::ProjectId,
        task: &quark_core::TaskId,
        q: Option<String>,
        kind: Option<String>,
    ) -> quark_core::Result<String> {
        let me = self.author(project, task).await?;
        crate::coordinator_hands::library_list(
            &self.store,
            project.as_str(),
            q,
            kind.as_deref(),
            &me,
        )
        .await
    }

    async fn read(
        &self,
        project: &quark_core::ProjectId,
        task: &quark_core::TaskId,
        id: &str,
        version: Option<i64>,
    ) -> quark_core::Result<String> {
        let me = self.author(project, task).await?;
        crate::coordinator_hands::library_read(&self.store, project.as_str(), id, version, &me)
            .await
    }

    async fn keep(
        &self,
        project: &quark_core::ProjectId,
        task: &quark_core::TaskId,
        host: Option<&HostId>,
        worktree: &Path,
        path: &str,
    ) -> quark_core::Result<()> {
        self.files
            .keep(project.as_str(), task.as_str(), host, worktree, path)
            .await
    }

    async fn resolve_comment(
        &self,
        project: &quark_core::ProjectId,
        task: &quark_core::TaskId,
        id: &str,
        note: Option<String>,
    ) -> quark_core::Result<String> {
        let (store, pid, engine_id, id) = (
            self.store.clone(),
            project.as_str().to_string(),
            task.as_str().to_string(),
            id.to_string(),
        );
        let c = tokio::task::spawn_blocking(move || {
            let task_id = store
                .task_id_for_engine(&pid, &engine_id)?
                .ok_or(StoreError::NotFound)?;
            store.resolve_comment(&pid, &id, &by_task(&task_id), note.as_deref(), true)
        })
        .await
        .map_err(|e| quark_core::CoreError::Backend(e.to_string()))?
        .map_err(|e| match e {
            StoreError::NotFound => {
                quark_core::CoreError::NotFound(format!("there is no comment {task} can resolve"))
            }
            e => quark_core::CoreError::Backend(e.to_string()),
        })?;
        Ok(format!(
            "Resolved comment {}; the user sees your note on it.",
            c.id
        ))
    }
}

/// Publishes the `artifact [path=...]: <title>` status lines of a Project's
/// workers that have no version yet: how a worker without MCP publishes.
/// A line that cannot be published is refused, with the reason in the task's
/// activity log; those are returned, to tell the workers. One whose worker
/// host is out of reach waits for it, up to [`HOST_WAIT`].
pub async fn publish_pending_lines(
    store: &Arc<Store>,
    files: &WorkerFiles,
    project_id: &str,
) -> Vec<Refused> {
    let mut refused = Vec::new();
    let pending = {
        let (s, p) = (store.clone(), project_id.to_string());
        match tokio::task::spawn_blocking(move || s.pending_artifacts(&p)).await {
            Ok(Ok(p)) => p,
            _ => return refused,
        }
    };
    for line in pending {
        let Some(path) = tag(&line.raw, "path") else {
            refused.extend(refuse(store, &line, "the line names no [path=...]".into()).await);
            continue;
        };
        // The worktree first: it has the newest content. The copy kept when
        // the line was read stands in once the worktree or its host is gone.
        let host = line.host.clone().map(HostId::from);
        let read = match line.worktree.as_deref() {
            Some(tree) => files.read(host.as_ref(), Path::new(tree), path).await,
            None => Err(CoreError::Invalid("the task has no working tree".into())),
        };
        let kept = match (&read, line.engine_id.as_deref()) {
            (Err(_), Some(task)) => files.kept(project_id, task, path).await,
            _ => None,
        };
        let (name, body) = match (read, kept) {
            (Ok(file), _) | (Err(_), Some(file)) => file,
            (Err(CoreError::Backend(e)), None) if !waited_out(&line.ts) => {
                tracing::debug!(task = %line.task_id, error = %e, "artifact line waits for its worker host");
                continue;
            }
            (Err(CoreError::Invalid(e) | CoreError::Backend(e)), None) => {
                refused.extend(refuse(store, &line, e).await);
                continue;
            }
            (Err(e), None) => {
                refused.extend(refuse(store, &line, e.to_string()).await);
                continue;
            }
        };
        let title = Some(line.note.trim().to_string()).filter(|t| !t.is_empty());
        let res = publish(
            store,
            project_id,
            NewVersion {
                slug: tag(&line.raw, "slug").map(str::to_string),
                title,
                kind: tag(&line.raw, "kind").and_then(LibraryKind::parse),
                note: tag(&line.raw, "note").map(str::to_string),
                created_by: by_task(&line.task_id),
                task_id: Some(line.task_id.clone()),
                file_name: name,
                body,
                task_event_id: Some(line.task_event_id),
                ..Default::default()
            },
        )
        .await;
        match res {
            Ok(_) => {}
            Err(ArtifactError::Repo(e)) => {
                // Possibly passing (a busy checkout): try again next pass.
                tracing::warn!(project = project_id, error = %e, "publishing an artifact line failed");
            }
            Err(e) => refused.extend(refuse(store, &line, e.to_string()).await),
        }
    }
    refused
}

/// Records that `line` was not published; `None` when that failed, so it is
/// tried again next pass and its worker is told once.
async fn refuse(store: &Arc<Store>, line: &PendingArtifact, reason: String) -> Option<Refused> {
    tracing::info!(task = %line.task_id, %reason, "artifact line not published");
    let refused = Refused {
        line: line.clone(),
        reason,
    };
    let s = store.clone();
    let recorded = tokio::task::spawn_blocking(move || {
        s.refuse_artifact_line(&refused.line, &refused.reason)
            .map(|()| refused)
    });
    match recorded.await {
        Ok(Ok(r)) => return Some(r),
        Ok(Err(e)) => tracing::warn!(error = %e, "recording a refused artifact line"),
        Err(e) => tracing::warn!(error = %e, "recording a refused artifact line"),
    }
    None
}

/// How long an `artifact` line waits for a worker host out of reach.
const HOST_WAIT: time::Duration = time::Duration::hours(24);

/// An `artifact` status line that was not published.
pub struct Refused {
    pub line: PendingArtifact,
    pub reason: String,
}

impl Refused {
    /// What its worker is told.
    pub fn message(&self) -> String {
        format!(
            "Your status line `{}` was not published to the Project's library: {}. Put the file \
             inside your worktree if it is elsewhere, then write the line again.",
            self.line.raw.trim(),
            self.reason
        )
    }
}

fn waited_out(ts: &str) -> bool {
    time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339)
        .map_or(true, |at| time::OffsetDateTime::now_utc() - at > HOST_WAIT)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use quark_systems::CreateProject;

    #[test]
    fn slugs() {
        assert_eq!(
            slugify("Migration plan: v2!").as_deref(),
            Some("migration-plan-v2")
        );
        assert_eq!(slugify("  --  "), None);
        assert_eq!(slugify(&"a".repeat(90)).unwrap().len(), MAX_SLUG);
        assert!(valid_slug("plan-2"));
        assert!(!valid_slug("Plan"));
        assert!(!valid_slug("a--b"));
        assert!(!valid_slug("../x"));
    }

    #[test]
    fn kinds_from_files() {
        assert_eq!(infer_kind("plan.md", b"# x"), LibraryKind::Doc);
        assert_eq!(infer_kind("a.HTML", b""), LibraryKind::Page);
        assert_eq!(infer_kind("flow.svg", b""), LibraryKind::Diagram);
        assert_eq!(infer_kind("shot.png", b""), LibraryKind::Image);
        assert_eq!(infer_kind("rows.json", b" [1]"), LibraryKind::Data);
        assert_eq!(infer_kind("conf.json", b"{}"), LibraryKind::File);
        assert_eq!(infer_kind("run.log", b""), LibraryKind::File);
        assert!(wants_lfs(LibraryKind::Image, b"x"));
        assert!(wants_lfs(LibraryKind::File, &[0xff, 0xfe]));
        assert!(!wants_lfs(LibraryKind::File, b"text"));
        assert!(wants_lfs(LibraryKind::Doc, &vec![b'a'; LFS_BYTES + 1]));
    }

    #[test]
    fn file_names_and_tags() {
        assert_eq!(clean_file_name("docs/plan.md").unwrap(), "plan.md");
        assert!(clean_file_name("artifact.yaml").is_err());
        assert!(clean_file_name(".env").is_err());
        assert!(clean_file_name("dir/").is_err());
        let raw = "artifact [path=docs/plan.md] [slug=plan]: Migration plan: v2";
        assert_eq!(tag(raw, "path"), Some("docs/plan.md"));
        assert_eq!(tag(raw, "slug"), Some("plan"));
        assert_eq!(tag(raw, "kind"), None);
        assert_eq!(tag("artifact: see [path=x]", "path"), None);
    }

    #[test]
    fn meta_round_trips() {
        let m = Meta {
            id: "art_1".into(),
            title: "Plan \"v2\"".into(),
            kind: LibraryKind::Doc,
            summary: None,
            created_by: "task:tsk_1".into(),
            task_id: Some("tsk_1".into()),
            created_at: "2026-12-05T00:00:00Z".into(),
            file: "plan.md".into(),
        };
        assert_eq!(parse_meta(&render_meta(&m)), Some(m));
        assert_eq!(default_title("plan.md", b"intro\n# The plan\n"), "The plan");
        assert_eq!(
            default_title("load-test_results.csv", b""),
            "Load test results"
        );
    }

    #[test]
    fn reads_only_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/plan.md"), "# Plan\n").unwrap();
        std::fs::write(dir.path().join("secret"), "s").unwrap();
        let (name, body) = read_inside(&root, "docs/plan.md").unwrap();
        assert_eq!(
            (name.as_str(), body.as_slice()),
            ("plan.md", b"# Plan\n".as_slice())
        );
        assert!(read_inside(&root, "../secret").is_err());
        assert!(read_inside(&root, dir.path().join("secret").to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("secret"), root.join("link")).unwrap();
            assert!(read_inside(&root, "link").is_err());
        }
        assert!(read_inside(&root, "docs").is_err());
        assert!(read_inside(&root, "nope.md").is_err());
    }

    /// A Project with a Project repo in a temp dir.
    pub(crate) fn project_with_repo(dir: &Path) -> (Arc<Store>, String) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let p = store
            .create_project(CreateProject {
                name: "P".into(),
                goal: None,
                workspace_path: Some(ws.to_string_lossy().into_owned()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap();
        let bare = dir.join("projects/p.git");
        project_repo::init(&bare, &ws.join("project"), &p).unwrap();
        store
            .set_project_status(
                &p.id,
                quark_systems::ProjectStatus::Ready,
                None,
                None,
                Some(&bare.to_string_lossy()),
            )
            .unwrap();
        (store, p.id)
    }

    fn doc(body: &str) -> NewVersion {
        NewVersion {
            title: Some("Migration plan".into()),
            created_by: by_task("tsk_1"),
            task_id: Some("tsk_1".into()),
            file_name: "plan.md".into(),
            body: body.as_bytes().to_vec(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn an_agent_republishing_quickly_amends_its_newest_version() {
        let dir = tempfile::tempdir().unwrap();
        let (store, p) = project_with_repo(dir.path());
        let id = publish(&store, &p, doc("tick 1"))
            .await
            .unwrap()
            .artifact
            .id;
        // Same maker, no note, inside the window: still version 1, newest bytes.
        let amended = publish(&store, &p, doc("tick 2")).await.unwrap();
        assert_eq!(amended.artifact.current_version, 1);
        let project = store.get_project(&p).unwrap();
        let v1 = store.artifact_version(&id, 1).unwrap();
        assert_eq!(read_version(&project, &v1).unwrap(), b"tick 2");
        // A note, or a person, adds a version.
        let mut noted = doc("tick 3");
        noted.note = Some("Final numbers".into());
        assert_eq!(
            publish(&store, &p, noted)
                .await
                .unwrap()
                .artifact
                .current_version,
            2
        );
        let mut by_user = doc("tick 4");
        by_user.created_by = "user".into();
        assert_eq!(
            publish(&store, &p, by_user)
                .await
                .unwrap()
                .artifact
                .current_version,
            3
        );
        // Git keeps every commit; the index read back from it has the same three versions.
        let bare = PathBuf::from(project.project_repo_path.clone().unwrap());
        let found = scan(&bare, &p).unwrap();
        let versions = &found[0].1;
        assert_eq!(versions.len(), 3);
        assert_eq!(versions[0].sha256, v1.sha256);
        // Outside the window an agent's republish is a new version.
        assert!(!within(
            "2026-12-05T10:00:00Z",
            "2026-12-05T10:02:01Z",
            AMEND_SECS
        ));
        assert!(within(
            "2026-12-05T10:00:00Z",
            "2026-12-05T10:01:59Z",
            AMEND_SECS
        ));
    }

    #[tokio::test]
    async fn publishes_versions_into_git_and_reindexes() {
        let dir = tempfile::tempdir().unwrap();
        let (store, p) = project_with_repo(dir.path());
        let first = publish(&store, &p, doc("# Plan\n\nv1\n")).await.unwrap();
        let a = &first.artifact;
        assert_eq!(
            (a.slug.as_str(), a.kind, a.current_version),
            ("migration-plan", LibraryKind::Doc, 1)
        );
        let mut again = doc("# Plan\n\nv2\n");
        again.note = Some("Added rollback".into());
        again.base = Some(1);
        let second = publish(&store, &p, again).await.unwrap();
        assert_eq!(second.artifact.id, a.id);
        assert_eq!(second.artifact.current_version, 2);
        // A change on a stale version is refused.
        let mut stale = doc("x");
        stale.base = Some(1);
        assert!(matches!(
            publish(&store, &p, stale).await,
            Err(ArtifactError::Stale(_))
        ));

        let project = store.get_project(&p).unwrap();
        let v1 = store.artifact_version(&a.id, 1).unwrap();
        assert_eq!(read_version(&project, &v1).unwrap(), b"# Plan\n\nv1\n");

        // The index comes back from git alone, notes and makers included.
        let bare = PathBuf::from(project.project_repo_path.clone().unwrap());
        let found = scan(&bare, &p).unwrap();
        assert_eq!(found.len(), 1);
        let (art, versions) = &found[0];
        assert_eq!(
            (art.id.as_str(), art.title.as_str()),
            (a.id.as_str(), "Migration plan")
        );
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[1].note.as_deref(), Some("Added rollback"));
        assert_eq!(versions[1].created_by, "task:tsk_1");
        assert_eq!(
            versions[1].sha256,
            store.artifact_version(&a.id, 2).unwrap().sha256
        );
        store.reindex_artifacts(&p, &found).unwrap();
        assert_eq!(store.get_artifact(&p, &a.id).unwrap().current_version, 2);
    }

    #[tokio::test]
    async fn images_go_through_lfs() {
        if !project_repo::lfs_available() {
            eprintln!("git lfs is not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (store, p) = project_with_repo(dir.path());
        let png: Vec<u8> = (0..4096u32).map(|i| (i * 7 % 251) as u8).collect();
        let c = publish(
            &store,
            &p,
            NewVersion {
                created_by: "user".into(),
                file_name: "shot.png".into(),
                body: png.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let v = c.version.unwrap();
        assert!(v.lfs);
        assert_eq!(c.artifact.title, "Shot");
        let project = store.get_project(&p).unwrap();
        let bare = PathBuf::from(project.project_repo_path.clone().unwrap());
        // git holds a pointer; the bytes sit in the bare repo's LFS store.
        let stored = project_repo::read_object(&bare, &bare, &format!("main:{}", v.path)).unwrap();
        assert!(project_repo::is_lfs_pointer(&stored));
        assert!(bare.join("lfs/objects").is_dir());
        assert_eq!(read_version(&project, &v).unwrap(), png);
        // A fresh checkout reads it back from the bare repo.
        std::fs::remove_dir_all(
            Path::new(project.workspace_path.as_deref().unwrap()).join("project"),
        )
        .unwrap();
        assert_eq!(read_version(&project, &v).unwrap(), png);
        let found = scan(&bare, &p).unwrap();
        assert_eq!(found[0].1[0].sha256, v.sha256);
        assert_eq!(found[0].1[0].bytes, png.len() as i64);
    }
}
