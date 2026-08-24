//! Widens `libraries.item_type`'s CHECK constraint from `('movie','show')`
//! to `('movie','show','game')` — adds the ROMs/games library type
//! (`api_types::MediaItemType::Game`). This is purely a schema change: a
//! game library becomes creatable/configurable with a name + root paths,
//! same as movie/show libraries structurally. Actually scanning ROM files
//! into `media_items`, matching game metadata, and emulator playback are
//! all deferred to a future emulation-focused phase, so `media_items.item_type`
//! and `provider_matches.item_type` (still `('movie','show','season','episode')`,
//! see `m20250101_000001_initial_schema`) are deliberately left untouched here.

use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

const OLD_VALUES: [&str; 2] = ["movie", "show"];
const NEW_VALUES: [&str; 3] = ["movie", "show", "game"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        rebuild_with_check(manager, &NEW_VALUES).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Reverses the CHECK constraint back to ('movie','show'). Any
        // 'game' library rows created in the meantime would violate it —
        // same "a down migration can fail against data written under the
        // newer schema" tradeoff every CHECK-narrowing rollback has.
        rebuild_with_check(manager, &OLD_VALUES).await
    }
}

/// Recreates `libraries.item_type`'s CHECK constraint to allow exactly
/// `values`. Backend-specific because SQLite has no `ALTER TABLE ... ALTER
/// COLUMN`/`DROP CONSTRAINT` for a column-level CHECK — the column must be
/// rebuilt under SQLite's documented "Making Other Kinds Of Table Schema
/// Changes" procedure — while Postgres supports dropping/adding the named
/// constraint directly.
async fn rebuild_with_check(manager: &SchemaManager<'_>, values: &[&str]) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let backend = db.get_database_backend();

    match backend {
        DbBackend::Sqlite => rebuild_sqlite(manager, values).await,
        _ => rebuild_postgres(db, backend, values).await,
    }
}

async fn rebuild_sqlite(manager: &SchemaManager<'_>, values: &[&str]) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let backend = db.get_database_backend();

    // `libraries` is the parent side of several `ON DELETE CASCADE`
    // foreign keys (library_paths, library_provider_config, media_items,
    // scan_jobs). SQLite's `DROP TABLE` performs an implicit
    // delete-then-cascade over any FK referencing the dropped table while
    // enforcement is on, which would wipe every dependent row out from
    // under this rebuild. Disable it first — this migration runs outside a
    // transaction on SQLite (see sea-orm-migration's
    // `exec_with_connection`, which only wraps Postgres in a `begin()`), so
    // the pragma actually takes effect rather than being a silent no-op
    // inside an open transaction.
    db.execute(Statement::from_string(
        backend,
        "PRAGMA foreign_keys = OFF".to_owned(),
    ))
    .await?;

    manager
        .create_table(
            Table::create()
                .table(name("libraries_new"))
                .col(pk_uuid(name("id")))
                .col(string(name("name")))
                .col(
                    ColumnDef::new(name("item_type"))
                        .string()
                        .not_null()
                        .check(Expr::col(name("item_type")).is_in(values.iter().copied()))
                        .to_owned(),
                )
                .col(timestamp_with_time_zone(name("created_at")))
                .col(timestamp_with_time_zone(name("updated_at")))
                .to_owned(),
        )
        .await?;

    db.execute(Statement::from_string(
        backend,
        r#"INSERT INTO "libraries_new" ("id", "name", "item_type", "created_at", "updated_at")
           SELECT "id", "name", "item_type", "created_at", "updated_at" FROM "libraries""#
            .to_owned(),
    ))
    .await?;

    manager
        .drop_table(Table::drop().table(name("libraries")).to_owned())
        .await?;

    manager
        .rename_table(
            Table::rename()
                .table(name("libraries_new"), name("libraries"))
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
    values: &[&str],
) -> Result<(), DbErr> {
    // The original CHECK was added as an unnamed column-level constraint
    // (`ColumnDef::check()` emits a bare `CHECK (...)`), so Postgres
    // auto-assigned it a default name. Look that name up rather than
    // hardcode the default-naming convention (`libraries_item_type_check`)
    // in case it was ever created under a different name.
    let rows = db
        .query_all(Statement::from_string(
            backend,
            r#"
            SELECT con.conname AS conname
            FROM pg_constraint con
            JOIN pg_class rel ON rel.oid = con.conrelid
            WHERE rel.relname = 'libraries'
              AND con.contype = 'c'
              AND pg_get_constraintdef(con.oid) LIKE '%item_type%'
            "#
            .to_owned(),
        ))
        .await?;

    for row in rows {
        let conname: String = row.try_get("", "conname")?;
        db.execute(Statement::from_string(
            backend,
            format!(r#"ALTER TABLE "libraries" DROP CONSTRAINT "{conname}""#),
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
            r#"ALTER TABLE "libraries" ADD CONSTRAINT "libraries_item_type_check" CHECK ("item_type" IN ({list}))"#
        ),
    ))
    .await?;

    Ok(())
}
