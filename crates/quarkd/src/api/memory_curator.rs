//! The curator of a Project's memory: runs it at night and after many new
//! memories, shows what it proposes, and carries out what the user accepts.
//! What it looks for is in [`crate::memory_curator`].

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    CurationAction, CurationItem, CurationState, DecideCuration, EditCuration, ErrorBody,
    MemoryArchiveReason, MemoryCurator, MemoryProposalState, ReviseCuration, UpdateMemoryCurator,
    WriteMemoryCharter,
};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use super::routes::daemon_user;
use super::{db, ApiError, AppState};
use crate::engine::WorkspaceRef;
use crate::memory_book;
use crate::memory_curator::{self as curator, MAX_CHARTER_BYTES};
use crate::store::BookEntry;

/// How often the daemon looks whether a run is due.
const TICK: Duration = Duration::from_secs(15 * 60);
/// The hour of the night it runs at, on this machine's clock.
const HOUR: u8 = 3;
/// New memories since the last run that make one due by day.
const MANY_NEW: usize = 15;
/// Fewer memories than this need no curator by night.
const FEW: usize = 10;
/// An unchanged set is looked at again after this many days: what was true
/// fades.
const AGAIN_DAYS: i64 = 7;
/// Longest the judge may take.
const JUDGE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Projects a run is under way for.
static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
/// Proposals an agent is revising. Taken under [`DECIDING`].
static REVISING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
/// Held while proposals are decided or changed.
static DECIDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Holds a place in [`RUNNING`] or [`REVISING`].
struct Running(&'static Mutex<HashSet<String>>, String);

impl Running {
    fn start(project_id: &str) -> Option<Self> {
        Self::take(&RUNNING, project_id)
    }

    fn take(of: &'static Mutex<HashSet<String>>, id: &str) -> Option<Self> {
        of.lock()
            .unwrap()
            .insert(id.to_string())
            .then(|| Running(of, id.to_string()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

/// Starts the loop that runs the curator by itself.
pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            let offset = local_offset().await;
            let Ok(projects) = db(&state, |s| s.list_projects()).await else {
                continue;
            };
            for p in projects.into_iter().filter(|p| p.archived_at.is_none()) {
                match due(&state, &p.id, OffsetDateTime::now_utc(), offset).await {
                    Ok(true) => {
                        if let Some(running) = Running::start(&p.id) {
                            run(&state, &p.id, running).await;
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        tracing::debug!(project = %p.id, error = %e.code(), "the curator did not look")
                    }
                }
            }
        }
    })
}

/// This machine's offset from UTC now; UTC when it cannot be told.
async fn local_offset() -> UtcOffset {
    let out = tokio::process::Command::new("date")
        .arg("+%z")
        .output()
        .await;
    out.ok()
        .and_then(|o| parse_offset(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or(UtcOffset::UTC)
}

/// `-0800` as an offset.
fn parse_offset(z: &str) -> Option<UtcOffset> {
    let sign = match z.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (h, m) = (
        z.get(1..3)?.parse::<i8>().ok()?,
        z.get(3..5)?.parse::<i8>().ok()?,
    );
    UtcOffset::from_hms(sign * h, sign * m, 0).ok()
}

/// The last time it was [`HOUR`] o'clock.
fn last_night(now: OffsetDateTime, offset: UtcOffset) -> OffsetDateTime {
    let local = now.to_offset(offset);
    let night = local.replace_time(time::Time::from_hms(HOUR, 0, 0).expect("an hour"));
    if night <= local {
        night
    } else {
        night - time::Duration::days(1)
    }
}

/// Whether the night's run (missed, if the machine slept) or one after many
/// new memories is due, and there is something new to look at.
async fn due(
    state: &AppState,
    project_id: &str,
    now: OffsetDateTime,
    offset: UtcOffset,
) -> Result<bool, ApiError> {
    if !super::beads::ready(state, project_id).await {
        return Ok(false);
    }
    let pid = project_id.to_string();
    let (status, seen, accepted) = db(state, move |s| {
        Ok((
            s.memory_curator(&pid)?,
            s.curator_last_seen(&pid)?,
            s.list_memory_proposals(&pid, Some(MemoryProposalState::Accepted))?,
        ))
    })
    .await?;
    if !status.enabled {
        return Ok(false);
    }
    let last = status
        .last_run
        .as_deref()
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok());
    let new = accepted
        .iter()
        .filter_map(|p| OffsetDateTime::parse(p.decided_at.as_deref()?, &Rfc3339).ok())
        .filter(|at| last.is_none_or(|l| *at > l))
        .count();
    let night = last.is_none_or(|l| l < last_night(now, offset));
    // The first run waits for a night too: it is no reason to start a
    // session the moment Quark is updated.
    let at_night = now.to_offset(offset).hour() >= HOUR && now.to_offset(offset).hour() < 7;
    let due = match last {
        None => at_night,
        Some(_) => night || new >= MANY_NEW,
    };
    if !due {
        return Ok(false);
    }
    let book = book(state, project_id).await?;
    let unchanged = seen.as_deref() == Some(curator::fingerprint(&book).as_str())
        && last.is_some_and(|l| now - l < time::Duration::days(AGAIN_DAYS));
    Ok(book.len() >= FEW && !unchanged)
}

async fn book(state: &AppState, project_id: &str) -> Result<Vec<BookEntry>, ApiError> {
    memory_book::current(
        &state.store,
        state.beads.bd_path(),
        &state.layout.home,
        project_id,
    )
    .await
    .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, "beads_failed", e.to_string()))
}

/// One run: looks, asks the judge, and records what it proposes.
async fn run(state: &AppState, project_id: &str, running: Running) {
    if let Err(e) = look(state, project_id).await {
        tracing::warn!(project = %project_id, error = %e.code(), "the curator's run failed");
    }
    drop(running);
    crate::beads::memories_changed(&state.store, project_id);
}

async fn look(state: &AppState, project_id: &str) -> Result<(), ApiError> {
    let book = book(state, project_id).await?;
    let pid = project_id.to_string();
    let (status, declined) = db(state, move |s| {
        Ok((s.memory_curator(&pid)?, s.declined_curation(&pid)?))
    })
    .await?;
    let charter = status.charter.as_ref().map(|c| c.text.as_str());
    let now = OffsetDateTime::now_utc();
    let (items, topics, judged) = if book.is_empty() {
        Default::default()
    } else {
        let found = curator::candidates(&book, now);
        let prompt = curator::prompt(&book, &found, charter, now);
        match ask(state, project_id, prompt, curator::SYSTEM).await {
            Ok(answer) => match curator::parse(&answer, &book, charter) {
                Ok(j) => (j.items, j.topics, true),
                Err(e) => {
                    tracing::info!(project = %project_id, error = %e, "the curator's judge was not understood");
                    (curator::certain(&book, now), Default::default(), false)
                }
            },
            Err(e) => {
                tracing::info!(project = %project_id, error = %e, "the curator had no judge");
                (curator::certain(&book, now), Default::default(), false)
            }
        }
    };
    let items = curator::undeclined(items, &declined);
    let mut note = format!(
        "Looked at {} memor{} and proposed {} change{}.",
        book.len(),
        if book.len() == 1 { "y" } else { "ies" },
        items.len(),
        if items.len() == 1 { "" } else { "s" },
    );
    if !judged && !book.is_empty() {
        note.push_str(
            " No agent could judge them, so it only looked for near-copies and long-past snapshots.",
        );
    }
    let seen = curator::fingerprint(&book);
    let mut texts: BTreeMap<String, String> = book.into_iter().map(|e| (e.key, e.text)).collect();
    texts.insert(String::new(), charter.unwrap_or_default().to_string());
    let pid = project_id.to_string();
    let made = db(state, move |s| {
        s.fill_memory_topics(&pid, &topics)?;
        s.record_curation(&pid, &items, &texts, &note, &seen)
    })
    .await?;
    if status.auto_archive {
        for i in made {
            if matches!(i.action, CurationAction::Supersede | CurationAction::Expire) {
                if let Err(e) = accept(state, project_id, &i, "curator").await {
                    tracing::warn!(project = %project_id, item = %i.id, error = %e.code(), "the curator archived nothing");
                }
            }
        }
    }
    Ok(())
}

async fn ask(
    state: &AppState,
    project_id: &str,
    prompt: String,
    system: &str,
) -> Result<String, String> {
    let chats = state
        .side_chats
        .as_ref()
        .ok_or("side sessions are not available in this daemon")?;
    let judged = chats.judge(project_id, prompt, system);
    match tokio::time::timeout(JUDGE_TIMEOUT, judged).await {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(_) => Err("no answer in time".into()),
    }
}

/// Carries out `item` for `who` and records it as accepted.
async fn accept(
    state: &AppState,
    project_id: &str,
    item: &CurationItem,
    who: &str,
) -> Result<(), ApiError> {
    let home = &state.layout.home;
    let live = state.beads.raw_memories(home, project_id).await?;
    let (pid, id) = (project_id.to_string(), item.id.clone());
    let (read, charter) = db(state, move |s| {
        Ok((
            s.curation_texts(&pid, &id)?,
            s.memory_curator(&pid)?.charter,
        ))
    })
    .await?;
    let gone = item
        .keys
        .iter()
        .chain(&item.keep)
        .find(|k| !live.contains_key(*k))
        .map(|k| format!("{k} is no longer one of the Project's memories"));
    // A merge would write over what was corrected since, and the rest were
    // judged on what the memory no longer says.
    let changed = || {
        read.iter().find_map(|(k, was)| {
            if k.is_empty() {
                let now = charter.as_ref().map_or("", |c| c.text.as_str());
                return (now != was)
                    .then(|| "the charter changed since the curator read it".into());
            }
            (live.get(k) != Some(was)).then(|| format!("{k} changed since the curator read it"))
        })
    };
    if let Some(message) = gone.or_else(changed) {
        let (pid, id) = (project_id.to_string(), item.id.clone());
        db(state, move |s| {
            s.decide_curation(&pid, &id, CurationState::Lapsed, "curator")
        })
        .await?;
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "memory_changed",
            message,
        ));
    }
    let reason = match item.action {
        CurationAction::Supersede => Some(MemoryArchiveReason::Superseded),
        CurationAction::Merge => Some(MemoryArchiveReason::Merged),
        CurationAction::Expire => Some(MemoryArchiveReason::Expired),
        CurationAction::Verify | CurationAction::Graduate | CurationAction::Charter => None,
    };
    if let (CurationAction::Merge, Some(keep), Some(text)) = (item.action, &item.keep, &item.text) {
        // First, so nothing is archived before its facts are kept.
        state
            .beads
            .revise(&state.store, home, project_id, keep, text)
            .await?;
    }
    if let Some(reason) = reason {
        for key in &item.keys {
            memory_book::put_away(
                &state.beads,
                &state.store,
                home,
                project_id,
                key,
                reason,
                item.keep.as_deref(),
            )
            .await?;
        }
    }
    let (pid, i, by) = (project_id.to_string(), item.clone(), who.to_string());
    db(state, move |s| {
        match i.action {
            CurationAction::Verify => s.verify_memories(&pid, &i.keys)?,
            CurationAction::Charter => {
                s.set_memory_charter(&pid, i.text.as_deref().unwrap_or_default(), &by)?
            }
            _ => {}
        }
        s.decide_curation(&pid, &i.id, CurationState::Accepted, &by)
    })
    .await?;
    if item.action == CurationAction::Graduate {
        graduate(state, project_id, item, &live).await;
    }
    Ok(())
}

