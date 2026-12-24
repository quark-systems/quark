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
    BundleCounts, BundleLink, BundleManifest, BundleProject, BundleSource, BundleTarget,
    CheckLevel, PreflightCheck, Project, RepoSource, SplitItem, SplitItemKind, SplitPreview,
    SplitSpec, SplitTarget, TaskState, BUNDLE_FORMAT, GROUP_FORMAT,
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
    #[error("{0}")]
    Invalid(String),
}

pub(crate) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> ExportError + '_ {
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
    let mut manifest = export_split(src, project, &whole(project), root).await?;
    manifest
        .checks
        .extend(links_outside(src.store, std::slice::from_ref(project))?);
    write_json(&root.join(MANIFEST), &manifest)?;
    Ok(manifest)
}

/// Writes the program office `office` and its `teams` as one bundle into
/// `root`, an empty directory: one target per Project, each whole and
/// keeping its id, with the links between their issues.
pub async fn export_group(
    src: &Sources<'_>,
    office: &Project,
    teams: &[Project],
    root: &Path,
) -> Result<BundleManifest, ExportError> {
    let members: Vec<Project> = std::iter::once(office).chain(teams).cloned().collect();
    let mut dirs: BTreeMap<String, String> = BTreeMap::new();
    let mut group = BundleManifest {
        format: GROUP_FORMAT.into(),
        exported_at: crate::now_rfc3339(),
        source: BundleSource {
            project_id: office.id.clone(),
            project_name: office.name.clone(),
            quarkd_version: env!("CARGO_PKG_VERSION").into(),
        },
        targets: Vec::new(),
        links: Vec::new(),
        left_behind: BundleCounts::default(),
        checks: Vec::new(),
        parent: None,
    };
    let targets = root.join(TARGETS_DIR);
    std::fs::create_dir_all(&targets).map_err(io(&targets))?;
    for (i, p) in members.iter().enumerate() {
        // Two Projects may share a name; the number keeps their
        // directories apart.
        let dir = format!("p{}", i + 1);
        let part = root.join("part");
        std::fs::create_dir(&part).map_err(io(&part))?;
        let one = export_split(src, p, &whole(p), &part).await?;
        let mut t = one.targets.into_iter().next().expect("one target");
        let from = part.join(TARGETS_DIR).join(&t.dir);
        std::fs::rename(&from, targets.join(&dir)).map_err(io(&from))?;
        std::fs::remove_dir_all(&part).map_err(io(&part))?;
        t.dir = dir.clone();
        t.project_id = Some(p.id.clone());
        t.archived = p.archived_at.is_some();
        group.targets.push(t);
        group.left_behind.memories += one.left_behind.memories;
        group
            .checks
            .extend(one.checks.into_iter().map(|c| PreflightCheck {
                target: Some(dir.clone()),
                message: format!("{}: {}", p.name, c.message),
                ..c
            }));
        dirs.insert(p.id.clone(), dir);
    }
    group.parent = dirs.get(&office.id).cloned();
    for p in &members {
        for l in src.store.list_project_links(&p.id)? {
            // Each link is listed by both its Projects; take it once.
            if l.project_id != p.id {
                continue;
            }
            if let Some(on) = dirs.get(&l.depends_on_project) {
                group.links.push(BundleLink {
                    target: dirs[&p.id].clone(),
                    issue: l.issue_id,
                    depends_on_target: Some(on.clone()),
                    depends_on: l.depends_on_issue,
                    kind: l.kind,
                    resolved: l.resolved_at.is_some(),
                });
            }
        }
    }
    group.checks.extend(links_outside(src.store, &members)?);
    write_json(&root.join(MANIFEST), &group)?;
    Ok(group)
}

/// The open links between one of `members` and a Project that is not.
pub fn outside_links(
    store: &Store,
    members: &[Project],
) -> Result<Vec<quark_systems::ProjectLink>, StoreError> {
    let inside = |id: &str| members.iter().any(|m| m.id == id);
    let mut out = Vec::new();
    for m in members {
        // Only one end is a member, so no link is listed twice.
        out.extend(store.list_project_links(&m.id)?.into_iter().filter(|l| {
            l.resolved_at.is_none() && inside(&l.project_id) != inside(&l.depends_on_project)
        }));
    }
    Ok(out)
}

/// A blocking check for each Project outside `members` that shares open
/// issue links with one of them: they cannot follow a move.
fn links_outside(store: &Store, members: &[Project]) -> Result<Vec<PreflightCheck>, ExportError> {
    let inside = |id: &str| members.iter().any(|m| m.id == id);
    let mut outside: BTreeMap<String, usize> = BTreeMap::new();
    for l in outside_links(store, members)? {
        let other = if inside(&l.project_id) {
            l.depends_on_project
        } else {
            l.project_id
        };
        *outside.entry(other).or_default() += 1;
    }
    Ok(outside
        .into_iter()
        .map(|(id, n)| {
            let name = store.get_project(&id).map_or(id, |p| p.name);
            PreflightCheck {
                level: CheckLevel::Block,
                code: "linked_outside".into(),
                target: None,
                message: format!(
                    "{n} issue {} with {name}, which stays here; finish or remove {} before moving",
                    if n == 1 { "link" } else { "links" },
                    if n == 1 { "it" } else { "them" }
                ),
            }
        })
        .collect())
}

