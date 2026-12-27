//! Works out a transfer: what one Project hands to another, or a merge of
//! it into one (quark#614). Changes nothing; [`crate::api`]'s
//! `project_transfer` applies it, and the coordinator's tools preview it.

use std::collections::{BTreeMap, BTreeSet};

use quark_systems::{
    BundleLink, CheckLevel, DecisionState, Issue, PreflightCheck, Project, ProjectStatus,
    SplitItemKind, SplitState, SplitTarget, TransferPreview, TransferSpec,
};
use serde::{Deserialize, Serialize};

use crate::beads::BeadsError;
use crate::project_export::{
    artifacts_of, export_transfer, io, target_dir_name, ExportError, Sources, TARGETS_DIR,
};
use crate::project_repo::paths_of as repo;
use crate::store::project_transfers::{TakenArtifact, TakenMemory};
use crate::store::StoreError;

fn jsonl(e: serde_json::Error) -> ExportError {
    ExportError::Jsonl(e.to_string())
}

/// What a transfer carries from one Project to another, as it was when it
/// was written down.
#[derive(Default, Serialize, Deserialize)]
pub struct Load {
    /// The commit of the Project repo library files come from.
    pub head: Option<String>,
    /// The issues as Beads exports them, without the dependencies that end
    /// outside them.
    pub issues: String,
    /// Each issue's status, by id.
    pub statuses: BTreeMap<String, String>,
    /// Issues the Project they go to has a closed copy of, from an earlier
    /// split or transfer, with when each was last updated there.
    pub had: BTreeMap<String, String>,
    /// Dependencies cut by the move, between issues still open.
    pub links: Vec<BundleLink>,
    pub memories: Vec<TakenMemory>,
    /// Keys of memories the Project they come from keeps as well.
    pub keep: BTreeSet<String>,
    pub artifacts: Vec<TakenArtifact>,
}

/// A plan worked out against both Projects as they are now.
pub struct WorkedOut {
    pub to: Project,
    pub preview: TransferPreview,
    pub load: Load,
    pub repos: Vec<(String, String)>,
    /// Open memory proposals, which only a merge takes.
    pub proposals: Vec<String>,
}

fn check(level: CheckLevel, code: &str, message: String) -> PreflightCheck {
    PreflightCheck {
        level,
        code: code.into(),
        target: None,
        message,
    }
}