/// Asks the coordinator to move memories into the repo's docs. They stay in
/// force until the docs say it.
async fn graduate(
    state: &AppState,
    project_id: &str,
    item: &CurationItem,
    live: &BTreeMap<String, String>,
) {
    let pid = project_id.to_string();
    let Ok(project) = db(state, move |s| s.get_project(&pid)).await else {
        return;
    };
    let Some(root) = project.workspace_path.map(PathBuf::from) else {
        return;
    };
    let texts: Vec<String> = item
        .keys
        .iter()
        .filter_map(|k| Some(format!("{k}: {}", live.get(k)?)))
        .collect();
    let note = crate::chat::engine_note(
        &format!(
            "Project memory: the user wants this in the repository's docs ({}). Start a worker to add it to the \
             doc it belongs in (AGENTS.md when no other fits), in a pull request. Once that merges, call `forget_memory` \
             with `moved_to` naming the doc. The memory:",
            item.why
        ),
        &texts.join("\n"),
    );
    let ws = WorkspaceRef {
        project_id: project_id.to_string(),
        root,
    };
    let chat = state.chat.clone();
    tokio::spawn(async move {
        if let Err(e) = chat.send(&ws, &note).await {
            tracing::info!(project = %ws.project_id, error = %e, "coordinator not asked to move a memory to the docs");
        }
    });
}

