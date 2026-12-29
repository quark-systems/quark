//! Importing a `quark.project.v1` bundle (quark#614):
//! `POST /v1/imports/project`, and `POST /v1/projects/{id}/import` for a
//! Quark Cluster's gateway, which routes by Project id.
//!
//! The body is the bundle `GET /v1/projects/{id}/export` serves. It is
//! checked against its manifest (see [`crate::project_import`]) before
//! anything is written. Each target becomes a Project through the same path
//! as `POST /v1/projects`, its Project repo laid down from the bundle first
//! so provisioning keeps it; then, once the Project is ready, its settings,
//! Beads issues and memories, decisions and pending memory proposals.
//! Importing the same bundle again creates only what is missing, so a
//! target reported `pending` is finished by importing again.

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use futures_util::StreamExt;
use quark_auth::Claims;
use quark_systems::{
    AgentConfig, BeadsState, BundleManifest, BundleTarget, CheckLevel, CreateProject, ErrorBody,
    ImportCount, ImportOutcome, ImportedTarget, PreflightCheck, Project, ProjectImportReport,
    ProjectStatus, UpdateProject,
};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use utoipa::{IntoParams, OpenApi};

use super::{db, ApiError, AppState};
use crate::memory_guard::Claim;
use crate::project_import::{self, ImportError, Loaded};
use crate::runtime::DaemonRuntime;
use crate::store::LinkKey;

/// The largest bundle accepted: 4 GiB.
pub const MAX_BUNDLE_BYTES: u64 = 4 << 30;
const DEFAULT_WAIT: u64 = 120;

#[derive(OpenApi)]
#[openapi(
    paths(import, import_into, room),
    components(schemas(ProjectImportReport, ImportedTarget))
)]
pub struct Api;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/v1/imports/project", axum::routing::post(import))
        .route("/v1/imports/room", axum::routing::get(room))
        .route("/v1/projects/{id}/import", axum::routing::post(import_into))
}

#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ImportQuery {
    /// Check the bundle and report what would be imported; change nothing.
    #[serde(default)]
    pub dry_run: bool,
    /// Seconds to wait for each Project to be provisioned and its Beads
    /// database set up; default 120. A Project not ready by then is
    /// reported `pending`, and importing the same bundle again finishes it.
    #[serde(default)]
    pub wait_secs: Option<u64>,
    /// The bundle is a move: a Project already here but archived (an earlier
    /// move here was undone) takes the bundle's state and runs again.
    #[serde(default)]
    pub moved: bool,
    /// How many Projects the bundle holds, so one that would not fit in a
    /// Quark Cluster's memory is refused before it is sent; default 1.
    #[serde(default)]
    pub projects: Option<u64>,
    /// Set by a split where the Project lives: repos in local folders work
    /// for the teams too.
    #[serde(skip)]
    #[param(ignore)]
    pub in_place: bool,
}

impl From<ImportError> for ApiError {
    fn from(e: ImportError) -> Self {
        match e {
            ImportError::Invalid(why) => {
                ApiError::new(StatusCode::BAD_REQUEST, "invalid_bundle", why)
            }
            other => ApiError::internal(other.to_string()),
        }
    }
}

/// Import a Project bundle.
///
/// The body is a `quark.project.v1` bundle (`application/gzip`), as
/// `GET /v1/projects/{id}/export` serves it. A one-target bundle keeps the
/// source Project's id; each target of a split gets a new id. The caller
/// owns what is created. No sign-in, key or token comes with a bundle: the
/// Project runs on this Quark's agents. With `dry_run` the bundle is checked
/// and nothing is written.
#[utoipa::path(
    post,
    path = "/v1/imports/project",
    tag = "imports",
    params(ImportQuery),
    request_body(content = Vec<u8>, content_type = "application/gzip"),
    responses(
        (status = 200, body = ProjectImportReport),
        (status = 400, description = "Not a bundle, or one that does not match its manifest", body = ErrorBody),
        (status = 409, description = "A Project with the bundle's id belongs to someone else", body = ErrorBody),
        (status = 413, description = "Larger than 4 GiB", body = ErrorBody),
        (status = 507, description = "`low_memory`: it would not fit in this Quark Cluster's memory", body = ErrorBody)
    )
)]
pub async fn import(
    State(state): State<AppState>,
    person: Option<axum::Extension<crate::person::Person>>,
    claims: Option<axum::Extension<Claims>>,
    axum::Extension(rt): axum::Extension<Arc<DaemonRuntime>>,
    Query(q): Query<ImportQuery>,
    body: Body,
) -> Result<Response, ApiError> {
    let room = claim_room(&rt, &q, &body)?;
    run(
        state,
        person.as_deref().cloned(),
        claims.as_deref(),
        q,
        None,
        room,
        body,
    )
    .await
}

