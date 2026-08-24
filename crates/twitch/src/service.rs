//! `TwitchService` — the `StreamingAccountService` impl for Twitch, per
//! PHASE1_DESIGN.md's "YouTube & Twitch integration": Twitch OAuth2 +
//! Helix API (search, followed channels), playback deferred to the Twitch
//! embeddable player client-side.
//!
//! Beyond the trait, this also exposes three helpers for `ChannelNow` to
//! build on later (not wired to anything in this crate yet):
//! [`TwitchService::get_followed_channels`],
//! [`TwitchService::get_channel_stream_schedule`], and
//! [`TwitchService::get_live_status`].

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use time::{Duration, OffsetDateTime};

use api_types::enums::LinkedAccountService;
use api_types::linked_account::{LinkedAccount, StreamingSearchResult};
use linked_accounts::{EncryptionKey, LinkedAccountTokens, OAuthClient, OAuthConfig};
use storage::StreamitStorage;

use crate::config::{TwitchConfig, SCOPES};
use crate::error::{Result, TwitchError};
use crate::models::{
    FollowedChannel, HelixChannel, HelixResponse, HelixScheduleResponse, LiveStream,
    StreamScheduleSegment,
};

const AUTH_URL: &str = "https://id.twitch.tv/oauth2/authorize";
const TOKEN_URL: &str = "https://id.twitch.tv/oauth2/token";
const HELIX_BASE: &str = "https://api.twitch.tv/helix";

/// A small buffer subtracted from an app token's `expires_in` so a request
/// in flight doesn't race the token's actual expiry.
const APP_TOKEN_EXPIRY_SKEW: Duration = Duration::seconds(60);

pub struct TwitchService {
    oauth: OAuthClient,
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    storage: StreamitStorage,
    enc_key: Arc<EncryptionKey>,
    /// Cached app access token (client-credentials grant) for the
    /// account-agnostic Helix endpoints (`schedule`, `streams`) —
    /// `get_channel_stream_schedule`/`get_live_status` aren't scoped to a
    /// single linked user, so they can't use a per-account user token.
    app_token: Mutex<Option<(String, OffsetDateTime)>>,
}

impl TwitchService {
    pub fn new(
        config: TwitchConfig,
        storage: StreamitStorage,
        enc_key: Arc<EncryptionKey>,
    ) -> Result<Self> {
        let oauth_config = OAuthConfig {
            client_id: config.client_id.clone(),
            client_secret: config.client_secret.clone(),
            auth_url: AUTH_URL.to_owned(),
            token_url: TOKEN_URL.to_owned(),
            redirect_url: config.redirect_url,
            scopes: SCOPES.iter().map(|s| s.to_string()).collect(),
        };
        let oauth = OAuthClient::new(&oauth_config)?;

        Ok(Self {
            oauth,
            http: reqwest::Client::new(),
            client_id: config.client_id,
            client_secret: config.client_secret,
            storage,
            enc_key,
            app_token: Mutex::new(None),
        })
    }

    /// Loads the linked account's stored token, transparently refreshing
    /// (and persisting the refresh) if it has expired.
    async fn bearer_token(&self, account: &LinkedAccount) -> Result<String> {
        let tokens = linked_accounts::load_tokens(
            &self.storage,
            &self.enc_key,
            account.user_id,
            LinkedAccountService::Twitch,
        )
        .await?
        .ok_or(TwitchError::NotLinked)?;

        let expired = tokens
            .expires_at
            .map(|exp| exp <= OffsetDateTime::now_utc())
            .unwrap_or(false);

        if !expired {
            return Ok(tokens.access_token);
        }

        let refreshed = self.oauth.refresh_token(&tokens.refresh_token).await?;
        linked_accounts::store_refreshed_tokens(
            &self.storage,
            &self.enc_key,
            account.user_id,
            LinkedAccountService::Twitch,
            &refreshed,
        )
        .await?;
        Ok(refreshed.access_token)
    }

