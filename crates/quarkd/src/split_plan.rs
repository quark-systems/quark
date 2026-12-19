//! A split planned as files (quark#614): turns a folder of per-team plans
//! into the [`SplitSpec`] `POST /v1/projects/{id}/export` takes.
//!
//! The folder holds one directory per new Project under `teams/`:
//!
//! ```text
//! teams/<team>/project.yaml     name, goal, workspace.sources (repos by name)
//! teams/<team>/issues.jsonl     Beads issues it takes (`id` of each line)
//! teams/<team>/memories.jsonl   Beads memories it takes (`key` of each line)
//! teams/<team>/artifacts.txt    library files it takes, relative to library/
//! teams/<team>/instructions.md  its instructions (optional)
//! teams/<team>/first-sprint.md  appended to its instructions (optional)
//! ```
//!
//! Every file is optional but `project.yaml`. A memory more than one team
//! lists is the group's: it goes to the `rest` target (the program office
//! that keeps what is shared), or stays in the source Project. A
//! `project.yaml` that is not valid YAML (an unquoted `goal:` with a second
//! `: `, say) is read line by line.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use quark_systems::{SplitSpec, SplitTarget};

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{0}")]
    Invalid(String),
}

/// What reading the plan found besides the spec: things to tell the person.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PlanNotes {
    /// Memories several teams list, moved to the rest target (or left in
    /// the source Project when there is none).
    pub shared_memories: Vec<String>,
    /// Library files several teams list, which (like shared memories) go
    /// to the rest target or stay in the source Project: a file can only
    /// go to one place.
    pub shared_artifacts: Vec<String>,
    /// `project.yaml` files read line by line because they are not YAML.
    pub lenient: Vec<String>,
}

/// Reads the plan in `dir`. With `rest`, a last target of that name takes
/// everything no team takes, shared memories included.
pub fn read(dir: &Path, rest: Option<&str>) -> Result<(SplitSpec, PlanNotes), PlanError> {
    let teams = dir.join("teams");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&teams)
        .map_err(io(&teams))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("project.yaml").is_file())
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(PlanError::Invalid(format!(
            "{} has no team with a project.yaml",
            teams.display()
        )));
    }
    let mut notes = PlanNotes::default();
    let mut targets = Vec::new();
    let mut memory_teams: BTreeMap<String, usize> = BTreeMap::new();
    let mut artifact_teams: BTreeMap<String, usize> = BTreeMap::new();
    for team in &names {
        let (target, lenient) = team_target(team)?;
        if lenient {
            notes.lenient.push(target.name.clone());
        }
        for k in &target.memories {
            *memory_teams.entry(k.clone()).or_default() += 1;
        }
        for a in target.artifacts.iter().collect::<BTreeSet<_>>() {
            *artifact_teams.entry(a.clone()).or_default() += 1;
        }
        targets.push(target);
    }
    let several = |m: BTreeMap<String, usize>| -> BTreeSet<String> {
        m.into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(k, _)| k)
            .collect()
    };
    let shared = several(memory_teams);
    let shared_files = several(artifact_teams);
    for t in &mut targets {
        t.memories.retain(|k| !shared.contains(k));
        t.artifacts.retain(|a| !shared_files.contains(a));
    }
    notes.shared_memories = shared.iter().cloned().collect();
    notes.shared_artifacts = shared_files.iter().cloned().collect();
    if let Some(name) = rest {
        targets.push(SplitTarget {
            name: name.to_string(),
            memories: notes.shared_memories.clone(),
            rest: true,
            ..Default::default()
        });
    }
    Ok((
        SplitSpec {
            targets,
            parent: rest.map(str::to_string),
        },
        notes,
    ))
}

