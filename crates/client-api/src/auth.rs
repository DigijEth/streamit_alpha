//! `/api/v1/auth` — login/logout/refresh.

use api_types::{
    EmptyResponse, LoginRequest, LoginResponse, PublicProfile, RefreshRequest, SelectProfileRequest,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    /// `GET /api/v1/auth/profiles` — unauthenticated; one entry per
    /// selectable account (just id/username/`requires_password`), or only
    /// the bootstrap admin when multi-user is off. Never returns
    /// `password_hash` or anything else sensitive.
    pub async fn list_profiles(&self) -> ApiResult<Vec<PublicProfile>> {
        self.get_json("/auth/profiles").await
    }

    /// `POST /api/v1/auth/select-profile` — passwordless profile pick:
    /// issues tokens immediately for an account with no password set
    /// (`PublicProfile::requires_password == false`). Rejected server-side
    /// (`403`) for an account that has a password — use [`Self::login`]
    /// instead for that one.
    pub async fn select_profile(&self, req: &SelectProfileRequest) -> ApiResult<LoginResponse> {
        self.post_json("/auth/select-profile", req).await
    }

    pub async fn login(&self, req: &LoginRequest) -> ApiResult<LoginResponse> {
        self.post_json("/auth/login", req).await
    }

    /// Requires a valid access token already attached (`with_token`/`set_token`).
    pub async fn logout(&self) -> ApiResult<EmptyResponse> {
        self.post_empty("/auth/logout").await
    }

    pub async fn refresh(&self, req: &RefreshRequest) -> ApiResult<LoginResponse> {
        self.post_json("/auth/refresh", req).await
    }
}