/// The split that takes the whole Project as one target.
pub fn whole(project: &Project) -> SplitSpec {
    SplitSpec {
        targets: vec![SplitTarget {
            name: project.name.clone(),
            rest: true,
            ..Default::default()
        }],
        parent: None,
    }
}

/// One line of the Beads export: its text as `bd` wrote it, and parsed.
struct Line {
    raw: String,
    value: serde_json::Value,
}

impl Line {
    fn str_field(&self, key: &str) -> Option<&str> {
        self.value.get(key).and_then(|v| v.as_str())
    }
}

/// Writes `project` split as `spec` says into `root`, an empty directory:
/// one target directory per [`SplitTarget`], and `manifest.json`.
pub async fn export_split(
    src: &Sources<'_>,
    project: &Project,
    spec: &SplitSpec,
    root: &Path,
) -> Result<BundleManifest, ExportError> {
    split_into(src, project, spec, root, Make::Bundle, None).await
}

/// Writes the teams a split makes where the Project lives into `root`, an
/// empty directory. The Project stays as their program office, so no target
/// takes the rest; repos in local folders and memories about this machine
/// go to the teams as they are.
pub async fn export_teams(
    src: &Sources<'_>,
    project: &Project,
    spec: &SplitSpec,
    root: &Path,
) -> Result<BundleManifest, ExportError> {
    check_teams(src.store, project, spec)?;
    split_into(src, project, spec, root, Make::Teams, None).await
}

/// The manifest [`export_teams`] would write and where each item goes, without copying the Project
/// repo or its LFS objects for each team: no target has a head or hashes.
pub async fn preview_teams(
    src: &Sources<'_>,
    project: &Project,
    spec: &SplitSpec,
) -> Result<SplitPreview, ExportError> {
    check_teams(src.store, project, spec)?;
    let root = tempfile::tempdir().map_err(io(src.home))?;
    let mut items = Vec::new();
    let manifest = split_into(
        src,
        project,
        spec,
        root.path(),
        Make::TeamsPreview,
        Some(&mut items),
    )
    .await?;
    Ok(SplitPreview { manifest, items })
}

/// Writes what `target`, a Project that exists, takes from `project` into
/// `root`, an empty directory: its issues and memories as JSONL under
/// [`TARGETS_DIR`], without the dependencies that end outside. Returns the
/// manifest and where each item goes.
pub async fn export_transfer(
    src: &Sources<'_>,
    project: &Project,
    target: SplitTarget,
    root: &Path,
) -> Result<SplitPreview, ExportError> {
    let spec = SplitSpec {
        targets: vec![target],
        parent: None,
    };
    let mut items = Vec::new();
    let manifest = split_into(src, project, &spec, root, Make::Transfer, Some(&mut items)).await?;
    Ok(SplitPreview { manifest, items })
}

/// What [`split_into`] makes.
#[derive(Clone, Copy, PartialEq)]
enum Make {
    /// Bundles for another Quark.
    Bundle,
    /// Teams where the Project lives, which stays as their program office.
    Teams,
    /// Only the manifest of those teams.
    TeamsPreview,
    /// The issues and memories another Project takes, and the manifest.
    Transfer,
}

/// Refuses what a split where the Project lives does not do.
fn check_teams(store: &Store, project: &Project, spec: &SplitSpec) -> Result<(), ExportError> {
    let refuse = |why: &str| Err(ExportError::Invalid(why.to_string()));
    if project.parent_id.is_some() {
        return refuse("this Project is a team already; split its program office instead");
    }
    if project.archived_at.is_some() {
        return refuse("an archived Project cannot be split");
    }
    if !store.issue_tracking(&project.id)?.is_builtin() {
        return refuse("a Project whose issues live in another tracker cannot be split yet");
    }
    if spec.parent.is_some() || spec.targets.iter().any(|t| t.rest) {
        return refuse("the Project itself keeps the rest and becomes the program office; leave out `rest` and `parent`");
    }
    if let Some(t) = spec
        .targets
        .iter()
        .find(|t| !t.decisions.is_empty() || !t.memory_proposals.is_empty())
    {
        return refuse(&format!(
            "{}: decisions and memory proposals stay with the program office",
            t.name
        ));
    }
    Ok(())
}