async fn status(state: &AppState, project_id: String) -> Result<Json<MemoryCurator>, ApiError> {
    let running = RUNNING.lock().unwrap().contains(&project_id);
    let mut status = db(state, move |s| s.memory_curator(&project_id)).await?;
    {
        let revising = REVISING.lock().unwrap();
        for i in &mut status.items {
            i.revising = i.state == CurationState::Proposed && revising.contains(&i.id);
        }
    }
    Ok(Json(MemoryCurator { running, ..status }))
}

/// The curator of the Project's memory: its settings, the charter, what it
/// proposes and what was decided of late.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/memory/curator",
    tag = "memory",
    params(("id" = String, Path, description = "Project id")),
    responses((status = 200, body = MemoryCurator), (status = 404, body = ErrorBody))
)]
pub async fn get_curator(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<MemoryCurator>, ApiError> {
    status(&state, id).await
}

/// Turn the curator's own runs, or archiving without asking, on or off.
#[utoipa::path(
    patch,
    path = "/v1/projects/{id}/memory/curator",
    tag = "memory",
    params(("id" = String, Path, description = "Project id")),
    request_body = UpdateMemoryCurator,
    responses((status = 200, body = MemoryCurator), (status = 404, body = ErrorBody))
)]
pub async fn update_curator(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<UpdateMemoryCurator>,
) -> Result<Json<MemoryCurator>, ApiError> {
    let pid = id.clone();
    db(&state, move |s| {
        s.set_memory_curator(&pid, input.enabled, input.auto_archive)
    })
    .await?;
    status(&state, id).await
}

