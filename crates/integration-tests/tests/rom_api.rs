//! End-to-end HTTP proof of the ROM API: listing, detail, range-served ROM
//! images, battery saves, and per-slot save states, against the real
//! `streamit-server` axum app and a real temp SQLite database.
//!
//! Nothing here mocks the HTTP layer. Rows are seeded through `storage`
//! exactly as `media_scanner`'s ROM pass leaves them, a real file is written
//! to a real temp directory, and every assertion below is made against a
//! response that came back over a real socket.
//!
//! The ROM used is a synthetic 4 KiB file. Range behaviour does not depend on
//! the size, and a test that had to produce a multi-gigabyte disc image to
//! prove partial reads work would not be run by anyone.

use std::sync::Arc;

use api_types::{
    CreateLibraryRequest, LoginRequest, LoginResponse, MediaItemType, RomDetail, RomListResponse,
    RomSystem, SaveStateListResponse, SetupRequest, SetupResponse, StorageBackend,
    UpdateMultiUserSettingRequest,
};
use config::{AppConfig, ServerMode};
use metadata::ProviderRegistry;
use plugin_api::providers::{providers_cell, ProviderState};
use plugin_api::AppState;
use reqwest::StatusCode;
use storage::repos::rom::{RomIdentitySeed, RomRepository};
use storage::{
    MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed, StreamitStorage,
};
use subtitles::SubtitleProviderRegistry;

const ROM_LEN: usize = 4096;
const CONTENT_HASH: &str = "5f2b8c1d9e4a7c3b0d6e8f1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e";

struct SpawnedApp {
    base_url: String,
    storage: StreamitStorage,
    client: reqwest::Client,
    _data_dir: tempfile::TempDir,
}

impl SpawnedApp {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

/// Mirrors `tests/stereo_format_roundtrip.rs`'s `spawn_app`, with one
/// addition that matters for this suite: `config.storage_dirs.data_dir` is
/// pointed at the temp directory. The ROM save routes derive their storage
/// root from that config value (the same value `main.rs` derives every other
/// cache directory from), so a test that left it at the default would write
/// saves into the real install's data directory.
async fn spawn_app(database_url: &str) -> SpawnedApp {
    let storage = StreamitStorage::connect(database_url)
        .await
        .expect("connect to database");
    storage.migrate().await.expect("run migrations");

    let provider_state = ProviderState {
        metadata_registry: Arc::new(ProviderRegistry::new()),
        subtitle_registry: Arc::new(SubtitleProviderRegistry::new()),
        youtube: None,
        twitch: None,
    };

    let data_dir = tempfile::tempdir().expect("create data dir");

    let mut config = AppConfig::default();
    config.storage_dirs.data_dir = data_dir.path().to_string_lossy().into_owned();

    let state = AppState {
        storage: storage.clone(),
        bound_port: config.server.port,
        config,
        effective_server_mode: ServerMode::Local,
        providers: providers_cell(provider_state),
        jwt_secret: Arc::from(b"rom-api-test-not-a-real-secret".as_slice()),
        access_token_ttl_seconds: 3600,
        refresh_token_ttl_seconds: 86_400,
        transcode_cache_dir: data_dir.path().join("transcode-cache"),
        trickplay_cache_dir: data_dir.path().join("trickplay-cache"),
        subtitle_download_dir: data_dir.path().join("subtitles"),
        analysis_scratch_dir: data_dir.path().join("analysis-scratch"),
        linked_accounts_key: None,
    };

    let app = axum::Router::new()
        .nest("/api/v1", server::routes::build_router())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");

    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("server error");
    });

    SpawnedApp {
        base_url: format!("http://{addr}/api/v1"),
        storage,
        client: reqwest::Client::new(),
        _data_dir: data_dir,
    }
}

async fn expect_status(
    resp: reqwest::Response,
    expected: StatusCode,
    ctx: &str,
) -> reqwest::Response {
    let status = resp.status();
    if status != expected {
        let body = resp.text().await.unwrap_or_default();
        panic!("{ctx}: expected {expected}, got {status}: {body}");
    }
    resp
}

/// A deterministic, non-repeating byte pattern, so a range response that
/// returned the wrong offset cannot accidentally match.
fn rom_bytes() -> Vec<u8> {
    (0..ROM_LEN).map(|i| (i % 251) as u8).collect()
}

