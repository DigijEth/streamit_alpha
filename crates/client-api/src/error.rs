//! Error type returned by every `ApiClient` method.

use std::fmt;

/// Everything that can go wrong making a call against the StreamIt API from
/// the browser.
#[derive(Debug, Clone)]
pub enum ApiError {
    /// The request never got a valid HTTP response back: network failure,
    /// CORS rejection, aborted fetch, or the request/response body failed
    /// to (de)serialize as JSON.
    Transport(String),
    /// The server responded with a non-2xx status. `message` is the
    /// server's `api_types::ApiError.message` when the body parsed as one
    /// (the shape every StreamIt handler's error path returns), otherwise
    /// the raw response body text.
    Status { status: u16, message: String },
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Transport(msg) => write!(f, "request failed: {msg}"),
            ApiError::Status { status, message } => write!(f, "HTTP {status}: {message}"),
        }
    }
}

impl std::error::Error for ApiError {}

// Transport-error conversions, one per target's HTTP backend (see
// `client.rs`'s module doc comment on the web/desktop transport split).

#[cfg(target_arch = "wasm32")]
impl From<gloo_net::Error> for ApiError {
    fn from(err: gloo_net::Error) -> Self {
        ApiError::Transport(err.to_string())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl From<reqwest::Error> for ApiError {
    fn from(err: reqwest::Error) -> Self {
        ApiError::Transport(err.to_string())
    }
}

/// Convenience alias used throughout this crate's method signatures.
pub type ApiResult<T> = Result<T, ApiError>;
