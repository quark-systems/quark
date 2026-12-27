//! What a Project's coordinator is told about its group.
//!
//! A team Project (one with a parent) learns its program office, the
//! office's charter (its Project repo's `instructions.md`), where the group's
//! plan and shared memory are, and which tools reach the office. A program
//! office (one with teams) learns its teams and that its memory is the
//! group's. quarkd writes this to `.quark/group.md` in the workspace each
//! coordinator pass, and the coordinator's prompt reads it as its group
//! layer. It holds nothing that changes from hour to hour (no task or
//! decision counts), so the prompt changes only when the group does; the
//! `group` tool shows the group as it is now.
//!
//! Workers get the group's memory through [`crate::beads::WorkerMemory`].

use std::path::Path;

use quark_systems::Project;

use crate::engine::native_project::STATE_DIR;
use crate::store::{Result, Store};

/// The file in a workspace's state directory.
pub const FILE: &str = "group.md";

/// Most bytes of the program office's charter.
const MAX_CHARTER_BYTES: usize = 16 * 1024;

/// The group text for `pid`, or `None` when it is in no group.
pub fn text(store: &Store, pid: &str) -> Result<Option<String>> {
    let me = store.get_project(pid)?;
    let mut out = String::new();
    if let Some(parent_id) = &me.parent_id {
        out.push_str(&team_text(store, &me, &store.get_project(parent_id)?)?);
    }
    let teams: Vec<Project> = store
        .project_children(pid)?
        .into_iter()
        .filter(|p| p.archived_at.is_none())
        .collect();
    if !teams.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&office_text(&teams));
    }
    Ok((!out.is_empty()).then_some(out))
}

/// How a team waits for another, so that Quark knows it does.
const LINK: &str = "\n\
    When an issue of yours cannot start or finish until another team does something, link it as soon as you know, with `update_issue` (or `create_issue`) and `blocked_by`: [\"<team>:<issue>\"]. Quark then keeps it out of your ready list and wakes you when that issue closes. Writing the wait in a description, a status report or a message does neither. Find the other team's issue with `issues` and `project`; when the wait is for a choice that team has to make, link the issue that settles it. When it has no such issue, ask the program office for one with `report_status`, and link it once it is filed. Remove a link that no longer holds with `unlink`.\n";

fn line(p: &Project) -> String {
    match &p.goal {
        Some(g) if !g.trim().is_empty() => format!("- {} (`{}`): {}", p.name, p.id, g.trim()),
        _ => format!("- {} (`{}`)", p.name, p.id),
    }
}

fn team_text(store: &Store, me: &Project, parent: &Project) -> Result<String> {
    let mut out = format!(
        "This Project is a team in a group. Its program office is **{}** (`{}`)",
        parent.name, parent.id
    );
    match &parent.goal {
        Some(g) if !g.trim().is_empty() => {
            out.push_str(&format!(", whose goal is: {}\n", g.trim()))
        }
        _ => out.push_str(".\n"),
    }
    out.push_str(
        "\n- The program office sets the group's plan, settles what crosses teams, and holds the memories every team shares. Read them with `group_memory`; this Project's workers get them in their briefs beside its own.\n\
         - Ask what the program office or the person must settle for the whole group with `ask_user` and `parent: true`. Tell the program office how this team stands with `report_status`. `group` shows the group as it is now.\n",
    );
    let plan: Vec<String> = store
        .list_artifacts(&parent.id, &Default::default())?
        .into_iter()
        .filter(|a| a.pinned)
        .map(|a| format!("  - `{}`: {}", a.slug, a.title))
        .collect();
    if plan.is_empty() {
        out.push_str("- The group's plan is in the program office's Library: `group` lists it and `read_artifact` reads it from here.\n");
    } else {
        out.push_str(&format!(
            "- The group's plan, pinned in the program office's Library (read with `read_artifact`):\n{}\n",
            plan.join("\n")
        ));
    }
    let others: Vec<String> = store
        .project_children(&parent.id)?
        .iter()
        .filter(|p| p.id != me.id && p.archived_at.is_none())
        .map(line)
        .collect();
    if !others.is_empty() {
        out.push_str(&format!("\nThe other teams:\n{}\n", others.join("\n")));
        out.push_str(LINK);
    }
    if let Some(charter) = charter(parent) {
        out.push_str(&format!(
            "\n## Charter (the program office's instructions)\n\n{}\n",
            charter.trim_end()
        ));
    }
    Ok(out.trim_end().to_string())
}

