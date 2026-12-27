//! Side chats (`crate::side_chats`): start one, ask it, rename or archive
//! it, and hand back to the coordinator through briefs. Each change
//! arrives as a `side_chat.updated` event too.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use quark_systems::{
    AttachedBrief, BriefIntent, BriefState, ErrorBody, NewBrief, NewSideChat, SendBrief, SideChat,
    SideChatAnchor, SideChatAsk, SideChatBrief, SideChatDetail, SideChatMessage, SideChatRole,
    SideChatSource, SideChatState, SideChatSuggestion, UpdateSideChat,
};
use serde::Deserialize;
use std::sync::Arc;
use utoipa::IntoParams;

use super::{db, ApiError, AppState};
use crate::side_chats::{SideChatError, SideChats};

impl From<SideChatError> for ApiError {
    fn from(e: SideChatError) -> Self {
        match e {
            SideChatError::Invalid(m) => ApiError::invalid(m),
            SideChatError::NotFound => ApiError::not_found(),
            SideChatError::Busy(m) => ApiError::new(StatusCode::CONFLICT, "busy", m),
            SideChatError::Unavailable(m) => {
                ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "no_harness", m)
            }
            SideChatError::Failed(m) => ApiError::new(StatusCode::BAD_GATEWAY, "failed", m),
            SideChatError::Store(s) => s.into(),
        }
    }
}

pub(super) fn chats(state: &AppState) -> Result<Arc<SideChats>, ApiError> {
    state.side_chats.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "side_chats_off",
            "this daemon runs no side chats",
        )
    })
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// `true` lists archived side chats instead.
    #[serde(default)]
    pub archived: bool,
}

/// A Project's side chats, most recently active first.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/side-chats",
    tag = "side-chats",
    params(("id" = String, Path, description = "Project id"), ListQuery),
    responses((status = 200, body = Vec<SideChat>), (status = 404, body = ErrorBody))
)]
pub async fn list(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<SideChat>>, ApiError> {
    Ok(Json(
        db(&state, move |s| {
            s.get_project(&id)?;
            s.side_chats(&id, q.archived)
        })
        .await?,
    ))
}

/// Start a side chat, about an object or about nothing in particular. With
/// `text`, it starts answering at once; the answer arrives as
/// `side_chat.updated`.
#[utoipa::path(
    post,
    path = "/v1/projects/{id}/side-chats",
    tag = "side-chats",
    params(("id" = String, Path, description = "Project id")),
    request_body = NewSideChat,
    responses(
        (status = 201, body = SideChat),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<NewSideChat>,
) -> Result<(StatusCode, Json<SideChat>), ApiError> {
    let c = chats(&state)?
        .create(
            &id,
            input.text.as_deref(),
            input.anchor,
            input.title.as_deref(),
            input.model.as_deref(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(c)))
}

/// A side chat with its messages and briefs, oldest first.
#[utoipa::path(
    get,
    path = "/v1/side-chats/{id}",
    tag = "side-chats",
    params(("id" = String, Path, description = "Side chat id")),
    responses((status = 200, body = SideChatDetail), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SideChatDetail>, ApiError> {
    Ok(Json(chats(&state)?.detail(&id).await?))
}

/// Rename or archive a side chat.
#[utoipa::path(
    patch,
    path = "/v1/side-chats/{id}",
    tag = "side-chats",
    params(("id" = String, Path, description = "Side chat id")),
    request_body = UpdateSideChat,
    responses(
        (status = 200, body = SideChat),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<UpdateSideChat>,
) -> Result<Json<SideChat>, ApiError> {
    let title = input.title.map(|t| t.trim().to_string());
    if title.as_deref() == Some("") {
        return Err(ApiError::invalid("the title is empty"));
    }
    Ok(Json(
        db(&state, move |s| {
            s.update_side_chat(&id, title.as_deref(), input.archived)
        })
        .await?,
    ))
}

/// Ask the side chat something. It answers in the background: 202 with the
/// chat busy, then `side_chat.updated` with the answer. 409 while it is
/// still answering.
#[utoipa::path(
    post,
    path = "/v1/side-chats/{id}/messages",
    tag = "side-chats",
    params(
        ("id" = String, Path, description = "Side chat id"),
        ("Idempotency-Key" = Option<String>, Header, description = "Any text made up for this message. Sent again with the same key, it is not repeated: the first answer comes back")
    ),
    request_body = SideChatAsk,
    responses(
        (status = 202, body = SideChat),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, description = "Still answering", body = ErrorBody)
    )
)]
pub async fn ask(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<SideChatAsk>,
) -> Result<(StatusCode, Json<SideChat>), ApiError> {
    let c = chats(&state)?.ask(&id, &input.text).await?;
    Ok((StatusCode::ACCEPTED, Json(c)))
}

