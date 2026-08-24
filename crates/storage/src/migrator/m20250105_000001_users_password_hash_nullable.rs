//! Makes `users.password_hash` nullable — accounts can now exist with **no**
//! password at all (the "optional passwords, default off" auth model —
//! see `server::auth`'s doc comment and `docs/PHASE1_DESIGN.md`'s auth
//! section). `NULL` means "this account requires no password to select" —
//! `POST /auth/select-profile` issues tokens for it immediately; `Some(hash)`
//! means a real password is set and only `POST /auth/login` will accept it.
//!
//! Same SQLite table-rebuild-vs-Postgres-`ALTER COLUMN` split as
//! `m20250104_000001_libraries_allow_game`, for the same reason: SQLite has
//! no `ALTER TABLE ... ALTER COLUMN` at all, so relaxing a `NOT NULL`
//! constraint there requires rebuilding the table under SQLite's documented
//! "Making Other Kinds Of Table Schema Changes" procedure, while Postgres
//! supports `ALTER COLUMN ... DROP/SET NOT NULL` directly.

use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = db.get_database_backend();
        match backend {
            DbBackend::Sqlite => rebuild_sqlite(manager, true).await,
            _ => {
                db.execute(Statement::from_string(
                    backend,
                    r#"ALTER TABLE "users" ALTER COLUMN "password_hash" DROP NOT NULL"#.to_owned(),
                ))
                .await?;
                Ok(())
            }
        }
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Reversing this requires every existing row to already have a
        // non-null password_hash — any passwordless account created (or any
        // account that had its password cleared via self-service
        // `PATCH /me/password`) in the meantime would violate the restored
        // `NOT NULL` and fail this rollback. Same "a down migration can fail
        // against data written under the newer schema" tradeoff
        // `m20250104_000001_libraries_allow_game`'s down migration documents
        // for its own CHECK constraint.
        let db = manager.get_connection();
        let backend = db.get_database_backend();
        match backend {
            DbBackend::Sqlite => rebuild_sqlite(manager, false).await,
            _ => {
                db.execute(Statement::from_string(
                    backend,
                    r#"ALTER TABLE "users" ALTER COLUMN "password_hash" SET NOT NULL"#.to_owned(),
                ))
                .await?;
                Ok(())
            }
        }
    }
}

/// Rebuilds `users` under SQLite with `password_hash` either nullable
/// (`nullable = true`, the `up` direction) or `NOT NULL` (`nullable =
/// false`, the `down` direction) — everything else about the table is
/// unchanged.
async fn rebuild_sqlite(manager: &SchemaManager<'_>, nullable: bool) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let backend = db.get_database_backend();

    // `users` is the parent side of several `ON DELETE CASCADE` foreign keys
    // (watch_state, watchlist, user_preferences, linked_accounts,
    // playback_sessions). SQLite's `DROP TABLE` performs an implicit
    // delete-then-cascade over any FK referencing the dropped table while
    // enforcement is on, which would wipe every dependent row out from under
    // this rebuild — same hazard `m20250104`'s SQLite rebuild documents, and
    // the same fix: disable enforcement for the duration of this migration,
    // which runs outside a transaction on SQLite (sea-orm-migration's
    // `exec_with_connection` only wraps Postgres in a `begin()`), so the
    // pragma actually takes effect.
    db.execute(Statement::from_string(
        backend,
        "PRAGMA foreign_keys = OFF".to_owned(),
    ))
    .await?;

    let password_hash_col = if nullable {
        string_null(name("password_hash"))
    } else {
        string(name("password_hash"))
    };

    manager
        .create_table(
            Table::create()
                .table(name("users_new"))
                .col(pk_uuid(name("id")))
                .col(string_uniq(name("username")))
                .col(password_hash_col)
                .col(boolean(name("is_admin")))
                .col(timestamp_with_time_zone(name("created_at")))
                .to_owned(),
        )
        .await?;

    db.execute(Statement::from_string(
        backend,
        r#"INSERT INTO "users_new" ("id", "username", "password_hash", "is_admin", "created_at")
           SELECT "id", "username", "password_hash", "is_admin", "created_at" FROM "users""#
            .to_owned(),
    ))
    .await?;

    manager
        .drop_table(Table::drop().table(name("users")).to_owned())
        .await?;

    manager
        .rename_table(
            Table::rename()
                .table(name("users_new"), name("users"))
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
