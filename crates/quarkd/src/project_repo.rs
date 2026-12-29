//! The Project repo: a local bare git repo per Project that holds its durable,
//! reviewable record (spec ADR-10).
//!
//! ```text
//! ~/.quark/projects/<project-id>.git     bare repo, the source of truth
//! <workspace>/project/                   checkout inside the Project workspace
//!   project.yaml     goal, workspace sources, default agent config, trackers, delivery
//!   dispatch.yaml    rules and default (compiled to the engine's dispatch profiles, `crate::crew_dispatch`)
//!   instructions.md  Project-level guidance for the coordinator and workers
//!   memory/          one file per entry, with evidence and date (empty at creation)
//!   library/         files you add and artifacts agents produce
//!   holdout/         verification tests workers never see (ADR-15, `crate::gates`)
//! ```
//!
//! Files are rendered from the [`Project`] row. YAML string values are written
//! as JSON strings, which are valid double-quoted YAML scalars, so no value can
//! break the document structure.

use std::path::{Path, PathBuf};
use std::process::Command;

use quark_systems::{AgentConfig, DeliveryPolicy, DispatchPreset, Project, RepoSource};

pub const SCHEMA: &str = "quark.project.v1";

/// One commit to a Project repo at a time, so two writers never race for a
/// file name or for the Project repo's `main`.
pub static COMMITTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("git {args}: {stderr}")]
    Git { args: String, stderr: String },
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} exists but is not a Project repo checkout")]
    Unexpected(PathBuf),
    #[error("{0} has uncommitted changes in the Project repo checkout")]
    Uncommitted(String),
}

const HOLDOUT_README: &str = "# Holdout tests\n\n\
Tests here run before every PR, against a clean checkout of the worker's head, \
and the worker learns only each category's name and whether it passed. \
Workers never see this directory, so keep it to people and agents that do not work tasks.\n\n\
Layout: `holdout/<source>/<category>/run`, an executable started in its category directory with \
`GATE_TARGET` (the head checkout), `GATE_HEAD_SHA` and, when the source declares journeys, \
`GATE_APP_URL`. Exit 0 passes the category.\n\n\
Repo checks and Playwright journeys are declared per source in `project.yaml` under `verification`.\n";

/// Rendered Project repo files, relative path first.
pub fn render(p: &Project) -> Vec<(&'static str, String)> {
    render_with(p, None)
}

/// [`render`], with `dispatch` as `dispatch.yaml` when given: the default
/// rules copied with candidates filled from the agents set up
/// (`dispatch_defaults::Source::project_copy`).
pub fn render_with(p: &Project, dispatch: Option<&str>) -> Vec<(&'static str, String)> {
    vec![
        ("project.yaml", project_yaml(p)),
        (
            "dispatch.yaml",
            dispatch.map_or_else(|| dispatch_yaml(p), str::to_string),
        ),
        ("instructions.md", instructions_md(p)),
        ("memory/.gitkeep", String::new()),
        ("library/.gitkeep", String::new()),
        ("holdout/README.md", HOLDOUT_README.into()),
    ]
}

/// Create the bare repo and its checkout with the initial files, commit and
/// push. Safe to call again after a partial failure: an existing bare repo
/// with history is kept, and a missing checkout is cloned from it.
pub fn init(bare: &Path, checkout: &Path, p: &Project) -> Result<(), RepoError> {
    init_with(bare, checkout, p, None)
}

/// [`init`], with `dispatch` as the first `dispatch.yaml` when given.
pub fn init_with(
    bare: &Path,
    checkout: &Path,
    p: &Project,
    dispatch: Option<&str>,
) -> Result<(), RepoError> {
    if !bare.join("HEAD").is_file() {
        mkdir(bare.parent().unwrap_or(Path::new("/")))?;
        git(
            None,
            &["init", "--quiet", "--bare", "-b", "main", path_str(bare)?],
        )?;
    }
    if checkout.exists() {
        if !checkout.join(".git").exists() {
            return Err(RepoError::Unexpected(checkout.to_path_buf()));
        }
    } else {
        git(
            None,
            &["clone", "--quiet", path_str(bare)?, path_str(checkout)?],
        )?;
    }
    if git(
        Some(checkout),
        &["rev-parse", "--verify", "--quiet", "HEAD"],
    )
    .is_ok()
    {
        return Ok(());
    }
    git(Some(checkout), &["checkout", "--quiet", "-B", "main"])?;
    for (rel, body) in render_with(p, dispatch) {
        let path = checkout.join(rel);
        if let Some(dir) = path.parent() {
            mkdir(dir)?;
        }
        std::fs::write(&path, body).map_err(|source| RepoError::Io {
            path: path.clone(),
            source,
        })?;
    }
    git(Some(checkout), &["add", "--all"])?;
    commit(checkout, &format!("Create Project {}", p.name), &[])?;
    git(Some(checkout), &["push", "--quiet", "origin", "HEAD:main"])?;
    Ok(())
}