async fn split_into(
    src: &Sources<'_>,
    project: &Project,
    spec: &SplitSpec,
    root: &Path,
    make: Make,
    items: Option<&mut Vec<SplitItem>>,
) -> Result<BundleManifest, ExportError> {
    let in_place = make != Make::Bundle;
    let preview = matches!(make, Make::TeamsPreview | Make::Transfer);
    let dirs = check_spec(project, spec)?;
    let bare = project
        .project_repo_path
        .as_deref()
        .map(Path::new)
        .filter(|b| b.is_dir());
    let head = match bare {
        Some(b) => rev_parse(b)?,
        None => None,
    };
    let library = match (bare, &head) {
        (Some(b), Some(_)) => artifacts_of(b, &project.id)?,
        _ => Vec::new(),
    };
    let artifacts: Vec<String> = library.iter().map(|(id, _)| id.clone()).collect();
    let (issues, memories) = beads_lines(src, &project.id).await?;
    let decisions = src.store.list_project_decisions(Some(&project.id), None)?;
    let proposals: Vec<_> = src
        .store
        .list_memory_proposals(&project.id, None)?
        .into_iter()
        .filter(|p| p.state.is_open())
        .collect();

    let book = src.store.memory_book(&project.id)?;
    let charter = src
        .store
        .memory_curator(&project.id)?
        .charter
        .map(|c| c.text);

    // Which target takes each item: `None` leaves it in the source.
    let rest = spec.targets.iter().position(|t| t.rest);
    let issue_ids: Vec<String> = issues
        .iter()
        .map(|l| l.str_field("id").unwrap_or_default().to_string())
        .collect();
    let mut issue_to = assign(
        "issue",
        &issue_ids,
        spec,
        rest,
        |t, i| {
            t.issues.contains(&issue_ids[i])
                || issues[i]
                    .value
                    .get("labels")
                    .and_then(|l| l.as_array())
                    .is_some_and(|ls| {
                        ls.iter()
                            .filter_map(|l| l.as_str())
                            .any(|l| t.labels.iter().any(|x| x == l))
                    })
        },
        |t| &t.issues,
    )?;
    let memory_keys: Vec<String> = memories
        .iter()
        .map(|l| l.str_field("key").unwrap_or_default().to_string())
        .collect();
    let mut memory_to = assign(
        "memory",
        &memory_keys,
        spec,
        rest,
        |t, i| t.memories.contains(&memory_keys[i]),
        |t| &t.memories,
    )?;
    if make == Make::Transfer {
        // Quark mirrors each Project's own decisions and standing rules in
        // its Beads; the mirror stays with them.
        for (i, line) in issues.iter().enumerate() {
            let of = line.str_field("external_ref").unwrap_or_default();
            if of.starts_with(crate::beads::REF_PREFIX) {
                issue_to[i] = None;
            }
        }
        for (i, key) in memory_keys.iter().enumerate() {
            if key.starts_with(crate::beads::RULE_KEY_PREFIX) {
                memory_to[i] = None;
            }
        }
    }
    let mut checks = Vec::new();
    // A memory about this machine stays here unless a target names it.
    for (i, line) in memories.iter().enumerate() {
        if in_place {
            break;
        }
        let Some(why) = host_bound(&line.raw) else {
            continue;
        };
        let named = spec
            .targets
            .iter()
            .any(|t| t.memories.contains(&memory_keys[i]));
        if !named {
            memory_to[i] = None;
        }
        checks.push(PreflightCheck {
            level: CheckLevel::Warn,
            code: "memory_host_bound".into(),
            target: None,
            message: format!(
                "memory {:?} mentions {why}, which only holds on this machine; {}",
                memory_keys[i],
                if named {
                    "it moves because a target names it"
                } else {
                    "it stays here"
                }
            ),
        });
    }
    let repos = if in_place {
        project.repos.clone()
    } else {
        resolve_repos(&project.repos, &mut checks)
    };
    if in_place && (make != Make::Transfer || rest.is_some()) {
        let secrets = src.store.project_secrets(&project.id)?.len();
        let cloud = src.store.project_cloud_account(&project.id)?.is_some();
        let kept = match (secrets, cloud) {
            (0, false) => None,
            (0, true) => Some("the cloud account".to_string()),
            (n, false) => Some(format!("secrets ({n})")),
            (n, true) => Some(format!("secrets ({n}) and the cloud account")),
        };
        if let Some(kept) = kept {
            checks.push(PreflightCheck {
                level: CheckLevel::Warn,
                code: "access_stays".into(),
                target: None,
                message: format!(
                    "{kept} set for this Project stay with it; set up what {} needs in its Settings",
                    if make == Make::Transfer {
                        spec.targets[0].name.as_str()
                    } else {
                        "each team"
                    }
                ),
            });
        }
    }
    if in_place {
        // The worker and its pull request stay in this Project, and so
        // must the issue they are for.
        for l in src.store.open_task_issues(&project.id)? {
            let Some(ti) = issue_ids
                .iter()
                .position(|i| *i == l.issue_id)
                .and_then(|i| issue_to[i])
            else {
                continue;
            };
            let at = match (&l.pull_request_url, &l.task_title) {
                (Some(url), _) => format!("has a pull request open ({url})"),
                (None, Some(title)) => format!("has a worker on it ({title})"),
                (None, None) => "has a worker on it".into(),
            };
            checks.push(PreflightCheck {
                level: CheckLevel::Block,
                code: "issue_in_work".into(),
                target: Some(dirs[ti].clone()),
                message: format!(
                    "{} {at}; finish or cancel it before {} takes the issue",
                    l.issue_id, spec.targets[ti].name
                ),
            });
        }
    }
    let busy: Vec<String> = src
        .store
        .list_tasks(&project.id)?
        .into_iter()
        .filter(|t| {
            matches!(
                t.state,
                TaskState::Queued
                    | TaskState::Running
                    | TaskState::NeedsDecision
                    | TaskState::Blocked
                    | TaskState::Paused
            )
        })
        .map(|t| t.title)
        .collect();
    if !in_place && !busy.is_empty() {
        checks.push(PreflightCheck {
            level: CheckLevel::Warn,
            code: "workers_running".into(),
            target: None,
            message: format!(
                "{} workers are still at work ({}); a move waits for them to reach review or be cancelled",
                busy.len(),
                busy.join(", ")
            ),
        });
    }
    let decision_ids: Vec<String> = decisions.iter().map(|d| d.id.clone()).collect();
    let decision_to = assign(
        "decision",
        &decision_ids,
        spec,
        rest,
        |t, i| t.decisions.contains(&decision_ids[i]),
        |t| &t.decisions,
    )?;
    let proposal_ids: Vec<String> = proposals.iter().map(|p| p.id.clone()).collect();
    let proposal_to = assign(
        "memory proposal",
        &proposal_ids,
        spec,
        rest,
        |t, i| t.memory_proposals.contains(&proposal_ids[i]),
        |t| &t.memory_proposals,
    )?;
    // An artifact is named by its id or its slug.
    let named_artifact = |t: &SplitTarget, i: usize| {
        let (id, slug) = &library[i];
        t.artifacts.iter().any(|a| a == id || a == slug)
    };
    for t in &spec.targets {
        if let Some(missing) = t
            .artifacts
            .iter()
            .find(|a| !library.iter().any(|(id, slug)| id == *a || slug == *a))
        {
            return Err(ExportError::Invalid(format!(
                "{}: no artifact {missing:?} in the Project",
                t.name
            )));
        }
    }
    let artifact_to = assign("artifact", &artifacts, spec, rest, named_artifact, |_| {
        &NONE
    })?;
    if let Some(items) = items {
        let work = src.store.open_task_issues(&project.id)?;
        let at = |to: Option<usize>| to.map(|ti| dirs[ti].clone());
        for (i, line) in issues.iter().enumerate() {
            let on_it = work.iter().find(|l| l.issue_id == issue_ids[i]);
            items.push(SplitItem {
                kind: SplitItemKind::Issue,
                id: issue_ids[i].clone(),
                title: line.str_field("title").unwrap_or_default().to_string(),
                target: at(issue_to[i]),
                labels: line.value["labels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l.as_str().map(str::to_string))
                    .collect(),
                closed: line.str_field("status") == Some("closed"),
                in_work: on_it.is_some(),
                task_id: on_it.and_then(|l| l.task_id.clone()),
                arrives_as: None,
                known_there: false,
            });
        }
        let plain = |kind, id: &str, title: String, to| SplitItem {
            kind,
            id: id.to_string(),
            title,
            target: at(to),
            labels: Vec::new(),
            closed: false,
            in_work: false,
            task_id: None,
            arrives_as: None,
            known_there: false,
        };
        for (i, line) in memories.iter().enumerate() {
            let text = line.str_field("value").unwrap_or_default();
            items.push(plain(
                SplitItemKind::Memory,
                &memory_keys[i],
                opening(text),
                memory_to[i],
            ));
        }
        for (i, (id, slug)) in library.iter().enumerate() {
            let title = src
                .store
                .get_artifact(&project.id, id)
                .map_or_else(|_| slug.clone(), |a| a.title);
            items.push(plain(SplitItemKind::Artifact, id, title, artifact_to[i]));
        }
        if make == Make::Transfer {
            for (i, d) in decisions.iter().enumerate() {
                let to = decision_to[i];
                let named = format!("D-{} {}", d.number, opening(&d.question));
                items.push(SplitItem {
                    closed: d.state == quark_systems::DecisionState::Answered,
                    ..plain(SplitItemKind::Decision, &d.id, named, to)
                });
            }
        }
    }
    // Gates that hold an issue for another Project's: Beads does not export
    // them, and the Quark that imports the link makes its own.
    let gates: Vec<String> = src
        .store
        .list_project_links(&project.id)?
        .into_iter()
        .filter(|l| l.project_id == project.id)
        .filter_map(|l| l.gate_id)
        .collect();
    let target_of_issue: BTreeMap<&str, Option<usize>> = issue_ids
        .iter()
        .map(String::as_str)
        .zip(issue_to.iter().copied())
        .collect();

    let mut links = Vec::new();
    let mut targets = Vec::new();
    for (ti, t) in spec.targets.iter().enumerate() {
        let dir = &dirs[ti];
        let target_root = root.join(TARGETS_DIR).join(dir);
        std::fs::create_dir_all(&target_root).map_err(io(&target_root))?;
        let mut counts = BundleCounts::default();

        let mut settings = bundle_project(project);
        settings.repos = repos.clone();
        settings.name = t.name.trim().to_string();
        settings.memory_charter = charter.clone();
        if let Some(goal) = &t.goal {
            settings.goal = Some(goal.clone());
        }
        if let Some(keep) = &t.repos {
            settings
                .repos
                .retain(|r| r.name.as_ref().is_some_and(|n| keep.contains(n)));
        }
        write_json(&target_root.join("project.json"), &settings)?;

        // The Project repo, without the artifacts other targets take.
        let mut target_head = None;
        if preview {
            counts.artifacts = artifact_to.iter().filter(|to| **to == Some(ti)).count();
            if let Some(b) = bare {
                counts.lfs_objects = lfs_objects(b)?.len();
            }
        } else if let (Some(b), Some(h)) = (bare, &head) {
            let drop: Vec<&str> = library
                .iter()
                .zip(&artifact_to)
                .filter(|(_, to)| **to != Some(ti))
                .map(|((_, slug), _)| slug.as_str())
                .collect();
            let bundle = target_root.join("project.git");
            target_head = Some(if drop.is_empty() && t.instructions.is_none() {
                git(b, &["bundle", "create", &bundle.to_string_lossy(), "--all"])?;
                h.clone()
            } else {
                pruned_bundle(b, &drop, t.instructions.as_deref(), &t.name, &bundle)?
            });
            counts.artifacts = artifact_to.iter().filter(|to| **to == Some(ti)).count();
            counts.lfs_objects = copy_lfs(b, &target_root.join("lfs"))?;
        } else if let Some(b) = bare {
            counts.lfs_objects = copy_lfs(b, &target_root.join("lfs"))?;
        }

        // Issues, with dependencies on another Project's issues as links.
        let mut text = String::new();
        for (i, line) in issues.iter().enumerate() {
            if issue_to[i] != Some(ti) {
                continue;
            }
            counts.issues += 1;
            if line.str_field("status") != Some("closed") {
                counts.open_issues += 1;
            }
            let mut value = line.value.clone();
            let mut moved = false;
            if let Some(deps) = value.get_mut("dependencies").and_then(|d| d.as_array_mut()) {
                deps.retain(|d| {
                    let on = d
                        .get("depends_on_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if gates.iter().any(|g| g == on) {
                        moved = true;
                        return false;
                    }
                    match target_of_issue.get(on) {
                        Some(to) if *to != Some(ti) => {
                            links.push(BundleLink {
                                target: dir.clone(),
                                issue: issue_ids[i].clone(),
                                depends_on_target: to.map(|x| dirs[x].clone()),
                                depends_on: on.to_string(),
                                kind: d
                                    .get("type")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("blocks")
                                    .to_string(),
                                resolved: false,
                            });
                            moved = true;
                            false
                        }
                        _ => true,
                    }
                });
            }
            if moved {
                text.push_str(&serde_json::to_string(&value).expect("serializable"));
            } else {
                text.push_str(&line.raw);
            }
            text.push('\n');
        }
        let path = target_root.join("issues.jsonl");
        std::fs::write(&path, text).map_err(io(&path))?;

        let mut text = String::new();
        for (i, line) in memories.iter().enumerate() {
            if memory_to[i] == Some(ti) {
                counts.memories += 1;
                text.push_str(&line.raw);
                text.push('\n');
            }
        }
        let path = target_root.join("memories.jsonl");
        std::fs::write(&path, text).map_err(io(&path))?;

        // What the book knows of the memories it takes; the archive goes
        // with the rest.
        let takes = |key: &str| {
            memory_keys
                .iter()
                .position(|k| k == key)
                .is_some_and(|i| memory_to[i] == Some(ti))
        };
        let mine: Vec<_> = book
            .iter()
            .filter(|e| match e.archived {
                None => takes(&e.key),
                Some(_) => rest == Some(ti),
            })
            .collect();
        if !mine.is_empty() {
            write_jsonl(&target_root.join("memory-book.jsonl"), &mine)?;
        }

        let mine: Vec<_> = decisions
            .iter()
            .zip(&decision_to)
            .filter(|(_, to)| **to == Some(ti))
            .map(|(d, _)| d)
            .collect();
        counts.decisions = mine.len();
        counts.open_decisions = mine
            .iter()
            .filter(|d| d.state == quark_systems::DecisionState::Open)
            .count();
        write_jsonl(&target_root.join("decisions.jsonl"), &mine)?;

        let mine: Vec<_> = proposals
            .iter()
            .zip(&proposal_to)
            .filter(|(_, to)| **to == Some(ti))
            .map(|(p, _)| p)
            .collect();
        counts.memory_proposals = mine.len();
        write_jsonl(&target_root.join("memory-proposals.jsonl"), &mine)?;

        targets.push(BundleTarget {
            name: settings.name,
            dir: dir.clone(),
            // Teams get their ids here: a bundle with one target would
            // otherwise become the Project it was taken from.
            project_id: (make == Make::Teams)
                .then(|| format!("prj_{}", uuid::Uuid::now_v7().simple())),
            archived: false,
            project_repo_head: target_head,
            counts,
            files: if preview {
                BTreeMap::new()
            } else {
                hash_tree(&target_root)?
            },
        });
    }

    if in_place {
        // The Project stays, so what it keeps may wait for what went.
        for (i, line) in issues.iter().enumerate() {
            let deps = line.value.get("dependencies").and_then(|d| d.as_array());
            for d in deps.into_iter().flatten() {
                let on = d["depends_on_id"].as_str().unwrap_or_default();
                if let (None, Some(Some(to))) = (issue_to[i], target_of_issue.get(on)) {
                    links.push(BundleLink {
                        target: String::new(),
                        issue: issue_ids[i].clone(),
                        depends_on_target: Some(dirs[*to].clone()),
                        depends_on: on.to_string(),
                        kind: d["type"].as_str().unwrap_or("blocks").to_string(),
                        resolved: false,
                    });
                }
            }
        }
    }

    checks.extend(families_apart(&issues, &issue_ids, &links, &targets));

    let left = |to: &[Option<usize>]| to.iter().filter(|t| t.is_none()).count();
    let manifest = BundleManifest {
        format: if make == Make::Teams {
            GROUP_FORMAT
        } else {
            BUNDLE_FORMAT
        }
        .into(),
        exported_at: crate::now_rfc3339(),
        source: BundleSource {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            quarkd_version: env!("CARGO_PKG_VERSION").into(),
        },
        targets,
        links,
        left_behind: BundleCounts {
            issues: left(&issue_to),
            open_issues: issues
                .iter()
                .zip(&issue_to)
                .filter(|(l, to)| to.is_none() && l.str_field("status") != Some("closed"))
                .count(),
            memories: left(&memory_to),
            decisions: left(&decision_to),
            open_decisions: decisions
                .iter()
                .zip(&decision_to)
                .filter(|(d, to)| to.is_none() && d.state == quark_systems::DecisionState::Open)
                .count(),
            memory_proposals: left(&proposal_to),
            artifacts: left(&artifact_to),
            lfs_objects: 0,
        },
        checks,
        parent: spec
            .parent
            .as_ref()
            .map(|p| crate::project_export::target_dir_name(p)),
    };
    write_json(&root.join(MANIFEST), &manifest)?;
    Ok(manifest)
}

/// Says which open issues end up in another Project than the open issue
/// above them: often one the plan left out, and never seen once it is split.
fn families_apart(
    issues: &[Line],
    ids: &[String],
    links: &[BundleLink],
    targets: &[BundleTarget],
) -> Option<PreflightCheck> {
    const MOST: usize = 10;
    let open: BTreeMap<&str, &str> = ids
        .iter()
        .zip(issues)
        .filter(|(_, l)| l.str_field("status") != Some("closed"))
        .map(|(id, l)| (id.as_str(), l.str_field("title").unwrap_or_default()))
        .collect();
    let goes = |dir: Option<&str>| {
        targets
            .iter()
            .find(|t| Some(t.dir.as_str()) == dir)
            .map_or("stays".to_string(), |t| format!("goes to {}", t.name))
    };
    let apart: Vec<String> = links
        .iter()
        .filter(|l| l.kind == "parent-child")
        .filter_map(|l| {
            let child = open.get(l.issue.as_str())?;
            let above = open.get(l.depends_on.as_str())?;
            Some(format!(
                "{} \u{201c}{child}\u{201d} {}, and {} \u{201c}{above}\u{201d} above it {}",
                l.issue,
                goes(Some(&l.target)),
                l.depends_on,
                goes(l.depends_on_target.as_deref()),
            ))
        })
        .collect();
    let n = apart.len();
    let more = match n.saturating_sub(MOST) {
        0 => String::new(),
        more => format!("; and {more} more"),
    };
    (n > 0).then(|| PreflightCheck {
        level: CheckLevel::Warn,
        code: "family_apart".into(),
        target: None,
        message: format!(
            "{} from the issue above: {}{more}",
            if n == 1 {
                "1 issue is parted".to_string()
            } else {
                format!("{n} issues are parted")
            },
            apart[..n.min(MOST)].join("; ")
        ),
    })
}

static NONE: Vec<String> = Vec::new();

/// How a memory starts: its first line, cut short.
fn opening(text: &str) -> String {
    const MOST: usize = 160;
    let line = text.trim().lines().next().unwrap_or_default();
    match line.char_indices().nth(MOST) {
        Some((at, _)) => format!("{}…", line[..at].trim_end()),
        None => line.to_string(),
    }
}

/// What in a memory ties it to the machine it was written on, if anything:
/// a home folder path, the local host, a local secret store or a cache.
pub fn host_bound(text: &str) -> Option<&'static str> {
    const MARKERS: &[(&str, &str)] = &[
        ("/Users/", "a home folder path"),
        ("/home/", "a home folder path"),
        ("~/", "a home folder path"),
        ("localhost", "the local host"),
        ("127.0.0.1", "the local host"),
        ("Keychain", "the Keychain"),
        ("keychain", "the Keychain"),
        ("1Password", "1Password"),
        ("passkey", "a passkey sign-in"),
        (".cache/", "a local cache"),
    ];
    MARKERS
        .iter()
        .find(|(m, _)| text.contains(m))
        .map(|(_, why)| *why)
}

