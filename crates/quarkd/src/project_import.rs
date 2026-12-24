//! Importing a `quark.project.v1` bundle (quark#614), the other half of
//! [`crate::project_export`].
//!
//! [`unpack`] opens the gzipped tar into a fresh directory, refusing links,
//! paths outside it and any file the manifest does not list with its
//! SHA-256, then returns the manifest. [`load`] reads one target's settings,
//! decisions and memory proposals; [`seed_project_repo`] lays its Project
//! repo down where provisioning finds it, so the Project starts from the
//! exported instructions, dispatch rules, memory and library instead of a
//! fresh template. Everything that talks to the store, Beads or the engine
//! is in the API handler.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use quark_systems::{
    BundleManifest, BundleProject, BundleTarget, Decision, MemoryProposal, BUNDLE_FORMAT,
    GROUP_FORMAT,
};

use crate::project_export::{hash_tree, MANIFEST, TARGETS_DIR};
use crate::store::BookEntry;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("not a Project bundle: {0}")]
    Invalid(String),
    #[error("git {args}: {stderr}")]
    Git { args: String, stderr: String },
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> ImportError + '_ {
    move |source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn invalid(why: impl Into<String>) -> ImportError {
    ImportError::Invalid(why.into())
}

/// Unpacks the bundle at `bundle` into `root`, an empty directory, checks
/// it against its manifest and returns the manifest.
pub fn unpack(bundle: &Path, root: &Path) -> Result<BundleManifest, ImportError> {
    let file = std::fs::File::open(bundle).map_err(io(bundle))?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let entries = archive
        .entries()
        .map_err(|e| invalid(format!("not a gzipped tar: {e}")))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| invalid(format!("unreadable entry: {e}")))?;
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir()) {
            let path = entry.path().map(|p| p.display().to_string());
            return Err(invalid(format!(
                "{} is a link or special file",
                path.unwrap_or_default()
            )));
        }
        // `unpack_in` refuses absolute paths and `..`.
        if !entry
            .unpack_in(root)
            .map_err(|e| invalid(format!("unpacking: {e}")))?
        {
            return Err(invalid("an entry points outside the bundle"));
        }
    }
    let manifest_path = root.join(MANIFEST);
    let text =
        std::fs::read_to_string(&manifest_path).map_err(|_| invalid(format!("no {MANIFEST}")))?;
    let manifest: BundleManifest =
        serde_json::from_str(&text).map_err(|e| invalid(format!("{MANIFEST}: {e}")))?;
    verify(root, &manifest)?;
    Ok(manifest)
}

/// Checks the manifest's format, that its target directories are plain
/// names, and that each holds exactly the files it lists, unchanged.
pub fn verify(root: &Path, m: &BundleManifest) -> Result<(), ImportError> {
    let group = m.format == GROUP_FORMAT;
    if m.format != BUNDLE_FORMAT && !group {
        return Err(invalid(format!(
            "format {:?}; this Quark reads {BUNDLE_FORMAT} and {GROUP_FORMAT}",
            m.format
        )));
    }
    if m.targets.is_empty() {
        return Err(invalid("the manifest lists no targets"));
    }
    let mut dirs = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for t in &m.targets {
        // The id names files here, so it must look like one of Quark's.
        match &t.project_id {
            Some(id) if group && project_id(id) && ids.insert(id.as_str()) => {}
            None if !group => {}
            id => return Err(invalid(format!("{}: Project id {id:?}", t.dir))),
        }
        if !plain_dir(&t.dir) {
            return Err(invalid(format!("target directory {:?}", t.dir)));
        }
        if !dirs.insert(t.dir.as_str()) {
            return Err(invalid(format!("target directory {:?} twice", t.dir)));
        }
        let dir = root.join(TARGETS_DIR).join(&t.dir);
        if !dir.is_dir() {
            return Err(invalid(format!("no {TARGETS_DIR}/{}", t.dir)));
        }
        let found = hash_tree(&dir).map_err(|e| invalid(e.to_string()))?;
        if found != t.files {
            let listed: BTreeSet<_> = t.files.keys().collect();
            let have: BTreeSet<_> = found.keys().collect();
            let why = match (
                listed.difference(&have).next(),
                have.difference(&listed).next(),
            ) {
                (Some(f), _) => format!("{} is missing", f),
                (_, Some(f)) => format!("{} is not in the manifest", f),
                _ => found
                    .iter()
                    .find(|(k, v)| t.files.get(*k) != Some(v))
                    .map(|(k, _)| format!("{k} does not match its hash"))
                    .unwrap_or_default(),
            };
            return Err(invalid(format!("{}: {why}", t.dir)));
        }
        for required in ["project.json", "decisions.jsonl", "memory-proposals.jsonl"] {
            if !t.files.contains_key(required) {
                return Err(invalid(format!("{}: no {required}", t.dir)));
            }
        }
    }
    Ok(())
}

