//! A split plan as the coordinator reads it (`split_plan` and
//! `propose_split`, quark#614).

use std::fmt::Write;

use quark_systems::{BundleCounts, BundleManifest, CheckLevel, ProjectSplit, SplitState};

/// The most dependencies listed; the rest are counted.
const LINKS: usize = 30;

/// The plan, what each team takes and what stands in the way.
pub fn text(split: &ProjectSplit, preview: &BundleManifest) -> String {
    let mut out = format!(
        "Split plan, revision {} (last changed by {}). Each team takes:\n",
        split.revision, split.updated_by
    );
    for (t, s) in preview.targets.iter().zip(&split.spec.targets) {
        let _ = writeln!(out, "- {}: {}", t.name, counts(&t.counts));
        if let Some(repos) = &s.repos {
            let repos = if repos.is_empty() {
                "none".to_string()
            } else {
                repos.join(", ")
            };
            let _ = writeln!(out, "  Repos: {repos}");
        } else {
            out.push_str("  Repos: all of this Project's\n");
        }
    }
    let _ = writeln!(
        out,
        "This Project becomes their program office and keeps: {}",
        counts(&preview.left_behind)
    );
    if !preview.links.is_empty() {
        let _ = writeln!(
            out,
            "\nDependencies that become links between Projects ({}):",
            preview.links.len()
        );
        for l in preview.links.iter().take(LINKS) {
            let at = |dir: &str| {
                preview
                    .targets
                    .iter()
                    .find(|t| t.dir == dir)
                    .map_or("the program office", |t| t.name.as_str())
            };
            let _ = writeln!(
                out,
                "- {} ({}) waits for {} ({})",
                l.issue,
                at(&l.target),
                l.depends_on,
                at(l.depends_on_target.as_deref().unwrap_or_default())
            );
        }
        if preview.links.len() > LINKS {
            let _ = writeln!(out, "- and {} more", preview.links.len() - LINKS);
        }
    }
    for (level, title) in [
        (CheckLevel::Block, "In the way; it cannot be applied yet"),
        (CheckLevel::Warn, "Worth knowing"),
    ] {
        let found: Vec<&str> = preview
            .checks
            .iter()
            .filter(|c| c.level == level)
            .map(|c| c.message.as_str())
            .collect();
        if !found.is_empty() {
            let _ = writeln!(out, "\n{title}:\n- {}", found.join("\n- "));
        }
    }
    out.push_str("\nNothing has changed yet. Only the user can apply the plan, on its review screen: Settings > Lifecycle > Split into teams. Point them there; no decision or document stands in for it.");
    out
}

/// What to say of a plan that is past changing.
pub fn done(split: &ProjectSplit) -> Option<String> {
    let teams: Vec<&str> = split.teams.iter().map(|t| t.name.as_str()).collect();
    let teams = teams.join(", ");
    match split.state {
        SplitState::Proposed => None,
        SplitState::Applying => Some(format!(
            "The split into {teams} is being applied. The user finishes or undoes it."
        )),
        SplitState::Applied => Some(format!(
            "This Project was split into {teams}, and is their program office. Only the user can undo it."
        )),
    }
}

fn counts(c: &BundleCounts) -> String {
    format!(
        "{} issues ({} open), {} memories, {} library files",
        c.issues, c.open_issues, c.memories, c.artifacts
    )
}

#[cfg(test)]
mod tests {
    use quark_systems::{BundleLink, BundleSource, BundleTarget, PreflightCheck, SplitSpec};

    use super::*;

    #[test]
    fn a_plan_reads_as_who_takes_what() {
        let split = ProjectSplit {
            project_id: "prj_1".into(),
            revision: 2,
            state: SplitState::Proposed,
            spec: SplitSpec {
                targets: vec![quark_systems::SplitTarget {
                    name: "Lake writes".into(),
                    repos: Some(vec!["lake".into()]),
                    ..Default::default()
                }],
                parent: None,
            },
            updated_by: "Dana".into(),
            updated_at: String::new(),
            teams: Vec::new(),
            running: false,
        };
        let preview = BundleManifest {
            format: String::new(),
            exported_at: String::new(),
            source: BundleSource {
                project_id: "prj_1".into(),
                project_name: "Tempo".into(),
                quarkd_version: String::new(),
            },
            targets: vec![BundleTarget {
                name: "Lake writes".into(),
                dir: "lake-writes".into(),
                project_id: None,
                archived: false,
                project_repo_head: None,
                counts: BundleCounts {
                    issues: 3,
                    open_issues: 2,
                    ..Default::default()
                },
                files: Default::default(),
            }],
            links: vec![BundleLink {
                target: String::new(),
                issue: "t-1".into(),
                depends_on_target: Some("lake-writes".into()),
                depends_on: "t-2".into(),
                kind: "blocks".into(),
                resolved: false,
            }],
            left_behind: BundleCounts::default(),
            checks: vec![PreflightCheck {
                level: CheckLevel::Block,
                code: "issue_in_work".into(),
                target: None,
                message: "t-2 has a worker on it".into(),
            }],
            parent: None,
        };
        let s = text(&split, &preview);
        for want in [
            "revision 2 (last changed by Dana)",
            "- Lake writes: 3 issues (2 open)",
            "Repos: lake",
            "- t-1 (the program office) waits for t-2 (Lake writes)",
            "cannot be applied yet:\n- t-2 has a worker on it",
        ] {
            assert!(s.contains(want), "{want:?} not in {s}");
        }
        assert!(done(&split).is_none());
    }
}
