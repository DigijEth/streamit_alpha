//! `/api/v1/admin/plugins` — the installed-app registry the admin
//! "Apps / Plugins" page manages.
//!
//! Installing/removing a plugin is not an HTTP operation: a plugin registers
//! itself (`storage::PluginRepository::upsert_plugin`) when the server loads
//! it. What an administrator does over HTTP is list what's installed and
//! change two things about each — whether it runs, and its settings
//! document — which is exactly this module's surface.

use axum::extract::{Path, State};
use axum::Json;

use api_types::{
    EmptyResponse, PluginKind, PluginListResponse, PluginResponse, PluginSummary,
    UpdatePluginRequest,
};
use plugin_api::AppState;
use storage::entities::plugins;
use storage::PluginRepository;

use crate::auth::AdminUser;
use crate::error::ApiError;

/// `plugins` row + whatever this build still has compiled in for it -> wire
/// DTO.
///
/// The row supplies the persistent half (identity, on/off, settings); the
/// compiled-in manifest (`crate::plugin_seed`) supplies the half that belongs
/// to the code actually loaded — its description and settings schema — so a
/// row left behind by a build that no longer ships the plugin reports
/// `compiled_in: false` and describes nothing rather than advertising a
/// feature that cannot run.
///
/// Two deliberately lenient conversions, both for the same reason — one bad
/// row must never take the whole Apps page down:
/// - an unrecognised `kind` becomes [`PluginKind::Other`] (the column is
///   un-CHECK-constrained on purpose, so a plugin from a newer build can
///   still be listed and disabled);
/// - a `settings` document that won't parse becomes JSON `null` rather than
///   erroring the request. The admin can then overwrite it, which is the
///   only useful thing to do with an unparseable blob anyway.
pub fn plugin_to_api(model: plugins::Model) -> PluginSummary {
    let compiled = crate::plugin_seed::compiled_plugin(&model.plugin_key);
    PluginSummary {
        id: model.id,
        plugin_key: model.plugin_key,
        display_name: model.display_name,
        kind: PluginKind::from_storage_str(&model.kind),
        enabled: model.enabled,
        settings: serde_json::from_str(&model.settings).unwrap_or(serde_json::Value::Null),
        description: compiled
            .map(|c| c.description)
            .filter(|d| !d.trim().is_empty())
            .map(str::to_string),
        compiled_in: compiled.is_some(),
        settings_schema: compiled.map(|c| c.settings_schema.clone()).unwrap_or_default(),
    }
}