/// Add one new file to the Project repo in its own commit on `main`, through
/// the checkout: bring the checkout up to date with the bare repo, write the
/// file, commit only that path and push. `name` picks the file's path
/// (relative to the repo) given a test for paths already taken, so the file
/// never replaces another. Other changes in the checkout are left alone.
/// Returns the path and the commit id.
pub fn commit_new_file(
    bare: &Path,
    checkout: &Path,
    name: impl Fn(&dyn Fn(&str) -> bool) -> String,
    body: &str,
    message: &str,
) -> Result<(String, String), RepoError> {
    update_checkout(bare, checkout)?;
    let rel = name(&|rel: &str| checkout.join(rel).exists());
    let sha = commit_path(checkout, &rel, body, message)?;
    Ok((rel, sha))
}

/// Replace the file at `rel` (or add it) in its own commit on `main`, through
/// the checkout as [`commit_new_file`] does. `edit` is given the file as
/// `main` has it once the checkout is up to date, its blob id and text, and
/// returns the new text, or an error to change nothing. Returns the commit
/// id, or `None` when the new text is what `main` already has. An edit of the
/// file in the checkout that was never committed is refused, not overwritten.
pub fn commit_file<E: From<RepoError>>(
    bare: &Path,
    checkout: &Path,
    rel: &str,
    edit: impl FnOnce(Option<(&str, &str)>) -> Result<String, E>,
    message: &str,
) -> Result<Option<String>, E> {
    update_checkout(bare, checkout)?;
    if !git(Some(checkout), &["status", "--porcelain", "--", rel])?.is_empty() {
        return Err(RepoError::Uncommitted(rel.to_string()).into());
    }
    let path = checkout.join(rel);
    let current = match git(
        Some(checkout),
        &["rev-parse", "--verify", "--quiet", &format!("HEAD:{rel}")],
    ) {
        Ok(blob) => {
            let text = std::fs::read_to_string(&path).map_err(|source| RepoError::Io {
                path: path.clone(),
                source,
            })?;
            Some((blob, text))
        }
        Err(_) => None,
    };
    let body = edit(
        current
            .as_ref()
            .map(|(blob, text)| (blob.as_str(), text.as_str())),
    )?;
    if current.is_some_and(|(_, text)| text == body) {
        return Ok(None);
    }
    Ok(Some(commit_path(checkout, rel, &body, message)?))
}

/// One file to write or remove in [`commit_files`].
pub struct FileChange {
    /// Path relative to the repo.
    pub rel: String,
    /// The new bytes, or `None` to remove the file.
    pub body: Option<Vec<u8>>,
}

/// Write and remove `files` in one commit on `main`, through the checkout as
/// [`commit_new_file`] does, committing only those paths. A path the
/// checkout has uncommitted edits to is refused, not overwritten. Returns
/// the commit id, or `None` when nothing changed.
pub fn commit_files(
    bare: &Path,
    checkout: &Path,
    files: &[FileChange],
    message: &str,
) -> Result<Option<String>, RepoError> {
    update_checkout(bare, checkout)?;
    let paths: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
    let mut status_args = vec!["status", "--porcelain", "--"];
    status_args.extend(&paths);
    let dirty = git(Some(checkout), &status_args)?;
    if let Some(line) = dirty.lines().next() {
        return Err(RepoError::Uncommitted(
            line.get(3..).unwrap_or(line).to_string(),
        ));
    }
    for f in files {
        let path = checkout.join(&f.rel);
        match &f.body {
            Some(body) => {
                if let Some(dir) = path.parent() {
                    mkdir(dir)?;
                }
                std::fs::write(&path, body).map_err(|source| RepoError::Io {
                    path: path.clone(),
                    source,
                })?;
            }
            None => match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(RepoError::Io { path, source }),
            },
        }
    }
    let mut add = vec!["add", "--all", "--"];
    add.extend(&paths);
    git(Some(checkout), &add)?;
    let mut staged = vec!["diff", "--cached", "--name-only", "--"];
    staged.extend(&paths);
    if git(Some(checkout), &staged)?.is_empty() {
        return Ok(None);
    }
    let mut rest = vec!["--"];
    rest.extend(&paths);
    commit(checkout, message, &rest)?;
    let sha = git(Some(checkout), &["rev-parse", "HEAD"])?;
    git(Some(checkout), &["push", "--quiet", "origin", "HEAD:main"])?;
    Ok(Some(sha))
}

/// Removes `paths` (files or folders) in one commit on `main`, through the
/// checkout. Paths `main` does not have are passed over; one the checkout
/// has uncommitted edits to is refused. Returns the commit id, or `None`
/// when nothing changed.
pub fn remove_paths(
    bare: &Path,
    checkout: &Path,
    paths: &[String],
    message: &str,
) -> Result<Option<String>, RepoError> {
    change_paths(bare, checkout, paths, message, |path| {
        let mut rm = vec!["rm", "-r", "--quiet", "--ignore-unmatch", "--"];
        rm.push(path);
        git(Some(checkout), &rm).map(drop)
    })
}

