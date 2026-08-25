//! Makes a ROM library storable: widens the `item_type` CHECK on
//! `media_items` and `provider_matches` to accept `'game'`, and adds
//! `rom_files` — the game-identity record for one ROM file.
//!
//! # Why a companion table and not more columns on `media_files`
//!
//! `media_files` is video-shaped: `video_codec`, `width`, `height`,
//! `bitrate_bps`, `duration_ms`, `stereo_format`. None of those mean
//! anything for a cartridge dump or a disc image, and none of the six
//! columns a ROM needs (`system`, `game_id`, `region`, `content_hash`,
//! `identified`, `players`) mean anything for a movie. Folding them into
//! `media_files` would put six permanently-NULL columns on every row of the
//! table the video pipeline reads on every playback request, and would make
//! `content_hash` — which needs its own index for the "does this client
//! already have these bytes?" lookup — an index over a column that is NULL
//! for the overwhelming majority of rows.
//!
//! The spine is still shared, deliberately. A ROM keeps a `media_items` row
//! (library membership, display title, year, overview, poster path, and the
//! `scan_job_items.media_item_id` bookkeeping the scanner already writes)
//! and a `media_files` row (path, `size_bytes`, `file_modified_at`, and the
//! byte-range serving in `server::routes::playback`'s `streaming::serve_file`,
//! which keys off exactly those columns). Re-implementing library
//! membership, scan bookkeeping and range serving for a second file kind
//! would duplicate all three with no gain: the parts of that spine that are
//! generic really are generic. It is only the *identity* fields that are
//! per-medium, and those are what lives here.
//!
//! `rom_files` is therefore a 1:1 extension of `media_files`, keyed by
//! `media_file_id` as its own primary key rather than carrying a separate
//! surrogate `id`. A second uuid would have to be carried through every
//! route in the ROM API (`/roms/{id}/file`, `/save`, `/state/{slot}`) purely
//! to be translated back into the `media_files` row that actually holds the
//! path — so the ROM's id *is* its `media_files` id, and this table's
//! primary key is that same value. `ON DELETE CASCADE` means a rescan that
//! drops a `media_files` row drops its identity with it.
//!
//! # Why `media_items.item_type` has to be widened
//!
//! `m20250104_000001_libraries_allow_game` widened `libraries.item_type` so
//! a game *library* could be created, and deliberately left
//! `media_items.item_type` alone because nothing scanned ROMs yet. Scanning
//! them now means writing `media_items` rows for them, which the original
//! `CHECK (item_type IN ('movie','show','season','episode'))` rejects.
//!
//! `provider_matches.item_type` is widened alongside it, and for the same
//! reason: game metadata providers exist (`metadata::providers::igdb`,
//! `metadata::providers::libretro`), the scanner runs auto-match for a game
//! library like any other, and every candidate that search produces writes a
//! `provider_matches` row carrying `'game'`.
//!
//! # Why `release_year` and `players` live here and not on `media_items`
//!
//! `media_items.year` and `media_items.overview` are the denormalized mirror
//! of `metadata_field_values` — provider-written, per-field lockable, with
//! history. These two columns are the ROM's own record of the same facts,
//! read directly by the ROM API without a field-values join.
//!
//! Neither is written from the file itself: a disc or cartridge header
//! carries no player count and no release year. `players` is mirrored here
//! from a game provider's `game_facts` when auto-match applies one — the
//! authoritative, lockable copy still goes through
//! `metadata::apply_game_facts_to_storage` into `metadata_field_values`,
//! exactly as `media_items.title` mirrors the field value of the same name.
//! `release_year` is reserved for the same treatment; today the provider's
//! year lands in `media_items.year` and the API falls back to it.

use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

