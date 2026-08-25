//! Common `ApiError` — every route handler in this crate returns
//! `Result<T, ApiError>`, converted from whichever crate-local error type
//! the call underneath raised. Serializes as `api_types::ApiError` JSON.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

#[derive(Debug)]
pub enum ApiError {
    NotFound(String),
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    Conflict(String),
    /// The request body was larger than the endpoint accepts. Distinct from
    /// `BadRequest` because a client that uploads an oversized save state
    /// can do something about it (write a smaller one, or stop retrying) and
    /// needs to be able to tell that case apart from a malformed request.
    PayloadTooLarge(String),
    Internal(String),
}

impl ApiError {
    fn status_and_kind(&self) -> (StatusCode, &'static str) {
        match self {
            ApiError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            ApiError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            ApiError::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "unauthorized"),
            ApiError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            ApiError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            ApiError::PayloadTooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
            ApiError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
        }
    }

    fn message(&self) -> &str {
        match self {
            ApiError::NotFound(m)
            | ApiError::BadRequest(m)
            | ApiError::Unauthorized(m)
            | ApiError::Forbidden(m)
            | ApiError::Conflict(m)
            | ApiError::PayloadTooLarge(m)
            | ApiError::Internal(m) => m,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, kind) = self.status_and_kind();
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            tracing::error!(error = %self, "internal error");
        }
        let body = api_types::ApiError {
            error: kind.to_string(),
            message: self.message().to_string(),
        };
        (status, Json(body)).into_response()
    }
}

impl From<storage::StorageError> for ApiError {
    fn from(err: storage::StorageError) -> Self {
        match err {
            storage::StorageError::NotFound(m) => ApiError::NotFound(m),
            storage::StorageError::InvalidInput(m) => ApiError::BadRequest(m),
            storage::StorageError::Db(e) => ApiError::Internal(e.to_string()),
        }
    }
}

impl From<metadata::MetadataError> for ApiError {
    fn from(err: metadata::MetadataError) -> Self {
        match err {
            metadata::MetadataError::MissingApiKey { .. } => ApiError::BadRequest(err.to_string()),
            metadata::MetadataError::NotImplemented(_) => ApiError::BadRequest(err.to_string()),
            metadata::MetadataError::UnsupportedItemType => ApiError::BadRequest(err.to_string()),
            metadata::MetadataError::NotFound { .. } => ApiError::NotFound(err.to_string()),
            metadata::MetadataError::Storage(e) => e.into(),
            other => ApiError::Internal(other.to_string()),
        }
    }
}

impl From<subtitles::SubtitlesError> for ApiError {
    fn from(err: subtitles::SubtitlesError) -> Self {
        match &err {
            subtitles::SubtitlesError::MissingApiKey { .. } => ApiError::BadRequest(err.to_string()),
            subtitles::SubtitlesError::UnknownProvider(_) => ApiError::BadRequest(err.to_string()),
            subtitles::SubtitlesError::ProviderMismatch { .. } => ApiError::BadRequest(err.to_string()),
            _ => ApiError::Internal(err.to_string()),
        }
    }
}

impl From<transcode::TranscodeError> for ApiError {
    fn from(err: transcode::TranscodeError) -> Self {
        ApiError::Internal(err.to_string())
    }
}

impl From<streaming::StreamingError> for ApiError {
    fn from(err: streaming::StreamingError) -> Self {
        match err {
            streaming::StreamingError::SessionNotFound(id) => {
                ApiError::NotFound(format!("playback session {id}"))
            }
            streaming::StreamingError::InvalidRange(m) => ApiError::BadRequest(m),
            other => ApiError::Internal(other.to_string()),
        }
    }
}

impl From<media_scanner::ScannerError> for ApiError {
    fn from(err: media_scanner::ScannerError) -> Self {
        match err {
            media_scanner::ScannerError::LibraryNotFound(id) => {
                ApiError::NotFound(format!("library {id}"))
            }
            media_scanner::ScannerError::Storage(e) => e.into(),
            other => ApiError::Internal(other.to_string()),
        }
    }
}

impl From<media_analysis::MediaAnalysisError> for ApiError {
    fn from(err: media_analysis::MediaAnalysisError) -> Self {
        match err {
            media_analysis::MediaAnalysisError::Storage(e) => e.into(),
            other => ApiError::Internal(other.to_string()),
        }
    }
}

impl From<linked_accounts::LinkedAccountsError> for ApiError {
    fn from(err: linked_accounts::LinkedAccountsError) -> Self {
        match &err {
            linked_accounts::LinkedAccountsError::NotLinked { .. } => {
                ApiError::NotFound(err.to_string())
            }
            linked_accounts::LinkedAccountsError::MissingEncryptionKey
            | linked_accounts::LinkedAccountsError::OAuthConfig(_) => {
                ApiError::BadRequest(err.to_string())
            }
            linked_accounts::LinkedAccountsError::Storage(e) => e.clone_into_api_error(),
            _ => ApiError::Internal(err.to_string()),
        }
    }
}

// Small helper so the `Storage` variant above can reuse the same mapping
// logic as `From<storage::StorageError>` without moving out of a `&`.
trait StorageErrorExt {
    fn clone_into_api_error(&self) -> ApiError;
}

impl StorageErrorExt for storage::StorageError {
    fn clone_into_api_error(&self) -> ApiError {
        match self {
            storage::StorageError::NotFound(m) => ApiError::NotFound(m.clone()),
            storage::StorageError::InvalidInput(m) => ApiError::BadRequest(m.clone()),
            storage::StorageError::Db(e) => ApiError::Internal(e.to_string()),
        }
    }
}

impl From<jsonwebtoken::errors::Error> for ApiError {
    fn from(err: jsonwebtoken::errors::Error) -> Self {
        ApiError::Unauthorized(format!("invalid token: {err}"))
    }
}

impl From<argon2::password_hash::Error> for ApiError {
    fn from(err: argon2::password_hash::Error) -> Self {
        ApiError::Internal(format!("password hashing error: {err}"))
    }
}