    /// Client-credentials app access token, cached in-process until it's
    /// close to expiry. Used by the account-agnostic Helix endpoints.
    async fn app_access_token(&self) -> Result<String> {
        if let Some((token, expires_at)) = self.app_token.lock().unwrap().clone() {
            if expires_at > OffsetDateTime::now_utc() {
                return Ok(token);
            }
        }

        #[derive(Deserialize)]
        struct AppTokenResponse {
            access_token: String,
            expires_in: i64,
        }

        let response = self
            .http
            .post(TOKEN_URL)
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("grant_type", "client_credentials"),
            ])
            .send()
            .await
            .map_err(|source| TwitchError::Request {
                endpoint: "oauth2/token",
                source,
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(TwitchError::ApiStatus {
                endpoint: "oauth2/token",
                status: status.as_u16(),
                body,
            });
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|source| TwitchError::Request {
                endpoint: "oauth2/token",
                source,
            })?;
        let parsed: AppTokenResponse =
            serde_json::from_slice(&bytes).map_err(|source| TwitchError::Deserialize {
                endpoint: "oauth2/token",
                source,
            })?;

        let expires_at =
            OffsetDateTime::now_utc() + Duration::seconds(parsed.expires_in) - APP_TOKEN_EXPIRY_SKEW;
        *self.app_token.lock().unwrap() = Some((parsed.access_token.clone(), expires_at));
        Ok(parsed.access_token)
    }

    /// GET against Helix, attaching the required `Client-Id` + bearer
    /// headers, with response-shape/status errors folded into `TwitchError`.
    async fn helix_get<T: DeserializeOwned>(
        &self,
        endpoint: &'static str,
        url: &str,
        access_token: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        let response = self
            .http
            .get(url)
            .header("Client-Id", &self.client_id)
            .bearer_auth(access_token)
            .query(query)
            .send()
            .await
            .map_err(|source| TwitchError::Request { endpoint, source })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(TwitchError::ApiStatus {
                endpoint,
                status: status.as_u16(),
                body,
            });
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|source| TwitchError::Request { endpoint, source })?;
        serde_json::from_slice(&bytes).map_err(|source| TwitchError::Deserialize { endpoint, source })
    }

    /// Helper for `ChannelNow`: channels the linked account follows, via
    /// Helix "Get Followed Channels" (requires the `user:read:follows`
    /// scope granted at link time).
    pub async fn get_followed_channels(&self, account: &LinkedAccount) -> Result<Vec<FollowedChannel>> {
        let token = self.bearer_token(account).await?;
        let response: HelixResponse<FollowedChannel> = self
            .helix_get(
                "channels/followed",
                &format!("{HELIX_BASE}/channels/followed"),
                &token,
                &[
                    ("user_id", account.external_account_id.as_str()),
                    ("first", "100"),
                ],
            )
            .await?;
        Ok(response.data)
    }

    /// Helper for `ChannelNow`: a channel's upcoming stream schedule, via
    /// Helix "Get Channel Stream Schedule". Not scoped to a linked account
    /// (any public channel's schedule can be queried), so it authenticates
    /// with an app access token rather than a user token. Helix returns
    /// `404` for a broadcaster with no schedule configured at all — treated
    /// as an empty schedule rather than an error.
    pub async fn get_channel_stream_schedule(
        &self,
        channel_id: &str,
    ) -> Result<Vec<StreamScheduleSegment>> {
        let token = self.app_access_token().await?;
        match self
            .helix_get::<HelixScheduleResponse>(
                "schedule",
                &format!("{HELIX_BASE}/schedule"),
                &token,
                &[("broadcaster_id", channel_id)],
            )
            .await
        {
            Ok(response) => Ok(response.data.segments.unwrap_or_default()),
            Err(TwitchError::ApiStatus { status: 404, .. }) => Ok(Vec::new()),
            Err(other) => Err(other),
        }
    }

    /// Helper for `ChannelNow`: live/offline status (+ live metadata) for a
    /// batch of channel ids, via Helix "Get Streams". Up to 100 ids per
    /// call, per the Helix limit; callers are expected to chunk larger
    /// batches themselves.
    pub async fn get_live_status(&self, channel_ids: &[&str]) -> Result<Vec<LiveStream>> {
        if channel_ids.is_empty() {
            return Ok(Vec::new());
        }

        let token = self.app_access_token().await?;
        let query: Vec<(&str, &str)> = channel_ids.iter().map(|id| ("user_id", *id)).collect();
        let response: HelixResponse<LiveStream> = self
            .helix_get("streams", &format!("{HELIX_BASE}/streams"), &token, &query)
            .await?;
        Ok(response.data)
    }
}

#[async_trait]
impl linked_accounts::StreamingAccountService for TwitchService {
    fn service(&self) -> &'static str {
        "twitch"
    }

    fn oauth_authorize_url(&self, state: &str) -> String {
        self.oauth.authorize_url(state)
    }

    async fn oauth_exchange(&self, code: &str) -> linked_accounts::Result<LinkedAccountTokens> {
        self.oauth.exchange_code(code).await
    }

    async fn refresh(&self, refresh_token: &str) -> linked_accounts::Result<LinkedAccountTokens> {
        self.oauth.refresh_token(refresh_token).await
    }

    async fn search(
        &self,
        account: &LinkedAccount,
        query: &str,
    ) -> linked_accounts::Result<Vec<StreamingSearchResult>> {
        let token = self.bearer_token(account).await?;
        let response: HelixResponse<HelixChannel> = self
            .helix_get(
                "search/channels",
                &format!("{HELIX_BASE}/search/channels"),
                &token,
                &[("query", query), ("first", "20")],
            )
            .await?;

        Ok(response.data.into_iter().map(map_search_result).collect())
    }
}