/// Import a one-target bundle as Project `id`.
///
/// What `POST /v1/imports/project` does, for a bundle of Project `id`
/// itself; refused for a split or another Project's bundle. A Quark
/// Cluster's gateway routes this path to the runtime that will hold `id`.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/import",
    tag = "imports",
    params(("id" = String, Path, description = "Project id"), ImportQuery),
    request_body(content = Vec<u8>, content_type = "application/gzip"),
    responses(
        (status = 200, body = ProjectImportReport),
        (status = 400, description = "Not a bundle of this Project", body = ErrorBody),
        (status = 409, description = "The Project belongs to someone else", body = ErrorBody),
        (status = 413, description = "Larger than 4 GiB", body = ErrorBody),
        (status = 507, description = "`low_memory`: it would not fit in this Quark Cluster's memory", body = ErrorBody)
    )
)]
pub async fn import_into(
    State(state): State<AppState>,
    person: Option<axum::Extension<crate::person::Person>>,
    claims: Option<axum::Extension<Claims>>,
    axum::Extension(rt): axum::Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    Query(q): Query<ImportQuery>,
    body: Body,
) -> Result<Response, ApiError> {
    let room = claim_room(&rt, &q, &body)?;
    run(
        state,
        person.as_deref().cloned(),
        claims.as_deref(),
        q,
        Some(id),
        room,
        body,
    )
    .await
}

#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RoomQuery {
    /// How many Projects would come; default 1.
    #[serde(default)]
    pub projects: Option<u64>,
    /// The bundle's size in bytes, when known.
    #[serde(default)]
    pub bytes: Option<u64>,
}

/// Whether an import would fit.
///
/// A move asks the target before it exports, and again before it sends the
/// bundle. Only a Quark Cluster ever says no: its memory is limited.
#[utoipa::path(
    get,
    path = "/v1/imports/room",
    tag = "imports",
    params(RoomQuery),
    responses(
        (status = 204, description = "It fits"),
        (status = 507, description = "`low_memory`: it would not fit in this Quark Cluster's memory", body = ErrorBody)
    )
)]
pub async fn room(
    axum::Extension(rt): axum::Extension<Arc<DaemonRuntime>>,
    Query(q): Query<RoomQuery>,
) -> Result<StatusCode, ApiError> {
    if let Some(m) = &rt.memory {
        m.room_for(q.projects.unwrap_or(1), q.bytes.unwrap_or(0))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Refuses a bundle that would not fit, before its body is read (a hosted
/// Quark's temporary files are in memory too), and keeps the room for one
/// that does. An estimate, from what the caller says it sends:
/// [`import_bundle`] checks what the bundle really holds.
fn claim_room(rt: &DaemonRuntime, q: &ImportQuery, body: &Body) -> Result<Option<Claim>, ApiError> {
    let Some(m) = &rt.memory else { return Ok(None) };
    m.claim(q.projects.unwrap_or(1), size_of(body)).map(Some)
}

/// The body's size as its sender gave it; 0 when it did not.
fn size_of(body: &Body) -> u64 {
    axum::body::HttpBody::size_hint(body).exact().unwrap_or(0)
}

/// Takes the bundle in, then imports it as a task of its own: a group takes
/// minutes, longer than what stands in front of a Cluster keeps a silent
/// connection, and must not stop half way when the caller leaves.
async fn run(
    state: AppState,
    person: Option<crate::person::Person>,
    claims: Option<&Claims>,
    q: ImportQuery,
    want_id: Option<String>,
    mut room: Option<Claim>,
    body: Body,
) -> Result<Response, ApiError> {
    /// One import at a time, so asking again waits for the one still going
    /// on and then finds what it made.
    static IMPORTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    let work = tempfile::tempdir().map_err(internal)?;
    let bundle = work.path().join("bundle.tar.gz");
    let projects = q.projects.unwrap_or(1);
    let size = receive(body, &bundle, room.as_mut().map(|r| (r, projects))).await?;
    let owner = super::owners::caller_as_owner(claims, person.as_ref());
    let changed_by = person;
    Ok(super::long_answer::answer(async move {
        let _one = IMPORTING.lock().await;
        if let Some(room) = &mut room {
            // What was free may have gone to the import it waited for. That
            // one may have made these Projects too, so only the bundle counts
            // until it is unpacked and says which they are.
            room.change(0, size)?;
        }
        import_bundle(
            &state,
            &owner,
            &q,
            want_id,
            false,
            room,
            work.path(),
            &bundle,
            changed_by,
        )
        .await
    })
    .await)
}

/// Imports the bundle at `bundle`, unpacking it under `work`. With
/// `refresh`, a Project already here takes the bundle's Project repo and
/// decision answers too (Move back); otherwise those are only added. `room`
/// is the import's claim on a hosted Quark's memory, held until it is done;
/// a bundle whose Projects don't fit is refused before any is made.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn import_bundle(
    state: &AppState,
    owner: &Option<crate::store::ProjectOwner>,
    q: &ImportQuery,
    want_id: Option<String>,
    refresh: bool,
    mut room: Option<Claim>,
    work: &FsPath,
    bundle: &FsPath,
    changed_by: Option<crate::person::Person>,
) -> Result<ProjectImportReport, ApiError> {
    let bundle = bundle.to_path_buf();
    let root = work.join("unpacked");
    std::fs::create_dir(&root).map_err(internal)?;
    let manifest = {
        let (bundle, root) = (bundle.clone(), root.clone());
        tokio::task::spawn_blocking(move || project_import::unpack(&bundle, &root))
            .await
            .map_err(internal)??
    };
    let _ = std::fs::remove_file(&bundle);
    if let Some(id) = &want_id {
        if manifest.targets.len() != 1 || &manifest.source.project_id != id {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_bundle",
                format!("not a bundle of Project {id}; use POST /v1/imports/project"),
            ));
        }
    }
    if refresh {
        // Only a Project frozen here may be overwritten.
        for id in manifest.targets.iter().map(|t| target_id(&manifest, t)) {
            let pid = id.clone();
            let free = db(state, move |s| match s.get_project(&pid) {
                Ok(_) => s.is_moved(&pid),
                Err(crate::store::StoreError::NotFound) => Ok(true),
                Err(e) => Err(e),
            })
            .await?;
            if !free {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "project_exists",
                    format!("Project {id} is running here"),
                ));
            }
        }
    }
    if let Some(room) = &mut room {
        // Unpacked by now, so its files are in what is used.
        room.change(coming(state, &manifest).await?, 0)?;
    }
    let wait = Duration::from_secs(q.wait_secs.unwrap_or(DEFAULT_WAIT));
    let mut targets = Vec::new();
    let mut ids = std::collections::BTreeMap::new();
    for t in &manifest.targets {
        let loaded = project_import::load(&root, t)?;
        let id = target_id(&manifest, t);
        ids.insert(t.dir.clone(), id.clone());
        targets.push(
            target(
                state,
                q,
                owner,
                t,
                &loaded,
                id,
                wait,
                refresh,
                changed_by.clone(),
            )
            .await?,
        );
    }
    if refresh || (q.moved && !q.dry_run) {
        drop_links(state, &manifest, &ids).await?;
    }
    let links = record_links(
        state,
        &manifest,
        &ids,
        &targets,
        q.dry_run,
        refresh || q.moved,
    )
    .await?;
    if !q.dry_run {
        set_parents(state, &manifest, &ids, &targets).await?;
    }
    Ok(ProjectImportReport {
        source: manifest.source,
        dry_run: q.dry_run,
        targets,
        links,
    })
}

