//! `/api/v1/admin/plugins` — the installed-app registry
//! (`crates/server/src/routes/plugins.rs`). Admin-gated.
//!
//! There is no install/uninstall method here on purpose: a plugin registers
//! itself when the server loads it, so the only HTTP operations are listing
//! what's installed and changing whether it runs / how it's configured.

use api_types::{EmptyResponse, PluginListResponse, PluginResponse, UpdatePluginRequest};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    /// `GET /api/v1/admin/plugins` — everything installed, enabled or not,
    /// ordered by display name.
    pub async fn list_plugins(&self) -> ApiResult<PluginListResponse> {
        self.get_json("/admin/plugins").await
    }

    /// `PATCH /api/v1/admin/plugins/{pluginKey}` — toggle and/or replace the
    /// settings document. Sparse in both fields, so an on/off switch can
    /// never clobber settings being edited elsewhere and vice versa.
    ///
    /// `settings`, when given, *replaces* the whole document — the server
    /// has no schema for it and so no basis on which to merge. A patch that
    /// sets neither field is refused with `400`.
    pub async fn update_plugin(
        &self,
        plugin_key: &str,
        req: &UpdatePluginRequest,
    ) -> ApiResult<PluginResponse> {
        self.patch_json(&format!("/admin/plugins/{plugin_key}"), req).await
    }

    /// `DELETE /api/v1/admin/plugins/{pluginKey}` — forgets a registry row
    /// whose plugin the server no longer has compiled in.
    ///
    /// Not an uninstall: a plugin is code inside the server binary, so this
    /// only clears the leftover row (and its settings) after a rebuild
    /// dropped the plugin. The server answers `400` for a plugin it still
    /// ships, since the next startup would re-register it.
    pub async fn delete_plugin(&self, plugin_key: &str) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/admin/plugins/{plugin_key}")).await
    }
}