const OLD_ITEM_TYPES: [&str; 4] = ["movie", "show", "season", "episode"];
const NEW_ITEM_TYPES: [&str; 5] = ["movie", "show", "season", "episode", "game"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        rebuild_item_type_check(manager, "media_items", &NEW_ITEM_TYPES).await?;
        rebuild_item_type_check(manager, "provider_matches", &NEW_ITEM_TYPES).await?;

        manager
            .create_table(
                Table::create()
                    .table(name("rom_files"))
                    .if_not_exists()
                    // Primary key *and* foreign key: see the module doc.
                    .col(
                        ColumnDef::new(name("media_file_id"))
                            .uuid()
                            .not_null()
                            .primary_key()
                            .to_owned(),
                    )
                    .col(string(name("system")))
                    .col(string_null(name("game_id")))
                    .col(string_null(name("region")))
                    .col(string(name("content_hash")))
                    .col(boolean(name("identified")))
                    .col(string_null(name("internal_title")))
                    .col(text_null(name("identify_note")))
                    .col(integer_null(name("players")))
                    .col(integer_null(name("release_year")))
                    .col(timestamp_with_time_zone(name("created_at")))
                    .col(timestamp_with_time_zone(name("updated_at")))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk-rom_files-media_file_id")
                            .from(name("rom_files"), name("media_file_id"))
                            .to(name("media_files"), name("id"))
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // Not unique: the same dump can legitimately sit in two libraries, or
        // twice in one under different names, and a scan must not fail on
        // that. The index exists for the content-hash lookup the ROM API
        // does, not to enforce anything.
        manager
            .create_index(
                Index::create()
                    .name("ix-rom_files-content_hash")
                    .table(name("rom_files"))
                    .col(name("content_hash"))
                    .to_owned(),
            )
            .await?;

        // Serials and disc ids are how a per-game fixes database, a save-file
        // convention, or a future game metadata provider joins to a row.
        manager
            .create_index(
                Index::create()
                    .name("ix-rom_files-game_id")
                    .table(name("rom_files"))
                    .col(name("game_id"))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(name("rom_files")).if_exists().to_owned())
            .await?;

        // Narrowing the CHECK back rejects any `'game'` row written under the
        // newer schema — the same rollback tradeoff
        // `m20250104_000001_libraries_allow_game` documents. `rom_files` is
        // dropped first so the rows this would strand are gone either way.
        rebuild_item_type_check(manager, "provider_matches", &OLD_ITEM_TYPES).await?;
        rebuild_item_type_check(manager, "media_items", &OLD_ITEM_TYPES).await
    }
}

/// Recreates `table`'s `item_type` CHECK constraint to allow exactly
/// `values`. Backend-specific for the same reason
/// `m20250104_000001_libraries_allow_game` is: SQLite has no
/// `ALTER TABLE ... DROP CONSTRAINT` for a column-level CHECK, so the table
/// has to be rebuilt under SQLite's "Making Other Kinds Of Table Schema
/// Changes" procedure, while Postgres can drop and re-add the constraint by
/// name.
async fn rebuild_item_type_check(
    manager: &SchemaManager<'_>,
    table: &str,
    values: &[&str],
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    match db.get_database_backend() {
        DbBackend::Sqlite if table == "media_items" => rebuild_media_items_sqlite(manager, values).await,
        DbBackend::Sqlite => rebuild_provider_matches_sqlite(manager, values).await,
        backend => rebuild_postgres(db, backend, table, values).await,
    }
}