/// How many of the manifest's Projects don't run here yet.
async fn coming(state: &AppState, m: &BundleManifest) -> Result<u64, ApiError> {
    let ids: Vec<String> = m.targets.iter().map(|t| target_id(m, t)).collect();
    db(state, move |s| {
        let mut n = 0;
        for id in &ids {
            match s.get_project(id) {
                Ok(p) if p.archived_at.is_none() => {}
                Ok(_) | Err(crate::store::StoreError::NotFound) => n += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(n)
    })
    .await
}

/// Removes the links between the manifest's Projects that it does not list:
/// someone removed them where the group was.
async fn drop_links(
    state: &AppState,
    m: &BundleManifest,
    ids: &std::collections::BTreeMap<String, String>,
) -> Result<(), ApiError> {
    let listed: Vec<LinkKey> = m
        .links
        .iter()
        .filter_map(|l| {
            Some(LinkKey {
                project_id: ids.get(&l.target)?.clone(),
                issue_id: l.issue.clone(),
                depends_on_project: ids.get(l.depends_on_target.as_ref()?)?.clone(),
                depends_on_issue: l.depends_on.clone(),
            })
        })
        .collect();
    let issues = super::beads::issues(state);
    for id in ids.values() {
        let pid = id.clone();
        for l in db(state, move |s| s.list_project_links(&pid)).await? {
            let key = LinkKey::from(&l);
            if &l.project_id != id
                || !ids.values().any(|x| x == &l.depends_on_project)
                || listed.contains(&key)
            {
                continue;
            }
            crate::cross_links::unlink(&issues, &state.store, &key).await?;
        }
    }
    Ok(())
}

/// Records the manifest's links between Projects, by the ids the targets
/// became; a link whose blocker stays behind points at the source Project.
/// Links of a target that was not created are left for the next import.
async fn record_links(
    state: &AppState,
    m: &BundleManifest,
    ids: &std::collections::BTreeMap<String, String>,
    targets: &[ImportedTarget],
    dry_run: bool,
    moved: bool,
) -> Result<ImportCount, ApiError> {
    let mut out = ImportCount::default();
    let created = |dir: &str| {
        ids.get(dir).is_some_and(|id| {
            targets
                .iter()
                .any(|t| &t.project_id == id && t.outcome != ImportOutcome::NotImported)
        })
    };
    for l in &m.links {
        if !created(&l.target) {
            continue;
        }
        if dry_run {
            out.imported += 1;
            continue;
        }
        let project = ids[&l.target].clone();
        let on = match &l.depends_on_target {
            Some(d) => ids.get(d).cloned().unwrap_or_default(),
            None => m.source.project_id.clone(),
        };
        let l = l.clone();
        if db(state, move |s| {
            let new = s.add_project_link(&project, &l.issue, &on, &l.depends_on, &l.kind)?;
            let key = LinkKey {
                project_id: project,
                issue_id: l.issue,
                depends_on_project: on,
                depends_on_issue: l.depends_on,
            };
            if new && l.resolved {
                s.resolve_project_link(&key)?;
            } else if !new && moved && !l.resolved {
                // Its blocker closed here after an earlier move, but is open
                // again in what arrives now: hold the issue anew.
                let done = s
                    .get_project_link(&key)?
                    .is_some_and(|have| have.resolved_at.is_some());
                if done {
                    s.remove_project_link(&key)?;
                    s.add_project_link(
                        &key.project_id,
                        &key.issue_id,
                        &key.depends_on_project,
                        &key.depends_on_issue,
                        &l.kind,
                    )?;
                }
            }
            Ok(new)
        })
        .await?
        {
            out.imported += 1;
        } else {
            out.present += 1;
        }
    }
    Ok(out)
}

/// Makes the manifest's parent target the parent of every other target
/// that was imported; a Project already in a parent keeps it.
async fn set_parents(
    state: &AppState,
    m: &BundleManifest,
    ids: &std::collections::BTreeMap<String, String>,
    targets: &[ImportedTarget],
) -> Result<(), ApiError> {
    let Some(parent) = m.parent.as_ref().and_then(|d| ids.get(d)).cloned() else {
        return Ok(());
    };
    let imported = |id: &str| {
        targets
            .iter()
            .any(|t| t.project_id == id && t.outcome == ImportOutcome::Imported)
    };
    if !imported(&parent) {
        return Ok(());
    }
    for id in ids.values().filter(|id| **id != parent && imported(id)) {
        let (id, parent) = (id.clone(), parent.clone());
        db(state, move |s| {
            if s.get_project(&id)?.parent_id.is_none() {
                s.set_project_parent(&id, Some(&parent))?;
            }
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// The id target `t` becomes: the source Project's for a one-target bundle
/// (the Project moves), its own in a group, a new one for each target of a
/// split.
pub(super) fn target_id(m: &BundleManifest, t: &BundleTarget) -> String {
    if let Some(id) = &t.project_id {
        id.clone()
    } else if m.targets.len() == 1 {
        m.source.project_id.clone()
    } else {
        // Stable across imports of the same bundle, so importing again
        // finds what the first import made.
        let mut h = <sha2::Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut h, m.source.project_id.as_bytes());
        sha2::Digest::update(&mut h, m.exported_at.as_bytes());
        sha2::Digest::update(&mut h, t.dir.as_bytes());
        let d = sha2::Digest::finalize(h);
        let hex: String = d[..16].iter().map(|b| format!("{b:02x}")).collect();
        format!("prj_{hex}")
    }
}

/// Streams the request body to `to`, refusing more than
/// [`MAX_BUNDLE_BYTES`]; returns its size. One that did not say its size
/// grows its claim, on `room` for that many Projects, as it comes in.
async fn receive(
    body: Body,
    to: &FsPath,
    mut room: Option<(&mut Claim, u64)>,
) -> Result<u64, ApiError> {
    /// How much more is claimed at a time.
    const STEP: u64 = 64 << 20;
    let mut expected = size_of(&body);
    let mut file = tokio::fs::File::create(to).await.map_err(internal)?;
    let mut stream = body.into_data_stream();
    let mut n: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| ApiError::invalid(format!("reading the body: {e}")))?;
        n += chunk.len() as u64;
        if n > MAX_BUNDLE_BYTES {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "a bundle may be at most 4 GiB",
            ));
        }
        if n > expected {
            expected = n + STEP;
            if let Some((room, projects)) = &mut room {
                room.change(*projects, expected)?;
            }
        }
        file.write_all(&chunk).await.map_err(internal)?;
    }
    file.flush().await.map_err(internal)?;
    if n == 0 {
        return Err(ApiError::invalid("send the bundle as the request body"));
    }
    Ok(n)
}

#[allow(clippy::too_many_arguments)]
async fn target(
    state: &AppState,
    q: &ImportQuery,
    owner: &Option<crate::store::ProjectOwner>,
    t: &BundleTarget,
    loaded: &Loaded,
    id: String,
    wait: Duration,
    refresh: bool,
    changed_by: Option<crate::person::Person>,
) -> Result<ImportedTarget, ApiError> {
    let c = &t.counts;
    let mut out = ImportedTarget {
        name: t.name.clone(),
        project_id: id.clone(),
        project: "existing".into(),
        outcome: ImportOutcome::Imported,
        detail: None,
        project_repo: ImportOutcome::Present,
        issues: count(c.issues),
        memories: count(c.memories),
        decisions: count(c.decisions),
        memory_proposals: count(c.memory_proposals),
        lfs_objects: c.lfs_objects,
        dispatch: ImportOutcome::NotImported,
        checks: Vec::new(),
    };
    let existing = {
        let id = id.clone();
        db(state, move |s| match s.get_project(&id) {
            Ok(p) => Ok(Some((p, s.project_owner(&id)?))),
            Err(crate::store::StoreError::NotFound) => Ok(None),
            Err(e) => Err(e),
        })
        .await?
    };
    if let Some((_, Some(have))) = &existing {
        // Importing into someone else's Project would add to their
        // work. Only an owner who runs the work (a Quark Cloud
        // owner) is refused: an accountable-only owner changes no
        // permission, so an OIDC or gateway caller may import into
        // a Project as before, when this check did not apply to
        // them at all.
        if owner.as_ref().is_some_and(|o| {
            o.runs_work && !belongs_to(o, have, state.store.own_issuer().as_deref())
        }) {
            // The stored name may be the subject itself (an email
            // address): use the cleaned name, or no name.
            let who = crate::store::attribution::clean_name(Some(&have.name), &have.user_id)
                .map(|n| format!("belongs to {n}"))
                .unwrap_or_else(|| "belongs to someone else".into());
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "project_exists",
                format!("Project {id} is already here and {who}"),
            ));
        }
    }
    // An earlier move here that was undone left this copy archived.
    let again = q.moved
        && existing
            .as_ref()
            .is_some_and(|(p, _)| p.archived_at.is_some());
    let refresh = refresh || again;
    // There while a Project made here still lacks its settings: an import
    // that stopped before them leaves them to the next one.
    let unsettled = state.layout.project_repo(&id).with_extension("importing");
    let settle = existing.is_none() || unsettled.exists();
    let seeded = loaded.project_git().is_some();
    // Preflight: what this Quark needs before the Project can run here.
    let agent = if existing.is_none() {
        let agent = preflight(state, t, loaded, q.in_place, &mut out.checks).await?;
        if let Some(block) = out.checks.iter().find(|c| c.level == CheckLevel::Block) {
            let why = block.message.clone();
            return Ok(fail(out, &why));
        }
        agent
    } else {
        None
    };
    if existing.is_none() {
        out.project = "created".into();
        out.project_repo = if seeded {
            ImportOutcome::Imported
        } else {
            ImportOutcome::NotImported
        };
    }
    if q.dry_run {
        return Ok(out);
    }
    if existing.is_some() && refresh && seeded && !q.dry_run {
        let (dir, head, bare) = (
            loaded.dir.clone(),
            t.project_repo_head.clone(),
            state.layout.project_repo(&id),
        );
        let res = tokio::task::spawn_blocking(move || {
            project_import::refresh_project_repo(&dir, head.as_deref(), &bare)
        })
        .await
        .map_err(internal)?;
        match res {
            Ok(_) => out.project_repo = ImportOutcome::Imported,
            Err(e) => return Ok(fail(out, &format!("Project repo: {e}"))),
        }
    }
    if existing.is_none() {
        let bare = state.layout.project_repo(&id);
        if seeded {
            let (dir, head, b) = (
                loaded.dir.clone(),
                t.project_repo_head.clone(),
                bare.clone(),
            );
            let res = tokio::task::spawn_blocking(move || {
                project_import::seed_project_repo(&dir, head.as_deref(), &b)
            })
            .await
            .map_err(internal)?;
            if let Err(e) = res {
                return Ok(fail(out, &format!("Project repo: {e}")));
            }
        }
        std::fs::create_dir_all(unsettled.parent().unwrap_or(&bare)).map_err(internal)?;
        std::fs::write(&unsettled, "").map_err(internal)?;
        let p = &loaded.project;
        let input = CreateProject {
            name: p.name.clone(),
            goal: p.goal.clone(),
            repos: p.repos.clone(),
            agent_config: agent.clone(),
            dispatch_preset: p.dispatch_preset,
            delivery: p.delivery,
            ..Default::default()
        };
        let created = match super::routes::create_and_provision_as(
            state,
            Some(id.clone()),
            input,
            owner.clone(),
            changed_by,
            None,
        )
        .await
        {
            Ok(p) => p,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&bare);
                let _ = std::fs::remove_file(&unsettled);
                return Ok(fail(out, e.message()));
            }
        };
        // A Project without repos is not provisioned on creation, but one
        // that brings a Project repo (a program office) needs its
        // workspace and coordinator.
        if seeded && created.status == ProjectStatus::Ready && created.project_repo_path.is_none() {
            let pid = id.clone();
            db(state, move |s| {
                s.set_project_status(&pid, ProjectStatus::Provisioning, None, None, None)
            })
            .await?;
            super::routes::start_provisioning(state, &id);
        }
    }
    if existing
        .as_ref()
        .is_some_and(|(p, _)| p.status == ProjectStatus::Failed)
    {
        // An earlier import could not set it up; whatever stopped it may be
        // fixed by now.
        let pid = id.clone();
        db(state, move |s| {
            s.set_project_status(&pid, ProjectStatus::Provisioning, None, None, None)
        })
        .await?;
        super::routes::start_provisioning(state, &id);
    }
    let deadline = Instant::now() + wait;
    let project = match ready(state, &id, deadline).await {
        Ok(p) => p,
        Err(why) => return Ok(pending(out, &why)),
    };
    if settle {
        if let Err(e) = settings(state, &project, &loaded.project).await {
            out.detail = Some(format!("settings: {}", e.message()));
        }
        out.dispatch = match rebuild_dispatch(state, &project, &t.dir).await {
            Ok((outcome, check)) => {
                out.checks.extend(check);
                outcome
            }
            Err(e) => {
                out.detail = Some(format!("dispatch.yaml: {e}"));
                ImportOutcome::NotImported
            }
        };
        let _ = std::fs::remove_file(&unsettled);
    }
    // Not in until the issues are: a `pending` answer must not count them.
    out.decisions = ImportCount::default();
    let mut proposals = ImportCount::default();
    for p in &loaded.proposals {
        let (pid, p) = (id.clone(), p.clone());
        if db(state, move |s| s.import_memory_proposal(&pid, &p)).await? {
            proposals.imported += 1;
        } else {
            proposals.present += 1;
        }
    }
    out.memory_proposals = proposals;
    for e in &loaded.book {
        let (pid, e) = (id.clone(), e.clone());
        db(state, move |s| s.import_memory_book_entry(&pid, &e)).await?;
    }
    reindex_library(state, &project).await;
    if loaded.issues().is_some() || loaded.memories().is_some() {
        if let Err(why) = beads_ready(state, &id, deadline).await {
            return Ok(pending(
                out,
                &format!("{why}; import again once Beads is set up"),
            ));
        }
        match beads(state, &id, loaded, again).await {
            Ok((issues, memories)) => {
                out.issues = issues;
                out.memories = memories;
            }
            Err(e) => return Ok(pending(out, &format!("issues and memories: {e}"))),
        }
    }
    // After the issues: each decision gets a bead of its own
    // (`decision_beads`), and making hundreds of those beside `bd import`
    // makes one of the two fail.
    let mut decisions = ImportCount::default();
    for d in &loaded.decisions {
        let (pid, d) = (id.clone(), d.clone());
        let added = if refresh {
            db(state, move |s| s.refresh_decision(&pid, &d)).await?
        } else {
            db(state, move |s| s.import_decision(&pid, &d)).await?
        };
        if added {
            decisions.imported += 1;
        } else {
            decisions.present += 1;
        }
    }
    out.decisions = decisions;
    if t.archived && q.moved {
        super::lifecycle::archive(state, &id).await?;
        if let Err(e) = super::lifecycle::stop_coordinator(state, &id).await {
            tracing::warn!(project = %id, error = %e, "the archived Project's coordinator did not stop");
        }
    } else if again {
        let pid = id.clone();
        db(state, move |s| s.set_project_archived(&pid, false)).await?;
        state
            .beads
            .watch_project(state.store.clone(), state.layout.home.clone(), &id);
    }
    Ok(out)
}

