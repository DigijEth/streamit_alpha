//! Adds `media_files.stereo_format` — best-effort 3D stereo-format
//! auto-detection from the release filename (`media-scanner::filename`'s
//! `detect_stereo_format`, same "no match found just means the column stays
//! NULL, not an error" philosophy as skip-segment auto-detection). `NULL`
//! means "not (detected as) 3D"; `'sbs'`/`'hsbs'` mean full side-by-side /
//! half side-by-side.
//!
//! A plain nullable `ADD COLUMN ... CHECK (...)` — unlike
//! `m20250104_000001_libraries_allow_game` and
//! `m20250105_000001_users_password_hash_nullable`, this needs no SQLite
//! table-rebuild dance: those migrations changed the CHECK/NOT NULL
//! constraint on an *existing* column (something SQLite's `ALTER TABLE` truly
//! cannot do), but adding a brand-new nullable column with its own CHECK is
//! exactly what SQLite's `ALTER TABLE ... ADD COLUMN` supports directly — a
//! CHECK on a new column only has to hold for the value each existing row
//! gets, and every existing row gets `NULL`, which any `IN (...)` CHECK
//! passes (a `NULL` operand makes the whole expression evaluate to unknown,
//! not false). Postgres supports the same one-statement form.

use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(name("media_files"))
                    .add_column(
                        ColumnDef::new(name("stereo_format"))
                            .string()
                            .null()
                            .check(Expr::col(name("stereo_format")).is_in(["sbs", "hsbs"]))
                            .to_owned(),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(name("media_files"))
                    .drop_column(name("stereo_format"))
                    .to_owned(),
            )
            .await
    }
}
