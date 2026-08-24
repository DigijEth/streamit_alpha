//! [`YouTubeService`] — the `"youtube"` [`StreamingAccountService`] impl.

use std::sync::Arc;

use async_trait::async_trait;
use time::OffsetDateTime;
use uuid::Uuid;

use api_types::enums::LinkedAccountService as ServiceKind;
use api_types::linked_account::{LinkedAccount, StreamingSearchResult};
use linked_accounts::{
    load_tokens, store_refreshed_tokens, EncryptionKey, LinkedAccountTokens, LinkedAccountsError,
    OAuthClient, Result, StreamingAccountService,
};
use storage::StreamitStorage;

use crate::api;
use crate::config::YouTubeConfig;

/// A YouTube video id (the watch-URL `v=` param / IFrame Player `videoId`)
/// — returned by [`YouTubeService::resolve_channel_latest_upload`] for
/// ChannelNow to schedule later. A newtype rather than a bare `String` so a
/// video id can't be silently passed where a channel id (also a bare string
/// on the wire) was expected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoId(pub String);

impl std::fmt::Display for VideoId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `StreamingAccountService` for `"youtube"`. Holds the storage handle and
/// encryption key itself, not just the `OAuthClient` — `search()` on the
/// trait only receives a `&LinkedAccount` (no token), so per
/// PHASE1_DESIGN.md ("OAuth tokens live in `linked_accounts`... refreshed
/// server-side via `refresh()`") the token load-and-refresh-if-expired step
/// has to happen inside this impl.
pub struct YouTubeService {
    oauth: OAuthClient,
    config: YouTubeConfig,
    http: reqwest::Client,
    storage: StreamitStorage,
    // `Arc<EncryptionKey>`, not an owned `EncryptionKey` — `EncryptionKey`
    // has no `Clone` impl (deliberately: it wraps raw AES-256-GCM key
    // material and `crypto.rs`'s doc comment treats copies as something to
    // avoid), and the integration stage found the same key needs to be
    // shared between `AppState` (which hands it to route handlers directly
    // for `/linked-accounts/*`), `YouTubeService`, and `TwitchService`
    // simultaneously. `twitch::TwitchService` already took `Arc<EncryptionKey>`
    // for exactly this reason; this crate's constructor originally took an
    // owned `EncryptionKey`, which made that sharing impossible without
    // cloning key material. Fixed here to match `twitch`'s (correct)
    // pattern rather than the other way around.
    enc_key: Arc<EncryptionKey>,
}

impl YouTubeService {
    pub fn new(
        config: YouTubeConfig,
        storage: StreamitStorage,
        enc_key: Arc<EncryptionKey>,
    ) -> Result<Self> {
        let oauth = OAuthClient::new(&config.oauth_config())?;
        Ok(Self {
            oauth,
            config,
            http: reqwest::Client::new(),
            storage,
            enc_key,
        })
    }

    /// A valid (non-expired) access token for `user_id`'s linked YouTube
    /// account, transparently refreshing (and persisting the refreshed
    /// tokens) if the stored one has expired. `Err(NotLinked)` if the user
    /// has no linked YouTube account at all.
    async fn access_token_for(&self, user_id: Uuid) -> Result<String> {
        let tokens = load_tokens(&self.storage, &self.enc_key, user_id, ServiceKind::Youtube)
            .await?
            .ok_or(LinkedAccountsError::NotLinked {
                user_id,
                service: "youtube",
            })?;

        let expired = tokens
            .expires_at
            .map(|exp| exp <= OffsetDateTime::now_utc())
            .unwrap_or(false);
        if !expired {
            return Ok(tokens.access_token);
        }

        let refreshed = self.refresh(&tokens.refresh_token).await?;
        store_refreshed_tokens(
            &self.storage,
            &self.enc_key,
            user_id,
            ServiceKind::Youtube,
            &refreshed,
        )
        .await?;
        Ok(refreshed.access_token)
    }

    /// Not part of `StreamingAccountService` — a helper the
    /// [ChannelNow](../../docs/CHANNELNOW_DESIGN.md) plugin will call later
    /// to turn a channel into its most recent upload for scheduling into a
    /// linear channel. Unwired for now (no caller in this crate or
    /// elsewhere yet).
    ///
    /// Uses the app-level [`YouTubeConfig::api_key`] rather than a linked
    /// account's OAuth token: a channel's public upload list isn't scoped
    /// to any particular signed-in user, and ChannelNow will want this for
    /// channels the *server* is tracking, not necessarily ones any given
    /// user has linked.
    pub async fn resolve_channel_latest_upload(&self, channel_id: &str) -> Result<VideoId> {
        let api_key = self.config.api_key.as_deref().ok_or_else(|| {
            LinkedAccountsError::OAuthConfig(
                "YouTubeConfig::api_key is required for resolve_channel_latest_upload".to_owned(),
            )
        })?;

        let playlist_id = api::uploads_playlist_id(&self.http, api_key, channel_id).await?;
        let video_id = api::latest_playlist_video_id(&self.http, api_key, &playlist_id).await?;
        Ok(VideoId(video_id))
    }
}