/// `n` of `what`, in words.
pub fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Works out what `spec` takes from `from`, changing nothing. Refuses a
/// plan these Projects cannot carry out at all; what stands in its way for
/// now is a blocking check.
pub async fn work_out(
    src: &Sources<'_>,
    from: &Project,
    spec: &TransferSpec,
) -> Result<WorkedOut, ExportError> {
    let to = both(src, from, spec)?;
    let (mut preview, mut load) = gather(src, from, &to, target(&to, spec)).await?;
    let checks = &mut preview.manifest.checks;
    let block = |code: &str, why: String| check(CheckLevel::Block, code, why);
    let warn = |code: &str, why: String| check(CheckLevel::Warn, code, why);

    // Beads keeps an issue's id, so two issues cannot share one.
    let there = issue_list(src, &to.id).await?;
    let here = issue_list(src, &from.id).await?;
    for i in here.iter().filter(|i| load.statuses.contains_key(&i.id)) {
        let Some(copy) = there.iter().find(|t| t.id == i.id) else {
            continue;
        };
        if copy.created_at != i.created_at {
            checks.push(block(
                "issue_id_taken",
                format!("{} has another issue called {}", to.name, i.id),
            ));
        } else if copy.status != "closed" {
            checks.push(block(
                "issue_id_taken",
                format!(
                    "{} is open in {} too; close one of them first",
                    i.id, to.name
                ),
            ));
        }
    }

    for m in load.memories.iter().filter(|m| !m.had && m.key != m.to_key) {
        checks.push(warn(
            "memory_renamed",
            format!(
                "{} has another memory called {}, so this one arrives as {}",
                to.name, m.key, m.to_key
            ),
        ));
    }
    for a in load.artifacts.iter().filter(|a| a.slug != a.to_slug) {
        checks.push(warn(
            "file_renamed",
            format!(
                "{} has another library file called {}, so this one arrives as {}, without its earlier versions",
                to.name, a.slug, a.to_slug
            ),
        ));
    }

    for i in preview.items.iter_mut().filter(|i| i.target.is_some()) {
        match i.kind {
            SplitItemKind::Memory => {
                if let Some(m) = load.memories.iter().find(|m| m.key == i.id) {
                    i.known_there = m.had;
                    i.arrives_as = (m.key != m.to_key).then(|| m.to_key.clone());
                }
            }
            SplitItemKind::Artifact => {
                i.arrives_as = load
                    .artifacts
                    .iter()
                    .find(|a| a.id == i.id && a.slug != a.to_slug)
                    .map(|a| a.to_slug.clone());
            }
            _ => {}
        }
    }

    let (pid, merge) = (from.id.as_str(), spec.merge);
    let (tasks, decisions, proposals, rules, teams) = {
        let s = src.store;
        let teams: Vec<String> = s
            .list_projects()?
            .into_iter()
            .filter(|p| p.parent_id.as_deref() == Some(pid) && p.archived_at.is_none())
            .map(|p| p.name)
            .collect();
        (
            s.list_tasks(pid)?,
            s.list_project_decisions(Some(pid), None)?,
            s.list_memory_proposals(pid, None)?,
            s.list_rules(Some(pid), false)?.len(),
            teams,
        )
    };
    let open: Vec<String> = decisions
        .iter()
        .filter(|d| d.state != DecisionState::Answered && (merge || spec.decisions.contains(&d.id)))
        .map(|d| format!("“{}”", d.question))
        .collect();
    if !open.is_empty() {
        checks.push(block(
            "decision_open",
            format!("answer first: {}", open.join(", ")),
        ));
    }
    let mut repos = Vec::new();
    let mut proposal_ids = Vec::new();
    if merge {
        if !teams.is_empty() {
            checks.push(block(
                "has_teams",
                format!(
                    "{} is the program office of {}; merge those or take them out first",
                    from.name,
                    teams.join(", ")
                ),
            ));
        }
        let busy: Vec<&str> = tasks
            .iter()
            .filter(|t| crate::api::at_work(t))
            .map(|t| t.title.as_str())
            .collect();
        if !busy.is_empty() {
            checks.push(block(
                "workers_running",
                format!(
                    "{} at work ({}); let them finish or cancel them",
                    count(busy.len(), "worker"),
                    busy.join(", ")
                ),
            ));
        }
        repos = new_repos(from, &to);
        if !repos.is_empty() {
            let names: Vec<&str> = repos.iter().map(|(n, _)| n.as_str()).collect();
            checks.push(warn(
                "repos_added",
                format!("{} gets the repos {}", to.name, names.join(", ")),
            ));
        }
        checks.push(warn(
            "settings_stay",
            format!(
                "instructions, dispatch rules and settings{} stay in {}, archived; {} keeps its own",
                if rules > 0 {
                    format!(", with {},", count(rules, "standing rule"))
                } else {
                    String::new()
                },
                from.name,
                to.name
            ),
        ));
        proposal_ids = proposals
            .into_iter()
            .filter(|p| p.state.is_open())
            .map(|p| p.id)
            .collect();
    }

    load.had = copies(&there, &load.statuses);
    let joined = src
        .store
        .list_project_links(pid)?
        .into_iter()
        .filter(|l| l.resolved_at.is_none())
        .filter(|l| {
            (l.depends_on_project == to.id && load.statuses.contains_key(&l.issue_id))
                || (l.project_id == to.id && load.statuses.contains_key(&l.depends_on_issue))
        })
        .collect();
    Ok(WorkedOut {
        to,
        preview: TransferPreview {
            plan: preview,
            joined,
        },
        load,
        repos,
        proposals: proposal_ids,
    })
}

/// Checks that both Projects can take part, and returns the one that takes
/// the work.
fn both(src: &Sources<'_>, from: &Project, spec: &TransferSpec) -> Result<Project, ExportError> {
    let refuse = |why: &str| Err(ExportError::Invalid(why.to_string()));
    let lists = [
        &spec.issues,
        &spec.labels,
        &spec.memories,
        &spec.decisions,
        &spec.artifacts,
    ];
    let empty = lists.iter().all(|l| l.is_empty());
    if spec.to == from.id {
        return refuse("choose another Project to take the work");
    }
    if spec.merge && !empty {
        return refuse("a merge takes everything; leave out what to take");
    }
    if !spec.merge && empty {
        return refuse("choose something to hand over");
    }
    let to = match src.store.get_project(&spec.to) {
        Err(StoreError::NotFound) => return refuse("there is no Project to take the work"),
        r => r?,
    };
    for p in [from, &to] {
        if p.archived_at.is_some() {
            return refuse(&format!("{} is archived", p.name));
        }
        if p.status != ProjectStatus::Ready {
            return refuse(&format!("{} is not set up yet", p.name));
        }
        let name = &p.name;
        let builtin = src.store.issue_tracking(&p.id)?.is_builtin();
        let splitting = src
            .store
            .project_split(&p.id)?
            .is_some_and(|x| x.state == SplitState::Applying);
        if !builtin {
            return refuse(&format!(
                "the issues of {name} live in another tracker, so it cannot take part yet"
            ));
        }
        if splitting {
            return refuse(&format!("the split of {name} is not finished"));
        }
    }
    Ok(to)
}

fn target(to: &Project, spec: &TransferSpec) -> SplitTarget {
    SplitTarget {
        name: to.name.clone(),
        issues: spec.issues.clone(),
        labels: spec.labels.clone(),
        memories: spec.memories.clone(),
        decisions: spec.decisions.clone(),
        artifacts: spec.artifacts.clone(),
        rest: spec.merge,
        ..Default::default()
    }
}

