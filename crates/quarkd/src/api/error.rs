use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use quark_systems::{ErrorBody, ErrorDetail};

use crate::accounts::AccountError;
use crate::engine::EngineError;
use crate::store::StoreError;

/// Longest engine failure detail returned to a client, in bytes.
const ENGINE_DETAIL_MAX: usize = 2048;

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "resource not found")
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }

    /// The machine-readable error code.
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The human-readable message.
    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", message)
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound => ApiError::not_found(),
            StoreError::Invalid(m) => ApiError::invalid(m),
            StoreError::Conflict(m) => ApiError::new(StatusCode::CONFLICT, "conflict", m),
            other => {
                tracing::error!(error = %other, "store error");
                ApiError::internal("internal store error")
            }
        }
    }
}

impl From<crate::project_repo::RepoError> for ApiError {
    fn from(e: crate::project_repo::RepoError) -> Self {
        use crate::project_repo::RepoError;
        match e {
            RepoError::Uncommitted(_) => {
                ApiError::new(StatusCode::CONFLICT, "uncommitted_changes", e.to_string())
            }
            other => {
                tracing::warn!(error = %other, "committing to a Project repo failed");
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "project_repo_failed",
                    other.to_string(),
                )
            }
        }
    }
}

impl From<AccountError> for ApiError {
    fn from(e: AccountError) -> Self {
        match e {
            AccountError::Invalid(m) => ApiError::invalid(m),
            AccountError::NotFound => ApiError::not_found(),
            AccountError::Conflict(m) => ApiError::new(StatusCode::CONFLICT, "conflict", m),
            AccountError::Store(e) => e.into(),
        }
    }
}

impl From<crate::failover::FailoverError> for ApiError {
    fn from(e: crate::failover::FailoverError) -> Self {
        use crate::failover::FailoverError;
        match e {
            FailoverError::Store(e) => e.into(),
            FailoverError::Account(e) => e.into(),
            FailoverError::Engine(e) => e.into(),
        }
    }
}

impl From<crate::review_loop::AnswerError> for ApiError {
    fn from(e: crate::review_loop::AnswerError) -> Self {
        use crate::review_loop::AnswerError;
        match e {
            AnswerError::Store(e) => e.into(),
            AnswerError::Engine(e) => e.into(),
            AnswerError::Stale(m) => ApiError::new(StatusCode::CONFLICT, "stale_answer", m),
        }
    }
}

impl From<EngineError> for ApiError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::Invalid(m) => ApiError::invalid(m),
            EngineError::TaskNotFound(_) => ApiError::not_found(),
            EngineError::Queued(m) => ApiError::new(StatusCode::CONFLICT, "queued", m),
            EngineError::WorkspaceNotFound(_) => ApiError::new(
                StatusCode::CONFLICT,
                "workspace_missing",
                "the Project's workspace is not on this machine",
            ),
            EngineError::Unreachable(m) => {
                ApiError::new(StatusCode::CONFLICT, "host_unreachable", m)
            }
            other => {
                let message = other.to_string();
                tracing::warn!(error = %message, "engine call failed");
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "engine_failed",
                    tail(&message, ENGINE_DETAIL_MAX),
                )
            }
        }
    }
}

/// The last `max` bytes of `s`, on a character boundary.
fn tail(s: &str, max: usize) -> String {
    let s = s.trim_end();
    let mut start = s.len().saturating_sub(max);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    s[start..].to_string()
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            error: ErrorDetail {
                code: self.code.to_string(),
                message: self.message,
            },
        };
        (self.status, Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_task_is_a_conflict_not_a_missing_one() {
        let e: ApiError = EngineError::Queued("waiting in the queue".into()).into();
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(e.code(), "queued");
    }
}
