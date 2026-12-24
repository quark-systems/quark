//! Asks a coordinator to link its issues when one team waits on another.
//!
//! Quark holds an issue for one in another Project, and tells its
//! coordinator when that one closes, only when the two are linked
//! ([`crate::cross_links`]). Coordinators write "needs tempo-yngz" in an
//! issue, or "waiting on Engine" in a status report, and leave it there. So
//! the answers of the tools they do that with say what is not linked yet and
//! how to link it. Nothing is linked for them: naming another team's issue
//! does not always mean waiting for it.

use std::collections::HashSet;
use std::time::Duration;

use quark_systems::{Issue, Project};

use crate::issues::{IssueError, Issues};
use crate::store::{Result, Store};

/// Longest the other Projects' trackers may hold up a tool's answer.
const LOOK_FOR: Duration = Duration::from_secs(5);

/// Most issues one answer names.
const MAX_NAMED: usize = 5;

/// The live Projects in `pid`'s group beside it: its program office, the
/// teams beside it and the teams under it.
pub fn group_of(store: &Store, pid: &str) -> Result<Vec<Project>> {
    let mut out = Vec::new();
    if let Some(office) = store.get_project(pid)?.parent_id {
        out.push(store.get_project(&office)?);
        out.extend(store.project_children(&office)?);
    }
    out.extend(store.project_children(pid)?);
    out.retain(|p| p.id != pid && p.archived_at.is_none());
    Ok(out)
}

/// The Project in `pid`'s group that `who` names, by id or name.
pub fn in_group(store: &Store, pid: &str, who: &str) -> std::result::Result<Project, IssueError> {
    let who = who.trim();
    let group = group_of(store, pid).map_err(|e| IssueError::Failed(e.to_string()))?;
    let found: Vec<&Project> = match group.iter().find(|p| p.id == who) {
        Some(p) => vec![p],
        None => group
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case(who))
            .collect(),
    };
    match found.as_slice() {
        [p] => Ok((*p).clone()),
        [] => Err(IssueError::NotFound(format!(
            "{who:?} is not in this Project's group; `group` lists it"
        ))),
        _ => Err(IssueError::Invalid(format!(
            "more than one Project in this group is called {who:?}; name it by its id"
        ))),
    }
}

/// The words of `text` that could be issue ids (`tempo-yngz`, `ENG-12`,
/// `quark#42`), in lower case.
fn id_like(text: &str) -> HashSet<String> {
    text.split(|c: char| !(c.is_alphanumeric() || "-_.#/".contains(c)))
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|w| w.contains(['-', '#']))
        .map(str::to_lowercase)
        .collect()
}

/// What to say when `text`, written on or about issue `id`, names open
/// issues of the group's other Projects that `id` has no link with. Empty
/// when there are none, or when they cannot be read in time.
pub async fn for_issue(issues: &Issues, pid: &str, id: &str, text: &str) -> String {
    let words = id_like(text);
    if words.is_empty() {
        return String::new();
    }
    let store = issues.store();
    let (Ok(group), Ok(links)) = (group_of(store, pid), store.list_project_links(pid)) else {
        return String::new();
    };
    let linked = |other: &str, issue: &str| {
        links.iter().any(|l| {
            (l.issue_id == id && l.depends_on_project == other && l.depends_on_issue == issue)
                || (l.depends_on_issue == id && l.project_id == other && l.issue_id == issue)
        })
    };
    let read = futures_util::future::join_all(group.iter().map(|p| async move {
        let list = tokio::time::timeout(LOOK_FOR, issues.provider(&p.id).list()).await;
        (p, list.ok().and_then(|l| l.ok()).unwrap_or_default())
    }))
    .await;
    let named: Vec<(&Project, &Issue)> = read
        .iter()
        .flat_map(|(p, list)| list.iter().map(move |i| (*p, i)))
        .filter(|(p, i)| {
            i.id != id
                && i.status != "closed"
                && i.issue_type != "gate"
                && i.issue_type != "decision"
                && words.contains(&i.id.to_lowercase())
                && !linked(&p.id, &i.id)
        })
        .take(MAX_NAMED)
        .collect();
    if named.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = named
        .iter()
        .map(|(p, i)| format!("- {}:{} {}", p.name, i.id, i.title.trim()))
        .collect();
    format!(
        "\n\nNot linked: {id} names open work of another Project in your group:\n{}\nIf {id} waits for it, link it now with `update_issue` (`id` {id}, `blocked_by` [\"{}:{}\"]): Quark then holds {id} back and tells you when that closes. If it does not wait for it, leave it.",
        lines.join("\n"),
        named[0].0.name,
        named[0].1.id
    )
}

/// Whether `text` has `name` as whole words, in the same case: a team called
/// Engine is not every engine.
fn names(text: &str, name: &str) -> bool {
    let name = name.trim();
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    !name.is_empty()
        && text.match_indices(name).any(|(at, _)| {
            !word(text[..at].chars().next_back()) && !word(text[at + name.len()..].chars().next())
        })
}

