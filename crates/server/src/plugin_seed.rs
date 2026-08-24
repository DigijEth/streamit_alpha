//! Reconciles the `plugins` table with what this binary was actually built
//! with, and remembers the result for the admin Apps page.
//!
//! StreamIt's plugins are Rust trait objects compiled into the server
//! (PHASE1_DESIGN.md decision #10: "compile-time trait-object registry, not
//! WASM/dynamic loading"; CHANNELNOW_DESIGN.md: "compile-time gating, not
//! just runtime toggle"). There is no loader, no plugin directory, and no
//! install endpoint — a plugin exists because a Cargo feature put it in the
//! binary. What the `plugins` table adds on top is the *second* axis:
//! whether a compiled-in plugin is switched on, and how it is configured.
//! Those two facts must outlive a restart, which is why they live in the DB
//! rather than in the registry.
//!
//! So startup does the only "install" step that is meaningful here:
//! [`register_compiled_plugins`] walks [`PluginRegistry::all`] and upserts a
//! row per plugin, then caches each plugin's live description and settings
//! schema in [`COMPILED`] so the admin routes can answer "is there still
//! code behind this row?" without a second pass over the registry.
//!
//! **Rows can outlive their code.** Dropping a Cargo feature leaves the row
//! behind — enabled, configured, and inert. That is the one case where
//! "remove this plugin" is a real operation (see
//! `routes::plugins::delete_plugin`), and it is the only removal the server
//! offers: deleting a row whose plugin is still compiled in would simply be
//! re-created by the next startup.
//!
//! **On dynamic loading.** The clean path, if it is ever wanted, is a host
//! ABI rather than `dlopen`-ing Rust `dyn Trait` objects (which have no
//! stable ABI across compilers, so a "plugin" built by anything but this
//! exact toolchain would be undefined behaviour): compile plugins to
//! WASM/WASI components against a narrow host interface, and give this
//! module a second source that scans a plugin directory and registers what
//! it finds under the same `plugins` rows. Every surface below — the table,
//! the registration struct, the admin routes — was written to accept a
//! second source without changing shape. Nothing here half-implements it.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use api_types::PluginSettingField;
use plugin_api::PluginRegistry;
use storage::{PluginRegistration, PluginRepository, StreamitStorage};

/// The live half of a plugin's identity — the part that belongs to the code
/// currently loaded rather than to its database row.
pub struct CompiledPlugin {
    pub description: &'static str,
    pub settings_schema: Vec<PluginSettingField>,
}

/// Populated exactly once, by [`register_compiled_plugins`] at startup.
///
/// A process-global rather than a field on `AppState` because it is a
/// property of the *binary*, not of a server instance: it cannot change while
/// the process lives, and every `AppState` in the process necessarily shares
/// it. Tests that never call `register_compiled_plugins` see an empty map,
/// which reads correctly as "this build ships no plugins".
static COMPILED: OnceLock<BTreeMap<String, CompiledPlugin>> = OnceLock::new();

/// What this build ships under `plugin_key`, or `None` when the key belongs
/// to a row with no code behind it.
pub fn compiled_plugin(plugin_key: &str) -> Option<&'static CompiledPlugin> {
    COMPILED.get()?.get(plugin_key)
}

