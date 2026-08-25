//! Removes duplicate scan rows, and makes the duplication impossible.
//!
//! # What went wrong
//!
//! The scan pipeline processes files concurrently, and creating a row was a
//! check-then-insert: look for an existing item, and insert one if there is
//! none. With nothing enforcing uniqueness underneath, several tasks reaching
//! the same file at once all looked, all found nothing, and all inserted.
//!
//! It showed up as a library listing one game several times. On the machine
//! this was diagnosed from, three rows for the same file were created 1.4
//! milliseconds apart — far too close for anything but a race:
//!
//! ```text
//! 2026-08-25T02:17:43.068199Z
//! 2026-08-25T02:17:43.0689246Z
//! 2026-08-25T02:17:43.0695669Z
//! ```
//!
//! # The fix
//!
//! Existing duplicates are collapsed onto the oldest row of each set, and a
//! unique index is added on `media_files.path` so the database refuses the
//! second insert rather than relying on every caller to look first. A unique
//! index is the only thing that actually closes a check-then-insert race:
//! ordering the checks differently just narrows the window.

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = db.get_database_backend();

        // Order matters: the child rows go first, so nothing is left pointing
        // at an item that is about to be deleted.

        // 1. `rom_files` hangs off `media_files`; drop any whose file row is
        //    itself a duplicate of an older one for the same path.
        db.execute(Statement::from_string(
            backend,
            r#"
            DELETE FROM rom_files
            WHERE media_file_id IN (
                SELECT mf.id FROM media_files mf
                WHERE mf.id NOT IN (
                    SELECT MIN(id) FROM media_files GROUP BY path
                )
            )
            "#,
        ))
        .await?;

        // 2. The duplicate `media_files` rows themselves.
        db.execute(Statement::from_string(
            backend,
            r#"
            DELETE FROM media_files
            WHERE id NOT IN (SELECT MIN(id) FROM media_files GROUP BY path)
            "#,
        ))
        .await?;

        // 3. Items left with no file at all — the ones the surviving file row
        //    no longer points at. An item with no file cannot be played and
        //    exists only as a duplicate tile.
        db.execute(Statement::from_string(
            backend,
            r#"
            DELETE FROM media_items
            WHERE item_type = 'game'
              AND id NOT IN (SELECT media_item_id FROM media_files)
            "#,
        ))
        .await?;

        // 4. Anything hanging off those now-deleted items.
        for table in ["metadata_field_values", "metadata_field_history", "provider_matches"] {
            db.execute(Statement::from_string(
                backend,
                format!(
                    r#"
                    DELETE FROM {table}
                    WHERE media_item_id NOT IN (SELECT id FROM media_items)
                    "#
                ),
            ))
            .await?;
        }

        // 5. And the constraint that stops it happening again. One file lives
        //    at one path, so a second row for that path is always wrong.
        db.execute(Statement::from_string(
            backend,
            r#"CREATE UNIQUE INDEX IF NOT EXISTS "idx_media_files_path_unique" ON "media_files" ("path")"#,
        ))
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Only the index is reversible: the deleted duplicate rows were
        // duplicates, and recreating them would restore the bug.
        manager
            .get_connection()
            .execute(Statement::from_string(
                manager.get_connection().get_database_backend(),
                r#"DROP INDEX IF EXISTS "idx_media_files_path_unique""#,
            ))
            .await?;
        Ok(())
    }
}
