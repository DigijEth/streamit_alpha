//! `/api/v1/linked-accounts` + `/api/v1/youtube/search` + `/api/v1/twitch/search`.

use std::fmt::Display;

use api_types::{
    EmptyResponse, LinkedAccount, OAuthAuthorizeResponse, StreamingSearchRequest,
    StreamingSearchResult,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

/// `service` path segment used by every method below — `"youtube"` or
/// `"twitch"` (matches `server::routes::linked_accounts::parse_service`).
impl ApiClient {
    pub async fn list_linked_accounts(&self) -> ApiResult<Vec<LinkedAccount>> {
        self.get_json("/linked-accounts").await
    }

    pub async fn authorize_linked_account(
        &self,
        service: impl Display,
    ) -> ApiResult<OAuthAuthorizeResponse> {
        self.get_json(&format!("/linked-accounts/{service}/authorize")).await
    }

    /// `/linked-accounts/{service}/callback` is normally hit by the OAuth
    /// provider's redirect (a full-page navigation), not fetched by the SPA
    /// itself — but the redirect target page can call this to complete the
    /// exchange if it needs the resulting `LinkedAccount` back in-app rather
    /// than relying on a server-side redirect.
    pub async fn linked_account_callback(
        &self,
        service: impl Display,
        code: &str,
        state: &str,
    ) -> ApiResult<LinkedAccount> {
        let query = [("code", Some(code.to_string())), ("state", Some(state.to_string()))];
        self.get_json_query(&format!("/linked-accounts/{service}/callback"), &query).await
    }

    pub async fn unlink_account(&self, service: impl Display) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/linked-accounts/{service}")).await
    }

    pub async fn youtube_search(
        &self,
        req: &StreamingSearchRequest,
    ) -> ApiResult<Vec<StreamingSearchResult>> {
        self.post_json("/youtube/search", req).await
    }

    pub async fn twitch_search(
        &self,
        req: &StreamingSearchRequest,
    ) -> ApiResult<Vec<StreamingSearchResult>> {
        self.post_json("/twitch/search", req).await
    }
}