#[async_trait]
impl StreamingAccountService for YouTubeService {
    fn service(&self) -> &'static str {
        "youtube"
    }

    fn oauth_authorize_url(&self, state: &str) -> String {
        let base = self.oauth.authorize_url(state);
        // Google only issues a refresh_token when offline access is
        // explicitly requested and consent is force-shown (a returning
        // user's silent re-consent otherwise omits it) — `OAuthClient` is
        // shared across services and has no opinion on provider-specific
        // extra params, so these are appended here instead.
        format!("{base}&access_type=offline&prompt=consent")
    }

    async fn oauth_exchange(&self, code: &str) -> Result<LinkedAccountTokens> {
        self.oauth.exchange_code(code).await
    }

    async fn refresh(&self, refresh_token: &str) -> Result<LinkedAccountTokens> {
        self.oauth.refresh_token(refresh_token).await
    }

    async fn search(
        &self,
        account: &LinkedAccount,
        query: &str,
    ) -> Result<Vec<StreamingSearchResult>> {
        let access_token = self.access_token_for(account.user_id).await?;
        let items = api::search_videos(&self.http, &access_token, query).await?;

        Ok(items
            .into_iter()
            .map(|item| {
                let thumbnail_url = item
                    .snippet
                    .thumbnails
                    .high
                    .or(item.snippet.thumbnails.medium)
                    .or(item.snippet.thumbnails.default)
                    .map(|t| t.url);

                StreamingSearchResult {
                    service: ServiceKind::Youtube,
                    external_id: item.id.video_id.clone(),
                    title: item.snippet.title,
                    channel_name: Some(item.snippet.channel_title),
                    thumbnail_url,
                    embed_id: item.id.video_id,
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine as _;
    use url::Url;

    use super::*;

    /// 32 zero-ish bytes, base64-encoded — a syntactically valid
    /// `EncryptionKey` for tests that never actually encrypt/decrypt a
    /// token, just need to construct a [`YouTubeService`].
    fn test_encryption_key() -> Arc<EncryptionKey> {
        Arc::new(EncryptionKey::from_base64(&BASE64.encode([7u8; 32])).expect("valid test key"))
    }

    /// A real [`YouTubeService`], backed by an in-memory SQLite connection
    /// (no live network, no external DB needed) — enough to exercise
    /// `oauth_authorize_url`, which only touches `self.oauth`/`self.config`.
    async fn test_service(redirect_url: &str) -> YouTubeService {
        let storage = StreamitStorage::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connects");
        let config = YouTubeConfig {
            client_id: "test-client-id".to_owned(),
            client_secret: "test-client-secret".to_owned(),
            redirect_url: redirect_url.to_owned(),
            api_key: None,
        };
        YouTubeService::new(config, storage, test_encryption_key())
            .expect("service constructs from valid config")
    }

    /// The authorize URL must round-trip `client_id`/`redirect_uri`/`scope`
    /// exactly (a mismatch here breaks the OAuth flow at Google's consent
    /// screen, not at compile time), and must carry the YouTube-specific
    /// `access_type=offline&prompt=consent` this impl appends on top of the
    /// shared `OAuthClient` — without both, a returning user's re-consent
    /// silently omits a refresh token.
    #[tokio::test]
    async fn authorize_url_contains_client_id_redirect_and_scope() {
        let service = test_service("https://example.com/linked-accounts/youtube/callback").await;

        let url_str = service.oauth_authorize_url("csrf-state-123");
        let url = Url::parse(&url_str).expect("authorize_url produces a valid URL");

        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("accounts.google.com"));
        assert_eq!(url.path(), "/o/oauth2/v2/auth");

        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(params.get("client_id").map(String::as_str), Some("test-client-id"));
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some("https://example.com/linked-accounts/youtube/callback")
        );
        assert_eq!(
            params.get("scope").map(String::as_str),
            Some("https://www.googleapis.com/auth/youtube.readonly")
        );
        assert_eq!(params.get("state").map(String::as_str), Some("csrf-state-123"));
        assert_eq!(params.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(params.get("access_type").map(String::as_str), Some("offline"));
        assert_eq!(params.get("prompt").map(String::as_str), Some("consent"));
    }

    #[tokio::test]
    async fn authorize_url_embeds_the_given_state_and_varies_with_it() {
        let service = test_service("https://example.com/callback").await;

        let url_a = Url::parse(&service.oauth_authorize_url("state-a")).unwrap();
        let url_b = Url::parse(&service.oauth_authorize_url("state-b")).unwrap();

        let state_of = |url: &Url| {
            url.query_pairs()
                .find(|(k, _)| k == "state")
                .map(|(_, v)| v.into_owned())
        };
        assert_eq!(state_of(&url_a), Some("state-a".to_owned()));
        assert_eq!(state_of(&url_b), Some("state-b".to_owned()));
    }
}