/// Whether importing as `o` may take over a Project owned by `have`:
/// the same person by issuer and subject. An OIDC (or declared) person
/// whose subject equals a Quark Cloud owner's id may not.
fn belongs_to(
    o: &crate::store::ProjectOwner,
    have: &crate::store::ProjectOwner,
    own_issuer: Option<&str>,
) -> bool {
    crate::person::records_match(&have.record(), &o.record(), own_issuer)
}

fn count(n: usize) -> ImportCount {
    ImportCount {
        imported: n,
        present: 0,
    }
}

fn fail(mut out: ImportedTarget, why: &str) -> ImportedTarget {
    out.outcome = ImportOutcome::NotImported;
    out.detail = Some(why.to_string());
    out
}

fn pending(mut out: ImportedTarget, why: &str) -> ImportedTarget {
    out.outcome = ImportOutcome::Pending;
    out.detail = Some(why.to_string());
    out
}

/// Checks the target against this Quark and returns the coordinator's
/// agent: the bundle's when it can run here, otherwise the first agent set
/// up here. Blocks a local-folder repo and a Quark with no agent.
async fn preflight(
    state: &AppState,
    t: &BundleTarget,
    loaded: &Loaded,
    in_place: bool,
    checks: &mut Vec<PreflightCheck>,
) -> Result<Option<AgentConfig>, ApiError> {
    let check = |level, code: &str, message: String| PreflightCheck {
        level,
        code: code.into(),
        target: Some(t.dir.clone()),
        message,
    };
    for r in &loaded.project.repos {
        if !in_place && crate::project_export::local_path(&r.url).is_some() {
            checks.push(check(
                CheckLevel::Block,
                "repo_local",
                format!(
                    "repo {} is a folder on another machine; give it a clone URL",
                    r.url
                ),
            ));
        }
    }
    let wanted = loaded.project.agent_config.clone();
    let available = super::dispatch::defaults_source(state)
        .available(wanted.as_ref().map(|a| a.harness.as_str()))
        .await
        .map_err(internal)?;
    let Some(first) = available.first() else {
        checks.push(check(
            CheckLevel::Block,
            "no_agent",
            "no agent is set up here; connect one, then import again".into(),
        ));
        return Ok(None);
    };
    if let Some(a) = &wanted {
        let usable = available.contains(&a.harness)
            && super::routes::check_coordinator_agent(state, a)
                .await
                .is_ok();
        if usable {
            return Ok(Some(a.clone()));
        }
    }
    checks.push(check(
        CheckLevel::Warn,
        "coordinator_switched",
        format!(
            "the coordinator ran on {}, which is not set up here; it runs on {first}",
            wanted.as_ref().map_or("no agent", |a| a.harness.as_str())
        ),
    ));
    Ok(Some(AgentConfig {
        harness: first.clone(),
        model: None,
        effort: None,
        pool: None,
    }))
}

