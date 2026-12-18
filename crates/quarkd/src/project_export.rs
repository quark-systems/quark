//! Exporting a Project as a `quark.project.v1` bundle (quark#614): the
//! layout is in [`quark_systems::BundleManifest`]'s module.
//!
//! [`export`] writes one target directory per Project plus `manifest.json`
//! into a fresh directory; [`pack`] turns that into the gzipped tar the API
//! serves. Nothing in the Project changes, and no sign-in, key or token is
//! read: only the Project row, its Project repo, its Beads database and its
//! decisions and pending memory proposals.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use quark_systems::{
    BundleCounts, BundleManifest, BundleProject, BundleSource, BundleTarget, Project, BUNDLE_FORMAT,
};
use sha2::{Digest, Sha256};

use crate::beads::{Beads, BeadsError};
use crate::store::{Store, StoreError};

/// Directory under the bundle root that holds the targets.
pub const TARGETS_DIR: &str = "targets";
/// The bundle's manifest, at its root.
pub const MANIFEST: &str = "manifest.json";

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("reading the Project's issues and memories: {0}")]
    Beads(#[from] BeadsError),
    #[error("git {args}: {stderr}")]
    Git { args: String, stderr: String },
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("unreadable line in the Beads export: {0}")]
    Jsonl(String),
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> ExportError + '_ {
    move |source| ExportError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// What [`export`] reads from.
pub struct Sources<'a> {
    pub store: &'a Store,
    pub beads: &'a Beads,
    /// Quark's home, where each Project's Beads database lives.
    pub home: &'a Path,
}

/// Writes `project` as a one-target bundle into `root`, which must be an
/// empty directory, and returns its manifest (also written to
/// `root/manifest.json`).
pub async fn export(
    src: &Sources<'_>,
    project: &Project,
    root: &Path,
) -> Result<BundleManifest, ExportError> {
    let dir = target_dir_name(&project.name);
    let target_root = root.join(TARGETS_DIR).join(&dir);
    std::fs::create_dir_all(&target_root).map_err(io(&target_root))?;

    let mut counts = BundleCounts::default();
    write_json(&target_root.join("project.json"), &bundle_project(project))?;

    let head = match project.project_repo_path.as_deref().map(Path::new) {
        Some(bare) if bare.is_dir() => {
            let head = rev_parse(bare)?;
            if head.is_some() {
                git(
                    bare,
                    &[
                        "bundle",
                        "create",
                        &target_root.join("project.git").to_string_lossy(),
                        "--all",
                    ],
                )?;
                counts.artifacts = count_artifacts(bare)?;
            }
            counts.lfs_objects = copy_lfs(bare, &target_root.join("lfs"))?;
            head
        }
        _ => None,
    };

    let (issues, memories) = beads_export(src, &project.id, &target_root).await?;
    counts.issues = issues.0;
    counts.open_issues = issues.1;
    counts.memories = memories;

    let decisions = src.store.list_project_decisions(Some(&project.id), None)?;
    counts.decisions = decisions.len();
    counts.open_decisions = decisions
        .iter()
        .filter(|d| d.state == quark_systems::DecisionState::Open)
        .count();
    write_jsonl(&target_root.join("decisions.jsonl"), &decisions)?;

    let proposals: Vec<_> = src
        .store
        .list_memory_proposals(&project.id, None)?
        .into_iter()
        .filter(|p| p.state.is_open())
        .collect();
    counts.memory_proposals = proposals.len();
    write_jsonl(&target_root.join("memory-proposals.jsonl"), &proposals)?;

    let manifest = BundleManifest {
        format: BUNDLE_FORMAT.into(),
        exported_at: crate::now_rfc3339(),
        source: BundleSource {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            quarkd_version: env!("CARGO_PKG_VERSION").into(),
        },
        targets: vec![BundleTarget {
            name: project.name.clone(),
            dir,
            project_repo_head: head,
            counts,
            files: hash_tree(&target_root)?,
        }],
    };
    write_json(&root.join(MANIFEST), &manifest)?;
    Ok(manifest)
}

/// Packs the bundle at `root` as a gzipped tar at `out`, manifest first.
pub fn pack(root: &Path, out: &Path) -> Result<(), ExportError> {
    let file = std::fs::File::create(out).map_err(io(out))?;
    let gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    tar.follow_symlinks(false);
    tar.append_path_with_name(root.join(MANIFEST), MANIFEST)
        .map_err(io(root))?;
    tar.append_dir_all(TARGETS_DIR, root.join(TARGETS_DIR))
        .map_err(io(root))?;
    tar.into_inner()
        .and_then(|gz| gz.finish())
        .and_then(|mut f| f.flush())
        .map_err(io(out))
}

/// The Project's settings as `project.json` holds them.
pub fn bundle_project(p: &Project) -> BundleProject {
    BundleProject {
        name: p.name.clone(),
        goal: p.goal.clone(),
        repos: p.repos.clone(),
        agent_config: p.agent_config.clone(),
        dispatch_preset: p.dispatch_preset,
        delivery: p.delivery,
        standing_approval: p.standing_approval,
        merge_targets: p.merge_targets.clone(),
        icon: p.icon.clone(),
        icon_color: p.icon_color.clone(),
    }
}

