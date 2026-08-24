//! Creates every table in the Phase 1 data model, in FK-dependency order.
//! CHECK constraints enforce the enum-like TEXT columns; UNIQUE constraints
//! and ON DELETE CASCADE follow PHASE1_DESIGN.md's "Data model" section.

use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // ---------------------------------------------------------------
        // users — no dependencies.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("users"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(string_uniq(name("username")))
                    .col(string(name("password_hash")))
                    .col(boolean(name("is_admin")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // libraries — no dependencies.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("libraries"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(string(name("name")))
                    .col(
                        ColumnDef::new(name("item_type"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("item_type")).is_in(["movie", "show"]))
                            .to_owned(),
                    )
                    .col(timestamp_with_time_zone(name("created_at")))
                    .col(timestamp_with_time_zone(name("updated_at")))
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // library_paths — FK libraries.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("library_paths"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("library_id")))
                    .col(string(name("path")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-library_paths-library_id")
                            .from(name("library_paths"), name("library_id"))
                            .to(name("libraries"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .index(
                        Index::create()
                            .name("uq-library_paths-library_id-path")
                            .col(name("library_id"))
                            .col(name("path"))
                            .unique(),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // metadata_sources — no dependencies. Registry of provider keys.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("metadata_sources"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(string_uniq(name("key")))
                    .col(string(name("display_name")))
                    .col(boolean(name("enabled")))
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // library_provider_config — FK libraries, FK metadata_sources.key.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("library_provider_config"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("library_id")))
                    .col(string(name("source_key")))
                    .col(integer(name("priority")))
                    .col(boolean(name("enabled")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-library_provider_config-library_id")
                            .from(name("library_provider_config"), name("library_id"))
                            .to(name("libraries"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-library_provider_config-source_key")
                            .from(name("library_provider_config"), name("source_key"))
                            .to(name("metadata_sources"), name("key"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .index(
                        Index::create()
                            .name("uq-library_provider_config-library_id-source_key")
                            .col(name("library_id"))
                            .col(name("source_key"))
                            .unique(),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // media_items — FK libraries, self-FK parent_id.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("media_items"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("library_id")))
                    .col(
                        ColumnDef::new(name("item_type"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("item_type")).is_in([
                                "movie", "show", "season", "episode",
                            ]))
                            .to_owned(),
                    )
                    .col(uuid_null(name("parent_id")))
                    .col(integer_null(name("index_number")))
                    .col(integer_null(name("parent_index_number")))
                    .col(string(name("title")))
                    .col(string_null(name("sort_title")))
                    .col(text_null(name("overview")))
                    .col(integer_null(name("year")))
                    .col(integer_null(name("runtime_minutes")))
                    .col(string_null(name("primary_poster_path")))
                    .col(string_null(name("primary_backdrop_path")))
                    .col(
                        ColumnDef::new(name("match_status"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("match_status")).is_in([
                                "unmatched",
                                "needs_review",
                                "matched",
                            ]))
                            .to_owned(),
                    )
                    .col(double_null(name("match_confidence")))
                    .col(boolean(name("locked")))
                    .col(boolean(name("is_missing")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .col(timestamp_with_time_zone(name("updated_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-media_items-library_id")
                            .from(name("media_items"), name("library_id"))
                            .to(name("libraries"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-media_items-parent_id")
                            .from(name("media_items"), name("parent_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // media_files — FK media_items. 1:many, supports multiple versions.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("media_files"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_item_id")))
                    .col(string(name("path")))
                    .col(boolean(name("is_primary")))
                    .col(string_null(name("container")))
                    .col(string_null(name("video_codec")))
                    .col(string_null(name("audio_codec")))
                    .col(integer_null(name("width")))
                    .col(integer_null(name("height")))
                    .col(big_integer_null(name("bitrate_bps")))
                    .col(big_integer_null(name("duration_ms")))
                    .col(big_integer_null(name("size_bytes")))
                    .col(timestamp_with_time_zone_null(name("file_modified_at")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .col(timestamp_with_time_zone(name("updated_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-media_files-media_item_id")
                            .from(name("media_files"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // provider_matches — FK media_items, FK metadata_sources.key.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("provider_matches"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_item_id")))
                    .col(string(name("source_key")))
                    .col(string(name("external_id")))
                    .col(
                        ColumnDef::new(name("item_type"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("item_type")).is_in([
                                "movie", "show", "season", "episode",
                            ]))
                            .to_owned(),
                    )
                    .col(double(name("confidence")))
                    .col(boolean(name("is_selected")))
                    .col(json(name("normalized_payload")))
                    .col(json(name("raw_payload")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-provider_matches-media_item_id")
                            .from(name("provider_matches"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-provider_matches-source_key")
                            .from(name("provider_matches"), name("source_key"))
                            .to(name("metadata_sources"), name("key"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // metadata_field_values — one row per (item, field).
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("metadata_field_values"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_item_id")))
                    .col(string(name("field_name")))
                    .col(json(name("value")))
                    .col(
                        ColumnDef::new(name("origin"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("origin")).is_in(["provider", "manual"]))
                            .to_owned(),
                    )
                    .col(string_null(name("source_key")))
                    .col(uuid_null(name("provider_match_id")))
                    .col(boolean(name("locked")))
                    .col(uuid_null(name("updated_by")))
                    .col(timestamp_with_time_zone(name("updated_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-metadata_field_values-media_item_id")
                            .from(name("metadata_field_values"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-metadata_field_values-source_key")
                            .from(name("metadata_field_values"), name("source_key"))
                            .to(name("metadata_sources"), name("key"))
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-metadata_field_values-provider_match_id")
                            .from(name("metadata_field_values"), name("provider_match_id"))
                            .to(name("provider_matches"), name("id"))
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-metadata_field_values-updated_by")
                            .from(name("metadata_field_values"), name("updated_by"))
                            .to(name("users"), name("id"))
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .index(
                        Index::create()
                            .name("uq-metadata_field_values-item-field")
                            .col(name("media_item_id"))
                            .col(name("field_name"))
                            .unique(),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // metadata_field_history — audit trail.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("metadata_field_history"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_item_id")))
                    .col(string(name("field_name")))
                    .col(
                        ColumnDef::new(name("change_kind"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("change_kind")).is_in([
                                "created",
                                "updated",
                                "manual_override",
                                "locked",
                                "unlocked",
                                "rescan_skipped_locked",
                            ]))
                            .to_owned(),
                    )
                    .col(json_null(name("old_value")))
                    .col(json_null(name("new_value")))
                    .col(string_null(name("source_key")))
                    .col(uuid_null(name("changed_by")))
                    .col(timestamp_with_time_zone(name("changed_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-metadata_field_history-media_item_id")
                            .from(name("metadata_field_history"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-metadata_field_history-changed_by")
                            .from(name("metadata_field_history"), name("changed_by"))
                            .to(name("users"), name("id"))
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // artwork — parallel to metadata_field_values, image-specific.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("artwork"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_item_id")))
                    .col(
                        ColumnDef::new(name("image_type"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("image_type")).is_in([
                                "poster", "backdrop", "thumb", "banner", "logo",
                            ]))
                            .to_owned(),
                    )
                    .col(string(name("local_path")))
                    .col(string_null(name("source_key")))
                    .col(string_null(name("source_url")))
                    .col(integer_null(name("width")))
                    .col(integer_null(name("height")))
                    .col(boolean(name("is_selected")))
                    .col(boolean(name("locked")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-artwork-media_item_id")
                            .from(name("artwork"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-artwork-source_key")
                            .from(name("artwork"), name("source_key"))
                            .to(name("metadata_sources"), name("key"))
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // subtitles — embedded/sidecar/downloaded.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("subtitles"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_item_id")))
                    .col(uuid_null(name("media_file_id")))
                    .col(
                        ColumnDef::new(name("origin"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("origin")).is_in([
                                "embedded",
                                "sidecar",
                                "downloaded",
                            ]))
                            .to_owned(),
                    )
                    .col(string(name("language")))
                    .col(string_null(name("path")))
                    .col(big_integer(name("sync_offset_ms")))
                    .col(string_null(name("provider_key")))
                    .col(string_null(name("provider_external_id")))
                    .col(boolean(name("is_default")))
                    .col(boolean(name("is_forced")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-subtitles-media_item_id")
                            .from(name("subtitles"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-subtitles-media_file_id")
                            .from(name("subtitles"), name("media_file_id"))
                            .to(name("media_files"), name("id"))
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // scan_jobs — FK libraries.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("scan_jobs"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("library_id")))
                    .col(
                        ColumnDef::new(name("status"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("status")).is_in([
                                "pending",
                                "running",
                                "completed",
                                "failed",
                            ]))
                            .to_owned(),
                    )
                    .col(integer(name("items_found")))
                    .col(integer(name("items_created")))
                    .col(integer(name("items_updated")))
                    .col(integer(name("items_failed")))
                    .col(timestamp_with_time_zone(name("started_at")))
                    .col(timestamp_with_time_zone_null(name("finished_at")))
                    .col(text_null(name("error")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-scan_jobs-library_id")
                            .from(name("scan_jobs"), name("library_id"))
                            .to(name("libraries"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // scan_job_items — FK scan_jobs, FK media_items (nullable).
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("scan_job_items"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("scan_job_id")))
                    .col(uuid_null(name("media_item_id")))
                    .col(string(name("file_path")))
                    .col(
                        ColumnDef::new(name("outcome"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("outcome")).is_in([
                                "created",
                                "updated",
                                "unchanged",
                                "matched",
                                "needs_review",
                                "skipped_locked",
                                "failed",
                            ]))
                            .to_owned(),
                    )
                    .col(text_null(name("detail")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-scan_job_items-scan_job_id")
                            .from(name("scan_job_items"), name("scan_job_id"))
                            .to(name("scan_jobs"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-scan_job_items-media_item_id")
                            .from(name("scan_job_items"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // watch_state — one row per (user, media_item), composite PK.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("watch_state"))
                    .if_not_exists()
                    .col(uuid(name("user_id")))
                    .col(uuid(name("media_item_id")))
                    .col(big_integer(name("playback_position_ms")))
                    .col(boolean(name("watched")))
                    .col(timestamp_with_time_zone_null(name("watched_at")))
                    .col(timestamp_with_time_zone_null(name("last_played_at")))
                    .col(integer(name("completed_count")))
                    .col(
                        ColumnDef::new(name("status"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("status")).is_in([
                                "in_progress",
                                "completed",
                                "abandoned",
                            ]))
                            .to_owned(),
                    )
                    .primary_key(
                        Index::create()
                            .col(name("user_id"))
                            .col(name("media_item_id")),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-watch_state-user_id")
                            .from(name("watch_state"), name("user_id"))
                            .to(name("users"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-watch_state-media_item_id")
                            .from(name("watch_state"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // watchlist — (user_id, media_item_id, added_at), composite PK.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("watchlist"))
                    .if_not_exists()
                    .col(uuid(name("user_id")))
                    .col(uuid(name("media_item_id")))
                    .col(timestamp_with_time_zone(name("added_at")))
                    .primary_key(
                        Index::create()
                            .col(name("user_id"))
                            .col(name("media_item_id")),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-watchlist-user_id")
                            .from(name("watchlist"), name("user_id"))
                            .to(name("users"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-watchlist-media_item_id")
                            .from(name("watchlist"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // user_preferences — (user_id, key) -> value jsonb, composite PK.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("user_preferences"))
                    .if_not_exists()
                    .col(uuid(name("user_id")))
                    .col(string(name("key")))
                    .col(json(name("value")))
                    .primary_key(Index::create().col(name("user_id")).col(name("key")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-user_preferences-user_id")
                            .from(name("user_preferences"), name("user_id"))
                            .to(name("users"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // skip_segments — intro/credits/recap markers.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("skip_segments"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_item_id")))
                    .col(
                        ColumnDef::new(name("segment_type"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("segment_type")).is_in([
                                "intro", "credits", "recap",
                            ]))
                            .to_owned(),
                    )
                    .col(big_integer(name("start_ms")))
                    .col(big_integer(name("end_ms")))
                    .col(
                        ColumnDef::new(name("source"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("source")).is_in(["auto_detected", "user"]))
                            .to_owned(),
                    )
                    .col(double_null(name("confidence")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-skip_segments-media_item_id")
                            .from(name("skip_segments"), name("media_item_id"))
                            .to(name("media_items"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // trickplay_sprites — scrub-bar preview thumbnails.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("trickplay_sprites"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("media_file_id")))
                    .col(big_integer(name("interval_ms")))
                    .col(string(name("sprite_sheet_path")))
                    .col(integer(name("tile_width")))
                    .col(integer(name("tile_height")))
                    .col(integer(name("tile_count")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-trickplay_sprites-media_file_id")
                            .from(name("trickplay_sprites"), name("media_file_id"))
                            .to(name("media_files"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // ---------------------------------------------------------------
        // linked_accounts — one per (user, service). Tokens encrypted at rest.
        // ---------------------------------------------------------------
        manager
            .create_table(
                Table::create()
                    .table(name("linked_accounts"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(uuid(name("user_id")))
                    .col(
                        ColumnDef::new(name("service"))
                            .string()
                            .not_null()
                            .check(Expr::col(name("service")).is_in(["youtube", "twitch"]))
                            .to_owned(),
                    )
                    .col(string(name("external_account_id")))
                    .col(string(name("display_name")))
                    .col(blob(name("access_token_enc")))
                    .col(blob(name("refresh_token_enc")))
                    .col(timestamp_with_time_zone_null(name("token_expires_at")))
                    .col(string(name("scopes")))
                    .col(timestamp_with_time_zone(name("linked_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-linked_accounts-user_id")
                            .from(name("linked_accounts"), name("user_id"))
                            .to(name("users"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .index(
                        Index::create()
                            .name("uq-linked_accounts-user_id-service")
                            .col(name("user_id"))
                            .col(name("service"))
                            .unique(),
                    )
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Reverse dependency order.
        for table in [
            "linked_accounts",
            "trickplay_sprites",
            "skip_segments",
            "user_preferences",
            "watchlist",
            "watch_state",
            "scan_job_items",
            "scan_jobs",
            "subtitles",
            "artwork",
            "metadata_field_history",
            "metadata_field_values",
            "provider_matches",
            "media_files",
            "media_items",
            "library_provider_config",
            "metadata_sources",
            "library_paths",
            "libraries",
            "users",
        ] {
            manager
                .drop_table(Table::drop().table(name(table)).if_exists().to_owned())
                .await?;
        }
        Ok(())
    }
}
