//! Adds `playback_sessions` — one row per playback session (`POST
//! /playback/sessions` in PHASE1_DESIGN.md's HTTP API surface), the
//! `streaming` crate's session-lifecycle table. Kept as its own migration
//! (rather than folded into the initial schema) since it lands after that
//! migration was already applied by earlier phases of the build.

use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(name("playback_sessions"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("user_id")))
                    .col(uuid(name("media_item_id")))
                    .col(uuid(name("media_file_id")))
                    .col(
                        ColumnDef::new(name("decision"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("decision")).is_in(["direct_play", "transcode"]))
                            .to_owned(),
                    )
                    .col(string_null(name("transcode_profile_name")))
                    .col(boolean(name("incognito")))
                    .col(
                        ColumnDef::new(name("status"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("status")).is_in(["active", "stopped"]))
                            .to_owned(),
                    )
                    .col(big_integer(name("position_ms")))
                    .col(timestamp_with_time_zone(name("started_at")))
                    .col(timestamp_with_time_zone(name("last_heartbeat_at")))
                    .col(timestamp_with_time_zone_null(name("stopped_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-playback_sessions-user_id")
                            .from(name("playback_sessions"), name("user_id"))
                            .to(name("users"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-playback_sessions-media_item_id")
                            .from(name("playback_sessions"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-playback_sessions-media_file_id")
                            .from(name("playback_sessions"), name("media_file_id"))
                            .to(name("media_files"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // Plain (non-unique) indexes must be created via `create_index`, not
        // chained onto `Table::create()` via `.index(...)` — that only
        // produces valid DDL for a *unique* index (sea-query emits it as an
        // inline `CONSTRAINT ... UNIQUE (...)`), since a table-level
        // constraint clause requires a constraint keyword. Chaining a plain
        // index the same way instead emits a bare `CONSTRAINT "name" (cols)`
        // with no keyword, which is invalid DDL — SQLite rejects it outright
        // ("near '(': syntax error"); Postgres's inline `CREATE TABLE`
        // constraint grammar has no unkeyworded plain-index form either.
        manager
            .create_index(
                Index::create()
                    .name("ix-playback_sessions-user_id-status")
                    .table(name("playback_sessions"))
                    .col(name("user_id"))
                    .col(name("status"))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("ix-playback_sessions-status-last_heartbeat_at")
                    .table(name("playback_sessions"))
                    .col(name("status"))
                    .col(name("last_heartbeat_at"))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(name("playback_sessions"))
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}