/// Run the curator now. It answers at once with `running`; a
/// `beads.changed` event follows when it is done.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/memory/curator/run",
    tag = "memory",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 202, body = MemoryCurator),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`no_beads`, or `running` already")
    )
)]
pub async fn run_curator(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<MemoryCurator>), ApiError> {
    {
        let pid = id.clone();
        db(&state, move |s| s.get_project(&pid)).await?;
    }
    if !super::beads::ready(&state, &id).await {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_beads",
            "the Project has no Beads database yet",
        ));
    }
    let Some(running) = Running::start(&id) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "running",
            "the curator is already looking",
        ));
    };
    let (s, pid) = (state.clone(), id.clone());
    tokio::spawn(async move { run(&s, &pid, running).await });
    Ok((StatusCode::ACCEPTED, status(&state, id).await?))
}

/// Accept or decline what the curator proposes, several at once.
///
/// Accepting archives what is replaced, merged or expired (each can be put
/// back from the archive), marks a checked memory as fresh, writes the
/// charter, or asks the coordinator for a pull request to the docs. When
/// one cannot be carried out, those before it stand and the answer says why.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/memory/curator/decide",
    tag = "memory",
    params(("id" = String, Path, description = "Project id")),
    request_body = DecideCuration,
    responses(
        (status = 200, body = MemoryCurator),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`conflict`: already decided; `revising`: an agent is changing one to accept; `memory_changed`: a memory it names, or the charter, is gone or changed since")
    )
)]
pub async fn decide(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<DecideCuration>,
) -> Result<Json<MemoryCurator>, ApiError> {
    let _one = DECIDING.lock().await;
    let who = daemon_user();
    let done = async {
        for i in &input.decline {
            let (pid, i, by) = (id.clone(), i.clone(), who.clone());
            db(&state, move |s| {
                s.open_curation(&pid, &i)?;
                s.decide_curation(&pid, &i, CurationState::Declined, &by)
            })
            .await?;
        }
        for i in &input.accept {
            not_revising(i)?;
            let (pid, i) = (id.clone(), i.clone());
            let item = db(&state, move |s| s.open_curation(&pid, &i)).await?;
            accept(&state, &id, &item, &who).await?;
        }
        Ok::<_, ApiError>(())
    }
    .await;
    // What stands is news either way.
    crate::beads::memories_changed(&state.store, &id);
    done?;
    status(&state, id).await
}

