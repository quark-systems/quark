//! A transfer plan as the coordinator reads it (`transfer_plan` and
//! `propose_transfer`, quark#614).

use std::fmt::Write;

use quark_systems::{CheckLevel, ProjectTransfer, SplitItemKind, SplitState, TransferPreview};

/// The most dependencies listed; the rest are counted.
const LINKS: usize = 30;

/// The plan, what the other Project takes and what stands in the way.
pub fn text(plan: &ProjectTransfer, preview: &TransferPreview) -> String {
    let p = &preview.plan.manifest;
    let to = p.targets.first().map_or("", |t| t.name.as_str());
    let from = p.source.project_name.as_str();
    let going = |kind| {
        let items = preview.plan.items.iter();
        items
            .filter(|i| i.kind == kind && i.target.is_some())
            .count()
    };
    let open = p.targets.first().map_or(0, |t| t.counts.open_issues);
    let mut out = format!(
        "{} {to}, revision {} (last changed by {}). {to} takes {} issues ({open} open), {} memories, {} library files and a copy of {} decisions.\n",
        if plan.spec.merge { "Merge into" } else { "Hand over to" },
        plan.revision,
        plan.updated_by,
        going(SplitItemKind::Issue),
        going(SplitItemKind::Memory),
        going(SplitItemKind::Artifact),
        going(SplitItemKind::Decision),
    );
    if plan.spec.merge {
        let _ = writeln!(out, "{from} is archived then.");
    }
    if !p.links.is_empty() {
        let _ = writeln!(
            out,
            "\nDependencies that become links between the two Projects ({}):",
            p.links.len()
        );
        for l in p.links.iter().take(LINKS) {
            // An empty target is this Project.
            let (a, b) = if l.target.is_empty() {
                (from, to)
            } else {
                (to, from)
            };
            let _ = writeln!(out, "- {} ({a}) waits for {} ({b})", l.issue, l.depends_on);
        }
        if p.links.len() > LINKS {
            let _ = writeln!(out, "- and {} more", p.links.len() - LINKS);
        }
    }
    if !preview.joined.is_empty() {
        let _ = writeln!(
            out,
            "\nLinks between the two that become ordinary dependencies: {}",
            preview.joined.len()
        );
    }
    for (level, title) in [
        (CheckLevel::Block, "In the way; it cannot be applied yet"),
        (CheckLevel::Warn, "Worth knowing"),
    ] {
        let found: Vec<&str> = p
            .checks
            .iter()
            .filter(|c| c.level == level)
            .map(|c| c.message.as_str())
            .collect();
        if !found.is_empty() {
            let _ = writeln!(out, "\n{title}:\n- {}", found.join("\n- "));
        }
    }
    out.push_str("\nNothing has changed yet. Only the user can apply the plan, on its review screen under Settings > Lifecycle. Point them there; no decision or document stands in for it.");
    out
}

/// What to say of a plan that is past changing, or done; `to` is the other
/// Project's name.
pub fn done(plan: &ProjectTransfer, to: &str) -> Option<String> {
    match plan.state {
        SplitState::Proposed => None,
        SplitState::Applying => Some(format!(
            "The transfer to {to} is being applied. The user finishes or undoes it."
        )),
        SplitState::Applied => Some(format!(
            "The last transfer, to {to}, was applied. The user can undo it until there is a new plan. Write one with `propose_transfer` and revision {}.",
            plan.revision
        )),
    }
}