/// Puts `paths` back as commit `from` had them, in one commit on `main`, as
/// [`remove_paths`] takes them out.
pub fn restore_paths(
    bare: &Path,
    checkout: &Path,
    from: &str,
    paths: &[String],
    message: &str,
) -> Result<Option<String>, RepoError> {
    change_paths(bare, checkout, paths, message, |path| {
        git(Some(checkout), &["checkout", "--quiet", from, "--", path]).map(drop)
    })
}

/// The Project repo and its checkout.
pub(crate) fn paths_of(p: &Project) -> Option<(PathBuf, PathBuf)> {
    let bare = PathBuf::from(p.project_repo_path.as_ref()?);
    let checkout = Path::new(p.workspace_path.as_ref()?).join("project");
    bare.is_dir().then_some((bare, checkout))
}

/// A library folder [`graft_library`] brings over: its slug in the repo it
/// comes from, and here.
pub type Graft = (String, String);

/// Brings library folders from commit `commit` of another Project repo onto
/// `main`. One that keeps its slug comes with its history, through a merge
/// that changes nothing else; one that takes a new slug comes as it is now.
/// A slug that is already here is passed over, so it can run again.
pub fn graft_library(
    bare: &Path,
    checkout: &Path,
    from: &Path,
    commit: &str,
    folders: &[Graft],
    message: &str,
) -> Result<(), RepoError> {
    let here = |args: &[&str]| git(Some(bare), args);
    here(&["fetch", "--quiet", path_str(from)?, "main"])?;
    let (same, renamed): (Vec<&Graft>, Vec<&Graft>) = folders.iter().partition(|(a, b)| a == b);
    for (group, with_history) in [(same, true), (renamed, false)] {
        let head = here(&["rev-parse", "main"])?;
        let tree = |at: &str, slug: &str| {
            here(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{at}:library/{slug}"),
            ])
            .ok()
        };
        let mut bring = Vec::new();
        for (slug, to) in group {
            let Some(theirs) = tree(commit, slug) else {
                continue;
            };
            if tree(&head, to).is_none() {
                bring.push((theirs, to));
            }
        }
        if bring.is_empty() {
            continue;
        }
        // Through an index of its own over an empty folder (reading a tree
        // under a prefix wants a work tree): no checkout is touched, and
        // files in Git LFS stay the pointers they are.
        let scratch = tempfile::tempdir().map_err(|source| RepoError::Io {
            path: bare.to_path_buf(),
            source,
        })?;
        let index = scratch.path().join("index");
        let staged = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(scratch.path())
                .env("GIT_DIR", bare)
                .env("GIT_WORK_TREE", scratch.path())
                .env("GIT_INDEX_FILE", &index)
                .output()
                .map_err(|source| RepoError::Io {
                    path: PathBuf::from("git"),
                    source,
                })?;
            if !out.status.success() {
                return Err(RepoError::Git {
                    args: args.join(" "),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        staged(&["read-tree", &head])?;
        for (theirs, to) in bring {
            let dir = format!("library/{to}");
            staged(&["read-tree", &format!("--prefix={dir}/"), &theirs])?;
        }
        let new = staged(&["write-tree"])?;
        let mut args = Vec::new();
        if here(&["config", "user.email"]).is_err() {
            args.extend(["-c", "user.name=Quark", "-c", "user.email=quark@localhost"]);
        }
        args.extend(["commit-tree", &new, "-p", &head]);
        if with_history {
            args.extend(["-p", commit]);
        }
        args.extend(["-m", message]);
        let made = here(&args)?;
        here(&["update-ref", "refs/heads/main", &made, &head])?;
    }
    update_checkout(bare, checkout)
}

fn change_paths(
    bare: &Path,
    checkout: &Path,
    paths: &[String],
    message: &str,
    change: impl Fn(&str) -> Result<(), RepoError>,
) -> Result<Option<String>, RepoError> {
    if paths.is_empty() {
        return Ok(None);
    }
    update_checkout(bare, checkout)?;
    let scoped = |args: &[&str]| {
        let mut all = args.to_vec();
        all.push("--");
        all.extend(paths.iter().map(String::as_str));
        git(Some(checkout), &all)
    };
    if let Some(line) = scoped(&["status", "--porcelain"])?.lines().next() {
        return Err(RepoError::Uncommitted(
            line.get(3..).unwrap_or(line).to_string(),
        ));
    }
    for path in paths {
        change(path)?;
    }
    // Commit what is staged under the paths, by the files it touches: a
    // path that is gone from both sides would not match.
    let staged = scoped(&["diff", "--cached", "--name-only", "--no-renames"])?;
    if staged.is_empty() {
        return Ok(None);
    }
    let mut rest = vec!["--"];
    rest.extend(staged.lines());
    commit(checkout, message, &rest)?;
    let sha = git(Some(checkout), &["rev-parse", "HEAD"])?;
    git(Some(checkout), &["push", "--quiet", "origin", "HEAD:main"])?;
    Ok(Some(sha))
}

/// Whether `git lfs` runs on this machine.
pub fn lfs_available() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| git(None, &["lfs", "version"]).is_ok())
}

