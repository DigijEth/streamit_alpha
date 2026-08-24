use thiserror::Error;

#[derive(Debug, Error)]
pub enum SubtitlesError {
    /// `OPENSUBTITLES_API_KEY` (or equivalent) wasn't set in the
    /// environment. Providers must report this as an error at call time
    /// rather than panicking at construction — the server should be able to
    /// start with subtitle providers unconfigured and surface this per
    /// request instead.
    #[error("{provider}: missing API key (expected {env_var} in the environment)")]
    MissingApiKey {
        provider: &'static str,
        env_var: &'static str,
    },

    #[error("{provider}: request failed: {source}")]
    Request {
        provider: &'static str,
        #[source]
        source: reqwest::Error,
    },

    #[error("{provider}: API returned {status}: {body}")]
    ApiStatus {
        provider: &'static str,
        status: reqwest::StatusCode,
        body: String,
    },

    #[error("{provider}: couldn't parse API response: {source}")]
    Decode {
        provider: &'static str,
        #[source]
        source: serde_json::Error,
    },

    #[error("{provider}: {message}")]
    Provider {
        provider: &'static str,
        message: String,
    },

    #[error("failed writing subtitle file to {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("no subtitle provider registered for key {0:?}")]
    UnknownProvider(String),

    #[error(
        "candidate is from provider {actual:?}, not {expected:?} — pass it to that provider's download() instead"
    )]
    ProviderMismatch {
        expected: &'static str,
        actual: String,
    },
}

pub type Result<T> = std::result::Result<T, SubtitlesError>;