/// Fails while an agent is changing the proposal's text.
fn not_revising(item_id: &str) -> Result<(), ApiError> {
    if REVISING.lock().unwrap().contains(item_id) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "revising",
            "an agent is still revising it",
        ));
    }
    Ok(())
}

/// Fails when a run of the curator, which does not take [`DECIDING`], let
/// the proposal lapse before it was changed.
fn still_waits(saved: bool) -> Result<(), ApiError> {
    if !saved {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "conflict",
            "the curator has just run and no longer proposes this",
        ));
    }
    Ok(())
}

/// The waiting proposal, when it is a charter nobody is revising.
async fn open_charter(
    state: &AppState,
    project_id: &str,
    item_id: &str,
) -> Result<CurationItem, ApiError> {
    let (pid, i) = (project_id.to_string(), item_id.to_string());
    let item = db(state, move |s| s.open_curation(&pid, &i)).await?;
    if item.action != CurationAction::Charter {
        return Err(ApiError::invalid("only a proposed charter can be changed"));
    }
    not_revising(item_id)?;
    Ok(item)
}

/// Change the text of a charter the curator proposes, before accepting it.
#[utoipa::path(
    patch,
    path = "/v1/projects/{id}/memory/curator/proposals/{item_id}",
    tag = "memory",
    params(
        ("id" = String, Path, description = "Project id"),
        ("item_id" = String, Path, description = "Proposal id")
    ),
    request_body = EditCuration,
    responses(
        (status = 200, body = MemoryCurator),
        (status = 400, body = ErrorBody, description = "Empty, longer than 8 KB, or not a charter"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`conflict`: already decided; `revising`: an agent is changing it")
    )
)]
pub async fn edit_proposal(
    State(state): State<AppState>,
    Path((id, item_id)): Path<(String, String)>,
    Json(input): Json<EditCuration>,
) -> Result<Json<MemoryCurator>, ApiError> {
    let text = input.text.trim().to_string();
    if text.is_empty() {
        return Err(ApiError::invalid(
            "a proposed charter cannot be empty; decline it instead",
        ));
    }
    charter_fits(&text)?;
    {
        let _one = DECIDING.lock().await;
        open_charter(&state, &id, &item_id).await?;
        let (pid, by) = (id.clone(), daemon_user());
        let saved = db(&state, move |s| {
            s.edit_curation(&pid, &item_id, Some(&text), &by, None)
        })
        .await?;
        still_waits(saved)?;
    }
    crate::beads::memories_changed(&state.store, &id);
    status(&state, id).await
}

/// Ask an agent to revise a charter the curator proposes. It answers at once
/// with the proposal `revising`; a `beads.changed` event follows when the
/// proposal has the new text, or says in `revise_error` why not.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/memory/curator/proposals/{item_id}/revise",
    tag = "memory",
    params(
        ("id" = String, Path, description = "Project id"),
        ("item_id" = String, Path, description = "Proposal id")
    ),
    request_body = ReviseCuration,
    responses(
        (status = 202, body = MemoryCurator),
        (status = 400, body = ErrorBody, description = "An empty or overlong note, or not a charter"),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`conflict`: already decided; `revising` already")
    )
)]
pub async fn revise_proposal(
    State(state): State<AppState>,
    Path((id, item_id)): Path<(String, String)>,
    Json(input): Json<ReviseCuration>,
) -> Result<(StatusCode, Json<MemoryCurator>), ApiError> {
    let note = input.note.trim().to_string();
    if note.is_empty() || note.len() > MAX_CHARTER_BYTES {
        return Err(ApiError::invalid(format!(
            "say what to change, in at most {MAX_CHARTER_BYTES} bytes"
        )));
    }
    let by = daemon_user();
    let (item, revising) = {
        let _one = DECIDING.lock().await;
        let item = open_charter(&state, &id, &item_id).await?;
        // Stands only if the daemon stops before the agent is done.
        let (pid, i, by) = (id.clone(), item_id.clone(), by.clone());
        let saved = db(&state, move |s| {
            let stopped = "Quark stopped before the agent was done.";
            s.edit_curation(&pid, &i, None, &by, Some(stopped))
        })
        .await?;
        still_waits(saved)?;
        let revising = Running::take(&REVISING, &item_id).ok_or_else(|| {
            ApiError::new(StatusCode::CONFLICT, "revising", "an agent is revising it")
        })?;
        (item, revising)
    };
    crate::beads::memories_changed(&state.store, &id);
    let (s, pid) = (state.clone(), id.clone());
    tokio::spawn(async move {
        let was = item.text.unwrap_or_default();
        let made = revise(&s, &pid, &was, &note).await;
        if let Err(e) = &made {
            tracing::info!(project = %pid, item = %item_id, error = %e, "the proposed charter was not revised");
        }
        let _one = DECIDING.lock().await;
        let p = pid.clone();
        let saved = db(&s, move |s| {
            let (text, error) = (made.as_deref().ok(), made.as_ref().err());
            s.edit_curation(&p, &item_id, text, &by, error.map(String::as_str))
        })
        .await;
        if let Err(e) = saved {
            tracing::warn!(project = %pid, error = %e.code(), "a revised charter was not kept");
        }
        drop(revising);
        crate::beads::memories_changed(&s.store, &pid);
    });
    Ok((StatusCode::ACCEPTED, status(&state, id).await?))
}

