//! `/api/v1/admin/settings/*` — server-wide streaming defaults and server
//! identity (`crates/server/src/routes/admin_settings.rs`).
//!
//! Every method here needs an admin bearer token; a non-admin (or
//! unauthenticated, once `auth.multi_user_enabled` is on) caller gets
//! `ApiError::Status { status: 401 | 403, .. }`.

use api_types::{
    ServerSettings, StreamingSettings, UpdateServerSettingsRequest, UpdateStreamingSettingsRequest,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    /// `GET /api/v1/admin/settings/streaming` — the fully-resolved streaming
    /// defaults. Every field is concrete: unset keys are already defaulted
    /// server-side, so a caller never reimplements the defaulting rules.
    pub async fn get_streaming_settings(&self) -> ApiResult<StreamingSettings> {
        self.get_json("/admin/settings/streaming").await
    }

    /// `PATCH /api/v1/admin/settings/streaming` — sparse update; `None`
    /// fields are left alone. Returns the merged result, so there is no need
    /// to follow this with a `get_streaming_settings`.
    ///
    /// Combinations that would leave the server unable to start any session
    /// (both direct play *and* transcoding off, a default quality above its
    /// own cap, an unsupported channel count) come back as
    /// `ApiError::Status { status: 400, .. }` with an explanatory message
    /// and nothing is written.
    pub async fn update_streaming_settings(
        &self,
        req: &UpdateStreamingSettingsRequest,
    ) -> ApiResult<StreamingSettings> {
        self.patch_json("/admin/settings/streaming", req).await
    }

    /// `GET /api/v1/admin/settings/server` — the instance's mDNS-advertised
    /// display name, whether the first-run wizard was completed, and the
    /// running build's version.
    pub async fn get_server_settings(&self) -> ApiResult<ServerSettings> {
        self.get_json("/admin/settings/server").await
    }

    /// `PATCH /api/v1/admin/settings/server` — sparse, same convention as
    /// [`Self::update_streaming_settings`]. A blank `server_name` is
    /// rejected (`400`): it would advertise an unlabelled row in every
    /// client's discovery picker.
    pub async fn update_server_settings(
        &self,
        req: &UpdateServerSettingsRequest,
    ) -> ApiResult<ServerSettings> {
        self.patch_json("/admin/settings/server", req).await
    }
}
