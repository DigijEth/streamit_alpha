//! End-to-end tests for the ROM branch of the scan pipeline: real files on
//! disk, a real SQLite database, and `scan_library` driving both.
//!
//! What these pin down is the behaviour that is expensive to get wrong —
//! that a ROM nothing can identify is still stored, and that a rescan of an
//! untouched library does not read a single byte of game data again.

use std::sync::Arc;

use api_types::MediaItemType;
use media_scanner::scan_library;
use metadata::{
    GameFacts, MetadataProvider, NormalizedMediaMetadata, ProviderRegistry, SearchQuery,
};
use storage::{
    LibraryRepository, MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed,
    MetadataSourceRepository, RomIdentitySeed, RomRepository, StreamitStorage,
};
use time::OffsetDateTime;
use uuid::Uuid;

/// One throwaway SQLite file per test, plus the temp directory that will
/// hold the ROM library. Both guards have to outlive the test.
async fn setup() -> (StreamitStorage, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("create temp dir");
    let db_path = dir.path().join("rom-scan-test.db");
    // Parsed as a URL, not a native path, so forward slashes on every host.
    let db_path_str = db_path.to_string_lossy().replace('\\', "/");
    let storage = StreamitStorage::connect(&format!("sqlite://{db_path_str}?mode=rwc"))
        .await
        .expect("connect to sqlite temp db");
    storage.migrate().await.expect("run migrations");
    (storage, dir)
}

/// A game library rooted at a fresh subdirectory of `dir`.
async fn game_library(storage: &StreamitStorage, dir: &tempfile::TempDir) -> (Uuid, std::path::PathBuf) {
    let root = dir.path().join("roms");
    std::fs::create_dir_all(&root).expect("create rom root");
    let library = storage
        .create_library("ROMs", "game", &[root.to_string_lossy().into_owned()])
        .await
        .expect("create game library");
    (library.id, root)
}

/// A library with no game provider configured. Most of these tests are
/// about identification, which never consults one.
fn no_providers() -> ProviderRegistry {
    ProviderRegistry::new()
}

/// A game provider that always answers, and records the query it was given.
///
/// The point is the query, not the answer: the scanner has to hand a game
/// provider the console-assigned id, the system and the region that
/// identification produced, because those are the keys `metadata::game` is
/// built around and a `media_items` row has nowhere to put them.
#[derive(Default)]
struct RecordingGameProvider {
    queries: std::sync::Mutex<Vec<SearchQuery>>,
}

impl RecordingGameProvider {
    fn last_query(&self) -> SearchQuery {
        self.queries
            .lock()
            .expect("query log")
            .last()
            .cloned()
            .expect("the provider was queried at least once")
    }

    fn result() -> NormalizedMediaMetadata {
        NormalizedMediaMetadata {
            source_key: "stub_game".to_string(),
            external_id: "stub-1".to_string(),
            item_type: MediaItemType::Game,
            title: "Chrono Trigger".to_string(),
            original_title: None,
            overview: Some("A time-travelling RPG.".to_string()),
            year: Some(1995),
            runtime_minutes: None,
            genres: vec![],
            people: vec![],
            artwork: vec![],
            external_ids: vec![],
        }
    }
}

#[async_trait::async_trait]
impl MetadataProvider for RecordingGameProvider {
    fn key(&self) -> &'static str {
        "stub_game"
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        item_type == MediaItemType::Game
    }

    async fn search(&self, query: &SearchQuery) -> metadata::Result<Vec<NormalizedMediaMetadata>> {
        self.queries.lock().expect("query log").push(query.clone());
        Ok(vec![Self::result()])
    }

    async fn fetch(
        &self,
        _external_id: &str,
        _item_type: MediaItemType,
    ) -> metadata::Result<NormalizedMediaMetadata> {
        Ok(Self::result())
    }

    async fn game_facts(&self, _external_id: &str) -> metadata::Result<GameFacts> {
        Ok(GameFacts {
            players: Some(3),
            ..Default::default()
        })
    }
}

/// A registry holding one game provider, plus the `metadata_sources` row
/// every `provider_matches` write foreign-keys into.
async fn one_game_provider(storage: &StreamitStorage) -> (ProviderRegistry, Arc<RecordingGameProvider>) {
    storage
        .ensure_metadata_source("stub_game", "Stub Game Provider")
        .await
        .expect("seed the provider's metadata_sources row");
    let provider = Arc::new(RecordingGameProvider::default());
    let mut registry = ProviderRegistry::new();
    registry.register(provider.clone());
    (registry, provider)
}

