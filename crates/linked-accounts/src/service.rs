//! `StreamingAccountService` — the YouTube/Twitch account-linking trait,
//! defined exactly as in PHASE1_DESIGN.md's "YouTube & Twitch integration".
//! Deliberately its own trait rather than reusing `MetadataProvider`/
//! `SubtitleProvider`: these are user-authenticated linked accounts, not
//! app-level API-key providers. `youtube` and `twitch` each provide one
//! implementation, built on this crate's [`crate::oauth::OAuthClient`] for
//! the OAuth2 mechanics and [`crate::repository`] for token persistence.

use async_trait::async_trait;
use time::OffsetDateTime;

use api_types::linked_account::{LinkedAccount, StreamingSearchResult};

use crate::error::Result;

/// Tokens returned by an OAuth2 exchange or refresh. Deliberately not part
/// of `api-types` — server-internal only, never serialized to the frontend,
/// same reasoning as the note atop `api_types::linked_account`. `Debug` is
/// hand-written so a stray `{:?}` in logs can't leak a raw token.
#[derive(Clone)]
pub struct LinkedAccountTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: Option<OffsetDateTime>,
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for LinkedAccountTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkedAccountTokens")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("scopes", &self.scopes)
            .finish()
    }
}

/// One implementation per linked service (`youtube`, `twitch`). OAuth tokens
/// live in `linked_accounts`, encrypted at rest, refreshed server-side via
/// `refresh()` — the frontend calls our API, never talks to YouTube/Twitch
/// directly or sees a raw token.
#[async_trait]
pub trait StreamingAccountService: Send + Sync {
    /// `"youtube"` | `"twitch"`.
    fn service(&self) -> &'static str;

    /// Builds the URL the frontend redirects the user to; `state` is the
    /// caller-supplied CSRF token, verified again on the callback.
    fn oauth_authorize_url(&self, state: &str) -> String;

    /// `GET /linked-accounts/{service}/callback` — exchanges the
    /// authorization code for tokens.
    async fn oauth_exchange(&self, code: &str) -> Result<LinkedAccountTokens>;

    /// Exchanges a stored refresh token for a fresh access token, called
    /// server-side whenever `token_expires_at` has passed.
    async fn refresh(&self, refresh_token: &str) -> Result<LinkedAccountTokens>;

    /// `/youtube/search` | `/twitch/search` — proxy search, keeps API
    /// credentials server-side.
    async fn search(
        &self,
        account: &LinkedAccount,
        query: &str,
    ) -> Result<Vec<StreamingSearchResult>>;
}
