//! Test-only helpers shared by this crate's unit tests (`auth`'s and
//! `routes::setup`'s `#[cfg(test)] mod tests`). Not compiled into the
//! `streamit_server` binary — this whole file is `#![cfg(test)]`.
//!
//! Builds a real [`plugin_api::AppState`] against a throwaway, migrated
//! SQLite database in a tempdir, mirroring `crates/server/src/main.rs`'s
//! production wiring and
//! `crates/integration-tests/tests/correction_workflow.rs`'s `spawn_app`
//! helper — same pattern, scoped down for handler-level unit tests instead
//! of a full HTTP harness.

#![cfg(test)]

use std::sync::Arc;

use config::{AppConfig, ServerMode};
use metadata::ProviderRegistry;
use plugin_api::providers::{providers_cell, ProviderState};
use plugin_api::AppState;
use storage::StreamitStorage;
use subtitles::SubtitleProviderRegistry;

/// Spins up a fresh, migrated SQLite database in a tempdir and wraps it in
/// a real `AppState`. The returned `TempDir` must be kept alive for as long
/// as the `AppState`/its `storage` handle is used — the backing SQLite file
/// is deleted when it drops.
pub(crate) async fn test_app_state() -> (AppState, tempfile::TempDir) {
    let db_dir = tempfile::tempdir().expect("create temp db dir");
    let db_path = db_dir.path().join("test.db");
    let database_url = format!("sqlite://{}?mode=rwc", db_path.to_string_lossy());

    let storage = StreamitStorage::connect(&database_url)
        .await
        .expect("connect to sqlite");
    storage.migrate().await.expect("run migrations");

    let provider_state = ProviderState {
        metadata_registry: Arc::new(ProviderRegistry::new()),
        subtitle_registry: Arc::new(SubtitleProviderRegistry::new()),
        youtube: None,
        twitch: None,
    };

    let state = AppState {
        storage,
        config: AppConfig::default(),
        effective_server_mode: ServerMode::Local,
        bound_port: AppConfig::default().server.port,
        providers: providers_cell(provider_state),
        jwt_secret: Arc::from(b"unit-test-not-a-real-secret".as_slice()),
        access_token_ttl_seconds: 3600,
        refresh_token_ttl_seconds: 86_400,
        transcode_cache_dir: db_dir.path().join("transcode-cache"),
        trickplay_cache_dir: db_dir.path().join("trickplay-cache"),
        subtitle_download_dir: db_dir.path().join("subtitles"),
        analysis_scratch_dir: db_dir.path().join("analysis-scratch"),
        linked_accounts_key: None,
    };

    (state, db_dir)
}
