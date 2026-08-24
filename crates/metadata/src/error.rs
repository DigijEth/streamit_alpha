//! Crate-local error type. Providers never panic on a missing API key —
//! they return [`MetadataError::MissingApiKey`] so the caller (registry /
//! server) can surface a clear "provider not configured" message instead.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum MetadataError {
    /// The provider needs an API key that isn't set in the environment.
    /// Not a panic path — providers are constructed successfully even
    /// without a key; this only fires when `search`/`fetch` is actually
    /// called.
    #[error("{provider} is not configured: set the {env_var} environment variable")]
    MissingApiKey {
        provider: &'static str,
        env_var: &'static str,
    },

    #[error("{provider} request failed: {source}")]
    Http {
        provider: &'static str,
        #[source]
        source: reqwest::Error,
    },

    #[error("{provider} returned an error response ({status}): {message}")]
    Api {
        provider: &'static str,
        status: u16,
        message: String,
    },

    #[error("{provider} did not return a result for {external_id}")]
    NotFound {
        provider: &'static str,
        external_id: String,
    },

    /// Raised by capabilities a provider hasn't implemented yet (e.g. the
    /// TVDB stub) rather than guessing at an API shape.
    #[error("{0} is not implemented yet")]
    NotImplemented(&'static str),

    #[error("unsupported item type for this provider")]
    UnsupportedItemType,

    #[error(transparent)]
    Storage(#[from] storage::StorageError),
}

pub type Result<T> = std::result::Result<T, MetadataError>;
