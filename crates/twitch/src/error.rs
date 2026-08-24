//! `twitch`'s own error type. Everything below the `StreamingAccountService`
//! boundary (Helix requests, response parsing, missing config) uses this;
//! `service::TwitchService`'s trait-method impls convert it into
//! `linked_accounts::LinkedAccountsError` at the boundary since the trait's
//! `Result` alias is fixed to that type (see `linked_accounts::service`).

use thiserror::Error;

#[derive(Debug, Error)]
pub enum TwitchError {
    #[error("TWITCH_CLIENT_ID / TWITCH_CLIENT_SECRET / TWITCH_REDIRECT_URL must all be set")]
    MissingConfig,

    #[error(transparent)]
    LinkedAccounts(#[from] linked_accounts::LinkedAccountsError),

    #[error("Twitch account is not linked for this user")]
    NotLinked,

    #[error("Helix request to {endpoint} failed: {source}")]
    Request {
        endpoint: &'static str,
        #[source]
        source: reqwest::Error,
    },

    #[error("Helix {endpoint} returned {status}: {body}")]
    ApiStatus {
        endpoint: &'static str,
        status: u16,
        body: String,
    },

    #[error("failed to parse Helix {endpoint} response: {source}")]
    Deserialize {
        endpoint: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

pub type Result<T> = std::result::Result<T, TwitchError>;

/// Every `StreamingAccountService` method on `TwitchService` returns this
/// (the trait signature fixes it, defined in `linked_accounts::service`) —
/// `TwitchError` collapses into it at the trait boundary rather than
/// threading two error types through call sites.
impl From<TwitchError> for linked_accounts::LinkedAccountsError {
    fn from(err: TwitchError) -> Self {
        match err {
            TwitchError::LinkedAccounts(inner) => inner,
            other => linked_accounts::LinkedAccountsError::ApiRequest(other.to_string()),
        }
    }
}
