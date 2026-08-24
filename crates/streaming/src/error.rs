//! Error type for the `streaming` crate.

use std::path::PathBuf;

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StreamingError {
    #[error(transparent)]
    Transcode(#[from] transcode::TranscodeError),

    #[error(transparent)]
    Storage(#[from] storage::StorageError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// A `Range` header that couldn't be parsed at all (malformed syntax,
    /// non-UTF8 bytes) — distinct from [`StreamingError::RangeNotSatisfiable`],
    /// which is a well-formed range that doesn't fit the resource.
    #[error("invalid Range header: {0}")]
    InvalidRange(String),

    /// A well-formed `Range` header whose bounds don't fit the resource
    /// (e.g. `start >= total_len`) — maps to `416 Range Not Satisfiable`.
    #[error("requested range not satisfiable for a {total_len}-byte resource")]
    RangeNotSatisfiable { total_len: u64 },

    #[error("playback session {0} not found")]
    SessionNotFound(Uuid),

    /// A requested cache-relative path (e.g. an HLS segment filename off a
    /// URL) resolved outside the cache directory it should be confined to.
    #[error("invalid cache-relative path: {0}")]
    InvalidCachePath(PathBuf),

    #[error("timed out waiting for HLS playlist to appear at {0}")]
    PlaylistTimeout(PathBuf),
}

pub type Result<T, E = StreamingError> = std::result::Result<T, E>;

impl StreamingError {
    fn status_code(&self) -> StatusCode {
        match self {
            StreamingError::RangeNotSatisfiable { .. } => StatusCode::RANGE_NOT_SATISFIABLE,
            StreamingError::InvalidRange(_) | StreamingError::InvalidCachePath(_) => {
                StatusCode::BAD_REQUEST
            }
            StreamingError::SessionNotFound(_) => StatusCode::NOT_FOUND,
            StreamingError::Io(err) if err.kind() == std::io::ErrorKind::NotFound => {
                StatusCode::NOT_FOUND
            }
            StreamingError::PlaylistTimeout(_) => StatusCode::GATEWAY_TIMEOUT,
            StreamingError::Transcode(_) | StreamingError::Storage(_) | StreamingError::Io(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }
}

/// Lets handlers return `Result<_, StreamingError>` directly from an axum
/// handler and get a sensible status code + body back.
impl IntoResponse for StreamingError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        // RFC 7233: a 416 response should carry `Content-Range: bytes */{total_len}`
        // so the client knows the resource's actual size.
        let range_total = match &self {
            StreamingError::RangeNotSatisfiable { total_len } => Some(*total_len),
            _ => None,
        };

        let mut response = (status, self.to_string()).into_response();
        if let Some(total_len) = range_total {
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
        }
        response
    }
}
