//! Server-supplied configuration for [`crate::YouTubeService`] — client
//! credentials come from the Google Cloud console project's OAuth2 client
//! (Web application type), same as PHASE1_DESIGN.md's `OAuthConfig` note for
//! `linked-accounts` generally.

use linked_accounts::OAuthConfig;

/// Google's OAuth2 endpoints (fixed, not user-configurable).
const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// Read-only YouTube Data API v3 access, which also covers
/// `subscriptions.list` (Google doesn't split subscriptions into a separate
/// scope) — no scope grants upload/edit/delete on the user's channel.
const YOUTUBE_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/youtube.readonly";

pub const YOUTUBE_DATA_API_BASE: &str = "https://www.googleapis.com/youtube/v3";

#[derive(Clone)]
pub struct YouTubeConfig {
    /// OAuth2 client id from the Google Cloud console.
    pub client_id: String,
    /// OAuth2 client secret from the Google Cloud console.
    pub client_secret: String,
    /// Must exactly match a redirect URI registered on the OAuth2 client,
    /// e.g. `https://your-server/linked-accounts/youtube/callback`.
    pub redirect_url: String,
    /// A YouTube Data API v3 key (Google Cloud console -> Credentials -> API
    /// key), used only for calls that aren't scoped to a specific user's
    /// account — currently just
    /// [`crate::YouTubeService::resolve_channel_latest_upload`], which looks
    /// up a channel's public uploads and has no `LinkedAccount` (and
    /// therefore no user OAuth token) to authenticate with. `search()` never
    /// uses this — it always authenticates with the linked account's own
    /// OAuth token.
    pub api_key: Option<String>,
}

impl YouTubeConfig {
    pub(crate) fn oauth_config(&self) -> OAuthConfig {
        OAuthConfig {
            client_id: self.client_id.clone(),
            client_secret: self.client_secret.clone(),
            auth_url: GOOGLE_AUTH_URL.to_owned(),
            token_url: GOOGLE_TOKEN_URL.to_owned(),
            redirect_url: self.redirect_url.clone(),
            scopes: vec![YOUTUBE_READONLY_SCOPE.to_owned()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> YouTubeConfig {
        YouTubeConfig {
            client_id: "abc-client-id".to_owned(),
            client_secret: "abc-client-secret".to_owned(),
            redirect_url: "https://example.com/linked-accounts/youtube/callback".to_owned(),
            api_key: Some("abc-api-key".to_owned()),
        }
    }

    /// [`YouTubeConfig::oauth_config`] feeds `OAuthClient::new` — this
    /// checks it carries the caller's credentials/redirect through
    /// unchanged and pins Google's fixed endpoints + the read-only scope,
    /// since a typo in any of those would silently break every OAuth flow.
    #[test]
    fn oauth_config_maps_fields_and_fixed_google_endpoints() {
        let config = sample_config();
        let oauth = config.oauth_config();

        assert_eq!(oauth.client_id, "abc-client-id");
        assert_eq!(oauth.client_secret, "abc-client-secret");
        assert_eq!(
            oauth.redirect_url,
            "https://example.com/linked-accounts/youtube/callback"
        );
        assert_eq!(oauth.auth_url, "https://accounts.google.com/o/oauth2/v2/auth");
        assert_eq!(oauth.token_url, "https://oauth2.googleapis.com/token");
        assert_eq!(
            oauth.scopes,
            vec!["https://www.googleapis.com/auth/youtube.readonly".to_owned()]
        );
    }

    #[test]
    fn oauth_config_does_not_request_broader_scopes() {
        // Guards against ever widening this beyond read-only by accident —
        // no scope here should grant upload/edit/delete on the user's
        // channel.
        let oauth = sample_config().oauth_config();
        assert_eq!(oauth.scopes.len(), 1);
        assert!(!oauth.scopes[0].contains("force-ssl"));
        assert!(!oauth.scopes[0].contains("upload"));
    }
}