/// Registers every compiled-in plugin and caches its live metadata.
///
/// Returns the keys that should actually run — compiled in *and* enabled in
/// the DB — for `main` to feed to [`PluginRegistry::enabled_plugins`]. Doing
/// the read here (rather than letting `main` re-query) keeps a single
/// ordering guarantee in one place: a plugin's row always exists before
/// anything asks whether it is enabled, so a first-ever startup enables new
/// plugins in the same run that registers them instead of needing a second
/// restart.
///
/// A newly registered plugin defaults to enabled because compiling it in
/// *is* the opt-in — the Cargo feature is the deliberate act, and requiring a
/// second toggle afterwards would only surprise the operator who added it.
/// Re-registration never re-enables a plugin an admin has switched off (see
/// `storage::PluginRepository::upsert_plugin`).
pub async fn register_compiled_plugins(
    storage: &StreamitStorage,
    registry: &PluginRegistry,
) -> anyhow::Result<Vec<String>> {
    let mut manifest = BTreeMap::new();

    for plugin in registry.all() {
        let key = plugin.key();

        // A non-object default is a plugin bug, not an operator problem, and
        // must not be able to stop the server booting — the plugin gets an
        // empty document and a warning it can act on.
        let default_settings = match plugin.default_settings() {
            value @ serde_json::Value::Object(_) => value,
            other => {
                tracing::warn!(
                    plugin = key,
                    got = %other,
                    "plugin default_settings() is not a JSON object; registering with {{}}"
                );
                serde_json::Value::Object(serde_json::Map::new())
            }
        };

        storage
            .upsert_plugin(PluginRegistration {
                plugin_key: key.to_string(),
                display_name: plugin.display_name().to_string(),
                kind: plugin.kind().as_storage_str().to_string(),
                enabled: true,
                settings: default_settings.to_string(),
            })
            .await?;

        manifest.insert(
            key.to_string(),
            CompiledPlugin {
                description: plugin.description(),
                settings_schema: plugin.settings_schema(),
            },
        );
    }

    let compiled_keys = manifest.keys().cloned().collect::<std::collections::HashSet<_>>();

    // Ignore a second `set` rather than panicking: only `main` calls this,
    // but a test harness booting two servers in one process would otherwise
    // abort the second one over a value that is identical by construction.
    // Everything below reads `compiled_keys` instead of the global for the
    // same reason — this call's answer must depend only on this call's
    // registry.
    let _ = COMPILED.set(manifest);

    let mut enabled = Vec::new();
    for row in storage.list_plugins().await? {
        if !compiled_keys.contains(&row.plugin_key) {
            // Invisible until someone opens the Apps page, so say it once at
            // startup: this row is inert and is the only kind an admin can
            // actually delete.
            tracing::info!(
                plugin = %row.plugin_key,
                "plugins row has no compiled-in code in this build; it will not run \
                 (removable from the admin Apps page)"
            );
            continue;
        }
        if row.enabled {
            enabled.push(row.plugin_key);
        }
    }

    Ok(enabled)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use api_types::PluginKind;
    use axum::Router;
    use plugin_api::{AppState, MigrationTrait, PluginContext, ServerPlugin};

    use super::*;

    struct DemoPlugin;

    #[async_trait::async_trait]
    impl ServerPlugin for DemoPlugin {
        fn key(&self) -> &'static str {
            "demo"
        }
        fn display_name(&self) -> &'static str {
            "Demo"
        }
        fn kind(&self) -> PluginKind {
            PluginKind::Integration
        }
        fn description(&self) -> &'static str {
            "A test plugin."
        }
        fn migrations(&self) -> Vec<Box<dyn MigrationTrait>> {
            vec![]
        }
        fn routes(&self) -> Router<AppState> {
            Router::new()
        }
        async fn on_startup(&self, _ctx: &PluginContext) -> anyhow::Result<()> {
            Ok(())
        }
    }

    /// The whole point of the DB half: an admin's "off" must survive the
    /// restart that re-registers the plugin.
    #[tokio::test]
    async fn a_disabled_plugin_is_not_returned_as_enabled_after_re_registration() {
        let (state, _db_dir) = crate::test_support::test_app_state().await;
        let mut registry = PluginRegistry::new();
        registry.register(Arc::new(DemoPlugin));

        let enabled = register_compiled_plugins(&state.storage, &registry)
            .await
            .expect("first startup");
        assert_eq!(enabled, vec!["demo".to_string()]);

        state
            .storage
            .set_plugin_enabled("demo", false)
            .await
            .expect("admin switches it off");

        let enabled = register_compiled_plugins(&state.storage, &registry)
            .await
            .expect("restart");
        assert!(
            enabled.is_empty(),
            "re-registration must not resurrect a plugin the admin disabled"
        );
    }

    /// A row whose plugin was dropped from the build must never be reported
    /// as something to start.
    #[tokio::test]
    async fn a_row_without_compiled_in_code_is_never_enabled() {
        let (state, _db_dir) = crate::test_support::test_app_state().await;
        state
            .storage
            .upsert_plugin(PluginRegistration {
                plugin_key: "removed-in-this-build".to_string(),
                display_name: "Gone".to_string(),
                kind: "integration".to_string(),
                enabled: true,
                settings: "{}".to_string(),
            })
            .await
            .expect("row left by an older build");

        let enabled = register_compiled_plugins(&state.storage, &PluginRegistry::new())
            .await
            .expect("startup");
        assert!(enabled.is_empty());
    }
}
