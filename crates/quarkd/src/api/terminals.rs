//! Terminal routes: list, input, resize and snapshot for session panes.
//! Output arrives on the event stream as `worker.output`.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::Json;
use base64::Engine as _;
use quark_systems::{CreateShell, ErrorBody, Event, Terminal, TerminalInput, TerminalResize};

use crate::pairing::Access;

use super::{db, ApiError, AppState};
use crate::runtime::DaemonRuntime;
use crate::sessions::{ControlError, SessionError};

impl From<SessionError> for ApiError {
    fn from(e: SessionError) -> Self {
        match e {
            SessionError::NotFound => ApiError::not_found(),
            SessionError::Invalid(m) => ApiError::invalid(m),
            e @ SessionError::StaleInput { .. } => {
                ApiError::new(StatusCode::CONFLICT, "stale_input", e.to_string())
            }
            e @ (SessionError::Unavailable(_) | SessionError::Control(ControlError::Closed)) => {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    e.to_string(),
                )
            }
            SessionError::Store(e) => e.into(),
            e => ApiError::new(StatusCode::BAD_GATEWAY, "session_error", e.to_string()),
        }
    }
}

/// Live terminals of one Project: its coordinator and its workers.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/terminals",
    tag = "terminals",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = Vec<Terminal>),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn list_terminals(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Terminal>>, ApiError> {
    let project = id.clone();
    db(&state, move |s| s.get_project(&project)).await?;
    Ok(Json(state.sessions.list(&id)))
}

/// One terminal. Its id is the task id for a worker and the Project id for
/// a coordinator.
#[utoipa::path(
    get,
    path = "/v1/terminals/{id}",
    tag = "terminals",
    params(("id" = String, Path, description = "Terminal id")),
    responses(
        (status = 200, body = Terminal),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn get_terminal(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Terminal>, ApiError> {
    Ok(Json(state.sessions.get(&id)?))
}

impl From<crate::shells::ShellError> for ApiError {
    fn from(e: crate::shells::ShellError) -> Self {
        use crate::shells::ShellError;
        match e {
            ShellError::NotFound => ApiError::not_found(),
            ShellError::Invalid(m) => ApiError::invalid(m),
            e @ ShellError::Unavailable => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                e.to_string(),
            ),
            ShellError::Backend(e) => {
                ApiError::new(StatusCode::BAD_GATEWAY, "session_error", e.to_string())
            }
        }
    }
}

/// A Project's plain shells for the terminal drawer, oldest first.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/shells",
    tag = "terminals",
    params(("id" = String, Path, description = "Project id")),
    responses(
        (status = 200, body = Vec<Terminal>),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody)
    )
)]
pub async fn list_shells(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Terminal>>, ApiError> {
    let project = id.clone();
    db(&state, move |s| s.get_project(&project)).await?;
    Ok(Json(rt.shells.list(&id).await?))
}

/// Open a login shell for a Project, in `cwd` or the Project's workspace.
///
/// Its output is not recorded: watch it on `GET /v1/shells/{id}/stream`.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/shells",
    tag = "terminals",
    params(("id" = String, Path, description = "Project id")),
    request_body = Option<CreateShell>,
    responses(
        (status = 201, body = Terminal),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody)
    )
)]
pub async fn create_shell(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    input: Option<Json<CreateShell>>,
) -> Result<(StatusCode, Json<Terminal>), ApiError> {
    let req = input.map(|j| j.0).unwrap_or_default();
    let pid = id.clone();
    let project = db(&state, move |s| s.get_project(&pid)).await?;
    let cwd = req
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            project
                .workspace_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(|| ApiError::invalid("no working directory for the shell"))?;
    rt.activity.record_activity();
    let term = rt.shells.create(&id, cwd, req.title).await?;
    Ok((StatusCode::CREATED, Json(term)))
}

/// End a shell.
#[utoipa::path(
    delete,
    path = "/v1/shells/{id}",
    tag = "terminals",
    params(("id" = String, Path, description = "Shell id")),
    responses(
        (status = 204, description = "Closed"),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody)
    )
)]
pub async fn close_shell(
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    rt.shells.close(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A shell's screen and output, live (WebSocket).
///
/// Server frames are JSON `ShellFrame`s: first a `snapshot` that repaints the
/// screen at its size, then `output`, and `exited` when the shell ends.
/// Client frames are JSON too: `{"type":"input","data_b64":…}` types bytes,
/// `{"type":"resize","cols":…,"rows":…}` resizes. Nothing is recorded.
#[utoipa::path(
    get,
    path = "/v1/shells/{id}/stream",
    tag = "terminals",
    params(("id" = String, Path, description = "Shell id")),
    responses(
        (status = 101, description = "Switching to WebSocket; each frame is a ShellFrame",
            body = quark_systems::ShellFrame),
        (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody)
    )
)]
pub async fn stream_shell(
    ws: axum::extract::ws::WebSocketUpgrade,
    access: Option<Extension<Access>>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let (session, size, output) = rt.shells.attach(&id).await?;
    Ok(ws.on_upgrade(move |socket| async move {
        tokio::select! {
            r = run_shell_stream(socket, rt, session, size, output) => if let Err(e) = r {
                tracing::debug!(error = %e, "shell stream closed");
            },
            () = Access::ended(access.map(|Extension(a)| a)) => {}
        }
    }))
}