/// `GET /api/v1/admin/plugins` — everything installed, enabled or not,
/// ordered by display name.
pub async fn list_plugins(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<PluginListResponse>, ApiError> {
    let plugins = state
        .storage
        .list_plugins()
        .await?
        .into_iter()
        .map(plugin_to_api)
        .collect();
    Ok(Json(PluginListResponse { plugins }))
}

/// `PATCH /api/v1/admin/plugins/{key}` — toggle and/or replace settings.
///
/// Sparse in both fields, so the Apps page's on/off switch can never clobber
/// a settings document being edited in another tab, and vice versa. An empty
/// patch is refused rather than treated as a no-op success: it is always a
/// caller bug, and answering `200` would hide it.
pub async fn update_plugin(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(plugin_key): Path<String>,
    Json(req): Json<UpdatePluginRequest>,
) -> Result<Json<PluginResponse>, ApiError> {
    if req.enabled.is_none() && req.settings.is_none() {
        return Err(ApiError::BadRequest(
            "at least one of enabled, settings must be provided".to_string(),
        ));
    }

    // Settings first: if the document is rejected we must not have already
    // applied the toggle, or a failed request would leave a half-applied
    // patch behind.
    let mut updated: Option<plugins::Model> = None;
    if let Some(settings) = &req.settings {
        let encoded = serde_json::to_string(settings).map_err(|e| {
            ApiError::Internal(format!("failed to re-encode plugin settings: {e}"))
        })?;
        updated = Some(state.storage.set_plugin_settings(&plugin_key, &encoded).await?);
    }
    if let Some(enabled) = req.enabled {
        updated = Some(state.storage.set_plugin_enabled(&plugin_key, enabled).await?);
    }

    let model = match updated {
        Some(model) => model,
        // Unreachable: the empty-patch guard above already returned.
        None => {
            return Err(ApiError::Internal(
                "plugin patch applied no changes".to_string(),
            ))
        }
    };

    Ok(Json(PluginResponse {
        plugin: plugin_to_api(model),
    }))
}

/// `DELETE /api/v1/admin/plugins/{key}` — forgets a registry row whose
/// plugin this build no longer ships.
///
/// This is not an uninstall, because there is nothing to uninstall: a plugin
/// is code compiled into the binary (see `crate::plugin_seed`), so the only
/// way to take one away is to build without it. What that leaves behind is a
/// row — enabled, configured, and inert — and *that* is what this removes,
/// along with the settings document attached to it.
///
/// A plugin that is still compiled in is refused rather than deleted: the
/// next startup would re-register it anyway, so accepting the request would
/// report a removal that silently undoes itself on restart. Disabling it is
/// the operation that actually sticks, and the error says so.
pub async fn delete_plugin(
    _admin: AdminUser,
    State(state): State<AppState>,
    Path(plugin_key): Path<String>,
) -> Result<Json<EmptyResponse>, ApiError> {
    if state.storage.get_plugin(&plugin_key).await?.is_none() {
        return Err(ApiError::NotFound(format!("plugin {plugin_key}")));
    }

    if crate::plugin_seed::compiled_plugin(&plugin_key).is_some() {
        return Err(ApiError::BadRequest(format!(
            "plugin {plugin_key} is compiled into this server build, so it cannot be removed \
             here — the next startup would register it again. Disable it instead, or rebuild \
             the server without its feature."
        )));
    }

    state.storage.delete_plugin(&plugin_key).await?;
    Ok(Json(EmptyResponse {}))
}

#[cfg(test)]
mod tests {
    use storage::PluginRegistration;

    use crate::auth::AuthUser;
    use crate::test_support::test_app_state;

    use super::*;

    fn fake_admin() -> AdminUser {
        AdminUser(AuthUser {
            user_id: uuid::Uuid::new_v4(),
            is_admin: true,
        })
    }

    fn registration(key: &str, kind: &str) -> PluginRegistration {
        PluginRegistration {
            plugin_key: key.to_string(),
            display_name: "Trakt Scrobbler".to_string(),
            kind: kind.to_string(),
            enabled: true,
            settings: "{}".to_string(),
        }
    }

    #[tokio::test]
    async fn list_is_empty_on_a_fresh_server() {
        let (state, _db_dir) = test_app_state().await;
        let Json(resp) = list_plugins(fake_admin(), State(state)).await.expect("list");
        assert!(resp.plugins.is_empty());
    }

    #[tokio::test]
    async fn toggle_and_settings_are_independently_patchable() {
        let (state, _db_dir) = test_app_state().await;
        state
            .storage
            .upsert_plugin(registration("trakt", "scrobbler"))
            .await
            .expect("install");

        let Json(disabled) = update_plugin(
            fake_admin(),
            State(state.clone()),
            Path("trakt".to_string()),
            Json(UpdatePluginRequest {
                enabled: Some(false),
                settings: None,
            }),
        )
        .await
        .expect("toggle");
        assert!(!disabled.plugin.enabled);
        assert_eq!(disabled.plugin.kind, PluginKind::Scrobbler);
        assert_eq!(disabled.plugin.settings, serde_json::json!({}));

        let Json(configured) = update_plugin(
            fake_admin(),
            State(state.clone()),
            Path("trakt".to_string()),
            Json(UpdatePluginRequest {
                enabled: None,
                settings: Some(serde_json::json!({"username": "me"})),
            }),
        )
        .await
        .expect("configure");
        assert_eq!(
            configured.plugin.settings,
            serde_json::json!({"username": "me"})
        );
        assert!(
            !configured.plugin.enabled,
            "writing settings must not re-enable a disabled plugin"
        );
    }

    /// A `kind` this build has never heard of must still list and toggle —
    /// the column is deliberately un-CHECK-constrained.
    #[tokio::test]
    async fn an_unknown_kind_degrades_to_other_instead_of_failing() {
        let (state, _db_dir) = test_app_state().await;
        state
            .storage
            .upsert_plugin(registration("future", "teleporter"))
            .await
            .expect("install");

        let Json(resp) = list_plugins(fake_admin(), State(state)).await.expect("list");
        assert_eq!(resp.plugins[0].kind, PluginKind::Other);
    }

    #[tokio::test]
    async fn an_empty_patch_is_refused() {
        let (state, _db_dir) = test_app_state().await;
        state
            .storage
            .upsert_plugin(registration("trakt", "scrobbler"))
            .await
            .expect("install");

        let err = update_plugin(
            fake_admin(),
            State(state),
            Path("trakt".to_string()),
            Json(UpdatePluginRequest::default()),
        )
        .await
        .expect_err("an empty patch is always a caller bug");
        assert!(matches!(err, ApiError::BadRequest(_)));
    }

    /// The stale-row case this endpoint exists for. Nothing is compiled in
    /// under this test binary (`plugin_seed::COMPILED` is never populated
    /// here), so every row is by definition a leftover — which is exactly
    /// the state a build that dropped a plugin's Cargo feature leaves behind.
    #[tokio::test]
    async fn a_row_with_no_compiled_in_code_can_be_removed() {
        let (state, _db_dir) = test_app_state().await;
        state
            .storage
            .upsert_plugin(registration("trakt", "scrobbler"))
            .await
            .expect("install");

        let _ = delete_plugin(fake_admin(), State(state.clone()), Path("trakt".to_string()))
            .await
            .expect("remove the stale row");

        let Json(resp) = list_plugins(fake_admin(), State(state)).await.expect("list");
        assert!(resp.plugins.is_empty());
    }

    #[tokio::test]
    async fn deleting_an_unknown_plugin_is_a_404() {
        let (state, _db_dir) = test_app_state().await;
        let err = delete_plugin(
            fake_admin(),
            State(state),
            Path("never-installed".to_string()),
        )
        .await
        .expect_err("unknown key must 404");
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn patching_an_unknown_plugin_is_a_404() {
        let (state, _db_dir) = test_app_state().await;
        let err = update_plugin(
            fake_admin(),
            State(state),
            Path("not-installed".to_string()),
            Json(UpdatePluginRequest {
                enabled: Some(true),
                settings: None,
            }),
        )
        .await
        .expect_err("unknown key must 404");
        assert!(matches!(err, ApiError::NotFound(_)));
    }
}
