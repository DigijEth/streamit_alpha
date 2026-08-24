//! Adds `app_settings` — a generic global key/value store for
//! application-level configuration (e.g. provider API keys under
//! `"provider.<name>.<field>"` keys, PHASE1_DESIGN.md's `/api/v1/admin`
//! "provider config/API keys" surface). Deliberately plain TEXT/TEXT/TEXT
//! columns (no `json`/`jsonb`, no `timestamp_with_time_zone`) so the schema
//! stays trivially portable and callers own their own value encoding — see
//! `entities::app_settings`'s doc comment. Kept as its own migration (rather
//! than folded into the initial schema), same rationale as
//! `m20250102_000001_playback_sessions`.

use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(name("app_settings"))
                    .if_not_exists()
                    .col(text(name("key")).primary_key())
                    .col(text(name("value")))
                    .col(text(name("updated_at")))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(name("app_settings")).if_exists().to_owned())
            .await
    }
}
