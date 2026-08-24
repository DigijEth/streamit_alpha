//! [`PluginRegistry`] — the collection `server` builds at startup from
//! whichever plugins were compiled in (CHANNELNOW_DESIGN.md's "Compile-time
//! gating, not just runtime toggle": a plugin is included in the binary via
//! a Cargo feature, then independently switched on/off at runtime via
//! server config).

use std::sync::Arc;

use crate::plugin::ServerPlugin;

/// Holds every compiled-in [`ServerPlugin`]. `server` registers one entry
/// per feature-gated plugin crate at startup (see CHANNELNOW_DESIGN.md's
/// `server/src/main.rs` sketch: `registry.register(channelnow::plugin())`
/// behind `#[cfg(feature = "channelnow")]`), then asks for the
/// config-enabled subset before running migrations / mounting routes /
/// calling `on_startup`.
#[derive(Default)]
pub struct PluginRegistry {
    plugins: Vec<Arc<dyn ServerPlugin>>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self { plugins: Vec::new() }
    }

    /// Adds a compiled-in plugin to the registry. Does not check
    /// enablement — that happens later, per-startup, via
    /// [`PluginRegistry::enabled_plugins`], since "compiled in" and
    /// "currently enabled" are deliberately separate axes (Cargo feature
    /// vs. `plugins.<key>.enabled` config).
    pub fn register(&mut self, plugin: Arc<dyn ServerPlugin>) {
        self.plugins.push(plugin);
    }

    /// Every compiled-in plugin, regardless of config-enabled state.
    pub fn all(&self) -> &[Arc<dyn ServerPlugin>] {
        &self.plugins
    }

    /// Filters down to only the plugins `is_enabled` approves of, keyed by
    /// [`ServerPlugin::key`].
    ///
    /// Takes a predicate rather than a concrete config type: `config`
    /// (PHASE1_DESIGN.md's "layered config (file/env)" crate) is still an
    /// empty stub at the point this crate was implemented, and `plugin-api`
    /// shouldn't have to know its schema anyway — `server` is the one
    /// place both `PluginRegistry` and the real config type meet, so it's
    /// the one place that should translate `plugins.<key>.enabled` lookups
    /// into this predicate, e.g.
    /// `registry.enabled_plugins(|key| config.plugins.get(key).map_or(false, |p| p.enabled))`.
    pub fn enabled_plugins<F>(&self, is_enabled: F) -> Vec<Arc<dyn ServerPlugin>>
    where
        F: Fn(&str) -> bool,
    {
        self.plugins
            .iter()
            .filter(|plugin| is_enabled(plugin.key()))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use sea_orm_migration::prelude::MigrationTrait;

    use super::*;
    use crate::{AppState, PluginContext};

    /// Minimal test-only `ServerPlugin` — no real migrations/routes/startup
    /// behavior, just enough surface to exercise `PluginRegistry` itself.
    struct FakePlugin {
        key: &'static str,
    }

    #[async_trait::async_trait]
    impl ServerPlugin for FakePlugin {
        fn key(&self) -> &'static str {
            self.key
        }

        fn display_name(&self) -> &'static str {
            "Fake Plugin"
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

    #[test]
    fn register_makes_plugin_retrievable_via_all() {
        let mut registry = PluginRegistry::new();
        registry.register(Arc::new(FakePlugin { key: "fake" }));

        let all = registry.all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].key(), "fake");
        assert_eq!(all[0].display_name(), "Fake Plugin");
    }

    #[test]
    fn enabled_plugins_includes_and_excludes_by_config_flag() {
        let mut registry = PluginRegistry::new();
        registry.register(Arc::new(FakePlugin { key: "alpha" }));
        registry.register(Arc::new(FakePlugin { key: "beta" }));

        // Mock config: only "alpha" is enabled (mirrors
        // `plugins.<key>.enabled` lookups `server` will do for real).
        let enabled_keys = ["alpha"];
        let enabled = registry.enabled_plugins(|key| enabled_keys.contains(&key));

        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].key(), "alpha");
    }

    #[test]
    fn enabled_plugins_excludes_everything_when_predicate_rejects_all() {
        let mut registry = PluginRegistry::new();
        registry.register(Arc::new(FakePlugin { key: "alpha" }));

        let enabled = registry.enabled_plugins(|_| false);
        assert!(enabled.is_empty());
    }

    /// `PluginRegistry::register` currently performs no duplicate-key check:
    /// registering two plugins under the same key silently keeps both. This
    /// test pins down that (footgun) behavior so a future change to reject
    /// or dedupe duplicates is a deliberate, visible decision rather than an
    /// accidental behavior change that only shows up as this test failing.
    #[test]
    fn register_allows_duplicate_keys_without_warning_or_error() {
        let mut registry = PluginRegistry::new();
        registry.register(Arc::new(FakePlugin { key: "dup" }));
        registry.register(Arc::new(FakePlugin { key: "dup" }));

        let all = registry.all();
        assert_eq!(
            all.len(),
            2,
            "registering a duplicate key currently keeps both entries (no rejection, no last-wins dedup)"
        );
        assert!(all.iter().all(|p| p.key() == "dup"));

        // The collision surfaces downstream too: a config-enabled lookup for
        // "dup" returns *both* plugins, i.e. both would have their routes
        // mounted / migrations run / `on_startup` called by `server`.
        let enabled = registry.enabled_plugins(|key| key == "dup");
        assert_eq!(enabled.len(), 2);
    }
}