/// A directory name for a target: the name in lower case, with every run of
/// other characters as one `-`.
pub fn target_dir_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() {
        "project".into()
    } else {
        out.chars().take(64).collect()
    }
}

/// Exports the Project's Beads database and splits it into `issues.jsonl`
/// and `memories.jsonl`. Returns (issues, open issues) and memories. A
/// Project with no Beads database yet gets two empty files.
async fn beads_export(
    src: &Sources<'_>,
    project_id: &str,
    target_root: &Path,
) -> Result<((usize, usize), usize), ExportError> {
    let issues_path = target_root.join("issues.jsonl");
    let memories_path = target_root.join("memories.jsonl");
    let raw = tempfile::NamedTempFile::new().map_err(io(target_root))?;
    let text = match src
        .beads
        .export_jsonl(src.home, project_id, raw.path())
        .await
    {
        Ok(()) => std::fs::read_to_string(raw.path()).map_err(io(raw.path()))?,
        Err(BeadsError::Missing) => String::new(),
        Err(e) => return Err(e.into()),
    };
    let (mut issues, mut memories) = (String::new(), String::new());
    let (mut n_issues, mut open, mut n_memories) = (0, 0, 0);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value =
            serde_json::from_str(line).map_err(|e| ExportError::Jsonl(e.to_string()))?;
        if v.get("_type").and_then(|t| t.as_str()) == Some("memory") {
            n_memories += 1;
            memories.push_str(line);
            memories.push('\n');
        } else {
            n_issues += 1;
            if v.get("status").and_then(|s| s.as_str()) != Some("closed") {
                open += 1;
            }
            issues.push_str(line);
            issues.push('\n');
        }
    }
    std::fs::write(&issues_path, issues).map_err(io(&issues_path))?;
    std::fs::write(&memories_path, memories).map_err(io(&memories_path))?;
    Ok(((n_issues, open), n_memories))
}

fn git(repo: &Path, args: &[&str]) -> Result<String, ExportError> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(io(repo))?;
    if !out.status.success() {
        return Err(ExportError::Git {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `main`'s commit, or `None` for a repo with no commits yet.
fn rev_parse(bare: &Path) -> Result<Option<String>, ExportError> {
    let out = Command::new("git")
        .arg("-C")
        .arg(bare)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/heads/main^{commit}",
        ])
        .output()
        .map_err(io(bare))?;
    Ok(out
        .status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

/// Artifacts in the library: directories under `library/` on `main` with
/// an `artifact.yaml`.
fn count_artifacts(bare: &Path) -> Result<usize, ExportError> {
    let listed = git(
        bare,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            "refs/heads/main",
            "--",
            "library/",
        ],
    )?;
    Ok(listed
        .lines()
        .filter(|l| {
            l.strip_prefix("library/")
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(_, file)| file == crate::artifacts::META_FILE)
        })
        .count())
}

/// Copies the bare repo's `lfs/objects` tree to `to`, keeping its
/// `<aa>/<bb>/<oid>` layout. Returns how many objects it copied.
fn copy_lfs(bare: &Path, to: &Path) -> Result<usize, ExportError> {
    let from = bare.join("lfs").join("objects");
    if !from.is_dir() {
        return Ok(0);
    }
    let mut n = 0;
    for path in files_under(&from)? {
        let rel = path.strip_prefix(&from).expect("under lfs/objects");
        let dest = to.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        std::fs::copy(&path, &dest).map_err(io(&path))?;
        n += 1;
    }
    Ok(n)
}

/// Every regular file under `dir`, sorted, symlinks skipped.
fn files_under(dir: &Path) -> Result<Vec<PathBuf>, ExportError> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).map_err(io(&d))? {
            let entry = entry.map_err(io(&d))?;
            let kind = entry.file_type().map_err(io(&entry.path()))?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// SHA-256 of every file under `root`, by path relative to it with `/`.
pub(crate) fn hash_tree(root: &Path) -> Result<BTreeMap<String, String>, ExportError> {
    let mut out = BTreeMap::new();
    for path in files_under(root)? {
        let mut file = std::fs::File::open(&path).map_err(io(&path))?;
        let mut hasher = Sha256::new();
        std::io::copy(&mut file, &mut hasher).map_err(io(&path))?;
        let rel = path
            .strip_prefix(root)
            .expect("under root")
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        out.insert(rel, hex(&hasher.finalize()));
    }
    Ok(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), ExportError> {
    let mut text = serde_json::to_string_pretty(value).expect("serializable");
    text.push('\n');
    std::fs::write(path, text).map_err(io(path))
}

fn write_jsonl<T: serde::Serialize>(path: &Path, rows: &[T]) -> Result<(), ExportError> {
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row).expect("serializable"));
        text.push('\n');
    }
    std::fs::write(path, text).map_err(io(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_dir_names_are_plain() {
        assert_eq!(target_dir_name("Tempo: Agent Access"), "tempo-agent-access");
        assert_eq!(target_dir_name("  "), "project");
        assert_eq!(target_dir_name("Lake/Writes 2"), "lake-writes-2");
        assert_eq!(target_dir_name(&"x".repeat(100)).len(), 64);
    }
}