/// Maps one Helix "Search Channels" result onto the `StreamingAccountService`
/// boundary type: `title` falls back to `display_name` when Helix returns an
/// empty title (channel currently offline with no title set), and an empty
/// `thumbnail_url` becomes `None` rather than an empty-string URL.
fn map_search_result(channel: HelixChannel) -> StreamingSearchResult {
    StreamingSearchResult {
        service: LinkedAccountService::Twitch,
        external_id: channel.id,
        title: if channel.title.is_empty() {
            channel.display_name.clone()
        } else {
            channel.title
        },
        channel_name: Some(channel.display_name),
        thumbnail_url: if channel.thumbnail_url.is_empty() {
            None
        } else {
            Some(channel.thumbnail_url)
        },
        embed_id: channel.broadcaster_login,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use linked_accounts::StreamingAccountService;

    /// 32 bytes of `0x07`, base64-encoded — an arbitrary-but-valid
    /// `EncryptionKey`; these tests never encrypt/decrypt anything, they
    /// just need `TwitchService::new` to succeed.
    const TEST_ENC_KEY_B64: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

    fn sample_channel(title: &str, thumbnail_url: &str) -> HelixChannel {
        HelixChannel {
            id: "41245072".to_owned(),
            broadcaster_login: "loserfruit".to_owned(),
            display_name: "loserfruit".to_owned(),
            thumbnail_url: thumbnail_url.to_owned(),
            title: title.to_owned(),
            is_live: false,
        }
    }

    #[test]
    fn map_search_result_keeps_nonempty_title() {
        let result = map_search_result(sample_channel(
            "Chatting!",
            "https://static-cdn.jtvnw.net/thumb.jpg",
        ));
        assert_eq!(result.title, "Chatting!");
    }

    #[test]
    fn map_search_result_falls_back_to_display_name_when_title_empty() {
        let result = map_search_result(sample_channel(
            "",
            "https://static-cdn.jtvnw.net/thumb.jpg",
        ));
        assert_eq!(result.title, "loserfruit");
    }

    #[test]
    fn map_search_result_maps_empty_thumbnail_to_none() {
        let result = map_search_result(sample_channel("Chatting!", ""));
        assert_eq!(result.thumbnail_url, None);
    }

    #[test]
    fn map_search_result_maps_nonempty_thumbnail_to_some() {
        let result = map_search_result(sample_channel(
            "Chatting!",
            "https://static-cdn.jtvnw.net/thumb.jpg",
        ));
        assert_eq!(
            result.thumbnail_url,
            Some("https://static-cdn.jtvnw.net/thumb.jpg".to_owned())
        );
    }

    #[test]
    fn map_search_result_sets_service_external_id_and_embed_id() {
        let result = map_search_result(sample_channel("Chatting!", "thumb.jpg"));
        assert_eq!(result.service, LinkedAccountService::Twitch);
        assert_eq!(result.external_id, "41245072");
        assert_eq!(result.embed_id, "loserfruit");
        assert_eq!(result.channel_name, Some("loserfruit".to_owned()));
    }

    /// Builds a `TwitchService` against an in-memory sqlite connection —
    /// none of these tests touch storage, they only exercise
    /// `oauth_authorize_url`, which is pure URL construction over the
    /// config `TwitchService::new` was given.
    async fn test_service(config: TwitchConfig) -> TwitchService {
        let storage = StreamitStorage::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite connect");
        let enc_key = Arc::new(EncryptionKey::from_base64(TEST_ENC_KEY_B64).unwrap());
        TwitchService::new(config, storage, enc_key).expect("TwitchService::new")
    }

    #[tokio::test]
    async fn oauth_authorize_url_includes_client_id_redirect_and_scope() {
        let service = test_service(TwitchConfig {
            client_id: "test_client_id".to_owned(),
            client_secret: "test_client_secret".to_owned(),
            redirect_url: "https://example.com/twitch/callback".to_owned(),
        })
        .await;

        let url = service.oauth_authorize_url("csrf_state_123");

        assert!(url.starts_with(AUTH_URL), "unexpected base url: {url}");
        assert!(
            url.contains("client_id=test_client_id"),
            "missing client_id in {url}"
        );
        assert!(
            url.contains("redirect_uri=https%3A%2F%2Fexample.com%2Ftwitch%2Fcallback"),
            "missing/incorrect redirect_uri in {url}"
        );
        assert!(
            url.contains("scope=user%3Aread%3Afollows"),
            "missing SCOPES in {url}"
        );
        assert!(
            url.contains("state=csrf_state_123"),
            "missing state in {url}"
        );
        assert!(
            url.contains("response_type=code"),
            "missing response_type in {url}"
        );
    }

    #[tokio::test]
    async fn oauth_authorize_url_reflects_configured_client_id() {
        let service = test_service(TwitchConfig {
            client_id: "another_client".to_owned(),
            client_secret: "shh".to_owned(),
            redirect_url: "https://other.example/cb".to_owned(),
        })
        .await;

        let url = service.oauth_authorize_url("state_abc");

        assert!(url.contains("client_id=another_client"));
        assert!(!url.contains("client_id=test_client_id"));
        assert!(url.contains("redirect_uri=https%3A%2F%2Fother.example%2Fcb"));
    }
}