/// Sets Git LFS up in the checkout (its filters and its pre-push hook, so
/// LFS objects reach the bare repo's `lfs/objects`). `false` when `git lfs`
/// is not installed, and files then go into git as they are.
pub fn ensure_lfs(checkout: &Path) -> bool {
    if !lfs_available() {
        return false;
    }
    if git(Some(checkout), &["config", "--local", "filter.lfs.process"]).is_ok() {
        return true;
    }
    match git(Some(checkout), &["lfs", "install", "--local"]) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(checkout = %checkout.display(), error = %e, "git lfs install failed");
            false
        }
    }
}

/// The bytes of `object` (`<commit>:<path>`) as git stores them in the
/// checkout's repo, fetching from the bare repo when the checkout lacks
/// the commit.
pub fn read_object(bare: &Path, checkout: &Path, object: &str) -> Result<Vec<u8>, RepoError> {
    match git_bytes(checkout, &["cat-file", "blob", object], None) {
        Ok(b) => Ok(b),
        Err(_) => {
            update_checkout(bare, checkout)?;
            git_bytes(checkout, &["cat-file", "blob", object], None)
        }
    }
}

/// Whether `bytes` is a Git LFS pointer file.
pub fn is_lfs_pointer(bytes: &[u8]) -> bool {
    bytes.len() < 1024 && bytes.starts_with(b"version https://git-lfs.github.com/spec/v1")
}

/// The content an LFS pointer stands for, read (or fetched from the bare
/// repo) by `git lfs smudge` in the checkout.
pub fn lfs_smudge(checkout: &Path, pointer: &[u8]) -> Result<Vec<u8>, RepoError> {
    git_bytes(checkout, &["lfs", "smudge"], Some(pointer))
}