const DISPATCH_COMMIT: &str = "Rebuild dispatch rules for this Quark's agents";

/// Refills the imported `dispatch.yaml`'s candidates from the agents set
/// up here, the coordinator's first, and commits it when that changed it.
async fn rebuild_dispatch(
    state: &AppState,
    project: &Project,
    dir: &str,
) -> Result<(ImportOutcome, Option<PreflightCheck>), String> {
    let (Some(bare), Some(root)) = (&project.project_repo_path, &project.workspace_path) else {
        return Ok((ImportOutcome::NotImported, None));
    };
    let (bare, checkout) = (
        std::path::PathBuf::from(bare),
        std::path::PathBuf::from(root).join("project"),
    );
    let show = format!("main:{}", crate::crew_dispatch::FILE);
    let Ok(current) = crate::project_repo::git(Some(&bare), &["show", &show]) else {
        return Ok((ImportOutcome::NotImported, None));
    };
    let lead = project.agent_config.as_ref().map(|a| a.harness.as_str());
    let (yaml, dropped) = super::dispatch::defaults_source(state)
        .rebuild(&current, lead)
        .await?;
    let check = (!dropped.is_empty()).then(|| PreflightCheck {
        level: CheckLevel::Warn,
        code: "dispatch_rebuilt".into(),
        target: Some(dir.to_string()),
        message: format!(
            "dispatch rules named agents not set up here ({}); their rules use this Quark's agents",
            dropped.join(", ")
        ),
    });
    if yaml == current {
        return Ok((ImportOutcome::Present, check));
    }
    let _one = crate::project_repo::COMMITTING.lock().await;
    let committed = tokio::task::spawn_blocking(move || {
        crate::project_repo::commit_file::<crate::project_repo::RepoError>(
            &bare,
            &checkout,
            crate::crew_dispatch::FILE,
            |_| Ok(yaml),
            DISPATCH_COMMIT,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    Ok((
        if committed.is_some() {
            ImportOutcome::Imported
        } else {
            ImportOutcome::Present
        },
        check,
    ))
}

/// The settings `POST /v1/projects` does not take: standing approval, merge
/// targets and the Project's icon.
async fn settings(
    state: &AppState,
    project: &Project,
    p: &quark_systems::BundleProject,
) -> Result<(), ApiError> {
    if p.standing_approval {
        super::routes::set_standing_approval(state, project, true).await?;
    }
    let input = UpdateProject {
        standing_approval: p.standing_approval.then_some(true),
        merge_targets: (!p.merge_targets.any_branch.is_empty()).then(|| p.merge_targets.clone()),
        icon: p.icon.clone(),
        icon_color: p.icon_color.clone(),
        ..Default::default()
    };
    let id = project.id.clone();
    db(state, move |s| s.update_project(&id, input)).await?;
    if let Some(text) = p.memory_charter.clone() {
        let id = project.id.clone();
        db(state, move |s| s.set_memory_charter(&id, &text, "import")).await?;
    }
    Ok(())
}

/// Indexes the library the imported Project repo brought.
pub(super) async fn reindex_library(state: &AppState, project: &Project) {
    let Some(bare) = project.project_repo_path.clone() else {
        return;
    };
    let (store, id) = (state.store.clone(), project.id.clone());
    let res = tokio::task::spawn_blocking(move || {
        let found = crate::artifacts::scan(FsPath::new(&bare), &id).map_err(|e| e.to_string())?;
        store
            .reindex_artifacts(&id, &found)
            .map_err(|e| e.to_string())
    })
    .await;
    if let Ok(Err(e)) = res {
        tracing::warn!(project = %project.id, error = %e, "indexing an imported library failed");
    }
}

/// Upserts the target's issues and memories into the Project's Beads
/// database, counting those already there.
async fn beads(
    state: &AppState,
    id: &str,
    loaded: &Loaded,
    replace: bool,
) -> Result<(ImportCount, ImportCount), String> {
    let home = &state.layout.home;
    let before = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    state
        .beads
        .export_jsonl(home, id, before.path())
        .await
        .map_err(|e| e.to_string())?;
    let have = project_import::beads_keys(before.path()).map_err(|e| e.to_string())?;
    let mut counts = Vec::new();
    for file in [loaded.issues(), loaded.memories()] {
        let Some(file) = file else {
            counts.push(ImportCount::default());
            continue;
        };
        let keys = project_import::beads_keys(&file).map_err(|e| e.to_string())?;
        let present = keys.iter().filter(|k| have.contains(*k)).count();
        state
            .beads
            .import_jsonl(home, id, &file, replace)
            .await
            .map_err(|e| e.to_string())?;
        counts.push(ImportCount {
            imported: keys.len() - present,
            present,
        });
    }
    let memories = counts.pop().unwrap_or_default();
    let issues = counts.pop().unwrap_or_default();
    if memories.imported > 0 {
        crate::beads::memories_changed(&state.store, id);
    }
    Ok((issues, memories))
}

/// Waits for the Project to be provisioned.
pub(super) async fn ready(
    state: &AppState,
    id: &str,
    deadline: Instant,
) -> Result<Project, String> {
    loop {
        let sid = id.to_string();
        let p = db(state, move |s| s.get_project(&sid))
            .await
            .map_err(|e| e.message().to_string())?;
        match p.status {
            ProjectStatus::Failed => {
                return Err(format!(
                    "provisioning failed: {}",
                    p.status_detail.unwrap_or_default()
                ))
            }
            ProjectStatus::Ready => return Ok(p),
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err("the Project was not ready in time; import again once it is".into());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Waits for the Project's Beads database to be set up.
pub(super) async fn beads_ready(
    state: &AppState,
    id: &str,
    deadline: Instant,
) -> Result<(), String> {
    loop {
        let b = state.beads.status(&state.layout.home, id).await;
        match b.state {
            BeadsState::Ready => return Ok(()),
            BeadsState::Unavailable | BeadsState::Failed => {
                return Err(format!(
                    "Beads is not available: {}",
                    b.detail.unwrap_or_default()
                ))
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err("its Beads database was not set up in time".into());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::internal(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oidc_or_declared_importer_cannot_take_over_a_cloud_owners_project() {
        let have = crate::store::ProjectOwner::from_github(
            "https://cp.example",
            "usr_1",
            Some("Ada"),
            "1",
            "ada",
        );
        let cloud = crate::store::ProjectOwner::from_github(
            "https://cp.example",
            "usr_1",
            Some("Ada"),
            "1",
            "ada",
        );
        assert!(belongs_to(&cloud, &have, Some("https://cp.example")));
        let oidc = crate::person::Person::from_oidc(
            "https://id.example".into(),
            "usr_1".into(),
            Some("Ada".into()),
            None,
        )
        .unwrap();
        assert!(!belongs_to(
            &crate::store::ProjectOwner::from_person(&oidc),
            &have,
            Some("https://cp.example")
        ));
        let declared = crate::person::Person {
            issuer: "urn:quark:instance:x".into(),
            subject: "usr_1".into(),
            name: Some("Ada".into()),
            email: None,
            proof: crate::person::Proof::Declared,
        };
        assert!(!belongs_to(
            &crate::store::ProjectOwner::from_person(&declared),
            &have,
            Some("https://cp.example")
        ));
    }
}