fn project_id(id: &str) -> bool {
    id.strip_prefix("prj_").is_some_and(|r| {
        !r.is_empty() && r.len() <= 64 && r.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn plain_dir(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 64
        && d.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// One target, read.
pub struct Loaded {
    pub dir: PathBuf,
    pub project: BundleProject,
    pub decisions: Vec<Decision>,
    pub proposals: Vec<MemoryProposal>,
    /// What the Project knows of its memories, and the archived ones; empty
    /// in a bundle from before it was kept.
    pub book: Vec<BookEntry>,
}

impl Loaded {
    pub fn project_git(&self) -> Option<PathBuf> {
        Some(self.dir.join("project.git")).filter(|p| p.is_file())
    }

    pub fn issues(&self) -> Option<PathBuf> {
        Some(self.dir.join("issues.jsonl")).filter(|p| nonempty(p))
    }

    pub fn memories(&self) -> Option<PathBuf> {
        Some(self.dir.join("memories.jsonl")).filter(|p| nonempty(p))
    }
}

fn nonempty(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.len() > 0)
}

/// Reads target `t` of the bundle unpacked at `root`.
pub fn load(root: &Path, t: &BundleTarget) -> Result<Loaded, ImportError> {
    let dir = root.join(TARGETS_DIR).join(&t.dir);
    let read = |name: &str| {
        let p = dir.join(name);
        std::fs::read_to_string(&p).map_err(io(&p))
    };
    let project: BundleProject = serde_json::from_str(&read("project.json")?)
        .map_err(|e| invalid(format!("{}/project.json: {e}", t.dir)))?;
    Ok(Loaded {
        decisions: jsonl(&read("decisions.jsonl")?, &t.dir, "decisions.jsonl")?,
        proposals: jsonl(
            &read("memory-proposals.jsonl")?,
            &t.dir,
            "memory-proposals.jsonl",
        )?,
        book: match dir.join("memory-book.jsonl").is_file() {
            true => jsonl(&read("memory-book.jsonl")?, &t.dir, "memory-book.jsonl")?,
            false => Vec::new(),
        },
        project,
        dir,
    })
}

fn jsonl<T: serde::de::DeserializeOwned>(
    text: &str,
    dir: &str,
    name: &str,
) -> Result<Vec<T>, ImportError> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(i, l)| {
            serde_json::from_str(l)
                .map_err(|e| invalid(format!("{dir}/{name} line {}: {e}", i + 1)))
        })
        .collect()
}

/// The ids of the issues, or the keys of the memories, in a Beads JSONL
/// file, as `bd export` writes them.
pub fn beads_keys(path: &Path) -> Result<BTreeSet<String>, ImportError> {
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|mut f| f.read_to_string(&mut text))
        .map_err(io(path))?;
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| {
            let memory = v.get("_type").and_then(|t| t.as_str()) == Some("memory");
            let field = if memory { "key" } else { "id" };
            v.get(field).and_then(|k| k.as_str()).map(|k| {
                if memory {
                    format!("memory:{k}")
                } else {
                    k.to_string()
                }
            })
        })
        .collect())
}