/// The Project's repos with each local checkout replaced by its `origin`,
/// which another machine can clone. One without an origin is kept and
/// blocks the move.
fn resolve_repos(repos: &[RepoSource], checks: &mut Vec<PreflightCheck>) -> Vec<RepoSource> {
    repos
        .iter()
        .map(|r| {
            let Some(path) = local_path(&r.url) else {
                return r.clone();
            };
            let origin = Command::new("git")
                .arg("-C")
                .arg(&path)
                .args(["remote", "get-url", "origin"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|u| !u.is_empty() && local_path(u).is_none());
            let name = r.name.clone().unwrap_or_else(|| r.url.clone());
            match origin {
                Some(url) => {
                    checks.push(PreflightCheck {
                        level: CheckLevel::Warn,
                        code: "repo_resolved".into(),
                        target: None,
                        message: format!("repo {name} is a local folder; its origin {url} is used"),
                    });
                    RepoSource {
                        url,
                        name: r.name.clone(),
                    }
                }
                None => {
                    checks.push(PreflightCheck {
                        level: CheckLevel::Block,
                        code: "repo_local".into(),
                        target: None,
                        message: format!(
                            "repo {name} is a local folder with no origin to clone; push it somewhere first"
                        ),
                    });
                    r.clone()
                }
            }
        })
        .collect()
}

/// The folder a repo URL names when it is a local path, not a clone URL.
pub fn local_path(url: &str) -> Option<PathBuf> {
    let url = url.trim();
    if let Some(p) = url.strip_prefix("file://") {
        return Some(PathBuf::from(p));
    }
    if let Some(rest) = url.strip_prefix("~/") {
        return std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest));
    }
    (url.starts_with('/') || url.starts_with("./") || url.starts_with("../"))
        .then(|| PathBuf::from(url))
}