/// `provider_matches` is a leaf: nothing has a foreign key *into* it, so the
/// rebuild is the plain create/copy/drop/rename with no cascade to guard
/// against. Its own two outgoing foreign keys are recreated as they were.
async fn rebuild_provider_matches_sqlite(
    manager: &SchemaManager<'_>,
    values: &[&str],
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let backend = db.get_database_backend();

    db.execute(Statement::from_string(
        backend,
        "PRAGMA foreign_keys = OFF".to_owned(),
    ))
    .await?;

    manager
        .create_table(
            Table::create()
                .table(name("provider_matches_new"))
                .col(pk_uuid(name("id")))
                .col(uuid(name("media_item_id")))
                .col(string(name("source_key")))
                .col(string(name("external_id")))
                .col(
                    ColumnDef::new(name("item_type"))
                        .string()
                        .not_null()
                        .check(Expr::col(name("item_type")).is_in(values.iter().copied()))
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
                        .from(name("provider_matches_new"), name("media_item_id"))
                        .to(name("media_items"), name("id"))
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk-provider_matches-source_key")
                        .from(name("provider_matches_new"), name("source_key"))
                        .to(name("metadata_sources"), name("key"))
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;

    db.execute(Statement::from_string(
        backend,
        r#"INSERT INTO "provider_matches_new" ("id", "media_item_id", "source_key", "external_id",
               "item_type", "confidence", "is_selected", "normalized_payload", "raw_payload",
               "created_at")
           SELECT "id", "media_item_id", "source_key", "external_id",
               "item_type", "confidence", "is_selected", "normalized_payload", "raw_payload",
               "created_at"
           FROM "provider_matches""#
            .to_owned(),
    ))
    .await?;

    manager
        .drop_table(Table::drop().table(name("provider_matches")).to_owned())
        .await?;

    manager
        .rename_table(
            Table::rename()
                .table(name("provider_matches_new"), name("provider_matches"))
                .to_owned(),
        )
        .await?;

    db.execute(Statement::from_string(
        backend,
        "PRAGMA foreign_keys = ON".to_owned(),
    ))
    .await?;

    Ok(())
}

async fn rebuild_media_items_sqlite(
    manager: &SchemaManager<'_>,
    values: &[&str],
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let backend = db.get_database_backend();

    // `media_items` is the parent of a long list of `ON DELETE CASCADE`
    // foreign keys (media_files, provider_matches, metadata_field_values,
    // metadata_field_history, artwork, subtitles, skip_segments, watch_state,
    // watchlist, playback_sessions) plus its own self-FK. SQLite's
    // `DROP TABLE` runs those cascades while enforcement is on, which would
    // delete every dependent row out from under the rebuild. Migrations run
    // outside a transaction on SQLite (sea-orm-migration only wraps Postgres
    // in a `begin()`), so this pragma actually takes effect instead of being
    // a silent no-op inside an open transaction.
    db.execute(Statement::from_string(
        backend,
        "PRAGMA foreign_keys = OFF".to_owned(),
    ))
    .await?;

    // The self-FK is declared against `media_items_new`, not `media_items`:
    // the final `ALTER TABLE ... RENAME TO` rewrites a table's references to
    // itself along with the name, so it lands pointing at `media_items`.
    // Child tables keep referencing `media_items` by name throughout and
    // resolve again the moment the rename puts that name back.
    manager
        .create_table(
            Table::create()
                .table(name("media_items_new"))
                .col(pk_uuid(name("id")))
                .col(uuid(name("library_id")))
                .col(
                    ColumnDef::new(name("item_type"))
                        .string()
                        .not_null()
                        .check(Expr::col(name("item_type")).is_in(values.iter().copied()))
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
                        .from(name("media_items_new"), name("library_id"))
                        .to(name("libraries"), name("id"))
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk-media_items-parent_id")
                        .from(name("media_items_new"), name("parent_id"))
                        .to(name("media_items_new"), name("id"))
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;

    db.execute(Statement::from_string(
        backend,
        r#"INSERT INTO "media_items_new" ("id", "library_id", "item_type", "parent_id",
               "index_number", "parent_index_number", "title", "sort_title", "overview",
               "year", "runtime_minutes", "primary_poster_path", "primary_backdrop_path",
               "match_status", "match_confidence", "locked", "is_missing", "created_at",
               "updated_at")
           SELECT "id", "library_id", "item_type", "parent_id",
               "index_number", "parent_index_number", "title", "sort_title", "overview",
               "year", "runtime_minutes", "primary_poster_path", "primary_backdrop_path",
               "match_status", "match_confidence", "locked", "is_missing", "created_at",
               "updated_at"
           FROM "media_items""#
            .to_owned(),
    ))
    .await?;

    manager
        .drop_table(Table::drop().table(name("media_items")).to_owned())
        .await?;

    manager
        .rename_table(
            Table::rename()
                .table(name("media_items_new"), name("media_items"))
                .to_owned(),
        )
        .await?;

    db.execute(Statement::from_string(
        backend,
        "PRAGMA foreign_keys = ON".to_owned(),
    ))
    .await?;

    Ok(())
}

async fn rebuild_postgres(
    db: &SchemaManagerConnection<'_>,
    backend: DbBackend,
    table: &str,
    values: &[&str],
) -> Result<(), DbErr> {
    // The original CHECK came from `ColumnDef::check()`, which emits an
    // unnamed column-level constraint, so Postgres auto-named it. Look the
    // name up rather than assume the default naming convention, exactly as
    // `m20250104_000001_libraries_allow_game` does. `conname` is filtered on
    // the constraint *definition* mentioning `item_type` so the
    // `match_status` CHECK on `media_items` is left alone.
    let rows = db
        .query_all(Statement::from_string(
            backend,
            format!(
                r#"
                SELECT con.conname AS conname
                FROM pg_constraint con
                JOIN pg_class rel ON rel.oid = con.conrelid
                WHERE rel.relname = '{table}'
                  AND con.contype = 'c'
                  AND pg_get_constraintdef(con.oid) LIKE '%item_type%'
                "#
            ),
        ))
        .await?;

    for row in rows {
        let conname: String = row.try_get("", "conname")?;
        db.execute(Statement::from_string(
            backend,
            format!(r#"ALTER TABLE "{table}" DROP CONSTRAINT "{conname}""#),
        ))
        .await?;
    }

    let list = values
        .iter()
        .map(|v| format!("'{v}'"))
        .collect::<Vec<_>>()
        .join(", ");
    db.execute(Statement::from_string(
        backend,
        format!(
            r#"ALTER TABLE "{table}" ADD CONSTRAINT "{table}_item_type_check" CHECK ("item_type" IN ({list}))"#
        ),
    ))
    .await?;

    Ok(())
}