/// Lays the Project repo of the target at `target_dir` down as the bare repo at `bare`, which
/// must not exist yet, and its Git LFS objects under `bare/lfs/objects`.
/// Its `main` must be `head`, the commit the manifest names. Returns how
/// many LFS objects it copied.
pub fn seed_project_repo(
    target_dir: &Path,
    head: Option<&str>,
    bare: &Path,
) -> Result<usize, ImportError> {
    let bundle = target_dir.join("project.git");
    if !bundle.is_file() {
        return Ok(0);
    }
    if bare.exists() {
        return Err(invalid(format!("{} already exists", bare.display())));
    }
    if let Some(parent) = bare.parent() {
        std::fs::create_dir_all(parent).map_err(io(parent))?;
    }
    let seeded = (|| {
        git(
            None,
            &[
                "clone",
                "--quiet",
                "--bare",
                &bundle.to_string_lossy(),
                &bare.to_string_lossy(),
            ],
        )?;
        git(Some(bare), &["remote", "remove", "origin"])?;
        git(Some(bare), &["symbolic-ref", "HEAD", "refs/heads/main"])?;
        let main = git(Some(bare), &["rev-parse", "--verify", "refs/heads/main"])?;
        if let Some(want) = head {
            if main.trim() != want {
                return Err(invalid(format!(
                    "the Project repo's main is {}, the manifest says {want}",
                    main.trim()
                )));
            }
        }
        copy_tree(&target_dir.join("lfs"), &bare.join("lfs").join("objects"))
    })();
    if seeded.is_err() {
        let _ = std::fs::remove_dir_all(bare);
    }
    seeded
}

/// Brings the Project repo at `bare` up to the bundle's (Move back,
/// quark#614): its branches take the bundle's, and `main` must end at
/// `head`. Seeds it when there is none yet. Returns the LFS objects copied.
pub fn refresh_project_repo(
    target_dir: &Path,
    head: Option<&str>,
    bare: &Path,
) -> Result<usize, ImportError> {
    let bundle = target_dir.join("project.git");
    if !bundle.is_file() {
        return Ok(0);
    }
    if !bare.exists() {
        return seed_project_repo(target_dir, head, bare);
    }
    git(
        Some(bare),
        &[
            "fetch",
            "--quiet",
            "--update-head-ok",
            &bundle.to_string_lossy(),
            "+refs/heads/*:refs/heads/*",
        ],
    )?;
    let main = git(Some(bare), &["rev-parse", "--verify", "refs/heads/main"])?;
    if let Some(want) = head {
        if main.trim() != want {
            return Err(invalid(format!(
                "the Project repo's main is {}, the manifest says {want}",
                main.trim()
            )));
        }
    }
    copy_tree(&target_dir.join("lfs"), &bare.join("lfs").join("objects"))
}

fn copy_tree(from: &Path, to: &Path) -> Result<usize, ImportError> {
    if !from.is_dir() {
        return Ok(0);
    }
    let mut n = 0;
    let mut stack = vec![from.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(io(&dir))? {
            let entry = entry.map_err(io(&dir))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(io(&path))?;
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                let dest = to.join(path.strip_prefix(from).expect("under from"));
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(io(parent))?;
                }
                std::fs::copy(&path, &dest).map_err(io(&path))?;
                n += 1;
            }
        }
    }
    Ok(n)
}

fn git(dir: Option<&Path>, args: &[&str]) -> Result<String, ImportError> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    let out = cmd
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|source| ImportError::Io {
            path: PathBuf::from("git"),
            source,
        })?;
    if !out.status.success() {
        return Err(ImportError::Git {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_dirs_are_plain() {
        assert!(plain_dir("team-a"));
        for bad in ["", "..", "a/b", "A", "x".repeat(65).as_str()] {
            assert!(!plain_dir(bad), "{bad}");
        }
    }
}