/// What to say when the status report `text` names teams beside `pid` that
/// none of its issues waits for. Empty when there are none.
pub fn for_status(store: &Store, pid: &str, text: &str) -> Result<String> {
    let me = store.get_project(pid)?;
    let links = store.list_project_links(pid)?;
    let teams: Vec<String> = group_of(store, pid)?
        .into_iter()
        .filter(|p| Some(&p.id) != me.parent_id.as_ref() && names(text, &p.name))
        .filter(|p| {
            !links.iter().any(|l| {
                l.project_id == pid && l.depends_on_project == p.id && l.resolved_at.is_none()
            })
        })
        .map(|p| p.name)
        .collect();
    let Some(first) = teams.first() else {
        return Ok(String::new());
    };
    Ok(format!(
        " None of your issues is linked to wait for {}. If one does wait, link it now: find what it waits for with `issues` (`project` \"{first}\", `filter` \"open\"), then `update_issue` with `blocked_by` [\"{first}:<issue>\"]. Quark then holds it back and tells you when that closes.",
        teams.join(" or ")
    ))
}

/// The open links from `pid`'s issues to other Projects', for `group`:
/// `lake-4 for Engine:eng-12`.
pub fn waits(store: &Store, pid: &str) -> Result<Vec<String>> {
    Ok(store
        .list_project_links(pid)?
        .iter()
        .filter(|l| l.project_id == pid && l.resolved_at.is_none())
        .map(|l| {
            let other = store
                .get_project(&l.depends_on_project)
                .map_or_else(|_| l.depends_on_project.clone(), |p| p.name);
            format!("{} for {other}:{}", l.issue_id, l.depends_on_issue)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use quark_systems::CreateProject;

    use super::*;

    fn project(store: &Store, name: &str, office: Option<&str>) -> String {
        let id = store
            .create_project(CreateProject {
                name: name.into(),
                goal: None,
                workspace_path: None,
                repos: vec![],
                agent_config: None,
                dispatch_preset: None,
                delivery: None,
            })
            .unwrap()
            .id;
        if office.is_some() {
            store.set_project_parent(&id, office).unwrap();
        }
        id
    }

    #[test]
    fn ids_are_found_in_prose() {
        let got = id_like("Needs Engine's tempo-yngz. See (ENG-12), quark#42; not a word - here.");
        for id in ["tempo-yngz", "eng-12", "quark#42"] {
            assert!(got.contains(id), "{id}: {got:?}");
        }
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(id_like("Nothing to see").is_empty());
    }

    #[test]
    fn a_status_that_names_an_unlinked_team_asks_for_the_link() {
        let store = Store::open_in_memory().unwrap();
        let office = project(&store, "Tempo", None);
        let access = project(&store, "Agent Access", Some(&office));
        let engine = project(&store, "Engine", Some(&office));
        let say = |text: &str| for_status(&store, &access, text).unwrap();

        let asked = say("Blocked on Engine's gateway.");
        assert!(asked.contains("wait for Engine."), "{asked}");
        assert!(asked.contains("[\"Engine:<issue>\"]"), "{asked}");
        // Neither the word, nor this team, nor the office is another team.
        assert_eq!(say("The query engine landed; Engineering agrees."), "");
        assert_eq!(say("Agent Access is done. Tempo can plan."), "");

        store
            .add_project_link(&access, "tempo-noi4", &engine, "tempo-yngz", "blocks")
            .unwrap();
        assert_eq!(say("Blocked on Engine's gateway."), "");
        assert_eq!(
            waits(&store, &access).unwrap(),
            ["tempo-noi4 for Engine:tempo-yngz"]
        );
        assert!(waits(&store, &engine).unwrap().is_empty());
        // Engine is waited for, and waits for nothing itself.
        assert!(for_status(&store, &engine, "Agent Access needs us.")
            .unwrap()
            .contains("Agent Access"));
    }

    #[test]
    fn only_the_group_is_named_and_read() {
        let store = Store::open_in_memory().unwrap();
        let office = project(&store, "Tempo", None);
        let engine = project(&store, "Engine", Some(&office));
        let lake = project(&store, "Lake", Some(&office));
        let alone = project(&store, "Alone", None);
        assert_eq!(in_group(&store, &engine, "lake").unwrap().id, lake);
        assert_eq!(in_group(&store, &engine, &office).unwrap().id, office);
        assert_eq!(in_group(&store, &office, "Engine").unwrap().id, engine);
        assert!(in_group(&store, &engine, "Alone").is_err());
        assert!(in_group(&store, &engine, "Engine").is_err());
        assert!(group_of(&store, &alone).unwrap().is_empty());
        // Two of one name are told apart by id.
        let twin = project(&store, "Lake", Some(&office));
        assert!(matches!(
            in_group(&store, &engine, "Lake"),
            Err(IssueError::Invalid(_))
        ));
        assert_eq!(in_group(&store, &engine, &twin).unwrap().id, twin);
    }
}