/// Checks `spec` against the Project and returns each target's directory.
fn check_spec(project: &Project, spec: &SplitSpec) -> Result<Vec<String>, ExportError> {
    if spec.targets.is_empty() {
        return Err(ExportError::Invalid(
            "a split needs at least one target".into(),
        ));
    }
    if spec.targets.iter().filter(|t| t.rest).count() > 1 {
        return Err(ExportError::Invalid(
            "only one target may take the rest".into(),
        ));
    }
    let mut dirs = Vec::new();
    for t in &spec.targets {
        if t.name.trim().is_empty() {
            return Err(ExportError::Invalid("every target needs a name".into()));
        }
        let dir = target_dir_name(&t.name);
        if dirs.contains(&dir) {
            return Err(ExportError::Invalid(format!(
                "two targets are both named like {:?}",
                t.name
            )));
        }
        if let Some(repos) = &t.repos {
            for r in repos {
                if !project.repos.iter().any(|x| x.name.as_ref() == Some(r)) {
                    return Err(ExportError::Invalid(format!(
                        "{}: the Project has no repo {r:?}",
                        t.name
                    )));
                }
            }
        }
        dirs.push(dir);
    }
    if let Some(p) = &spec.parent {
        if !spec.targets.iter().any(|t| &t.name == p) {
            return Err(ExportError::Invalid(format!(
                "the parent {p:?} is not one of the targets"
            )));
        }
    }
    Ok(dirs)
}

