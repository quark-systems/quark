//! Tells the coordinator about workers' learnings waiting for it to vet.
//!
//! A worker's `learned` report becomes a proposal in `triage`: the
//! coordinator vets it (`vet_memory`) before the user sees it. This loop
//! sends the coordinator one engine note per burst of new ones, and at
//! start for any left waiting, so none sit unseen.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use quark_systems::{EventType, MemoryProposal, MemoryProposalState, MemorySource};
use tokio::sync::broadcast::error::RecvError;

use super::{db, AppState};
use crate::engine::WorkspaceRef;

/// How long a burst of new learnings settles before the note.
const DEBOUNCE: Duration = Duration::from_secs(5);

/// Starts the loop.
pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = state.store.subscribe();
        let mut told: HashSet<String> = HashSet::new();
        let mut due: HashMap<String, tokio::time::Instant> = HashMap::new();
        for p in state.store.list_projects().unwrap_or_default() {
            due.insert(p.id, tokio::time::Instant::now() + DEBOUNCE);
        }
        loop {
            let next = due.values().min().copied();
            tokio::select! {
                ev = rx.recv() => match ev {
                    Ok(ev) if ev.event_type == EventType::MemoryProposed
                        && ev.payload.get("state").and_then(|s| s.as_str()) == Some("triage") =>
                    {
                        if let Some(pid) = ev.project_id {
                            due.insert(pid, tokio::time::Instant::now() + DEBOUNCE);
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {
                        for p in state.store.list_projects().unwrap_or_default() {
                            due.insert(p.id, tokio::time::Instant::now() + DEBOUNCE);
                        }
                    }
                    Err(RecvError::Closed) => return,
                },
                _ = async {
                    match next {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let now = tokio::time::Instant::now();
                    let ready: Vec<String> =
                        due.iter().filter(|(_, at)| **at <= now).map(|(p, _)| p.clone()).collect();
                    for pid in ready {
                        due.remove(&pid);
                        tell(&state, &pid, &mut told).await;
                    }
                }
            }
        }
    })
}

/// Sends the note for `project_id`'s learnings not yet told about.
async fn tell(state: &AppState, project_id: &str, told: &mut HashSet<String>) {
    let (pid, pid2) = (project_id.to_string(), project_id.to_string());
    let Ok(waiting) = db(state, move |s| {
        s.list_memory_proposals(&pid, Some(MemoryProposalState::Triage))
    })
    .await
    else {
        return;
    };
    let Some(note) = note(&waiting, told) else {
        return;
    };
    let Ok(project) = db(state, move |s| s.get_project(&pid2)).await else {
        return;
    };
    let Some(root) = project.workspace_path.map(PathBuf::from) else {
        return;
    };
    let ws = WorkspaceRef {
        project_id: project_id.to_string(),
        root,
    };
    match state.chat.send(&ws, &note).await {
        Ok(_) => told.extend(waiting.into_iter().map(|m| m.id)),
        Err(e) => {
            tracing::info!(project = %project_id, error = %e, "coordinator not told about learnings to vet")
        }
    }
}

/// The engine note listing `waiting`, or `None` when every one was told
/// about already.
pub fn note(waiting: &[MemoryProposal], told: &HashSet<String>) -> Option<String> {
    let new: Vec<&MemoryProposal> = waiting
        .iter()
        .filter(|m| m.source == MemorySource::Worker && !told.contains(&m.id))
        .collect();
    if new.is_empty() {
        return None;
    }
    let what = format!(
        "Workers proposed {} for Project memory; the user sees none until you vet {}. \
         For each, call `vet_memory`: endorse a durable fact (tighten its text if needed), \
         file work that has a done-state as an issue (`create_issue`, then `file` with its id), \
         or drop progress, snapshot state and duplicates. `memory_proposals` lists all that wait.",
        match new.len() {
            1 => "a learning".to_string(),
            n => format!("{n} learnings"),
        },
        if new.len() == 1 { "it" } else { "them" }
    );
    let body = new
        .iter()
        .map(|m| {
            let from = m
                .evidence
                .task_title
                .as_deref()
                .map(|t| format!(" (task: {t})"))
                .unwrap_or_default();
            format!("{}{from}: {}", m.id, m.text.trim())
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(crate::chat::engine_note(&what, &body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::{MemoryChange, MemoryEvidence};

    fn learning(id: &str, source: MemorySource) -> MemoryProposal {
        MemoryProposal {
            id: id.into(),
            project_id: "p".into(),
            text: format!("fact {id}"),
            evidence: MemoryEvidence {
                task_title: Some("Fix it".into()),
                ..Default::default()
            },
            source,
            state: MemoryProposalState::Triage,
            proposed_at: "2026-12-02T00:00:00Z".into(),
            decided_at: None,
            decided_by: None,
            entry: None,
            issue_id: None,
            change: MemoryChange::Add,
            target: None,
            reason: None,
            replaces: Vec::new(),
        }
    }

    #[test]
    fn the_note_names_each_new_learning_once() {
        let waiting = [
            learning("mpr_1", MemorySource::Worker),
            learning("mpr_2", MemorySource::Worker),
        ];
        let note = note(&waiting, &HashSet::new()).unwrap();
        assert!(
            note.contains("2 learnings") && note.contains("vet_memory"),
            "{note}"
        );
        assert!(note.contains("mpr_1 (task: Fix it): fact mpr_1"), "{note}");
        let told: HashSet<String> = ["mpr_1".to_string()].into();
        let again = super::note(&waiting, &told).unwrap();
        assert!(
            again.contains("a learning") && !again.contains("mpr_1"),
            "{again}"
        );
        let all: HashSet<String> = ["mpr_1".to_string(), "mpr_2".to_string()].into();
        assert_eq!(super::note(&waiting, &all), None);
    }
}
