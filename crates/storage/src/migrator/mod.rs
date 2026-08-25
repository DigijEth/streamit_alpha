//! SeaORM migrator. `sea-orm-migration`'s DDL is backend-aware per
//! connection (SQLite vs. Postgres), so this one migration tree serves both
//! backends the user can pick at setup time — see PHASE1_DESIGN.md's
//! "Storage engine: SeaORM" decision.

use sea_orm_migration::prelude::*;

mod m20250101_000001_initial_schema;
mod m20250102_000001_playback_sessions;
mod m20250103_000001_app_settings;
mod m20250104_000001_libraries_allow_game;
mod m20250105_000001_users_password_hash_nullable;
mod m20250106_000001_media_files_stereo_format;
mod m20250107_000001_devices;
mod m20250108_000001_plugins;
mod m20250109_000001_rom_files;
mod m20250110_000001_dedupe_scans;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20250101_000001_initial_schema::Migration),
            Box::new(m20250102_000001_playback_sessions::Migration),
            Box::new(m20250103_000001_app_settings::Migration),
            Box::new(m20250104_000001_libraries_allow_game::Migration),
            Box::new(m20250105_000001_users_password_hash_nullable::Migration),
            Box::new(m20250106_000001_media_files_stereo_format::Migration),
            Box::new(m20250107_000001_devices::Migration),
            Box::new(m20250108_000001_plugins::Migration),
            Box::new(m20250109_000001_rom_files::Migration),
            Box::new(m20250110_000001_dedupe_scans::Migration),
        ]
    }
}
