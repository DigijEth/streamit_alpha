//! Tests for `rom_files` — the migration that adds it, and the
//! [`RomRepository`] reads the ROM API is built on.
//!
//! Run against a real temp-file SQLite database, one per test, the same way
//! `repository_tests.rs` does. The migration half matters as much as the
//! repository half here: `m20250109_000001_rom_files` rebuilds `media_items`
//! under SQLite to widen a CHECK constraint, and a rebuild that silently
//! dropped rows or broke a foreign key would not show up anywhere else.

use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::MigratorTrait;
use storage::{
    LibraryRepository, MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed,
    MetadataCandidateRepository, MetadataSourceRepository, Migrator, RomIdentitySeed, RomRecord,
    RomRepository, StreamitStorage,
};
use uuid::Uuid;

/// A brand-new temp-file SQLite database with every migration applied. The
/// `TempDir` guard has to outlive the test — dropping it deletes the file.
async fn setup() -> (StreamitStorage, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("create temp dir");
    let db_path = dir.path().join("rom-storage-test.db");
    // Parsed as a URL by sqlx/sea-orm, not as a native path, so forward
    // slashes regardless of host OS separator.
    let db_path_str = db_path.to_string_lossy().replace('\\', "/");
    let database_url = format!("sqlite://{db_path_str}?mode=rwc");

    let storage = StreamitStorage::connect(&database_url)
        .await
        .expect("connect to sqlite temp db");
    storage.migrate().await.expect("run migrations");
    (storage, dir)
}

