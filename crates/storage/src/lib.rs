//! SeaORM entities + repository traits for StreamIt. Storage-engine choice
//! (SQLite vs. Postgres) is resolved at runtime from the connection string
//! passed to [`StreamitStorage::connect`] — no compile-time backend
//! selection, per PHASE1_DESIGN.md's "Storage engine: SeaORM" decision.

pub mod entities;
pub mod error;
pub mod migrator;
pub mod repos;
mod storage;

pub use error::{StorageError, Result};
pub use migrator::Migrator;
pub use repos::{
    DeviceRegistration, DeviceRepository, LibraryRepository, LinkedAccountRepository,
    LinkedAccountUpsert, MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed,
    MetadataCandidateRepository, MetadataSourceRepository, NetworkOverrides,
    NetworkSettingsRepository, PlaybackSessionRepository,
    PluginRegistration, PluginRepository, RomIdentitySeed, RomRecord, RomRepository,
    ScanJobRepository, ServerIdentityRepository,
    SettingsRepository, SkipSegmentRepository, StreamingSettingsRepository,
    TrickplaySpriteRepository, UserRepository, WatchStateRepository,
};
pub use storage::StreamitStorage;
