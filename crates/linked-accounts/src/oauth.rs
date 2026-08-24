//! Thin wrapper around `oauth2::basic::BasicClient` — the OAuth2 mechanics
//! shared by every `StreamingAccountService` implementation. `youtube` and
//! `twitch` each build one [`OAuthClient`] from their provider's endpoints
//! (Google OAuth2 / Twitch OAuth2 per PHASE1_DESIGN.md) and delegate
//! `oauth_authorize_url`/`oauth_exchange`/`refresh` to it, so the actual
//! `oauth2` crate usage lives in one place instead of being duplicated per
//! service.

use oauth2::basic::{BasicClient, BasicTokenType};
use oauth2::reqwest::async_http_client;
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EmptyExtraTokenFields,
    RedirectUrl, RefreshToken, Scope, StandardTokenResponse, TokenResponse, TokenUrl,
};
use time::{Duration, OffsetDateTime};

use crate::error::{LinkedAccountsError, Result};
use crate::service::LinkedAccountTokens;

/// Static OAuth2 endpoint + credential configuration for one service.
/// Built once at startup from server config/env (client id/secret come from
/// the provider's developer console — Google Cloud console for YouTube,
/// the Twitch developer console for Twitch).
#[derive(Clone)]
pub struct OAuthConfig {
    pub client_id: String,
    pub client_secret: String,
    pub auth_url: String,
    pub token_url: String,
    pub redirect_url: String,
    pub scopes: Vec<String>,
}

/// The `oauth2`-crate-backed authorize/exchange/refresh building block a
/// `StreamingAccountService` implementation delegates to.
pub struct OAuthClient {
    client: BasicClient,
    scopes: Vec<String>,
}

impl OAuthClient {
    pub fn new(config: &OAuthConfig) -> Result<Self> {
        let auth_url = AuthUrl::new(config.auth_url.clone())
            .map_err(|e| LinkedAccountsError::OAuthConfig(e.to_string()))?;
        let token_url = TokenUrl::new(config.token_url.clone())
            .map_err(|e| LinkedAccountsError::OAuthConfig(e.to_string()))?;
        let redirect_url = RedirectUrl::new(config.redirect_url.clone())
            .map_err(|e| LinkedAccountsError::OAuthConfig(e.to_string()))?;

        let client = BasicClient::new(
            ClientId::new(config.client_id.clone()),
            Some(ClientSecret::new(config.client_secret.clone())),
            auth_url,
            Some(token_url),
        )
        .set_redirect_uri(redirect_url);

        Ok(Self {
            client,
            scopes: config.scopes.clone(),
        })
    }

    /// Builds the URL to redirect the user to; `state` is the caller-supplied
    /// CSRF token (persisted server-side and verified again on the
    /// callback).
    pub fn authorize_url(&self, state: &str) -> String {
        let owned_state = state.to_owned();
        let mut request = self
            .client
            .authorize_url(move || CsrfToken::new(owned_state));
        for scope in &self.scopes {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        let (url, _csrf) = request.url();
        url.to_string()
    }

    /// `oauth_exchange` — trades an authorization code for tokens.
    pub async fn exchange_code(&self, code: &str) -> Result<LinkedAccountTokens> {
        let token = self
            .client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .request_async(async_http_client)
            .await
            .map_err(|e| LinkedAccountsError::OAuthRequest(e.to_string()))?;
        Ok(token_response_to_tokens(token))
    }

    /// `refresh` — trades a refresh token for a fresh access token.
    pub async fn refresh_token(&self, refresh_token: &str) -> Result<LinkedAccountTokens> {
        let token = self
            .client
            .exchange_refresh_token(&RefreshToken::new(refresh_token.to_owned()))
            .request_async(async_http_client)
            .await
            .map_err(|e| LinkedAccountsError::OAuthRequest(e.to_string()))?;
        Ok(token_response_to_tokens(token))
    }
}

fn token_response_to_tokens(
    token: StandardTokenResponse<EmptyExtraTokenFields, BasicTokenType>,
) -> LinkedAccountTokens {
    let expires_at = token
        .expires_in()
        .map(|d| OffsetDateTime::now_utc() + Duration::seconds(d.as_secs() as i64));
    let scopes = token
        .scopes()
        .map(|scopes| scopes.iter().map(|s| s.as_str().to_owned()).collect())
        .unwrap_or_default();
    // Some providers omit `refresh_token` on a refresh response (the
    // existing one stays valid) — callers that need to persist it should
    // keep the previous refresh token when this comes back empty.
    let refresh_token = token
        .refresh_token()
        .map(|t| t.secret().clone())
        .unwrap_or_default();

    LinkedAccountTokens {
        access_token: token.access_token().secret().clone(),
        refresh_token,
        expires_at,
        scopes,
    }
}