async fn table_is_queryable(storage: &StreamitStorage, table: &str) -> bool {
    storage
        .conn
        .execute(Statement::from_string(
            DbBackend::Sqlite,
            format!(r#"SELECT COUNT(*) FROM "{table}""#),
        ))
        .await
        .is_ok()
}

/// Seeds a game library, a `media_items` row and a `media_files` row, then
/// attaches `seed` to it. Returns the library id and the ROM's id — which is
/// the `media_files` id.
async fn seed_rom(
    storage: &StreamitStorage,
    library_id: Uuid,
    title: &str,
    path: &str,
    seed: RomIdentitySeed,
) -> Uuid {
    let item = storage
        .upsert_from_scan(
            library_id,
            "game",
            None,
            None,
            None,
            MediaItemSeed {
                title: title.to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("seed media_items row");

    let file = storage
        .upsert_media_file(
            item.id,
            path,
            true,
            MediaFileSeed {
                size_bytes: Some(1_048_576),
                ..Default::default()
            },
        )
        .await
        .expect("seed media_files row");

    storage
        .upsert_rom_file(file.id, seed)
        .await
        .expect("seed rom_files row");

    file.id
}

fn identified_seed() -> RomIdentitySeed {
    RomIdentitySeed {
        system: "PlayStation".to_string(),
        game_id: Some("SCUS-94163".to_string()),
        region: Some("USA".to_string()),
        content_hash: "a".repeat(64),
        identified: true,
        internal_title: Some("CRASH BANDICOOT".to_string()),
        identify_note: None,
        players: None,
        release_year: None,
    }
}

// ---------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------

/// The migration has to be reversible, and re-applying it after a rollback
/// has to leave a working schema — otherwise a failed deploy leaves the
/// database unrecoverable without a restore.
#[tokio::test]
async fn rom_files_migration_goes_up_down_and_up_again() {
    let (storage, _dir) = setup().await;
    assert!(table_is_queryable(&storage, "rom_files").await);

    Migrator::down(&storage.conn, Some(1))
        .await
        .expect("roll back the rom_files migration");
    assert!(
        !table_is_queryable(&storage, "rom_files").await,
        "rom_files should be gone after the rollback"
    );
    // The `media_items` rebuild must leave a table that still works.
    assert!(table_is_queryable(&storage, "media_items").await);

    Migrator::up(&storage.conn, None)
        .await
        .expect("re-apply the rom_files migration");
    assert!(table_is_queryable(&storage, "rom_files").await);
}

/// The widened CHECK is the whole reason a ROM can have a `media_items` row.
/// Before this migration the constraint was
/// `('movie','show','season','episode')` and this insert failed.
#[tokio::test]
async fn media_items_accepts_the_game_item_type() {
    let (storage, _dir) = setup().await;
    let library = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create game library");

    let item = storage
        .upsert_from_scan(
            library.id,
            "game",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Chrono Trigger".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("a game item is allowed by the widened CHECK");

    assert_eq!(item.item_type, "game");
}

/// Game metadata providers exist, so auto-match writes `provider_matches`
/// rows for games. The CHECK on that table had to be widened alongside
/// `media_items`'.
#[tokio::test]
async fn provider_matches_accepts_the_game_item_type() {
    let (storage, _dir) = setup().await;
    storage
        .ensure_metadata_source("igdb", "IGDB")
        .await
        .expect("seed the provider's metadata_sources row");
    let library = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create game library");
    let item = storage
        .upsert_from_scan(
            library.id,
            "game",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Chrono Trigger".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("seed game item");

    let candidate = storage
        .add_candidate(
            item.id,
            "igdb",
            "1234",
            "game",
            0.91,
            serde_json::Value::Null,
            serde_json::Value::Null,
        )
        .await
        .expect("a game candidate is allowed by the widened CHECK");

    assert_eq!(candidate.item_type, "game");
}

/// The SQLite rebuild drops and recreates `media_items` with foreign key
/// enforcement off. Rows that existed before it — and the child rows hanging
/// off them — have to survive.
#[tokio::test]
async fn the_media_items_rebuild_preserves_existing_rows_and_their_children() {
    let (storage, _dir) = setup().await;
    let library = storage
        .create_library("Movies", "movie", &[])
        .await
        .expect("create movie library");

    let item = storage
        .upsert_from_scan(
            library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Arrival".to_string(),
                year: Some(2016),
                ..Default::default()
            },
        )
        .await
        .expect("seed movie");
    let file = storage
        .upsert_media_file(item.id, "/media/arrival.mkv", true, MediaFileSeed::default())
        .await
        .expect("seed movie file");

    // Roll the widening back and re-apply it: two rebuilds over live data.
    Migrator::down(&storage.conn, Some(1)).await.expect("down");
    Migrator::up(&storage.conn, None).await.expect("up");

    let reloaded = storage
        .get_item(item.id)
        .await
        .expect("read item back")
        .expect("the item survived the rebuild");
    assert_eq!(reloaded.title, "Arrival");
    assert_eq!(reloaded.year, Some(2016));

    let files = storage
        .list_media_files_by_item(item.id)
        .await
        .expect("read files back");
    assert_eq!(files.len(), 1, "the child media_files row survived too");
    assert_eq!(files[0].id, file.id);
}

// ---------------------------------------------------------------------
// Identity persistence and retrieval
// ---------------------------------------------------------------------

#[tokio::test]
async fn every_identity_field_survives_a_write_and_read_back() {
    let (storage, _dir) = setup().await;
    let library = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create game library");

    let rom_id = seed_rom(
        &storage,
        library.id,
        "Crash Bandicoot",
        "/roms/ps1/Crash Bandicoot (USA).bin",
        identified_seed(),
    )
    .await;

    let rom = storage
        .get_rom(rom_id)
        .await
        .expect("read the rom")
        .expect("the rom exists");

    assert_eq!(rom.media_file_id, rom_id);
    assert_eq!(rom.library_id, library.id);
    assert_eq!(rom.title, "Crash Bandicoot");
    assert_eq!(rom.system, "PlayStation");
    assert_eq!(rom.game_id.as_deref(), Some("SCUS-94163"));
    assert_eq!(rom.region.as_deref(), Some("USA"));
    assert_eq!(rom.content_hash, "a".repeat(64));
    assert!(rom.identified);
    assert_eq!(rom.internal_title.as_deref(), Some("CRASH BANDICOOT"));
    assert_eq!(rom.identify_note, None);
    assert_eq!(rom.size_bytes, Some(1_048_576));
    assert_eq!(rom.path, "/roms/ps1/Crash Bandicoot (USA).bin");
}

/// The fallback path: nothing but a filename. It has to store and read back
/// exactly as cleanly as a full identification, because it is what the
/// majority of a real library looks like.
#[tokio::test]
async fn an_unidentified_rom_stores_its_filename_title_and_its_reason() {
    let (storage, _dir) = setup().await;
    let library = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create game library");

    let rom_id = seed_rom(
        &storage,
        library.id,
        "Some Homebrew Thing",
        "/roms/misc/Some Homebrew Thing.chd",
        RomIdentitySeed {
            system: "Unknown".to_string(),
            game_id: None,
            region: None,
            content_hash: "b".repeat(64),
            identified: false,
            internal_title: None,
            identify_note: Some("CHD images store their track data compressed".to_string()),
            players: None,
            release_year: None,
        },
    )
    .await;

    let rom = storage
        .get_rom(rom_id)
        .await
        .expect("read the rom")
        .expect("an unidentified rom is still a row");

    assert!(!rom.identified);
    assert_eq!(rom.title, "Some Homebrew Thing");
    assert!(rom.game_id.is_none());
    assert!(rom.region.is_none());
    assert!(rom.identify_note.is_some(), "the reason is kept for the user");
    assert_eq!(rom.content_hash.len(), 64);
}

/// A rescan that re-identifies a file must replace its identity outright,
/// not merge fresh fields over stale ones.
#[tokio::test]
async fn re_upserting_an_identity_replaces_every_field() {
    let (storage, _dir) = setup().await;
    let library = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create game library");

    let rom_id = seed_rom(
        &storage,
        library.id,
        "Mystery Disc",
        "/roms/ps1/mystery.bin",
        RomIdentitySeed {
            system: "Unknown".to_string(),
            content_hash: "c".repeat(64),
            identified: false,
            identify_note: Some("nothing was readable".to_string()),
            ..Default::default()
        },
    )
    .await;

    storage
        .upsert_rom_file(rom_id, identified_seed())
        .await
        .expect("re-identify");

    let rom = storage
        .get_rom(rom_id)
        .await
        .expect("read back")
        .expect("still there");
    assert!(rom.identified);
    assert_eq!(rom.system, "PlayStation");
    assert_eq!(rom.game_id.as_deref(), Some("SCUS-94163"));
    assert_eq!(
        rom.identify_note, None,
        "the stale reason must not outlive the identification that replaced it"
    );
}

#[tokio::test]
async fn listing_is_scoped_to_one_library_and_ordered_by_title() {
    let (storage, _dir) = setup().await;
    let roms = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create game library");
    let other = storage
        .create_library("More ROMs", "game", &[])
        .await
        .expect("create second game library");

    seed_rom(
        &storage,
        roms.id,
        "Suikoden",
        "/roms/a.bin",
        identified_seed(),
    )
    .await;
    seed_rom(
        &storage,
        roms.id,
        "Chrono Cross",
        "/roms/b.bin",
        identified_seed(),
    )
    .await;
    seed_rom(
        &storage,
        other.id,
        "Xenogears",
        "/roms/c.bin",
        identified_seed(),
    )
    .await;

    let listed = storage
        .list_roms_by_library(roms.id)
        .await
        .expect("list roms");
    let titles: Vec<&str> = listed.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, vec!["Chrono Cross", "Suikoden"]);
}

/// A `media_files` row with no `rom_files` row is not a ROM, and the ROM
/// endpoints must not serve it as one.
#[tokio::test]
async fn a_file_with_no_identity_row_is_not_a_rom() {
    let (storage, _dir) = setup().await;
    let library = storage
        .create_library("Movies", "movie", &[])
        .await
        .expect("create movie library");
    let item = storage
        .upsert_from_scan(
            library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Arrival".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("seed movie");
    let file = storage
        .upsert_media_file(item.id, "/media/arrival.mkv", true, MediaFileSeed::default())
        .await
        .expect("seed movie file");

    assert_eq!(storage.get_rom(file.id).await.expect("lookup"), None);
    assert_eq!(storage.get_rom(Uuid::new_v4()).await.expect("lookup"), None);
}

/// The content hash is the client's cache key, and the same dump legitimately
/// appears more than once — which is why the lookup returns every match
/// rather than pretending the column is unique.
#[tokio::test]
async fn content_hash_lookup_returns_every_copy_of_the_same_dump() {
    let (storage, _dir) = setup().await;
    let first = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create library");
    let second = storage
        .create_library("Backup ROMs", "game", &[])
        .await
        .expect("create second library");

    seed_rom(
        &storage,
        first.id,
        "Crash Bandicoot",
        "/roms/ps1/crash.bin",
        identified_seed(),
    )
    .await;
    seed_rom(
        &storage,
        second.id,
        "Crash Bandicoot",
        "/backup/crash.bin",
        identified_seed(),
    )
    .await;
    seed_rom(
        &storage,
        first.id,
        "Something Else",
        "/roms/ps1/other.bin",
        RomIdentitySeed {
            system: "PlayStation".to_string(),
            content_hash: "d".repeat(64),
            ..Default::default()
        },
    )
    .await;

    let matches: Vec<RomRecord> = storage
        .find_roms_by_content_hash(&"a".repeat(64))
        .await
        .expect("lookup by content hash");

    assert_eq!(matches.len(), 2);
    assert!(matches.iter().all(|rom| rom.content_hash == "a".repeat(64)));

    assert!(storage
        .find_roms_by_content_hash(&"f".repeat(64))
        .await
        .expect("lookup a hash nothing has")
        .is_empty());
}

/// Deleting the file row has to take its identity with it, or `rom_files`
/// accumulates rows pointing at nothing.
#[tokio::test]
async fn deleting_a_media_file_cascades_to_its_identity_row() {
    let (storage, _dir) = setup().await;
    let library = storage
        .create_library("ROMs", "game", &[])
        .await
        .expect("create game library");
    let rom_id = seed_rom(
        &storage,
        library.id,
        "Crash Bandicoot",
        "/roms/ps1/crash.bin",
        identified_seed(),
    )
    .await;

    storage
        .delete_media_file(rom_id)
        .await
        .expect("delete the file row");

    assert_eq!(
        storage.get_rom_file(rom_id).await.expect("lookup"),
        None,
        "the identity row went with it"
    );
}
