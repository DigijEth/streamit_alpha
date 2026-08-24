//! `/api/v1/admin` — provider config/API keys, server settings, health.
//! `admin_health`/`admin_providers` return a server-local struct, not an
//! `api-types` DTO (there isn't one for either), so those two hand back the
//! raw JSON value. `provider_settings`/`update_provider_settings` are typed
//! against `api-types::provider_settings`, matching
//! `crates/server/src/routes/admin.rs`'s real request/response shapes.

use serde_json::Value as JsonValue;

use api_types::{
    MultiUserSettingResponse, ProviderCredentialStatus, ProviderEnabledResponse,
    ProviderSettingsResponse, UpdateMultiUserSettingRequest, UpdateProviderEnabledRequest,
    UpdateProviderSettingsRequest,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    /// `{"status": "ok", "version": "..."}`.
    pub async fn admin_health(&self) -> ApiResult<JsonValue> {
        self.get_json("/admin/health").await
    }

    /// `GET /api/v1/admin/auth/multi-user` — current `auth.multi_user_enabled`
    /// state. Admin-gated even to read (`crates/server/src/routes/admin.rs`'s
    /// `get_multi_user_setting`).
    pub async fn get_multi_user_setting(&self) -> ApiResult<MultiUserSettingResponse> {
        self.get_json("/admin/auth/multi-user").await
    }

    /// `PATCH /api/v1/admin/auth/multi-user` — turns real login enforcement
    /// on or off. Admin-gated in both directions, so a non-admin session can
    /// never disable it once an admin has turned it on.
    pub async fn update_multi_user_setting(
        &self,
        req: &UpdateMultiUserSettingRequest,
    ) -> ApiResult<MultiUserSettingResponse> {
        self.patch_json("/admin/auth/multi-user", req).await
    }

    /// `{"metadata_providers": [{"key": "..."}], "subtitle_providers": [...]}`.
    pub async fn admin_providers(&self) -> ApiResult<JsonValue> {
        self.get_json("/admin/providers").await
    }

    /// `GET /api/v1/admin/system/dependencies` — detection-only report of
    /// whether `ffmpeg`/`ffprobe`/`fpcalc` are present and what version each
    /// resolves to (`crates/server/src/routes/admin.rs`'s `dependencies`
    /// handler). Shape: `{"dependencies": [{"name": "ffmpeg", "found": bool,
    /// "path": string | null, "version": string | null}, ...]}`. No typed
    /// `api-types` DTO for this endpoint either, same as `admin_health`/
    /// `admin_providers` above.
    ///
    /// Requires an admin bearer token (`AdminUser` server-side) — a caller
    /// with no session yet (e.g. the first-run setup wizard, before any
    /// admin account exists to log in as) gets back
    /// `ApiError::Status { status: 401, .. }`. Callers in that position
    /// should treat that specific case as "not available yet", not as a
    /// real failure.
    pub async fn admin_dependencies(&self) -> ApiResult<JsonValue> {
        self.get_json("/admin/system/dependencies").await
    }

    /// `GET /api/v1/admin/system/browse-directory?path=...` — the
    /// in-app folder picker backing the library manager's "Browse" button
    /// (`crates/server/src/routes/admin.rs`'s `browse_directory`). `path`
    /// empty/omitted lists the starting points (drive letters on Windows,
    /// `/` elsewhere); pass a returned entry's `path` back in to descend.
    /// Shape: `{"current_path": string, "parent_path": string | null,
    /// "directories": [{"name": string, "path": string}, ...]}`. No typed
    /// `api-types` DTO, same reasoning as `admin_dependencies` above.
    pub async fn browse_directory(&self, path: &str) -> ApiResult<JsonValue> {
        self.get_json_query("/admin/system/browse-directory", &[("path", Some(path.to_string()))])
            .await
    }

    /// `GET /api/v1/admin/providers/settings` — every known metadata/
    /// subtitle/YouTube/Twitch provider's credential fields, resolved down
    /// to whether each is set and where from. Never the raw secret value.
    pub async fn admin_provider_settings(&self) -> ApiResult<ProviderSettingsResponse> {
        self.get_json("/admin/providers/settings").await
    }

    /// `PATCH /api/v1/admin/providers/{providerKey}/settings` — writes one
    /// or more of `provider_key`'s credential fields. Returns that
    /// provider's updated credential status (never the value just written).
    pub async fn update_provider_settings(
        &self,
        provider_key: &str,
        req: &UpdateProviderSettingsRequest,
    ) -> ApiResult<ProviderCredentialStatus> {
        self.patch_json(&format!("/admin/providers/{provider_key}/settings"), req).await
    }

    /// `PATCH /api/v1/admin/providers/{providerKey}/enabled` — the global
    /// on/off switch for a metadata provider (`metadata_sources.enabled`),
    /// distinct from `update_provider_settings`'s credential fields. Takes
    /// effect immediately (hot-reloaded server-side), no restart needed.
    pub async fn update_provider_enabled(
        &self,
        provider_key: &str,
        req: &UpdateProviderEnabledRequest,
    ) -> ApiResult<ProviderEnabledResponse> {
        self.patch_json(&format!("/admin/providers/{provider_key}/enabled"), req).await
    }
}