fn team_target(team: &Path) -> Result<(SplitTarget, bool), PlanError> {
    let yaml_path = team.join("project.yaml");
    let yaml = read_text(&yaml_path)?;
    let (name, goal, repos, lenient) = match project_yaml(&yaml) {
        Some((n, g, r)) => (n, g, r, false),
        None => {
            let (n, g, r) = project_yaml_lines(&yaml);
            (n, g, r, true)
        }
    };
    let name =
        name.ok_or_else(|| PlanError::Invalid(format!("{} has no name", yaml_path.display())))?;
    let issues = jsonl_field(&team.join("issues.jsonl"), "id")?;
    let memories = jsonl_field(&team.join("memories.jsonl"), "key")?;
    let artifacts = artifacts(&team.join("artifacts.txt"))?;
    let instructions = instructions(team)?;
    Ok((
        SplitTarget {
            name,
            goal,
            repos: (!repos.is_empty()).then_some(repos),
            issues,
            memories,
            artifacts,
            instructions,
            ..Default::default()
        },
        lenient,
    ))
}

type Settings = (Option<String>, Option<String>, Vec<String>);

fn project_yaml(text: &str) -> Option<Settings> {
    let v: serde_yaml_ng::Value = serde_yaml_ng::from_str(text).ok()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let repos = v
        .get("workspace")
        .and_then(|w| w.get("sources"))
        .and_then(|s| s.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|r| r.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Some((s("name"), s("goal"), repos))
}

/// `name:` and `goal:` at the top level, and each `- name:` under
/// `workspace:` `sources:`, taking the rest of the line as it is.
fn project_yaml_lines(text: &str) -> Settings {
    let (mut name, mut goal, mut repos) = (None, None, Vec::new());
    let mut in_sources = false;
    for line in text.lines() {
        let value = |key: &str| {
            line.strip_prefix(key).map(|v| {
                strip_comment(v)
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_string()
            })
        };
        if !line.starts_with([' ', '-', '#']) {
            in_sources = false;
            if let Some(v) = value("name:") {
                name = Some(v);
            } else if let Some(v) = value("goal:") {
                goal = Some(v);
            }
            continue;
        }
        let t = line.trim_start();
        if t.starts_with("sources:") {
            in_sources = true;
        } else if in_sources {
            if let Some(v) = t.strip_prefix("- name:") {
                repos.push(
                    strip_comment(v)
                        .trim()
                        .trim_matches(['"', '\''])
                        .to_string(),
                );
            }
        }
    }
    (name, goal, repos)
}

/// `v` without a trailing ` # comment`.
fn strip_comment(v: &str) -> &str {
    v.split_once(" #").map_or(v, |(a, _)| a)
}

fn jsonl_field(path: &Path, field: &str) -> Result<Vec<String>, PlanError> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (i, line) in read_text(path)?.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| PlanError::Invalid(format!("{} line {}: {e}", path.display(), i + 1)))?;
        if let Some(s) = v.get(field).and_then(|x| x.as_str()) {
            out.push(s.to_string());
        }
    }
    Ok(out)
}

/// Library artifacts by folder: the first part of each listed path.
fn artifacts(path: &Path) -> Result<Vec<String>, PlanError> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for line in read_text(path)?.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let slug = line
            .trim_start_matches("library/")
            .split('/')
            .next()
            .unwrap_or(line);
        if seen.insert(slug.to_string()) {
            out.push(slug.to_string());
        }
    }
    Ok(out)
}