/// Which target takes each of `ids`: the one that `takes` it, else the
/// `rest` target, else none. Refuses an id named that does not exist, and
/// one two targets take.
fn assign(
    kind: &str,
    ids: &[String],
    spec: &SplitSpec,
    rest: Option<usize>,
    takes: impl Fn(&SplitTarget, usize) -> bool,
    named: impl Fn(&SplitTarget) -> &Vec<String>,
) -> Result<Vec<Option<usize>>, ExportError> {
    for t in &spec.targets {
        if let Some(missing) = named(t).iter().find(|id| !ids.contains(id)) {
            return Err(ExportError::Invalid(format!(
                "{}: no {kind} {missing:?} in the Project",
                t.name
            )));
        }
    }
    ids.iter()
        .enumerate()
        .map(|(i, id)| {
            let mut takers = spec
                .targets
                .iter()
                .enumerate()
                .filter(|(_, t)| takes(t, i))
                .map(|(ti, _)| ti);
            match (takers.next(), takers.next()) {
                (Some(a), Some(b)) => Err(ExportError::Invalid(format!(
                    "{kind} {id} would go to both {} and {}",
                    spec.targets[a].name, spec.targets[b].name
                ))),
                (Some(a), None) => Ok(Some(a)),
                (None, _) => Ok(rest),
            }
        })
        .collect()
}