/// `git -C dir args`, its standard output as bytes, with `stdin` fed in.
fn git_bytes(dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, RepoError> {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| RepoError::Io {
            path: PathBuf::from("git"),
            source,
        })?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(input).map_err(|source| RepoError::Io {
            path: PathBuf::from("git"),
            source,
        })?;
    }
    let out = child.wait_with_output().map_err(|source| RepoError::Io {
        path: PathBuf::from("git"),
        source,
    })?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(RepoError::Git {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
}

/// Clone the checkout when it is missing, and fast-forward it to the bare
/// repo's `main`.
pub(crate) fn update_checkout(bare: &Path, checkout: &Path) -> Result<(), RepoError> {
    if !checkout.join(".git").exists() {
        if checkout.exists() {
            return Err(RepoError::Unexpected(checkout.to_path_buf()));
        }
        git(
            None,
            &["clone", "--quiet", path_str(bare)?, path_str(checkout)?],
        )?;
    }
    let branch = git(Some(checkout), &["rev-parse", "--abbrev-ref", "HEAD"])?;
    if branch != "main" {
        return Err(RepoError::Git {
            args: "rev-parse --abbrev-ref HEAD".into(),
            stderr: format!("the Project repo checkout is on {branch:?}, not main"),
        });
    }
    // Fetch and fast-forward rather than pull, so the person's pull config
    // (rebase, autostash) never applies here.
    git(Some(checkout), &["fetch", "--quiet", "origin", "main"])?;
    git(
        Some(checkout),
        &["merge", "--quiet", "--ff-only", "FETCH_HEAD"],
    )?;
    Ok(())
}

/// Write `body` to `rel` in the checkout, commit only that path and push.
/// Returns the commit id.
fn commit_path(checkout: &Path, rel: &str, body: &str, message: &str) -> Result<String, RepoError> {
    let path = checkout.join(rel);
    if let Some(dir) = path.parent() {
        mkdir(dir)?;
    }
    std::fs::write(&path, body).map_err(|source| RepoError::Io {
        path: path.clone(),
        source,
    })?;
    git(Some(checkout), &["add", "--", rel])?;
    commit(checkout, message, &["--", rel])?;
    let sha = git(Some(checkout), &["rev-parse", "HEAD"])?;
    git(Some(checkout), &["push", "--quiet", "origin", "HEAD:main"])?;
    Ok(sha)
}

/// Commit in `dir`, unsigned and without hooks, as the person's git identity
/// when they have one, otherwise as Quark. `rest` is appended, e.g. `--` and
/// the paths to commit.
fn commit(dir: &Path, message: &str, rest: &[&str]) -> Result<(), RepoError> {
    let mut args = vec!["-c", "commit.gpgsign=false"];
    if git(Some(dir), &["config", "user.email"]).is_err() {
        args.extend(["-c", "user.name=Quark", "-c", "user.email=quark@localhost"]);
    }
    args.extend(["commit", "--quiet", "--no-verify", "-m", message]);
    args.extend(rest);
    git(Some(dir), &args).map(drop)
}

pub(crate) fn git(dir: Option<&Path>, args: &[&str]) -> Result<String, RepoError> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    let out = cmd
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|source| RepoError::Io {
            path: PathBuf::from("git"),
            source,
        })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(RepoError::Git {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
}

fn mkdir(dir: &Path) -> Result<(), RepoError> {
    std::fs::create_dir_all(dir).map_err(|source| RepoError::Io {
        path: dir.to_path_buf(),
        source,
    })
}

fn path_str(p: &Path) -> Result<&str, RepoError> {
    p.to_str()
        .ok_or_else(|| RepoError::Unexpected(p.to_path_buf()))
}

/// A YAML double-quoted scalar.
fn q(s: &str) -> String {
    serde_json::to_string(s).expect("strings serialize")
}

fn project_yaml(p: &Project) -> String {
    let mut y = String::new();
    y.push_str(&format!("schema: {}\n", q(SCHEMA)));
    y.push_str(&format!("id: {}\n", q(&p.id)));
    y.push_str(&format!("name: {}\n", q(&p.name)));
    match p.goal.as_deref() {
        Some(g) => y.push_str(&format!("goal: {}\n", q(g))),
        None => y.push_str("goal: null\n"),
    }
    y.push_str(&format!("created_at: {}\n", q(&p.created_at)));
    y.push_str("workspace:\n  sources:\n");
    for r in &p.repos {
        y.push_str(&format!(
            "    - name: {}\n      url: {}\n",
            q(r.name.as_deref().unwrap_or_default()),
            q(&r.url)
        ));
    }
    y.push_str("agent_config:\n");
    y.push_str(&agent_yaml(p.agent_config.as_ref(), "  "));
    let trackers: Vec<_> = p.repos.iter().filter_map(|r| github_repo(&r.url)).collect();
    if trackers.is_empty() {
        y.push_str("trackers: []\n");
    } else {
        y.push_str("trackers:\n");
        for t in trackers {
            y.push_str(&format!(
                "  - kind: {}\n    repo: {}\n",
                q("github_issues"),
                q(&t)
            ));
        }
    }
    let delivery = match p.delivery.unwrap_or(DeliveryPolicy::Gated) {
        DeliveryPolicy::Gated => "gated",
        DeliveryPolicy::Direct => "direct",
    };
    y.push_str(&format!(
        "delivery:\n  policy: {}\n  standing_approval: {}\n",
        q(delivery),
        p.standing_approval
    ));
    y
}

fn agent_yaml(a: Option<&AgentConfig>, indent: &str) -> String {
    let Some(a) = a else {
        return format!("{indent}harness: null\n");
    };
    let mut y = format!("{indent}harness: {}\n", q(&a.harness));
    if let Some(m) = &a.model {
        y.push_str(&format!("{indent}model: {}\n", q(m)));
    }
    if let Some(e) = &a.effort {
        y.push_str(&format!("{indent}effort: {}\n", q(e)));
    }
    if let Some(p) = &a.pool {
        y.push_str(&format!("{indent}pool: {}\n", q(p)));
    }
    y
}

/// One flow-style dispatch profile.
fn profile(a: Option<&AgentConfig>, effort: Option<&str>) -> String {
    let Some(a) = a else {
        return "{}".into();
    };
    let mut parts = vec![format!("harness: {}", q(&a.harness))];
    if let Some(m) = &a.model {
        parts.push(format!("model: {}", q(m)));
    }
    if let Some(e) = effort.or(a.effort.as_deref()) {
        parts.push(format!("effort: {}", q(e)));
    }
    if let Some(p) = &a.pool {
        parts.push(format!("pool: {}", q(p)));
    }
    format!("{{ {} }}", parts.join(", "))
}

fn dispatch_yaml(p: &Project) -> String {
    let preset = p.dispatch_preset.unwrap_or(DispatchPreset::Defaults);
    if preset == DispatchPreset::Defaults {
        return format!(
            "{}{}",
            crate::crew_dispatch::FOLLOWS_DEFAULTS,
            crate::crew_dispatch::NO_CLASSIFIER
        );
    }
    let agent = p.agent_config.as_ref();
    let mut y = String::new();
    y.push_str(&format!(
        "# Dispatch rules for this Project, created from the {} preset.\n",
        q(preset.as_str())
    ));
    y.push_str(
        "# No classifier block here: the default in ~/.quark/config.yaml applies, and with\n",
    );
    y.push_str("# none there (provider: none) the coordinator picks the rule for each task.\n");
    y.push_str("# A classifier block in this file overrides that default field by field.\n");
    y.push_str("default_select: \"ordered\"\n");
    match preset {
        DispatchPreset::Single | DispatchPreset::Defaults => y.push_str("rules: []\n"),
        DispatchPreset::LightTrivial => {
            y.push_str("rules:\n");
            y.push_str("  - name: \"trivial-edit\"\n");
            y.push_str(
                "    when: \"A trivial mechanical edit such as a rename, typo or one-line fix.\"\n",
            );
            y.push_str(&format!(
                "    use:\n      - {}\n",
                profile(agent, Some("low"))
            ));
        }
    }
    y.push_str(&format!("default:\n  - {}\n", profile(agent, None)));
    y
}

fn instructions_md(p: &Project) -> String {
    let mut m = format!("# {}\n\n## Goal\n\n", p.name);
    match p.goal.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
        Some(g) => m.push_str(&format!("{g}\n")),
        None => m.push_str("Not stated yet.\n"),
    }
    m.push_str(&format!("\n{REPOSITORIES}\n\n"));
    m.push_str(&repositories(&p.repos));
    m.push_str(
        "\n## Guidance\n\n\
         Project-level guidance for the coordinator and every worker goes here: \
         conventions, constraints, and what done means for this Project.\n\n\
         Learnings accepted from finished tasks land in `memory/`, one file per entry. \
         A worker reports one by appending `learned: <what to keep>` to its status log \
         before `done:` (`learned [files=a,b]: ...` names the files it is about); \
         the coordinator adds `learned [source=coordinator]: ...` to a finished task's log. \
         Each becomes a memory proposal for review.\n",
    );
    m
}

