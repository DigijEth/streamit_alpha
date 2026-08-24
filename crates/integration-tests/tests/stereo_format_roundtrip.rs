//! Real, end-to-end HTTP proof that `media_files.stereo_format` round-trips
//! through the actual API: a row is seeded directly via `storage` (as a
//! scanner run would leave it after `media_scanner::filename::detect_stereo_format`
//! matched an HSBS release name) into a fresh temp SQLite DB, then the real
//! `streamit-server` axum app is asked for that item over real HTTP
//! (`GET /items/{id}`) and the response is checked for the field.
//!
//! Mirrors `tests/play_button_wiring.rs`'s `spawn_app` wiring exactly.

use std::sync::Arc;

use api_types::{
    CreateLibraryRequest, LoginRequest, LoginResponse, MediaItemDetail, MediaItemType, SetupRequest,
    SetupResponse, StereoFormat, StorageBackend,
};
use config::{AppConfig, ServerMode};
use metadata::ProviderRegistry;
use plugin_api::providers::{providers_cell, ProviderState};
use plugin_api::AppState;
use reqwest::StatusCode;
use storage::{MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed, StreamitStorage};
use subtitles::SubtitleProviderRegistry;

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

    let state = AppState {
        storage: storage.clone(),
        config: AppConfig::default(),
        effective_server_mode: ServerMode::Local,
        bound_port: AppConfig::default().server.port,
        providers: providers_cell(provider_state),
        jwt_secret: Arc::from(b"stereo-format-roundtrip-test-not-a-real-secret".as_slice()),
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

async fn expect_status(resp: reqwest::Response, expected: StatusCode, ctx: &str) -> reqwest::Response {
    let status = resp.status();
    if status != expected {
        let body = resp.text().await.unwrap_or_default();
        panic!("{ctx}: expected {expected}, got {status}: {body}");
    }
    resp
}

#[tokio::test]
async fn hsbs_stereo_format_seeded_in_storage_is_reported_by_get_item_api() {
    // --- Spawn the real server against a fresh temp SQLite DB ---------------
    let db_dir = tempfile::tempdir().expect("db dir");
    let db_path = db_dir.path().join("streamit-stereo-format-test.db");
    let db_path_str = db_path.to_string_lossy().replace('\\', "/");
    let database_url = format!("sqlite://{db_path_str}?mode=rwc");

    let app = spawn_app(&database_url).await;

    // --- Setup wizard + admin login ------------------------------------------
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

    // --- Create a Movie library via the real HTTP route ----------------------
    let movie_lib_dir = tempfile::tempdir().expect("movie lib dir");
    let movie_library_resp = auth(app.client.post(app.url("/libraries")))
        .json(&CreateLibraryRequest {
            name: "3D Movies".to_string(),
            item_type: MediaItemType::Movie,
            paths: vec![movie_lib_dir.path().to_string_lossy().into_owned()],
        })
        .send()
        .await
        .expect("POST /libraries");
    let movie_library_resp = expect_status(movie_library_resp, StatusCode::OK, "create movie library").await;
    let movie_library: api_types::Library = movie_library_resp.json().await.expect("parse movie library");

    // --- Seed a Movie item + a media_files row with stereo_format = "hsbs" --
    // directly via storage, exactly as `media_scanner::pipeline::scan_library`
    // would after `filename::detect_stereo_format` matched an HSBS release
    // name — the API round-trip under test starts from real storage state,
    // not from a mocked HTTP layer.
    let movie = app
        .storage
        .upsert_from_scan(
            movie_library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Avengers Endgame".to_string(),
                year: Some(2019),
                ..Default::default()
            },
        )
        .await
        .expect("seed movie item");

    let seeded_file = app
        .storage
        .upsert_media_file(
            movie.id,
            "Z:/3D/Avengers.Endgame.2019.1080p.HSBS.BluRay.x264-GROUP.mkv",
            true,
            MediaFileSeed {
                container: Some("mkv".to_string()),
                video_codec: Some("h264".to_string()),
                audio_codec: Some("aac".to_string()),
                width: Some(3840),
                height: Some(1080),
                duration_ms: Some(9_000_000),
                size_bytes: Some(12_345_678),
                stereo_format: Some("hsbs".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("seed media_file with stereo_format='hsbs'");
    println!(
        "seeded media_files row directly via storage: id={} stereo_format={:?}",
        seeded_file.id, seeded_file.stereo_format
    );
    assert_eq!(seeded_file.stereo_format.as_deref(), Some("hsbs"), "sanity: storage layer itself stored 'hsbs'");

    // --- The real proof: GET /items/{id} over real HTTP and check the field -
    let item_resp = auth(app.client.get(app.url(&format!("/items/{}", movie.id))))
        .send()
        .await
        .expect("GET /items/{movie.id}");
    let item_resp = expect_status(item_resp, StatusCode::OK, "GET item detail").await;
    let body_text = item_resp.text().await.expect("read response body as text");
    println!("=== GET /items/{{id}} raw JSON body ===\n{body_text}");

    let detail: MediaItemDetail = serde_json::from_str(&body_text).expect("parse item detail JSON");
    assert_eq!(detail.files.len(), 1, "exactly one seeded media_files row must come back");
    let file = &detail.files[0];
    println!(
        "GET /items/{}/... -> files[0].id={} files[0].stereo_format={:?}",
        movie.id, file.id, file.stereo_format
    );

    assert_eq!(file.id, seeded_file.id);
    assert_eq!(
        file.stereo_format,
        Some(StereoFormat::Hsbs),
        "the real GET /items/{{id}} API response must report stereo_format=hsbs for this file"
    );

    // Negative control: a plain 2D file (no stereo_format seeded) on the same
    // item's sibling must come back `None`, not accidentally inherit "hsbs" —
    // proves the field is genuinely per-file, not a hardcoded response.
    let plain_file = app
        .storage
        .upsert_media_file(
            movie.id,
            "Z:/3D/Avengers.Endgame.2019.1080p.BluRay.x264-GROUP.mkv",
            false,
            MediaFileSeed {
                container: Some("mkv".to_string()),
                video_codec: Some("h264".to_string()),
                audio_codec: Some("aac".to_string()),
                width: Some(1920),
                height: Some(1080),
                duration_ms: Some(9_000_000),
                size_bytes: Some(9_876_543),
                stereo_format: None,
                ..Default::default()
            },
        )
        .await
        .expect("seed second, plain-2D media_file");

    let item_resp_2 = auth(app.client.get(app.url(&format!("/items/{}", movie.id))))
        .send()
        .await
        .expect("GET /items/{movie.id} (second time)");
    let item_resp_2 = expect_status(item_resp_2, StatusCode::OK, "GET item detail (second time)").await;
    let detail_2: MediaItemDetail = item_resp_2.json().await.expect("parse item detail JSON (second time)");
    assert_eq!(detail_2.files.len(), 2);
    let plain = detail_2
        .files
        .iter()
        .find(|f| f.id == plain_file.id)
        .expect("plain-2D file must be present in the response");
    let hsbs = detail_2
        .files
        .iter()
        .find(|f| f.id == seeded_file.id)
        .expect("hsbs file must still be present in the response");
    println!(
        "second GET: plain_file.stereo_format={:?} hsbs_file.stereo_format={:?}",
        plain.stereo_format, hsbs.stereo_format
    );
    assert_eq!(plain.stereo_format, None, "plain 2D file must report stereo_format=None, not inherit hsbs");
    assert_eq!(hsbs.stereo_format, Some(StereoFormat::Hsbs), "hsbs file must still correctly report hsbs");
}