#[tokio::test]
async fn rom_api_serves_listings_ranges_saves_and_save_states() {
    let db_dir = tempfile::tempdir().expect("db dir");
    let db_path = db_dir.path().join("streamit-rom-api-test.db");
    let db_path_str = db_path.to_string_lossy().replace('\\', "/");
    let database_url = format!("sqlite://{db_path_str}?mode=rwc");

    let app = spawn_app(&database_url).await;

    // --- Setup wizard + admin login ---------------------------------------
    let setup_resp = app
        .client
        .post(app.url("/setup"))
        .json(&SetupRequest {
            storage_backend: StorageBackend::Sqlite,
            connection_string: database_url.clone(),
            admin_username: "admin".to_string(),
            admin_password: "correct-horse-battery-staple".to_string(),
        })
        .send()
        .await
        .expect("POST /setup");
    let setup_resp = expect_status(setup_resp, StatusCode::OK, "POST /setup").await;
    let _setup: SetupResponse = setup_resp.json().await.expect("parse setup response");

    let login_resp = app
        .client
        .post(app.url("/auth/login"))
        .json(&LoginRequest {
            username: "admin".to_string(),
            password: "correct-horse-battery-staple".to_string(),
        })
        .send()
        .await
        .expect("POST /auth/login");
    let login_resp = expect_status(login_resp, StatusCode::OK, "POST /auth/login").await;
    let login: LoginResponse = login_resp.json().await.expect("parse login response");
    let token = login.access_token;
    let auth = |req: reqwest::RequestBuilder| req.bearer_auth(&token);

    // --- A real ROM library with a real file on disk ------------------------
    let rom_dir = tempfile::tempdir().expect("rom library dir");
    let rom_path = rom_dir.path().join("Final Fantasy VII (USA) (Disc 1).bin");
    tokio::fs::write(&rom_path, rom_bytes())
        .await
        .expect("write rom file");

    let library_resp = auth(app.client.post(app.url("/libraries")))
        .json(&CreateLibraryRequest {
            name: "Games".to_string(),
            item_type: MediaItemType::Game,
            paths: vec![rom_dir.path().to_string_lossy().into_owned()],
        })
        .send()
        .await
        .expect("POST /libraries");
    let library_resp = expect_status(library_resp, StatusCode::OK, "create game library").await;
    let library: api_types::Library = library_resp.json().await.expect("parse library");

    // Seeded through `storage` exactly as the scanner's ROM pass leaves it:
    // a `media_items` row for library membership and display title, a
    // `media_files` row for the path and size, and a `rom_files` row for the
    // identity.
    let item = app
        .storage
        .upsert_from_scan(
            library.id,
            "game",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Final Fantasy VII".to_string(),
                overview: Some("A mercenary joins an eco-terrorist cell.".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("seed game item");

    let file = app
        .storage
        .upsert_media_file(
            item.id,
            &rom_path.to_string_lossy(),
            true,
            MediaFileSeed {
                size_bytes: Some(ROM_LEN as i64),
                ..Default::default()
            },
        )
        .await
        .expect("seed media_file");

    app.storage
        .upsert_rom_file(
            file.id,
            RomIdentitySeed {
                // The console label the scanner actually writes into this
                // column, not the wire slug the client receives — seeding the
                // slug here would skip the translation the route performs.
                system: "PlayStation".to_string(),
                game_id: Some("SCUS-94163".to_string()),
                region: Some("USA".to_string()),
                content_hash: CONTENT_HASH.to_string(),
                identified: true,
                internal_title: Some("FF7".to_string()),
                release_year: Some(1997),
                players: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("seed rom identity");

    let rom_id = file.id;

    // --- GET /roms?library_id= ---------------------------------------------
    let list_resp = auth(
        app.client
            .get(app.url(&format!("/roms?library_id={}", library.id))),
    )
    .send()
    .await
    .expect("GET /roms");
    let list_resp = expect_status(list_resp, StatusCode::OK, "list roms").await;
    let listing: RomListResponse = list_resp.json().await.expect("parse rom listing");

    assert_eq!(listing.roms.len(), 1, "one seeded ROM must come back");
    let summary = &listing.roms[0];
    assert_eq!(summary.id, rom_id);
    assert_eq!(summary.title, "Final Fantasy VII");
    assert_eq!(summary.system, RomSystem::Ps1);
    assert_eq!(summary.game_id.as_deref(), Some("SCUS-94163"));
    assert_eq!(summary.region.as_deref(), Some("USA"));
    assert_eq!(summary.size_bytes, ROM_LEN as i64);
    assert_eq!(summary.content_hash, CONTENT_HASH);
    assert!(summary.identified);

    // --- GET /roms/{id} -----------------------------------------------------
    let detail_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}"))))
        .send()
        .await
        .expect("GET /roms/{id}");
    let detail_resp = expect_status(detail_resp, StatusCode::OK, "rom detail").await;
    let detail: RomDetail = detail_resp.json().await.expect("parse rom detail");
    assert_eq!(detail.summary.id, rom_id);
    assert_eq!(detail.release_year, Some(1997));
    assert_eq!(detail.players, Some(1));
    assert_eq!(
        detail.description.as_deref(),
        Some("A mercenary joins an eco-terrorist cell.")
    );
    assert!(detail.path_hint.is_some());

    let missing_resp = auth(
        app.client
            .get(app.url(&format!("/roms/{}", uuid::Uuid::new_v4()))),
    )
    .send()
    .await
    .expect("GET unknown rom");
    expect_status(missing_resp, StatusCode::NOT_FOUND, "unknown rom detail").await;

    // --- GET /roms/{id}/file, whole file ------------------------------------
    let file_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/file"))))
        .send()
        .await
        .expect("GET rom file");
    let file_resp = expect_status(file_resp, StatusCode::OK, "whole rom file").await;
    assert_eq!(
        file_resp
            .headers()
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok()),
        Some("bytes"),
        "the client has to be told ranges are available"
    );
    let body = file_resp.bytes().await.expect("read rom body");
    assert_eq!(body.as_ref(), rom_bytes().as_slice());

    // --- A range in the middle ----------------------------------------------
    let range_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/file"))))
        .header(reqwest::header::RANGE, "bytes=1000-1099")
        .send()
        .await
        .expect("GET rom range");
    let range_resp = expect_status(range_resp, StatusCode::PARTIAL_CONTENT, "partial rom").await;
    assert_eq!(
        range_resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 1000-1099/4096")
    );
    let partial = range_resp.bytes().await.expect("read partial body");
    assert_eq!(partial.len(), 100);
    assert_eq!(partial.as_ref(), &rom_bytes()[1000..1100]);

    // --- A range whose end runs past the end is clamped, not refused --------
    // This is what lets a client read in fixed-size chunks without having to
    // special-case the final one.
    let overrun_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/file"))))
        .header(reqwest::header::RANGE, "bytes=4000-999999")
        .send()
        .await
        .expect("GET overrunning range");
    let overrun_resp =
        expect_status(overrun_resp, StatusCode::PARTIAL_CONTENT, "overrunning range").await;
    assert_eq!(
        overrun_resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 4000-4095/4096")
    );
    let tail = overrun_resp.bytes().await.expect("read tail");
    assert_eq!(tail.as_ref(), &rom_bytes()[4000..]);

    // --- A range that starts past the end is 416, with the real length ------
    let past_end_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/file"))))
        .header(reqwest::header::RANGE, "bytes=99999-")
        .send()
        .await
        .expect("GET range past end");
    let past_end_resp = expect_status(
        past_end_resp,
        StatusCode::RANGE_NOT_SATISFIABLE,
        "range starting past the end",
    )
    .await;
    assert_eq!(
        past_end_resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes */4096"),
        "a 416 has to tell the client the real length so it can re-ask"
    );

    // --- Saves: absent until written ----------------------------------------
    let no_save_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/save"))))
        .send()
        .await
        .expect("GET absent save");
    expect_status(no_save_resp, StatusCode::NOT_FOUND, "absent battery save").await;

    let no_state_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/state/0"))))
        .send()
        .await
        .expect("GET absent state");
    expect_status(no_state_resp, StatusCode::NOT_FOUND, "absent save state").await;

    let states_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/states"))))
        .send()
        .await
        .expect("GET empty states");
    let states_resp = expect_status(states_resp, StatusCode::OK, "empty state listing").await;
    let states: SaveStateListResponse = states_resp.json().await.expect("parse states");
    assert!(states.states.is_empty());

    // --- Battery save round-trip --------------------------------------------
    let save_bytes: Vec<u8> = (0..8192).map(|i| (i % 97) as u8).collect();
    let put_save_resp = auth(app.client.put(app.url(&format!("/roms/{rom_id}/save"))))
        .body(save_bytes.clone())
        .send()
        .await
        .expect("PUT save");
    expect_status(put_save_resp, StatusCode::OK, "store battery save").await;

    let get_save_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/save"))))
        .send()
        .await
        .expect("GET save");
    let get_save_resp = expect_status(get_save_resp, StatusCode::OK, "read battery save").await;
    let stored_save = get_save_resp.bytes().await.expect("read save body");
    assert_eq!(
        stored_save.as_ref(),
        save_bytes.as_slice(),
        "a save must come back byte for byte — the server never interprets it"
    );

    // Overwriting is a replacement, not an append.
    let second_save: Vec<u8> = vec![0xAB; 4096];
    let overwrite_resp = auth(app.client.put(app.url(&format!("/roms/{rom_id}/save"))))
        .body(second_save.clone())
        .send()
        .await
        .expect("PUT save again");
    expect_status(overwrite_resp, StatusCode::OK, "replace battery save").await;
    let reread = auth(app.client.get(app.url(&format!("/roms/{rom_id}/save"))))
        .send()
        .await
        .expect("GET replaced save");
    let reread = expect_status(reread, StatusCode::OK, "read replaced save").await;
    assert_eq!(
        reread.bytes().await.expect("read body").as_ref(),
        second_save.as_slice()
    );

    // --- Save-state slots ----------------------------------------------------
    let state_one: Vec<u8> = (0..65536).map(|i| (i % 251) as u8).collect();
    let state_three: Vec<u8> = vec![0x5A; 32768];

    for (slot, bytes) in [(1, &state_one), (3, &state_three)] {
        let resp = auth(
            app.client
                .put(app.url(&format!("/roms/{rom_id}/state/{slot}"))),
        )
        .body(bytes.clone())
        .send()
        .await
        .expect("PUT state");
        expect_status(resp, StatusCode::OK, "store save state").await;
    }

    let slot_one_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/state/1"))))
        .send()
        .await
        .expect("GET slot 1");
    let slot_one_resp = expect_status(slot_one_resp, StatusCode::OK, "read slot 1").await;
    assert_eq!(
        slot_one_resp.bytes().await.expect("read slot 1").as_ref(),
        state_one.as_slice()
    );

    let empty_slot_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/state/2"))))
        .send()
        .await
        .expect("GET slot 2");
    expect_status(empty_slot_resp, StatusCode::NOT_FOUND, "empty slot 2").await;

    let states_resp = auth(app.client.get(app.url(&format!("/roms/{rom_id}/states"))))
        .send()
        .await
        .expect("GET states");
    let states_resp = expect_status(states_resp, StatusCode::OK, "state listing").await;
    let states: SaveStateListResponse = states_resp.json().await.expect("parse states");
    let slots: Vec<i32> = states.states.iter().map(|s| s.slot).collect();
    assert_eq!(slots, vec![1, 3], "only occupied slots are listed, in order");
    assert_eq!(states.states[0].size_bytes, state_one.len() as i64);
    assert_eq!(states.states[1].size_bytes, state_three.len() as i64);

    // The battery save shares the directory with the states and must not be
    // mistaken for one.
    assert!(
        states.states.iter().all(|s| s.slot != 0),
        "battery.sav must not be listed as a slot"
    );

    let bad_slot_resp = auth(
        app.client
            .get(app.url(&format!("/roms/{rom_id}/state/100"))),
    )
    .send()
    .await
    .expect("GET out-of-range slot");
    expect_status(bad_slot_resp, StatusCode::BAD_REQUEST, "out-of-range slot").await;

    // --- Saves follow the bytes, not the filename ---------------------------
    // A rescan after a rename retires the old `media_files` row and mints a
    // new one. Saves are keyed on the content hash precisely so that the
    // player's progress survives that.
    let renamed_path = rom_dir.path().join("FF7 disc one.bin");
    tokio::fs::write(&renamed_path, rom_bytes())
        .await
        .expect("write renamed rom");
    let renamed_file = app
        .storage
        .upsert_media_file(
            item.id,
            &renamed_path.to_string_lossy(),
            false,
            MediaFileSeed {
                size_bytes: Some(ROM_LEN as i64),
                ..Default::default()
            },
        )
        .await
        .expect("seed renamed media_file");
    app.storage
        .upsert_rom_file(
            renamed_file.id,
            RomIdentitySeed {
                // The console label the scanner actually writes into this
                // column, not the wire slug the client receives — seeding the
                // slug here would skip the translation the route performs.
                system: "PlayStation".to_string(),
                content_hash: CONTENT_HASH.to_string(),
                identified: true,
                ..Default::default()
            },
        )
        .await
        .expect("seed renamed rom identity");

    let renamed_save_resp = auth(
        app.client
            .get(app.url(&format!("/roms/{}/save", renamed_file.id))),
    )
    .send()
    .await
    .expect("GET save via renamed row");
    let renamed_save_resp = expect_status(
        renamed_save_resp,
        StatusCode::OK,
        "save reached through a different row with the same content hash",
    )
    .await;
    assert_eq!(
        renamed_save_resp.bytes().await.expect("read body").as_ref(),
        second_save.as_slice(),
        "the same dump under a different name must find the same save"
    );

    // --- An oversized upload is refused and the real save survives ----------
    let oversized = vec![0u8; 17 * 1024 * 1024];
    let oversized_resp = auth(app.client.put(app.url(&format!("/roms/{rom_id}/save"))))
        .body(oversized)
        .send()
        .await
        .expect("PUT oversized save");
    expect_status(
        oversized_resp,
        StatusCode::PAYLOAD_TOO_LARGE,
        "oversized battery save",
    )
    .await;

    let survivor = auth(app.client.get(app.url(&format!("/roms/{rom_id}/save"))))
        .send()
        .await
        .expect("GET save after refused upload");
    let survivor = expect_status(survivor, StatusCode::OK, "save survived a refused upload").await;
    assert_eq!(
        survivor.bytes().await.expect("read body").as_ref(),
        second_save.as_slice(),
        "a refused upload must never destroy the save it would have replaced"
    );

    // An empty body is refused for the same reason.
    let empty_resp = auth(app.client.put(app.url(&format!("/roms/{rom_id}/save"))))
        .body(Vec::<u8>::new())
        .send()
        .await
        .expect("PUT empty save");
    expect_status(empty_resp, StatusCode::BAD_REQUEST, "empty battery save").await;

    // --- Auth gating ---------------------------------------------------------
    // Multi-user is off by default, which makes every request the implicit
    // admin (see `server::auth`), so gating can only be observed with it on.
    let enable_resp = auth(app.client.patch(app.url("/admin/auth/multi-user")))
        .json(&UpdateMultiUserSettingRequest { enabled: true })
        .send()
        .await
        .expect("PATCH multi-user");
    expect_status(enable_resp, StatusCode::OK, "enable multi-user").await;

    for path in [
        format!("/roms?library_id={}", library.id),
        format!("/roms/{rom_id}"),
        format!("/roms/{rom_id}/file"),
        format!("/roms/{rom_id}/save"),
        format!("/roms/{rom_id}/state/1"),
        format!("/roms/{rom_id}/states"),
    ] {
        let resp = app
            .client
            .get(app.url(&path))
            .send()
            .await
            .expect("unauthenticated GET");
        expect_status(resp, StatusCode::UNAUTHORIZED, &format!("unauthenticated {path}")).await;
    }

    let unauth_put = app
        .client
        .put(app.url(&format!("/roms/{rom_id}/save")))
        .body(vec![1u8; 16])
        .send()
        .await
        .expect("unauthenticated PUT");
    expect_status(
        unauth_put,
        StatusCode::UNAUTHORIZED,
        "unauthenticated save upload",
    )
    .await;

    // The token still works — gating rejects anonymity, not everyone.
    let still_ok = auth(app.client.get(app.url(&format!("/roms/{rom_id}"))))
        .send()
        .await
        .expect("authenticated GET with multi-user on");
    expect_status(still_ok, StatusCode::OK, "authenticated rom detail").await;
}