/// The heading of the Repositories section in `instructions.md`.
const REPOSITORIES: &str = "## Repositories";

/// The Repositories section's list, one line per repo.
fn repositories(repos: &[RepoSource]) -> String {
    if repos.is_empty() {
        return "None yet.\n".to_string();
    }
    repos
        .iter()
        .map(|r| format!("- `{}`: {}\n", r.name.as_deref().unwrap_or_default(), r.url))
        .collect()
}

/// `instructions` with its Repositories section listing `repos`, so the
/// coordinator's prompt keeps in step when repos are added or removed. The
/// rest of the file, the person's own edits included, is kept. A file
/// without the section gains none.
pub fn with_repositories(instructions: &str, repos: &[RepoSource]) -> String {
    let lines: Vec<&str> = instructions.split_inclusive('\n').collect();
    let Some(start) = lines.iter().position(|l| l.trim_end() == REPOSITORIES) else {
        return instructions.to_string();
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("## ") || l.starts_with("# "))
        .map_or(lines.len(), |i| start + 1 + i);
    let mut out: String = lines[..start].concat();
    out.push_str(REPOSITORIES);
    out.push_str("\n\n");
    out.push_str(&repositories(repos));
    if end < lines.len() {
        out.push('\n');
        out.push_str(&lines[end..].concat());
    }
    out
}

