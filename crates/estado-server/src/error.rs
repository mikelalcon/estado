//! Typed HTTP API errors for `estado-server`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use estado_core::error::StorageError;
use serde_json::json;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("too many requests: {0}")]
    TooManyRequests(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl ApiError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::NotFound(_) => "not_found",
            Self::BadRequest(_) => "bad_request",
            Self::Conflict(_) => "conflict",
            Self::TooManyRequests(_) => "too_many_requests",
            Self::Internal(_) => "internal_error",
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        match &self {
            Self::Internal(detail) => {
                tracing::error!(
                    error_code = self.code(),
                    status = status.as_u16(),
                    error = %detail,
                    "internal server error"
                );
            }
            Self::Unauthorized(detail) => {
                tracing::debug!(
                    error_code = self.code(),
                    status = status.as_u16(),
                    error = %detail,
                    "unauthorized api error"
                );
            }
            _ => {
                tracing::warn!(
                    error_code = self.code(),
                    status = status.as_u16(),
                    error = %self,
                    "api error"
                );
            }
        }
        let body = json!({
            "error": {
                "code": self.code(),
                "message": self.to_string(),
            }
        });
        (status, Json(body)).into_response()
    }
}

impl From<StorageError> for ApiError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::NotFound(m) => Self::NotFound(m),
            StorageError::AlreadyExists(m) => Self::Conflict(m),
            StorageError::VersionConflict { expected, actual } => Self::Conflict(format!(
                "version conflict: expected {expected}, actual {actual}"
            )),
            StorageError::Validation(m) => Self::BadRequest(m),
            StorageError::UnfinishedChildren(ids) => {
                Self::Conflict(format!("unfinished children: {ids:?}"))
            }
            StorageError::CycleDetected => Self::Conflict("dependency cycle detected".into()),
            StorageError::DependenciesUnmet(ids) => {
                Self::Conflict(format!("unmet dependencies: {ids:?}"))
            }
            StorageError::AlreadyClaimed {
                holder,
                expires_at_ms,
            } => Self::Conflict(format!(
                "task already claimed by {holder} until {expires_at_ms}"
            )),
            StorageError::ConcurrencyLimitReached { active, max } => {
                Self::Conflict(format!("concurrency limit reached ({active}/{max})"))
            }
            StorageError::LeaseMismatch => Self::Conflict("lease mismatch or expired".into()),
            StorageError::ProjectPaused { reason } => {
                Self::Conflict(format!("project is paused: {reason}"))
            }
            StorageError::Backend(m) => Self::Internal(m),
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