/// A git bundle at `out` of `main` with the artifacts `drop` taken out of
/// the library in one more commit. Returns that commit.
fn pruned_bundle(
    bare: &Path,
    drop: &[&str],
    instructions: Option<&str>,
    target: &str,
    out: &Path,
) -> Result<String, ExportError> {
    let work = tempfile::tempdir().map_err(io(bare))?;
    let clone = work.path().join("repo");
    let clone_s = clone.to_string_lossy().into_owned();
    git(
        bare,
        &["clone", "--quiet", "--branch", "main", ".", &clone_s],
    )?;
    if !drop.is_empty() {
        let mut rm = vec!["rm", "-r", "--quiet", "--"];
        let paths: Vec<String> = drop.iter().map(|a| format!("library/{a}")).collect();
        rm.extend(paths.iter().map(String::as_str));
        git(&clone, &rm)?;
    }
    if let Some(text) = instructions {
        let file = clone.join("instructions.md");
        std::fs::write(&file, text).map_err(io(&file))?;
        git(&clone, &["add", "instructions.md"])?;
    }
    let what = match (drop.len(), instructions.is_some()) {
        (0, _) => "its own instructions".to_string(),
        (n, false) => format!("leave {n} artifacts to other Projects"),
        (n, true) => format!("its own instructions; leave {n} artifacts to other Projects"),
    };
    git(
        &clone,
        &[
            "-c",
            "user.name=Quark",
            "-c",
            "user.email=quark@localhost",
            "commit",
            "--quiet",
            "--no-verify",
            "--allow-empty",
            "-m",
            &format!("Split into {target}: {what}"),
        ],
    )?;
    git(
        &clone,
        &["bundle", "create", &out.to_string_lossy(), "main"],
    )?;
    Ok(git(&clone, &["rev-parse", "HEAD"])?.trim().to_string())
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
        memory_charter: None,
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

/// The Project's Beads issues and memories, as `bd export` writes them.
/// A Project with no Beads database yet has none.
async fn beads_lines(
    src: &Sources<'_>,
    project_id: &str,
) -> Result<(Vec<Line>, Vec<Line>), ExportError> {
    let raw = tempfile::NamedTempFile::new().map_err(io(src.home))?;
    let text = match src
        .beads
        .export_jsonl(src.home, project_id, raw.path())
        .await
    {
        Ok(()) => std::fs::read_to_string(raw.path()).map_err(io(raw.path()))?,
        Err(BeadsError::Missing) => String::new(),
        Err(e) => return Err(e.into()),
    };
    let (mut issues, mut memories) = (Vec::new(), Vec::new());
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|e| ExportError::Jsonl(e.to_string()))?;
        let line = Line {
            raw: line.to_string(),
            value,
        };
        if line.str_field("_type") == Some("memory") {
            memories.push(line);
        } else {
            issues.push(line);
        }
    }
    Ok((issues, memories))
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