/// `owner/repo` for a github.com clone URL.
pub(crate) fn github_repo(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))
        .or_else(|| url.strip_prefix("git@github.com:"))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, repo) = rest.split_once('/')?;
    (!owner.is_empty() && !repo.is_empty() && !repo.contains('/'))
        .then(|| format!("{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::ProjectStatus;

    fn project() -> Project {
        Project {
            id: "prj_1".into(),
            name: "Quark \"MVP\"".into(),
            goal: Some("Ship J2:\nproject creation".into()),
            workspace_path: None,
            status: ProjectStatus::Provisioning,
            status_detail: None,
            repos: vec![
                RepoSource {
                    url: "https://github.com/quark-systems/quark.git".into(),
                    name: Some("quark".into()),
                },
                RepoSource {
                    url: "/srv/local.git".into(),
                    name: Some("local".into()),
                },
            ],
            agent_config: Some(AgentConfig {
                harness: "claude-code".into(),
                model: Some("claude-sonnet-5".into()),
                effort: Some("medium".into()),
                pool: None,
            }),
            dispatch_preset: Some(DispatchPreset::LightTrivial),
            delivery: Some(DeliveryPolicy::Direct),
            project_repo_path: None,
            standing_approval: false,
            merge_cooldown_minutes: 0,
            merge_cooldown_reviewer: None,
            merge_recheck: Default::default(),
            merge_recheck_exempt: quark_systems::default_merge_recheck_exempt(),
            merge_targets: Default::default(),
            archived_at: None,
            hidden: false,
            icon: None,
            icon_color: None,
            parent_id: None,
            started_by: None,
            accountable: None,
            created_at: "2026-10-02T00:00:00Z".into(),
            updated_at: "2026-10-02T00:00:00Z".into(),
        }
    }

    #[test]
    fn project_yaml_quotes_every_value() {
        let y = project_yaml(&project());
        assert!(y.contains("name: \"Quark \\\"MVP\\\"\"\n"), "{y}");
        assert!(y.contains("goal: \"Ship J2:\\nproject creation\"\n"), "{y}");
        assert!(y.contains(
            "    - name: \"quark\"\n      url: \"https://github.com/quark-systems/quark.git\"\n"
        ));
        assert!(y.contains("  - kind: \"github_issues\"\n    repo: \"quark-systems/quark\"\n"));
        assert!(y.contains("  policy: \"direct\"\n"));
        assert!(y.contains("  harness: \"claude-code\"\n  model: \"claude-sonnet-5\"\n"));
    }

    #[test]
    fn the_repositories_section_follows_the_repos() {
        let mut p = project();
        let rendered = instructions_md(&p);
        assert!(
            rendered.contains("- `local`: /srv/local.git\n"),
            "{rendered}"
        );
        // The person's own edits around the section are kept.
        let edited = rendered.replace("## Guidance\n\n", "## Guidance\n\nMind the gap.\n\n");
        p.repos.truncate(1);
        let after = with_repositories(&edited, &p.repos);
        assert!(!after.contains("local"), "{after}");
        assert!(after.contains(
            "## Repositories\n\n- `quark`: https://github.com/quark-systems/quark.git\n\n## Guidance"
        ));
        assert!(after.contains("## Guidance\n\nMind the gap.\n"), "{after}");
        assert_eq!(with_repositories(&after, &p.repos), after);
        p.repos.clear();
        let none = with_repositories(&after, &p.repos);
        assert!(
            none.contains("## Repositories\n\nNone yet.\n\n## Guidance"),
            "{none}"
        );
        // A file without the section is left alone; one ending in it is
        // rewritten to its end.
        assert_eq!(with_repositories("# Mine\n", &p.repos), "# Mine\n");
        assert_eq!(
            with_repositories("# P\n\n## Repositories\n\n- `old`: x\n", &p.repos),
            "# P\n\n## Repositories\n\nNone yet.\n"
        );
    }

    #[test]
    fn dispatch_presets() {
        let mut p = project();
        let y = dispatch_yaml(&p);
        assert!(y.contains("  - name: \"trivial-edit\""), "{y}");
        assert!(
            y.contains(
                "      - { harness: \"claude-code\", model: \"claude-sonnet-5\", effort: \"low\" }"
            ),
            "{y}"
        );
        assert!(y.ends_with("default:\n  - { harness: \"claude-code\", model: \"claude-sonnet-5\", effort: \"medium\" }\n"), "{y}");
        p.dispatch_preset = Some(DispatchPreset::Single);
        assert!(dispatch_yaml(&p).contains("rules: []\n"));
        p.dispatch_preset = None;
        let y = dispatch_yaml(&p);
        assert!(!crate::crew_dispatch::owns_rules(&y).unwrap(), "{y}");
    }

    #[test]
    fn profiles_name_their_account_pool() {
        let mut p = project();
        p.agent_config.as_mut().unwrap().pool = Some("max".into());
        let y = dispatch_yaml(&p);
        assert!(y.ends_with("effort: \"medium\", pool: \"max\" }\n"), "{y}");
        assert!(project_yaml(&p).contains("  pool: \"max\"\n"));
    }

    #[test]
    fn github_trackers() {
        assert_eq!(
            github_repo("git@github.com:o/r.git").as_deref(),
            Some("o/r")
        );
        assert_eq!(
            github_repo("https://github.com/o/r").as_deref(),
            Some("o/r")
        );
        assert_eq!(github_repo("https://gitlab.com/o/r"), None);
        assert_eq!(github_repo("https://github.com/o/r/tree/x"), None);
    }

    #[test]
    fn init_commits_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("projects/prj_1.git");
        let checkout = dir.path().join("ws/project");
        std::fs::create_dir_all(dir.path().join("ws")).unwrap();
        let p = project();
        init(&bare, &checkout, &p).unwrap();
        for (rel, _) in render(&p) {
            assert!(checkout.join(rel).is_file(), "{rel}");
        }
        let log = git(Some(&bare), &["log", "--format=%s", "main"]).unwrap();
        assert_eq!(log, "Create Project Quark \"MVP\"");
        let files = git(Some(&bare), &["ls-tree", "-r", "--name-only", "main"]).unwrap();
        assert!(files.contains("memory/.gitkeep") && files.contains("instructions.md"));

        // A lost checkout is recloned; nothing new is committed.
        std::fs::remove_dir_all(&checkout).unwrap();
        init(&bare, &checkout, &p).unwrap();
        init(&bare, &checkout, &p).unwrap();
        assert!(checkout.join("project.yaml").is_file());
        let count = git(Some(&bare), &["rev-list", "--count", "main"]).unwrap();
        assert_eq!(count, "1");
    }

    #[test]
    fn commit_new_file_adds_one_file_in_its_own_commit() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("projects/prj_1.git");
        let checkout = dir.path().join("ws/project");
        std::fs::create_dir_all(dir.path().join("ws")).unwrap();
        init(&bare, &checkout, &project()).unwrap();

        // Someone else moved main, and the checkout has unrelated edits.
        let other = dir.path().join("other");
        git(
            None,
            &[
                "clone",
                "--quiet",
                bare.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        )
        .unwrap();
        std::fs::write(other.join("library/notes.md"), "notes\n").unwrap();
        git(Some(&other), &["add", "--all"]).unwrap();
        commit(&other, "Add notes", &[]).unwrap();
        git(Some(&other), &["push", "--quiet", "origin", "HEAD:main"]).unwrap();
        std::fs::write(checkout.join("instructions.md"), "edited\n").unwrap();

        let name = |taken: &dyn Fn(&str) -> bool| {
            assert!(taken("memory/.gitkeep"));
            "memory/2026-10-02-x.md".to_string()
        };
        let (rel, sha) = commit_new_file(&bare, &checkout, name, "entry\n", "Remember x").unwrap();
        assert_eq!(rel, "memory/2026-10-02-x.md");
        assert_eq!(git(Some(&bare), &["rev-parse", "main"]).unwrap(), sha);
        assert_eq!(
            git(Some(&bare), &["show", "main:memory/2026-10-02-x.md"]).unwrap(),
            "entry"
        );
        let changed = git(Some(&bare), &["show", "--name-only", "--format=%s", "main"]).unwrap();
        assert_eq!(changed, "Remember x\n\nmemory/2026-10-02-x.md");
        // The checkout has the entry and keeps its own edit uncommitted.
        assert!(checkout.join("library/notes.md").is_file());
        assert_eq!(
            std::fs::read_to_string(checkout.join("instructions.md")).unwrap(),
            "edited\n"
        );
    }

    #[test]
    fn commit_file_replaces_one_file_in_its_own_commit() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("projects/prj_1.git");
        let checkout = dir.path().join("ws/project");
        std::fs::create_dir_all(dir.path().join("ws")).unwrap();
        init(&bare, &checkout, &project()).unwrap();
        std::fs::write(checkout.join("instructions.md"), "edited\n").unwrap();
        let before = git(Some(&bare), &["rev-parse", "main:dispatch.yaml"]).unwrap();

        let save = |body: &'static str| {
            commit_file(
                &bare,
                &checkout,
                "dispatch.yaml",
                |current| {
                    let (blob, text) = current.expect("the file is on main");
                    assert_eq!(blob.len(), 40);
                    assert!(text.contains("rules:"));
                    Ok::<_, RepoError>(body.to_string())
                },
                "Update dispatch rules",
            )
        };
        let sha = save("rules: []\n").unwrap().expect("a commit");
        assert_eq!(git(Some(&bare), &["rev-parse", "main"]).unwrap(), sha);
        let changed = git(Some(&bare), &["show", "--name-only", "--format=%s", "main"]).unwrap();
        assert_eq!(changed, "Update dispatch rules\n\ndispatch.yaml");
        assert_ne!(
            git(Some(&bare), &["rev-parse", "main:dispatch.yaml"]).unwrap(),
            before
        );
        // The same text again is no commit, and the other edit is untouched.
        assert_eq!(save("rules: []\n").unwrap(), None);
        assert_eq!(git(Some(&bare), &["rev-parse", "main"]).unwrap(), sha);
        assert_eq!(
            std::fs::read_to_string(checkout.join("instructions.md")).unwrap(),
            "edited\n"
        );

        // An edit the closure refuses, and one the checkout has not committed.
        let refused = commit_file(
            &bare,
            &checkout,
            "dispatch.yaml",
            |_| Err(RepoError::Uncommitted("nope".into())),
            "m",
        );
        assert!(matches!(refused, Err(RepoError::Uncommitted(p)) if p == "nope"));
        std::fs::write(checkout.join("dispatch.yaml"), "rules: [] # mine\n").unwrap();
        let err = save("default: { harness: \"pi\" }\n").unwrap_err();
        assert!(matches!(err, RepoError::Uncommitted(p) if p == "dispatch.yaml"));
        assert_eq!(git(Some(&bare), &["rev-parse", "main"]).unwrap(), sha);

        // A file main does not have yet is added.
        let added = commit_file(
            &bare,
            &checkout,
            "library/x.md",
            |current| {
                assert_eq!(current, None);
                Ok::<_, RepoError>("x\n".to_string())
            },
            "Add x",
        );
        assert!(added.unwrap().is_some());
        assert_eq!(
            git(Some(&bare), &["show", "main:library/x.md"]).unwrap(),
            "x"
        );
    }
}