/// Auto-match for a game runs like any other, but the query carries what
/// identification found: the serial or disc id, the system and the region.
#[tokio::test]
async fn a_game_library_auto_matches_with_the_identity_the_scan_produced() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    std::fs::write(root.join("Chrono Trigger (USA).sfc"), vec![0u8; 4096]).expect("write rom");
    let (registry, provider) = one_game_provider(&storage).await;

    let summary = scan_library(&storage, &registry, library_id)
        .await
        .expect("scan completes");
    assert_eq!(summary.items_matched, 1);

    let query = provider.last_query();
    assert_eq!(query.item_type, MediaItemType::Game);
    assert_eq!(query.title, "Chrono Trigger");
    assert_eq!(query.system.as_deref(), Some("SNES"));
    assert_eq!(query.region.as_deref(), Some("USA"));

    // The player count the provider returned is mirrored onto the ROM's own
    // row, which is what `RomDetail.players` reads.
    let rom = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list roms")
        .pop()
        .expect("one rom");
    assert_eq!(rom.players, Some(3));
    // The descriptive record went through the ordinary correction workflow,
    // so the item's own columns carry it.
    assert_eq!(rom.item_year, Some(1995));
    assert_eq!(rom.description.as_deref(), Some("A time-travelling RPG."));
}

/// A rescan that skips hashing must not also skip a match that never landed
/// — otherwise a provider that was down once would leave the ROM unmatched
/// forever.
#[tokio::test]
async fn an_unchanged_rom_still_retries_a_match_that_never_landed() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    std::fs::write(root.join("Chrono Trigger (USA).sfc"), vec![0u8; 4096]).expect("write rom");

    // First scan: no providers at all, so nothing matches.
    let first = scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("first scan");
    assert_eq!(first.items_matched, 0);

    // Second scan: the file is untouched, but a provider now exists.
    let (registry, provider) = one_game_provider(&storage).await;
    let second = scan_library(&storage, &registry, library_id)
        .await
        .expect("second scan");
    assert_eq!(second.items_matched, 1);
    assert_eq!(provider.last_query().title, "Chrono Trigger");

    // Third scan: already matched, so no provider round trip at all.
    let before = provider.queries.lock().expect("query log").len();
    scan_library(&storage, &registry, library_id)
        .await
        .expect("third scan");
    assert_eq!(
        provider.queries.lock().expect("query log").len(),
        before,
        "a matched item must not be re-queried on every scan"
    );
}

/// The fallback path, end to end: a file whose bytes say nothing still
/// becomes a listed, streamable ROM with a readable title.
#[tokio::test]
async fn a_rom_nothing_can_identify_is_still_stored_with_its_filename_title() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    std::fs::write(root.join("Super Metroid (USA) [!].sfc"), vec![0u8; 4096])
        .expect("write rom");

    let summary = scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("scan completes");

    assert_eq!(summary.files_found, 1);
    assert_eq!(summary.items_created, 1);
    assert_eq!(summary.items_failed, 0, "identification must never fail a scan");
    assert_eq!(summary.error, None);

    let roms = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list roms");
    assert_eq!(roms.len(), 1);
    let rom = &roms[0];
    assert_eq!(rom.title, "Super Metroid");
    assert!(!rom.identified, "nothing but the filename was available");
    assert_eq!(rom.system, "SNES", "the extension still names the system");
    assert_eq!(rom.region.as_deref(), Some("USA"));
    assert!(rom.game_id.is_none());
    assert_eq!(rom.content_hash.len(), 64, "a cache key exists regardless");
    assert_eq!(rom.size_bytes, Some(4096));
}

/// A file the identification crate recognises as a wrapper it cannot open
/// still lists, and carries the explanation of what to convert it to.
#[tokio::test]
async fn a_compressed_container_lists_with_an_explanation_rather_than_vanishing() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    let mut bytes = b"MComprHD".to_vec();
    bytes.resize(8192, 0);
    std::fs::write(root.join("Sonic CD (USA).chd"), bytes).expect("write chd");

    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("scan completes");

    let roms = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list roms");
    assert_eq!(roms.len(), 1);
    assert!(!roms[0].identified);
    let note = roms[0]
        .identify_note
        .as_deref()
        .expect("a declined container explains itself");
    assert!(note.contains("CHD"), "note was: {note}");
}

