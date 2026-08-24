//! `/api/v1/admin/settings/network` — listener port, remote-access opt-in,
//! and the TLS certificate fingerprint clients pin
//! (`crates/server/src/routes/network_settings.rs`).
//!
//! Admin bearer token required, same as the rest of `/admin/*`.

use api_types::{NetworkSettingsResponse, UpdateNetworkSettingsRequest};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    /// `GET /api/v1/admin/settings/network` — the stored settings *plus*
    /// what the running process is actually doing (`active_port`,
    /// `remote_access_active`, `restart_required`). The two are reported
    /// together on purpose: a caller that showed only the stored values
    /// would tell the user a port change had taken effect when it hadn't.
    pub async fn get_network_settings(&self) -> ApiResult<NetworkSettingsResponse> {
        self.get_json("/admin/settings/network").await
    }

    /// `PATCH /api/v1/admin/settings/network` — sparse update; `None`
    /// fields are left alone. Returns the same shape as
    /// [`Self::get_network_settings`], so the caller can read
    /// `restart_required` straight off the write.
    ///
    /// Nothing here re-binds the running listener — a port change takes
    /// effect on the server's next start. A privileged (`< 1024`) port, or
    /// a `public_hostname` carrying a scheme/port/path, comes back as
    /// `ApiError::Status { status: 400, .. }` with an explanatory message
    /// and nothing is written.
    pub async fn update_network_settings(
        &self,
        req: &UpdateNetworkSettingsRequest,
    ) -> ApiResult<NetworkSettingsResponse> {
        self.patch_json("/admin/settings/network", req).await
    }
}
