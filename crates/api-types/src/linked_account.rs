//! `linked_accounts` — OAuth account linking (YouTube/Twitch).
//!
//! IMPORTANT: `access_token_enc` / `refresh_token_enc` from the `storage`
//! table are deliberately NOT represented anywhere in this DTO. Tokens are
//! encrypted at rest and are server-internal only; the frontend never sees
//! a raw or even an encrypted token blob.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::LinkedAccountService;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkedAccount {
    pub user_id: Uuid,
    pub service: LinkedAccountService,
    pub external_account_id: String,
    pub display_name: String,
    pub scopes: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub linked_at: OffsetDateTime,
    /// Whether the stored token is still valid, without revealing anything
    /// about the token itself.
    pub token_valid: bool,
}

/// `GET /linked-accounts/{service}/authorize` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthAuthorizeResponse {
    pub authorize_url: String,
}

/// `GET /linked-accounts/{service}/callback` query params.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthCallbackParams {
    pub code: String,
    pub state: String,
}

/// A single search result surfaced by `StreamingAccountService::search`
/// (`/youtube/search`, `/twitch/search`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamingSearchResult {
    pub service: LinkedAccountService,
    pub external_id: String,
    pub title: String,
    pub channel_name: Option<String>,
    pub thumbnail_url: Option<String>,
    /// Opaque player-embed identifier for the client-side IFrame/embed player.
    pub embed_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamingSearchRequest {
    pub query: String,
}