/// The staleness rule, tested by its consequence rather than its
/// implementation: a bogus content hash written into the database survives a
/// rescan of an untouched file, which is only possible if the file was never
/// read again.
#[tokio::test]
async fn a_rescan_does_not_rehash_a_file_whose_size_and_mtime_are_unchanged() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    let rom_path = root.join("Chrono Trigger (USA).sfc");
    std::fs::write(&rom_path, vec![0u8; 4096]).expect("write rom");

    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("first scan");
    let rom = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list roms")
        .pop()
        .expect("one rom");
    let real_hash = rom.content_hash.clone();

    // A value no hashing pass could ever produce. If the rescan rehashes,
    // this is overwritten.
    let sentinel = "0".repeat(64);
    storage
        .upsert_rom_file(
            rom.media_file_id,
            RomIdentitySeed {
                system: rom.system.clone(),
                content_hash: sentinel.clone(),
                identified: rom.identified,
                ..Default::default()
            },
        )
        .await
        .expect("plant the sentinel");

    let summary = scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("second scan");
    assert_eq!(summary.files_found, 1);
    assert_eq!(summary.items_created, 0, "the file was already known");

    let after = storage
        .get_rom(rom.media_file_id)
        .await
        .expect("read back")
        .expect("still there");
    assert_eq!(
        after.content_hash, sentinel,
        "an unchanged file must not be read again"
    );

    // Changing the file's size makes it stale, and the real hash comes back.
    std::fs::write(&rom_path, vec![1u8; 8192]).expect("rewrite rom");
    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("third scan");

    let rehashed = storage
        .get_rom(rom.media_file_id)
        .await
        .expect("read back")
        .expect("still there");
    assert_ne!(
        rehashed.content_hash, sentinel,
        "a changed file must be read again"
    );
    assert_ne!(
        rehashed.content_hash, real_hash,
        "and its new bytes must produce a new hash"
    );
    assert_eq!(rehashed.size_bytes, Some(8192));
}

/// A `media_files` row with an up-to-date size and mtime but no identity
/// row — what an interrupted scan leaves behind — has to be identified
/// anyway. Size and mtime alone would say "unchanged" and it would never
/// gain one.
#[tokio::test]
async fn a_file_with_no_identity_row_is_identified_even_when_size_and_mtime_match() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    let rom_path = root.join("Earthbound (USA).sfc");
    std::fs::write(&rom_path, vec![0u8; 4096]).expect("write rom");

    let meta = std::fs::metadata(&rom_path).expect("stat the rom");
    let item = storage
        .upsert_from_scan(
            library_id,
            "game",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Earthbound".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("seed the item an interrupted scan would have created");
    let file = storage
        .upsert_media_file(
            item.id,
            &rom_path.to_string_lossy(),
            true,
            MediaFileSeed {
                size_bytes: Some(meta.len() as i64),
                file_modified_at: meta.modified().ok().map(OffsetDateTime::from),
                ..Default::default()
            },
        )
        .await
        .expect("seed the file row");
    assert!(storage
        .get_rom_file(file.id)
        .await
        .expect("lookup")
        .is_none());

    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("scan completes");

    let recovered = storage
        .get_rom(file.id)
        .await
        .expect("read back")
        .expect("the identity was created");
    assert_eq!(recovered.content_hash.len(), 64);
    assert_eq!(recovered.system, "SNES");
}

/// Re-identifying a ROM must not throw away what auto-match already learned.
///
/// Identification reads the file's own headers, and no cartridge or disc
/// header carries a player count — that field only ever comes from a game
/// provider. Since re-identification rewrites the identity row wholesale, and
/// the auto-match step is skipped for an item that is already matched, a
/// re-identification that reset the field would clear it permanently: the ROM
/// would lose its player count for good the first time its mtime changed.
#[tokio::test]
async fn re_identifying_keeps_the_player_count_auto_match_supplied() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    let rom_path = root.join("Secret of Mana (USA).sfc");
    std::fs::write(&rom_path, vec![0u8; 4096]).expect("write rom");

    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("first scan");
    let rom = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list")
        .pop()
        .expect("one rom");

    // Stand in for a provider match having landed: the player count on the
    // identity row, and the item marked matched so the scan's auto-match
    // step is skipped exactly as it would be for a real match.
    let identity = storage
        .get_rom_file(rom.media_file_id)
        .await
        .expect("read identity")
        .expect("identity exists");
    storage
        .upsert_rom_file(
            rom.media_file_id,
            RomIdentitySeed {
                system: identity.system.clone(),
                content_hash: identity.content_hash.clone(),
                identified: identity.identified,
                players: Some(3),
                ..Default::default()
            },
        )
        .await
        .expect("record the player count");
    storage
        .set_match_status(rom.media_item_id, "matched", Some(0.95))
        .await
        .expect("mark the item matched");

    // Change the bytes so the staleness check forces a re-identification.
    std::fs::write(&rom_path, vec![1u8; 8192]).expect("rewrite rom");
    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("second scan");

    let after = storage
        .get_rom(rom.media_file_id)
        .await
        .expect("read back")
        .expect("still there");
    assert_eq!(after.size_bytes, Some(8192), "the file really was re-read");
    assert_eq!(
        after.players,
        Some(3),
        "the provider's player count survived re-identification"
    );
}