/// The library's artifacts as (id, slug): `library/<slug>/` on `main`.
pub(crate) fn artifacts_of(
    bare: &Path,
    project_id: &str,
) -> Result<Vec<(String, String)>, ExportError> {
    let found = crate::artifacts::scan(bare, project_id).map_err(|e| ExportError::Git {
        args: "reading the library".into(),
        stderr: e.to_string(),
    })?;
    Ok(found.into_iter().map(|(a, _)| (a.id, a.slug)).collect())
}

/// Copies the bare repo's `lfs/objects` tree to `to`, keeping its
/// `<aa>/<bb>/<oid>` layout. Returns how many objects it copied; one
/// already there is the same.
pub(crate) fn copy_lfs(bare: &Path, to: &Path) -> Result<usize, ExportError> {
    let from = bare.join("lfs").join("objects");
    let mut n = 0;
    for path in lfs_objects(bare)? {
        let rel = path.strip_prefix(&from).expect("under lfs/objects");
        let dest = to.join(rel);
        if dest.exists() {
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        std::fs::copy(&path, &dest).map_err(io(&path))?;
        n += 1;
    }
    Ok(n)
}

/// Every regular file under `dir`, sorted, symlinks skipped.
fn lfs_objects(bare: &Path) -> Result<Vec<PathBuf>, ExportError> {
    let dir = bare.join("lfs").join("objects");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    files_under(&dir)
}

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

    #[test]
    fn local_folders_and_host_bound_memories_are_spotted() {
        assert!(local_path("/Users/me/src/api").is_some());
        assert!(local_path("file:///srv/api").is_some());
        assert!(local_path("git@github.com:acme/api.git").is_none());
        assert!(local_path("https://github.com/acme/api.git").is_none());
        assert_eq!(
            host_bound("run ~/.cache/dev3/deploy"),
            Some("a home folder path")
        );
        assert_eq!(host_bound("the key is in 1Password"), Some("1Password"));
        assert_eq!(host_bound("branches are team/<name>/<topic>"), None);
    }
}