fn office_text(teams: &[Project]) -> String {
    let lines: Vec<String> = teams.iter().map(line).collect();
    format!(
        "This Project is the program office of {} team{}:\n{}\n\n\
         - This Project's memories are the group's: each team's coordinator reads them with `group_memory`, and their workers get them in their briefs. Keep here what every team must know, and leave a team's own facts to that team.\n\
         - Reach a team's coordinator with `send_to_team`, give a team work with `handoff`, and see every team's work and open decisions with `group`. Pin the group's plan in this Project's Library: each team's coordinator is pointed at what is pinned.\n\
         - When one team waits on another, their issues must be linked, or Quark neither holds the waiting one back nor tells its team when the other finishes. `group` shows each team's links. When a report, a handoff or the plan shows a wait with no link, find both issues with `issues` and `project` (`handoff` the blocker if nobody filed it), then ask the waiting team with `send_to_team` to link them, naming both ids.",
        teams.len(),
        if teams.len() == 1 { "" } else { "s" },
        lines.join("\n")
    )
}

/// The program office's `instructions.md`, cut to fit.
fn charter(parent: &Project) -> Option<String> {
    let ws = parent.workspace_path.as_ref()?;
    let text = std::fs::read_to_string(Path::new(ws).join("project/instructions.md")).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    if text.len() <= MAX_CHARTER_BYTES {
        return Some(text);
    }
    let mut end = MAX_CHARTER_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!(
        "{}\n\n(Cut here; read the program office's instructions.md for the rest.)",
        &text[..end]
    ))
}

/// Write `pid`'s group text into `workspace`, or remove it when the
/// Project is in no group. Leaves the file alone when it already says the
/// same, so the prompt's digest only changes with the group.
pub fn refresh(store: &Store, pid: &str, workspace: &Path) -> anyhow::Result<()> {
    let path = workspace.join(STATE_DIR).join(FILE);
    match text(store, pid)? {
        Some(t) => {
            if std::fs::read_to_string(&path).ok().as_deref() != Some(t.as_str()) {
                std::fs::create_dir_all(workspace.join(STATE_DIR))?;
                let tmp = path.with_extension("md.tmp");
                std::fs::write(&tmp, &t)?;
                std::fs::rename(&tmp, &path)?;
            }
        }
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        },
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use quark_systems::CreateProject;

    use super::*;

    fn project(store: &Store, name: &str, goal: Option<&str>, ws: Option<&Path>) -> String {
        store
            .create_project(CreateProject {
                name: name.into(),
                goal: goal.map(str::to_string),
                workspace_path: ws.map(|p| p.display().to_string()),
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap()
            .id
    }

    #[test]
    fn teams_and_their_program_office_are_told_about_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let office_ws = dir.path().join("office");
        std::fs::create_dir_all(office_ws.join("project")).unwrap();
        std::fs::write(
            office_ws.join("project/instructions.md"),
            "Every team ships behind a flag.\n",
        )
        .unwrap();
        let office = project(&store, "Tempo", Some("Ship Tempo 2"), Some(&office_ws));
        let engine = project(&store, "Engine", Some("The engine"), None);
        let lake = project(&store, "Lake writes", None, None);
        let alone = project(&store, "Alone", None, None);
        for t in [&engine, &lake] {
            store.set_project_parent(t, Some(&office)).unwrap();
        }

        assert!(text(&store, &alone).unwrap().is_none());

        let team = text(&store, &engine).unwrap().unwrap();
        assert!(team.contains(&format!(
            "program office is **Tempo** (`{office}`), whose goal is: Ship Tempo 2"
        )));
        assert!(team.contains("`group_memory`"));
        assert!(team.contains("`report_status`"));
        assert!(team.contains(&format!("- Lake writes (`{lake}`)")));
        assert!(team.contains("`blocked_by`: [\"<team>:<issue>\"]"));
        assert!(!team.contains("- Engine"));
        assert!(team.contains(
            "## Charter (the program office's instructions)\n\nEvery team ships behind a flag."
        ));
        assert!(team.contains("`group` lists it"));

        let o = text(&store, &office).unwrap().unwrap();
        assert!(o.starts_with("This Project is the program office of 2 teams:"));
        assert!(o.contains(&format!("- Engine (`{engine}`): The engine")));
        assert!(o.contains("`send_to_team`"));
        assert!(o.contains("their issues must be linked"));

        // Written into the workspace, and removed when the group goes.
        let ws = dir.path().join("engine");
        refresh(&store, &engine, &ws).unwrap();
        let path = ws.join(STATE_DIR).join(FILE);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), team);
        store.set_project_parent(&engine, None).unwrap();
        refresh(&store, &engine, &ws).unwrap();
        assert!(!path.exists());
    }
}
