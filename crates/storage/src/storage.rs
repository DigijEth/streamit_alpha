use sea_orm::{Database, DatabaseConnection};
use sea_orm_migration::MigratorTrait;

use crate::error::{Result, StorageError};
use crate::migrator::Migrator;
use crate::repos::MetadataSourceRepository;

/// `metadata_sources.key` values used internally by `storage` itself,
/// outside the pluggable `MetadataProvider` registry — `"user"` by every
/// `MediaItemRepository::apply_field_override` call (direct field edits),
/// `"filename_parser"` by the scanner's initial unmatched-item seed. Every
/// other table's `source_key` column is an FK into `metadata_sources`, so
/// both must exist before the very first correction-workflow write, not
/// just once a deployment configures a real provider's API key.
/// `MetadataProvider` keys themselves (`"tmdb"`, `"tvdb"`, a third-party
/// plugin, ...) are deliberately **not** seeded here — providers are
/// pluggable at the registry, one layer above this crate, so it's
/// `crates/server/src/main.rs` (or any other `ProviderRegistry` builder,
/// including tests) that calls
/// [`MetadataSourceRepository::ensure_metadata_source`] once per
/// *registered* provider.
const INTERNAL_METADATA_SOURCES: &[(&str, &str)] =
    &[("user", "Manual Entry"), ("filename_parser", "Filename Parser")];

/// Wraps a `sea_orm::DatabaseConnection`. Backend (SQLite vs. Postgres) is
/// selected at runtime by `Database::connect`'s dispatch on the connection
/// string scheme (`sqlite://...` vs. `postgres://...`) — no compile-time
/// backend selection, per PHASE1_DESIGN.md.
#[derive(Clone)]
pub struct StreamitStorage {
    pub conn: DatabaseConnection,
}

impl StreamitStorage {
    /// Connects using a connection string whose scheme picks the backend
    /// at runtime, e.g. `sqlite://data.db?mode=rwc` or
    /// `postgres://user:pass@host/db`.
    pub async fn connect(database_url: &str) -> Result<Self> {
        let conn = Database::connect(database_url)
            .await
            .map_err(StorageError::from)?;
        Ok(Self { conn })
    }

    pub fn from_connection(conn: DatabaseConnection) -> Self {
        Self { conn }
    }

    /// Runs all pending migrations, then seeds [`INTERNAL_METADATA_SOURCES`]
    /// (idempotent — only inserts keys that don't already exist). Safe to
    /// call on every startup. Does **not** seed any `MetadataProvider`'s
    /// key — see [`INTERNAL_METADATA_SOURCES`]'s doc comment for why that's
    /// the caller's job.
    pub async fn migrate(&self) -> Result<()> {
        Migrator::up(&self.conn, None).await?;
        for (key, display_name) in INTERNAL_METADATA_SOURCES {
            self.ensure_metadata_source(key, display_name).await?;
        }
        Ok(())
    }
}
