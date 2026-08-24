//! The [`ServerPlugin`] trait itself — see CHANNELNOW_DESIGN.md's "Plugin
//! architecture" section. A plugin owns a whole feature end to end: its own
//! migrations, its own routes (mounted at their natural path, not forced
//! under a `/plugins/` prefix), and its own background jobs. `server` only
//! ever talks to a plugin through this interface — it never references a
//! plugin's tables or routes directly.

use api_types::{PluginKind, PluginSettingField};
use axum::Router;
use sea_orm_migration::prelude::MigrationTrait;

use crate::context::PluginContext;
use crate::state::AppState;

/// A whole pluggable server feature (ChannelNow is the first real
/// implementor — see CHANNELNOW_DESIGN.md). Implementors are expected to be
/// cheap to construct and stored behind `Arc` in a [`crate::PluginRegistry`],
/// hence `Send + Sync`.
#[async_trait::async_trait]
pub trait ServerPlugin: Send + Sync {
    /// Stable identifier, e.g. `"channelnow"`. Used for config lookups
    /// (`plugins.<key>.enabled`) and logging — must be unique across every
    /// registered plugin.
    fn key(&self) -> &'static str;

    /// Human-readable name for admin UI / logs, e.g. `"ChannelNow"`.
    fn display_name(&self) -> &'static str;

    /// Coarse category, purely for grouping on the admin Apps page. Defaulted
    /// (like the two below) so adding these to the trait didn't break the
    /// contract every existing implementor was written against — a plugin
    /// that says nothing lands in [`api_types::PluginKind::Other`], which is
    /// exactly the honest answer.
    fn kind(&self) -> PluginKind {
        PluginKind::Other
    }

    /// One or two sentences on what this plugin does, shown next to it on the
    /// admin Apps page.
    ///
    /// Read live from the running code rather than stored alongside the
    /// plugin's `plugins` row on purpose: a description describes the version
    /// that is actually loaded, so a row left behind by a build that shipped
    /// this plugin must not keep describing itself once the plugin is gone.
    fn description(&self) -> &'static str {
        ""
    }

    /// Keys inside this plugin's settings document that the admin UI should
    /// render as real form controls.
    ///
    /// Declaring nothing is fine and is the default: the Apps page always
    /// offers a raw-JSON editor for the whole document, so a plugin only
    /// declares fields to spare its operator from hand-writing JSON. The
    /// server never validates a submitted document against this — only the
    /// plugin knows what a valid document means, so only the plugin can
    /// meaningfully reject one (at `on_startup`, where it already reads it).
    fn settings_schema(&self) -> Vec<PluginSettingField> {
        Vec::new()
    }

    /// The settings document a freshly-registered plugin starts with, before
    /// an operator has touched it. Must be a JSON object; anything else is
    /// stored as `{}` rather than failing the plugin's registration, since a
    /// bad default is a plugin bug that should not stop the server booting.
    ///
    /// Only ever applied at first registration — re-registering on a later
    /// startup deliberately leaves a configured document alone (see
    /// `storage::PluginRepository::upsert_plugin`), so changing this value
    /// does not reconfigure existing installs.
    fn default_settings(&self) -> serde_json::Value {
        serde_json::Value::Object(serde_json::Map::new())
    }

    /// This plugin's own migrations only — never touches core tables.
    /// `server` runs these for enabled plugins alongside the core
    /// migrator, per PHASE1_DESIGN.md's "Storage engine: SeaORM" decision
    /// (SeaORM's migrator emits backend-aware DDL per connection, so this
    /// works unchanged against both SQLite and Postgres).
    fn migrations(&self) -> Vec<Box<dyn MigrationTrait>>;

    /// This plugin's routes, mounted into the main router at their natural
    /// path (e.g. `/api/v1/channels`) — plugin-ness is a build/runtime
    /// modularity concern, not something the API consumer needs to know
    /// about.
    fn routes(&self) -> Router<AppState>;

    /// Called once at server startup for every enabled plugin, after its
    /// migrations have run and its routes are mounted. This is where a
    /// plugin spawns its periodic background work (Twitch polling, SM runs)
    /// via [`PluginContext::jobs`].
    async fn on_startup(&self, ctx: &PluginContext) -> anyhow::Result<()>;
}