fn instructions(team: &Path) -> Result<Option<String>, PlanError> {
    let main = team.join("instructions.md");
    let sprint = team.join("first-sprint.md");
    let mut text = if main.is_file() {
        read_text(&main)?
    } else {
        String::new()
    };
    if sprint.is_file() {
        let s = read_text(&sprint)?;
        let body = match s.split_once('\n') {
            Some((first, rest)) if first.starts_with("# ") => rest,
            _ => s.as_str(),
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("\n## First sprint\n");
        text.push_str(body.trim_start_matches('\n'));
    }
    Ok((!text.trim().is_empty()).then_some(text))
}

fn read_text(path: &Path) -> Result<String, PlanError> {
    std::fs::read_to_string(path).map_err(io(path))
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> PlanError + '_ {
    move |source| PlanError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team(root: &Path, dir: &str, files: &[(&str, &str)]) {
        let d = root.join("teams").join(dir);
        std::fs::create_dir_all(&d).unwrap();
        for (name, text) in files {
            std::fs::write(d.join(name), text).unwrap();
        }
    }

    #[test]
    fn a_folder_of_team_plans_becomes_a_split() {
        let root = tempfile::tempdir().unwrap();
        team(
            root.path(),
            "engine",
            &[
                (
                    "project.yaml",
                    "schema: quark.project.v1\n# a comment\nname: Engine\n\
                     goal: Run reads on the engine: close the gaps, then roll over.\n\
                     workspace:\n  sources:\n  - name: data-plane\n    url: git@example.com:a/data-plane.git\n\
                     \x20 - name: api\n    url: git@example.com:a/api.git  # from the clone\n\
                     agent_config:\n  harness: claude-code\n",
                ),
                (
                    "issues.jsonl",
                    "{\"_type\":\"issue\",\"id\":\"t-1\",\"title\":\"a\"}\n{\"_type\":\"issue\",\"id\":\"t-2\",\"title\":\"b\"}\n",
                ),
                (
                    "memories.jsonl",
                    "{\"_type\":\"memory\",\"key\":\"naming\",\"value\":\"x\"}\n{\"_type\":\"memory\",\"key\":\"engine-only\",\"value\":\"y\"}\n",
                ),
                (
                    "artifacts.txt",
                    "# comment\nplan/artifact.yaml\nplan/plan.md\nreport/report.md\n",
                ),
                ("instructions.md", "# Engine\n\nGuidance.\n"),
                ("first-sprint.md", "# Engine: first sprint\n\n1. `t-1` first.\n"),
            ],
        );
        team(
            root.path(),
            "writes",
            &[
                ("project.yaml", "name: Writes\ngoal: \"Writes\"\n"),
                (
                    "memories.jsonl",
                    "{\"_type\":\"memory\",\"key\":\"naming\",\"value\":\"x\"}\n",
                ),
                ("artifacts.txt", "report/report.md\n"),
            ],
        );
        let (spec, notes) = read(root.path(), Some("Program office")).unwrap();
        assert_eq!(spec.targets.len(), 3);
        let e = &spec.targets[0];
        assert_eq!(e.name, "Engine");
        assert_eq!(
            e.goal.as_deref(),
            Some("Run reads on the engine: close the gaps, then roll over.")
        );
        assert_eq!(e.repos, Some(vec!["data-plane".into(), "api".into()]));
        assert_eq!(e.issues, vec!["t-1", "t-2"]);
        assert_eq!(e.memories, vec!["engine-only"]);
        // A file two teams list is the group's.
        assert_eq!(e.artifacts, vec!["plan"]);
        assert_eq!(notes.shared_artifacts, vec!["report"]);
        let ins = e.instructions.as_deref().unwrap();
        assert!(
            ins.starts_with("# Engine\n\nGuidance.\n\n## First sprint\n1. `t-1` first."),
            "{ins}"
        );
        let w = &spec.targets[1];
        assert_eq!((w.name.as_str(), w.repos.clone()), ("Writes", None));
        assert!(w.memories.is_empty() && w.instructions.is_none() && w.artifacts.is_empty());
        assert_eq!(spec.parent.as_deref(), Some("Program office"));
        let rest = &spec.targets[2];
        assert!(rest.rest);
        assert_eq!(rest.memories, vec!["naming"]);
        assert_eq!(notes.shared_memories, vec!["naming"]);
        assert_eq!(notes.lenient, vec!["Engine"]);

        let (spec, _) = read(root.path(), None).unwrap();
        assert_eq!(spec.targets.len(), 2);
    }

    #[test]
    fn a_folder_without_teams_is_refused() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("teams")).unwrap();
        assert!(matches!(
            read(root.path(), None),
            Err(PlanError::Invalid(_))
        ));
    }
}