/// Each disc of a multi-disc release has to stay a distinct entry. Tag
/// cleaning strips `(Disc 2)` along with everything else in parentheses, and
/// without putting it back both discs would resolve to one `media_items` row
/// with one title.
#[tokio::test]
async fn each_disc_of_a_multi_disc_release_lists_separately() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    for disc in 1..=2 {
        std::fs::write(
            root.join(format!("Final Fantasy VII (USA) (Disc {disc}).img")),
            vec![disc as u8; 4096],
        )
        .expect("write disc");
    }

    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("scan completes");

    let roms = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list roms");
    let titles: Vec<&str> = roms.iter().map(|rom| rom.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["Final Fantasy VII (Disc 1)", "Final Fantasy VII (Disc 2)"]
    );
    assert_ne!(
        roms[0].media_item_id, roms[1].media_item_id,
        "two discs, two items"
    );
}

/// A cue sheet and the tracks it names are one game, and the scan has to
/// agree with the walk about that.
#[tokio::test]
async fn a_cue_sheet_and_its_tracks_produce_one_rom() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    std::fs::write(
        root.join("Wipeout (USA).cue"),
        "FILE \"Wipeout (USA) (Track 01).bin\" BINARY\n",
    )
    .expect("write cue");
    std::fs::write(
        root.join("Wipeout (USA) (Track 01).bin"),
        vec![0u8; 4096],
    )
    .expect("write track");

    let summary = scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("scan completes");
    assert_eq!(summary.files_found, 1);

    let roms = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list roms");
    assert_eq!(roms.len(), 1);
    assert_eq!(roms[0].title, "Wipeout");
}

/// A ROM library must not pick up video files, and a video library must not
/// pick up ROMs — the walk is chosen by the library's own type.
#[tokio::test]
async fn a_rom_library_walks_rom_extensions_and_a_video_library_does_not() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    std::fs::write(root.join("Chrono Trigger (USA).sfc"), vec![0u8; 4096]).expect("write rom");
    std::fs::write(root.join("trailer.mkv"), vec![0u8; 64]).expect("write video");

    let summary = scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("scan completes");
    assert_eq!(summary.files_found, 1, "the video file is not a ROM");

    let movies = storage
        .create_library("Movies", "movie", &[root.to_string_lossy().into_owned()])
        .await
        .expect("create movie library");
    let movie_summary = scan_library(&storage, &no_providers(), movies.id)
        .await
        .expect("scan completes");
    assert_eq!(movie_summary.files_found, 1, "the ROM is not a video file");
}

/// A scan is not allowed to leave a ROM without the `media_files` row the
/// byte-range serving reads, nor without the size and mtime the staleness
/// rule reads.
#[tokio::test]
async fn a_scanned_rom_carries_the_file_row_serving_and_rescans_depend_on() {
    let (storage, dir) = setup().await;
    let (library_id, root) = game_library(&storage, &dir).await;
    let rom_path = root.join("Metroid Prime (USA).gcm");
    std::fs::write(&rom_path, vec![7u8; 2048]).expect("write rom");

    scan_library(&storage, &no_providers(), library_id)
        .await
        .expect("scan completes");

    let rom = storage
        .list_roms_by_library(library_id)
        .await
        .expect("list roms")
        .pop()
        .expect("one rom");

    let file = storage
        .get_media_file(rom.media_file_id)
        .await
        .expect("read file row")
        .expect("the file row exists");
    assert_eq!(file.path, rom_path.to_string_lossy());
    assert_eq!(file.size_bytes, Some(2048));
    assert!(
        file.file_modified_at.is_some(),
        "the staleness rule needs a modification time"
    );
    assert!(
        file.duration_ms.is_none() && file.video_codec.is_none(),
        "the video-shaped columns stay empty for a ROM"
    );
}