async fn run_shell_stream(
    mut socket: axum::extract::ws::WebSocket,
    rt: Arc<DaemonRuntime>,
    session: quark_core::session::SessionId,
    size: quark_core::session::TermSize,
    mut output: Box<dyn quark_core::session::OutputStream>,
) -> anyhow::Result<()> {
    use axum::extract::ws::Message;
    use quark_core::session::{Output, TermSize};
    use quark_systems::{ShellFrame, ShellInput};
    let b64 = base64::engine::general_purpose::STANDARD;
    let send = |frame: ShellFrame| -> anyhow::Result<Message> {
        Ok(Message::Text(serde_json::to_string(&frame)?.into()))
    };
    let mut first = true;
    loop {
        tokio::select! {
            out = output.next() => match out {
                Some(Output::Bytes { data }) => {
                    let data_b64 = b64.encode(&data);
                    let frame = if std::mem::take(&mut first) {
                        ShellFrame::Snapshot { data_b64, cols: size.cols, rows: size.rows }
                    } else {
                        ShellFrame::Output { data_b64 }
                    };
                    socket.send(send(frame)?).await?;
                }
                Some(Output::Exited { code }) => {
                    socket.send(send(ShellFrame::Exited { code })?).await?;
                    return Ok(());
                }
                None => return Ok(()),
            },
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return Ok(()),
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<ShellInput>(&text) {
                    Ok(ShellInput::Input { data_b64 }) => {
                        let bytes = b64.decode(data_b64.as_bytes())?;
                        rt.activity.record_activity();
                        rt.shells.input(&session, &bytes).await?;
                    }
                    Ok(ShellInput::Resize { cols, rows }) => {
                        if cols > 0 && rows > 0 {
                            rt.shells.resize(&session, TermSize { cols, rows }).await?;
                        }
                    }
                    Err(e) => tracing::debug!(error = %e, "ignoring a shell frame"),
                },
                Some(Ok(_)) => {}
            },
        }
    }
}

/// Type raw bytes into a terminal.
///
/// Requests for one terminal are applied in the order they arrive, and HTTP
/// requests can overtake each other, so keep one request in flight per
/// terminal and coalesce keys typed meanwhile, or send `seq`.
#[utoipa::path(
    post,
    path = "/v1/terminals/{id}/input",
    tag = "terminals",
    params(("id" = String, Path, description = "Terminal id")),
    request_body = TerminalInput,
    responses(
        (status = 204, description = "Typed"),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody, description = "`seq` is not after the last applied one"),
        (status = 503, body = ErrorBody)
    )
)]
pub async fn input(
    State(state): State<AppState>,
    Extension(rt): Extension<Arc<DaemonRuntime>>,
    Path(id): Path<String>,
    Json(input): Json<TerminalInput>,
) -> Result<StatusCode, ApiError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(input.data_b64.as_bytes())
        .map_err(|e| ApiError::invalid(format!("data_b64 is not base64: {e}")))?;
    rt.activity.record_activity();
    state.sessions.input(&id, &bytes, input.seq).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Resize a terminal. The last size set wins for every viewer.
#[utoipa::path(
    post,
    path = "/v1/terminals/{id}/resize",
    tag = "terminals",
    params(("id" = String, Path, description = "Terminal id")),
    request_body = TerminalResize,
    responses(
        (status = 200, body = Terminal),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn resize(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(size): Json<TerminalResize>,
) -> Result<Json<Terminal>, ApiError> {
    Ok(Json(
        state.sessions.resize(&id, size.cols, size.rows).await?,
    ))
}

/// Snapshot a terminal's screen.
///
/// Appends a `worker.output` snapshot event and returns it. To open a
/// terminal, subscribe to the event stream, call this, apply the returned
/// snapshot, then apply the terminal's events with a greater `seq`.
#[utoipa::path(
    post,
    path = "/v1/terminals/{id}/snapshot",
    tag = "terminals",
    params(("id" = String, Path, description = "Terminal id")),
    responses(
        (status = 200, body = Event),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn snapshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Event>, ApiError> {
    Ok(Json(state.sessions.snapshot(&id).await?))
}

/// This module's endpoints, plus schemas the generator does not reach from
/// them (event payloads), merged into the served document by
/// [`super::ApiDoc`].
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        list_terminals,
        get_terminal,
        list_shells,
        create_shell,
        close_shell,
        stream_shell,
        input,
        resize,
        snapshot
    ),
    components(schemas(
        quark_systems::TerminalRole,
        quark_systems::TerminalChunkKind,
        quark_systems::TerminalOutput,
        quark_systems::CreateShell,
        quark_systems::ShellFrame,
        quark_systems::ShellInput,
    ))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/projects/{id}/terminals", get(list_terminals))
        .route("/v1/terminals/{id}", get(get_terminal))
        .route("/v1/terminals/{id}/input", post(input))
        .route("/v1/terminals/{id}/resize", post(resize))
        .route("/v1/terminals/{id}/snapshot", post(snapshot))
}

/// Plain shells are served by local and hosted workspace daemons, not cores.
pub(super) fn shell_router() -> axum::Router<AppState> {
    use axum::routing::{delete, get};
    axum::Router::new()
        .route(
            "/v1/projects/{id}/shells",
            get(list_shells).post(create_shell),
        )
        .route("/v1/shells/{id}", delete(close_shell))
        .route("/v1/shells/{id}/stream", get(stream_shell))
}