/// The charter `was` as an agent revised it, or why there is none.
async fn revise(
    state: &AppState,
    project_id: &str,
    was: &str,
    note: &str,
) -> Result<String, String> {
    let failed = |e: ApiError| format!("The project's memory could not be read: {}", e.message());
    let book = book(state, project_id).await.map_err(failed)?;
    let pid = project_id.to_string();
    let charter = db(state, move |s| s.memory_curator(&pid))
        .await
        .map_err(failed)?
        .charter
        .map(|c| c.text);
    let prompt = curator::revise_prompt(&book, was, charter.as_deref(), note);
    let answer = ask(state, project_id, prompt, curator::REVISE_SYSTEM)
        .await
        .map_err(|e| format!("No agent could revise it: {e}"))?;
    curator::parse_revision(&answer, was)
}

fn charter_fits(text: &str) -> Result<(), ApiError> {
    if text.trim().len() > MAX_CHARTER_BYTES {
        return Err(ApiError::invalid(format!(
            "a charter is at most {MAX_CHARTER_BYTES} bytes: every session reads it"
        )));
    }
    Ok(())
}

/// Write the Project's charter: what every session is told first.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/memory/charter",
    tag = "memory",
    params(("id" = String, Path, description = "Project id")),
    request_body = WriteMemoryCharter,
    responses(
        (status = 200, body = MemoryCurator),
        (status = 400, body = ErrorBody, description = "Longer than 8 KB"),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn write_charter(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<WriteMemoryCharter>,
) -> Result<Json<MemoryCurator>, ApiError> {
    charter_fits(&input.text)?;
    let (pid, who) = (id.clone(), daemon_user());
    db(&state, move |s| {
        s.set_memory_charter(&pid, &input.text, &who)
    })
    .await?;
    crate::beads::memories_changed(&state.store, &id);
    status(&state, id).await
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_curator,
    update_curator,
    run_curator,
    decide,
    edit_proposal,
    revise_proposal,
    write_charter
))]
pub(super) struct Api;

pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, patch, post, put};
    axum::Router::new()
        .route(
            "/v1/projects/{id}/memory/curator",
            get(get_curator).patch(update_curator),
        )
        .route("/v1/projects/{id}/memory/curator/run", post(run_curator))
        .route("/v1/projects/{id}/memory/curator/decide", post(decide))
        .route(
            "/v1/projects/{id}/memory/curator/proposals/{item_id}",
            patch(edit_proposal),
        )
        .route(
            "/v1/projects/{id}/memory/curator/proposals/{item_id}/revise",
            post(revise_proposal),
        )
        .route("/v1/projects/{id}/memory/charter", put(write_charter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_night_is_this_machines() {
        let at = |t: &str| OffsetDateTime::parse(t, &Rfc3339).unwrap();
        let pst = parse_offset("-0800").unwrap();
        assert_eq!(
            last_night(at("2026-12-24T12:00:00Z"), pst),
            at("2026-12-24T11:00:00Z")
        );
        assert_eq!(
            last_night(at("2026-12-24T10:00:00Z"), pst),
            at("2026-12-23T11:00:00Z")
        );
        assert_eq!(parse_offset("+0530").unwrap().whole_minutes(), 330);
        assert!(parse_offset("UTC").is_none());
    }
}