/// Have the side chat draft a brief for the coordinator from the
/// conversation: an update with only what changed when one was sent
/// already. With `ask`, the draft is written as given instead (from a
/// suggestion). The person edits it, then sends it with `:send`.
#[utoipa::path(
    post,
    path = "/v1/side-chats/{id}/briefs",
    tag = "side-chats",
    params(("id" = String, Path, description = "Side chat id")),
    request_body(content = NewBrief, description = "Optional", content_type = "application/json"),
    responses(
        (status = 201, body = SideChatBrief),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 502, description = "The side chat could not draft it", body = ErrorBody)
    )
)]
pub async fn draft(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<SideChatBrief>), ApiError> {
    let input: NewBrief = if body.iter().all(u8::is_ascii_whitespace) {
        NewBrief::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::invalid(format!("invalid brief body: {e}")))?
    };
    let chats = chats(&state)?;
    let b = match input
        .ask
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        Some(ask) => {
            chats
                .write_brief(&id, input.intent.unwrap_or(BriefIntent::Do), ask)
                .await?
        }
        None => chats.draft_brief(&id).await?,
    };
    Ok((StatusCode::CREATED, Json(b)))
}

/// Send a drafted brief as edited (`POST …/briefs/{brief}:send`), or
/// withdraw a draft or a brief still queued (`:withdraw`).
#[utoipa::path(
    post,
    path = "/v1/side-chats/{id}/briefs/{brief}",
    tag = "side-chats",
    params(
        ("id" = String, Path, description = "Side chat id"),
        ("brief" = String, Path, description = "`<brief id>:send` with a SendBrief body, or `:withdraw`")
    ),
    request_body(content = SendBrief, description = "SendBrief for :send, none for :withdraw", content_type = "application/json"),
    responses(
        (status = 200, body = SideChatBrief),
        (status = 400, body = ErrorBody),
        (status = 404, body = ErrorBody)
    )
)]
pub async fn brief_action(
    State(state): State<AppState>,
    Path((id, target)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<SideChatBrief>, ApiError> {
    let Some((bid, action)) = target.rsplit_once(':') else {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "use POST …/briefs/{brief}:send or :withdraw",
        ));
    };
    let chats = chats(&state)?;
    let b = match action {
        "send" => {
            let input: SendBrief = serde_json::from_slice(&body)
                .map_err(|e| ApiError::invalid(format!("invalid send body: {e}")))?;
            chats.send_brief(&id, bid, input).await?
        }
        "withdraw" => chats.withdraw_brief(&id, bid).await?,
        _ => return Err(ApiError::not_found()),
    };
    Ok(Json(b))
}

/// The answer a side chat is writing now, as Server-Sent Events: each
/// `data` frame is `{"text": "<the answer so far>"}`, and a `done` event
/// ends the stream when the turn ends (at once when none is running). The
/// finished answer then arrives as `side_chat.updated`.
#[utoipa::path(
    get,
    path = "/v1/side-chats/{id}/live",
    tag = "side-chats",
    params(("id" = String, Path, description = "Side chat id")),
    responses((status = 200, description = "text/event-stream of the answer so far"))
)]
pub async fn live(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<
    axum::response::sse::Sse<
        impl futures_util::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
    >,
    ApiError,
> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    let chats = chats(&state)?;
    let cid = id.clone();
    db(&state, move |s| s.side_chat(&cid)).await?;
    let rx = chats.live(&id);
    let idle = rx.is_none();
    let stream = futures_util::stream::unfold((rx, true), |(rx, first)| async move {
        let mut rx = rx?;
        if !first && rx.changed().await.is_err() {
            return Some((Ok(Event::default().event("done").data("{}")), (None, false)));
        }
        let text = rx.borrow_and_update().clone();
        // At most about ten frames a second; the latest text wins.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let data = serde_json::json!({ "text": text }).to_string();
        Some((Ok(Event::default().data(data)), (Some(rx), false)))
    });
    let done =
        futures_util::stream::iter(idle.then(|| Ok(Event::default().event("done").data("{}"))));
    Ok(Sse::new(futures_util::StreamExt::chain(done, stream)).keep_alive(KeepAlive::default()))
}

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(list, create, get, update, ask, draft, brief_action, live),
    components(schemas(
        SideChat,
        SideChatAnchor,
        SideChatState,
        SideChatDetail,
        SideChatMessage,
        SideChatRole,
        SideChatSource,
        SideChatSuggestion,
        SideChatBrief,
        BriefIntent,
        BriefState,
        NewSideChat,
        NewBrief,
        SideChatAsk,
        UpdateSideChat,
        SendBrief,
        AttachedBrief
    ))
)]
pub(super) struct Api;

/// This module's routes, merged into the `/v1` router.
pub(super) fn router() -> axum::Router<AppState> {
    use axum::routing::{get as get_route, post};
    axum::Router::new()
        .route("/v1/projects/{id}/side-chats", get_route(list).post(create))
        .route("/v1/side-chats/{id}", get_route(get).patch(update))
        .route("/v1/side-chats/{id}/messages", post(ask))
        .route("/v1/side-chats/{id}/live", get_route(live))
        .route("/v1/side-chats/{id}/briefs", post(draft))
        .route("/v1/side-chats/{id}/briefs/{brief}", post(brief_action))
}
