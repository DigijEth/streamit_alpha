//! Adds `plugins` — the registry backing the admin "Apps / Plugins" page.
//!
//! One row per installed plugin/app, keyed by a stable `plugin_key` the
//! plugin itself declares (same convention as `metadata_sources.key`, which
//! this table deliberately mirrors rather than reuses: a metadata source is
//! one *kind* of plugin, and folding arbitrary app settings into that
//! provider-shaped table would have forced every non-provider app to
//! masquerade as a provider).
//!
//! `settings` is a JSON document stored as TEXT, not a `json`/`jsonb`
//! column: its shape is owned entirely by the individual plugin, the server
//! never queries *into* it, and TEXT keeps the schema identical on SQLite
//! and Postgres — the same reasoning as `app_settings.value` (see
//! `m20250103_000001_app_settings`).

use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(name("plugins"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(string_uniq(name("plugin_key")))
                    .col(string(name("display_name")))
                    .col(string(name("kind")))
                    .col(boolean(name("enabled")))
                    .col(text(name("settings")))
                    .col(timestamp_with_time_zone(name("installed_at")))
                    .col(timestamp_with_time_zone(name("updated_at")))
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("ix-plugins-kind")
                    .table(name("plugins"))
                    .col(name("kind"))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(name("plugins")).if_exists().to_owned())
            .await
    }
}
