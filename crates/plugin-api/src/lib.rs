//! `ServerPlugin` trait + registry — the plugin boundary described in
//! CHANNELNOW_DESIGN.md's "Plugin architecture" section (added to the
//! workspace alongside the YouTube/Twitch work per PHASE1_DESIGN.md's
//! "Cargo workspace layout": `plugin-api/  # ServerPlugin trait + registry
//! — see CHANNELNOW_DESIGN.md for the first real plugin`).
//!
//! `core` (i.e. `server`) depends on this crate; no specific plugin crate
//! does. This crate has zero plugins registered in it — it is only the
//! trait/registry machinery that future plugin crates (`channelnow` and,
//! per CHANNELNOW_DESIGN.md's closing note, eventually an emulation-core
//! plugin) will implement against and that `server` will assemble a
//! [`PluginRegistry`] from.
//!
//! See [`state`] for the `AppState` placeholder situation — not the real
//! thing yet, flagged clearly there for the integration stage.

mod context;
mod plugin;
pub mod providers;
mod registry;
mod state;

pub use context::{JobScheduler, PluginContext};
pub use plugin::ServerPlugin;

/// Re-exported because [`ServerPlugin::migrations`] names it: an implementor
/// would otherwise have to add its own `sea-orm-migration` dependency and
/// keep that version in lockstep with this crate's, and a mismatch would
/// surface as a confusing "expected `MigrationTrait`, found `MigrationTrait`"
/// error rather than as the version conflict it is.
pub use sea_orm_migration::prelude::MigrationTrait;
pub use providers::ProviderState;
pub use registry::PluginRegistry;
pub use state::AppState;