/// Repos of `from` that `to` lacks, under names free there.
fn new_repos(from: &Project, to: &Project) -> Vec<(String, String)> {
    let mut taken: Vec<String> = to.repos.iter().filter_map(|r| r.name.clone()).collect();
    let mut out = Vec::new();
    for r in &from.repos {
        if to.repos.iter().any(|t| t.url == r.url) {
            continue;
        }
        let name = r.name.clone().unwrap_or_else(|| "repo".into());
        let name = free(&name, &target_dir_name(&from.name), 64, |n| {
            taken.iter().any(|t| t == n)
        });
        taken.push(name.clone());
        out.push((name, r.url.clone()));
    }
    out
}

/// `name`, or a name like it that is not `taken`.
pub fn free(name: &str, from: &str, most: usize, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let fit = |suffix: &str| {
        let keep: String = name
            .chars()
            .take(most.saturating_sub(suffix.len()))
            .collect();
        format!("{}{suffix}", keep.trim_end_matches('-'))
    };
    let from: String = from.chars().take(24).collect();
    let first = fit(&format!("-from-{}", from.trim_end_matches('-')));
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| fit(&format!("-{n}")))
        .find(|n| !taken(n))
        .expect("some number is free")
}

/// The Project's issues; none while it has no Beads database.
pub async fn issue_list(src: &Sources<'_>, id: &str) -> Result<Vec<Issue>, ExportError> {
    match src.beads.issues(src.home, id).await {
        Ok(l) => Ok(l),
        Err(BeadsError::Missing) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Which of `taken` are in `list`, with when each was last updated.
pub fn copies(list: &[Issue], taken: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    list.iter()
        .filter(|i| taken.contains_key(&i.id))
        .map(|i| (i.id.clone(), i.updated_at.clone()))
        .collect()
}

/// Reads what `target` takes from `from`, with names free in `to`.
pub async fn gather(
    src: &Sources<'_>,
    from: &Project,
    to: &Project,
    target: SplitTarget,
) -> Result<(quark_systems::SplitPreview, Load), ExportError> {
    let root = tempfile::tempdir().map_err(io(src.home))?;
    let preview = export_transfer(src, from, target, root.path()).await?;
    let dir = &preview.manifest.targets[0].dir;
    let read = |file: &str| {
        let path = root.path().join(TARGETS_DIR).join(dir);
        {
            let path = path.join(file);
            std::fs::read_to_string(&path).map_err(io(&path))
        }
    };
    let mut load = Load {
        issues: read("issues.jsonl")?,
        ..Default::default()
    };
    for line in load.issues.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(jsonl)?;
        let field = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        load.statuses.insert(field("id"), field("status"));
    }
    let open: BTreeSet<&str> = preview
        .items
        .iter()
        .filter(|i| i.kind == SplitItemKind::Issue && !i.closed)
        .map(|i| i.id.as_str())
        .collect();
    load.links = preview
        .manifest
        .links
        .iter()
        .filter(|l| open.contains(l.issue.as_str()) && open.contains(l.depends_on.as_str()))
        .cloned()
        .collect();

    let slug = target_dir_name(&from.name);
    let known: BTreeMap<String, String> =
        match src.beads.memories(src.store, src.home, &to.id).await {
            Ok(m) => m.into_iter().map(|m| (m.key, m.value)).collect(),
            Err(BeadsError::Missing) => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
    for line in read("memories.jsonl")?
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        let v: serde_json::Value = serde_json::from_str(line).map_err(jsonl)?;
        let key = v["key"].as_str().unwrap_or_default().to_string();
        let had = known.get(&key).map(String::as_str) == v["value"].as_str();
        let to_key = if had {
            key.clone()
        } else {
            free(&key, &slug, 200, |k| {
                known.contains_key(k) || load.memories.iter().any(|m| m.to_key == k)
            })
        };
        load.memories.push(TakenMemory {
            key,
            to_key,
            had,
            line: line.to_string(),
        });
    }

    let there = library_of(to)?;
    if let Some((bare, _)) = repo(from) {
        load.head = crate::project_repo::git(Some(&bare), &["rev-parse", "main"]).ok();
    }
    let mine = library_of(from)?;
    for i in &preview.items {
        if i.kind != SplitItemKind::Artifact || i.target.is_none() {
            continue;
        }
        let Some((id, from_slug)) = mine.iter().find(|(id, _)| *id == i.id) else {
            continue;
        };
        let to_slug = free(from_slug, &slug, crate::artifacts::MAX_SLUG, |s| {
            there.iter().any(|(other, t)| t == s && other != id)
                || load.artifacts.iter().any(|a| a.to_slug == s)
        });
        load.artifacts.push(TakenArtifact {
            id: id.clone(),
            slug: from_slug.clone(),
            to_slug,
        });
    }
    Ok((preview, load))
}

/// The library artifacts of `p`, id and slug.
pub fn library_of(p: &Project) -> Result<Vec<(String, String)>, ExportError> {
    match repo(p) {
        Some((bare, _)) => Ok(artifacts_of(&bare, &p.id)?),
        None => Ok(Vec::new()),
    }
}
