//! Twitch developer-console credentials + redirect URL, supplied by server
//! config/env (mirrors the `OAuthConfig` construction note in
//! `linked_accounts::oauth`).

use crate::error::{Result, TwitchError};

/// `user:read:follows` is the only scope Phase 1 needs — required by Helix
/// "Get Followed Channels" (`get_followed_channels`). Search, streams, and
/// schedule are all public/app-scoped endpoints.
pub const SCOPES: &[&str] = &["user:read:follows"];

#[derive(Clone)]
pub struct TwitchConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: String,
}

impl TwitchConfig {
    /// Reads `TWITCH_CLIENT_ID`, `TWITCH_CLIENT_SECRET`, `TWITCH_REDIRECT_URL`
    /// from the environment. Returns a clear error — never panics — if any
    /// are missing, matching `linked_accounts::EncryptionKey::from_env`'s
    /// pattern.
    pub fn from_env() -> Result<Self> {
        let client_id =
            std::env::var("TWITCH_CLIENT_ID").map_err(|_| TwitchError::MissingConfig)?;
        let client_secret =
            std::env::var("TWITCH_CLIENT_SECRET").map_err(|_| TwitchError::MissingConfig)?;
        let redirect_url =
            std::env::var("TWITCH_REDIRECT_URL").map_err(|_| TwitchError::MissingConfig)?;

        Ok(Self {
            client_id,
            client_secret,
            redirect_url,
        })
    }
}
