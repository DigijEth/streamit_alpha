//! Real, end-to-end HTTP proof that the Play button's server-side contract
//! actually works, for both a Movie and a Show episode.
//!
//! Runs the real `streamit-server` axum app (`server::routes::build_router`)
//! against a fresh temp SQLite DB, seeded directly via `storage` (bypassing
//! the filesystem scanner entirely, exactly like
//! `tests/correction_workflow.rs` does for its fixtures) with one Movie item
//! and one Show item with two episodes — each backed by a *real*, tiny,
//! ffmpeg-generated playable .mp4 file on disk (not a zero-byte placeholder:
//! `POST /playback/sessions` calls the real `transcode::probe()` -> real
//! `ffprobe` -> real direct-play decision on this file, exactly like it
//! would for a genuine media library).
//!
//! What this test cannot do (a headless agent can't literally click a
//! button) is drive the compiled Dioxus/WASM frontend's DOM. What it proves
//! instead, over real HTTP:
//!   1. `POST /playback/sessions` with the movie's id + its primary file id
//!      returns a real, usable `PlaybackSession`.
//!   2. Same for one specific episode.
//!   3. The returned session id is one `Route::Watch` could actually use:
//!      `GET /playback/sessions/{id}/direct` serves real bytes (200, not
//!      404) for both.
//!
//! The source-level half of the play-button proof — that the frontend's
//! actual compiled-in Play button on-click handlers call
//! `start_playback_and_navigate` (which calls `start_playback_session` with
//! the right id and pushes `Route::Watch`) rather than something else — is
//! grepped directly out of `apps/frontend/src` separately; see the report
//! this test run was requested alongside.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use api_types::{
    CreateLibraryRequest, LoginRequest, LoginResponse, MediaItemDetail, MediaItemType,
    PlaybackSession as ApiPlaybackSession, SetupRequest, SetupResponse, StartPlaybackSessionRequest,
    StorageBackend,
};
use config::{AppConfig, ServerMode};
use metadata::ProviderRegistry;
use plugin_api::providers::{providers_cell, ProviderState};
use plugin_api::AppState;
use reqwest::StatusCode;
use storage::{MediaFileRepository, MediaFileSeed, MediaItemRepository, MediaItemSeed, StreamitStorage};
use subtitles::SubtitleProviderRegistry;
use uuid::Uuid;

/// Shells out to the real `ffmpeg` on PATH to synthesize a tiny (2s,
/// 320x240, H.264 + AAC in an mp4 container) but genuinely decodable video
/// file at `path` — real enough that `transcode::probe()` (real `ffprobe`)
/// and `DirectPlayDecision::evaluate` (real codec/container matching) both
/// operate on authentic stream data, not a stub.
fn make_real_test_video(path: &Path, tone_hz: u32) {
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=320x240:rate=10",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={tone_hz}:duration=2"),
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(path)
        .status()
        .expect("spawn real ffmpeg to synthesize a test video");
    assert!(status.success(), "ffmpeg must succeed generating {path:?}");
    assert!(path.exists(), "generated video file must exist on disk");
    assert!(std::fs::metadata(path).unwrap().len() > 0, "generated video file must be non-empty");
}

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

/// Mirrors `crates/server/src/main.rs`'s real wiring — see
/// `tests/correction_workflow.rs::spawn_app`'s doc comment for the same
/// pattern. No metadata providers are needed for this test (playback has
/// nothing to do with metadata matching), so the registry is empty, exactly
/// as production would leave it if every provider were disabled — the
/// playback routes under test don't touch it at all.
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
        jwt_secret: Arc::from(b"play-button-wiring-test-not-a-real-secret".as_slice()),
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
async fn play_button_wiring_movie_and_episode_end_to_end() {
    // --- Real, tiny, playable video files on disk (not stubs) --------------
    let media_dir = tempfile::tempdir().expect("media dir");
    let movie_path = media_dir.path().join("Test Movie (2020).mp4");
    let ep1_path = media_dir.path().join("Test Show S01E01.mp4");
    let ep2_path = media_dir.path().join("Test Show S01E02.mp4");
    make_real_test_video(&movie_path, 440);
    make_real_test_video(&ep1_path, 523);
    make_real_test_video(&ep2_path, 659);

    // --- Spawn the real server against a fresh temp SQLite DB ---------------
    let db_dir = tempfile::tempdir().expect("db dir");
    let db_path = db_dir.path().join("streamit-play-button-test.db");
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

    // --- Create a Movie library and a Show library via the real HTTP route --
    let movie_lib_dir = tempfile::tempdir().expect("movie lib dir");
    let movie_library_resp = auth(app.client.post(app.url("/libraries")))
        .json(&CreateLibraryRequest {
            name: "Movies".to_string(),
            item_type: MediaItemType::Movie,
            paths: vec![movie_lib_dir.path().to_string_lossy().into_owned()],
        })
        .send()
        .await
        .expect("POST /libraries (movies)");
    let movie_library_resp = expect_status(movie_library_resp, StatusCode::OK, "create movie library").await;
    let movie_library: api_types::Library = movie_library_resp.json().await.expect("parse movie library");

    let show_lib_dir = tempfile::tempdir().expect("show lib dir");
    let show_library_resp = auth(app.client.post(app.url("/libraries")))
        .json(&CreateLibraryRequest {
            name: "Shows".to_string(),
            item_type: MediaItemType::Show,
            paths: vec![show_lib_dir.path().to_string_lossy().into_owned()],
        })
        .send()
        .await
        .expect("POST /libraries (shows)");
    let show_library_resp = expect_status(show_library_resp, StatusCode::OK, "create show library").await;
    let show_library: api_types::Library = show_library_resp.json().await.expect("parse show library");

    // --- Seed fixtures directly via storage (bypassing the scanner), -------
    // matching `tests/correction_workflow.rs`'s established pattern: one
    // Movie item, one Show item with a season and 2 episodes, each with a
    // `media_files` row pointing at a *real* file on disk.
    let movie = app
        .storage
        .upsert_from_scan(
            movie_library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Test Movie".to_string(),
                year: Some(2020),
                ..Default::default()
            },
        )
        .await
        .expect("seed movie item");
    let movie_file = app
        .storage
        .upsert_media_file(
            movie.id,
            &movie_path.to_string_lossy(),
            true,
            MediaFileSeed {
                container: Some("mp4".to_string()),
                video_codec: Some("h264".to_string()),
                audio_codec: Some("aac".to_string()),
                width: Some(320),
                height: Some(240),
                duration_ms: Some(2000),
                size_bytes: Some(std::fs::metadata(&movie_path).unwrap().len() as i64),
                ..Default::default()
            },
        )
        .await
        .expect("seed movie media_file");

    let show = app
        .storage
        .upsert_from_scan(
            show_library.id,
            "show",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Test Show".to_string(),
                year: Some(2019),
                ..Default::default()
            },
        )
        .await
        .expect("seed show item");
    let season = app
        .storage
        .upsert_from_scan(
            show_library.id,
            "season",
            Some(show.id),
            Some(1),
            None,
            MediaItemSeed {
                title: "Season 1".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("seed season item");
    let episode1 = app
        .storage
        .upsert_from_scan(
            show_library.id,
            "episode",
            Some(season.id),
            Some(1),
            Some(1),
            MediaItemSeed {
                title: "Episode One".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("seed episode 1 item");
    let episode2 = app
        .storage
        .upsert_from_scan(
            show_library.id,
            "episode",
            Some(season.id),
            Some(2),
            Some(1),
            MediaItemSeed {
                title: "Episode Two".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("seed episode 2 item");
    assert_ne!(episode1.id, episode2.id, "at least 2 distinct episodes seeded");

    let episode1_file = app
        .storage
        .upsert_media_file(
            episode1.id,
            &ep1_path.to_string_lossy(),
            true,
            MediaFileSeed {
                container: Some("mp4".to_string()),
                video_codec: Some("h264".to_string()),
                audio_codec: Some("aac".to_string()),
                width: Some(320),
                height: Some(240),
                duration_ms: Some(2000),
                size_bytes: Some(std::fs::metadata(&ep1_path).unwrap().len() as i64),
                ..Default::default()
            },
        )
        .await
        .expect("seed episode 1 media_file");
    let _episode2_file = app
        .storage
        .upsert_media_file(
            episode2.id,
            &ep2_path.to_string_lossy(),
            true,
            MediaFileSeed {
                container: Some("mp4".to_string()),
                video_codec: Some("h264".to_string()),
                audio_codec: Some("aac".to_string()),
                width: Some(320),
                height: Some(240),
                duration_ms: Some(2000),
                size_bytes: Some(std::fs::metadata(&ep2_path).unwrap().len() as i64),
                ..Default::default()
            },
        )
        .await
        .expect("seed episode 2 media_file");

    // =========================================================================
    // MOVIE — replicate exactly what `start_playback_and_navigate` does:
    // GET /items/{id} to find the primary file, then POST /playback/sessions
    // with that (media_item_id, media_file_id) pair. See
    // `apps/frontend/src/playback.rs`.
    // =========================================================================
    let movie_detail_resp = auth(app.client.get(app.url(&format!("/items/{}", movie.id))))
        .send()
        .await
        .expect("GET /items/{movie.id}");
    let movie_detail_resp = expect_status(movie_detail_resp, StatusCode::OK, "GET movie detail").await;
    let movie_detail: MediaItemDetail = movie_detail_resp.json().await.expect("parse movie detail");
    let movie_primary_file = movie_detail
        .files
        .iter()
        .find(|f| f.is_primary)
        .or_else(|| movie_detail.files.first())
        .expect("movie detail must carry its primary file, exactly what the frontend's playback.rs reads");
    assert_eq!(movie_primary_file.id, movie_file.id);

    let movie_session_resp = auth(app.client.post(app.url("/playback/sessions")))
        .json(&StartPlaybackSessionRequest {
            media_item_id: movie_detail.item.id,
            media_file_id: movie_primary_file.id,
            incognito: false,
            capabilities: None,
        })
        .send()
        .await
        .expect("POST /playback/sessions (movie)");
    let movie_session_resp = expect_status(movie_session_resp, StatusCode::OK, "start movie playback session").await;
    let movie_session: ApiPlaybackSession = movie_session_resp.json().await.expect("parse movie playback session");

    println!("=== Movie PlaybackSession (real POST /playback/sessions) ===");
    println!("session.id:            {}", movie_session.id);
    println!("session.media_item_id: {}", movie_session.media_item_id);
    println!("session.media_file_id: {}", movie_session.media_file_id);
    println!("session.direct_play:   {}", movie_session.direct_play);
    println!("session.playlist_url:  {:?}", movie_session.playlist_url);

    assert_ne!(movie_session.id, Uuid::nil(), "must be a real, usable session id");
    assert_eq!(movie_session.media_item_id, movie.id);
    assert_eq!(movie_session.media_file_id, movie_file.id);
    assert!(
        movie_session.direct_play,
        "a real h264/aac/mp4 320x240 file must be evaluated as direct-playable by the real DirectPlayDecision logic"
    );

    // Route::Watch's actual byte-serving path: confirm this exact session id
    // resolves to something real, not a 404.
    let movie_direct_resp = auth(app.client.get(app.url(&format!(
        "/playback/sessions/{}/direct",
        movie_session.id
    ))))
    .send()
    .await
    .expect("GET /playback/sessions/{id}/direct (movie)");
    let movie_direct_resp = expect_status(movie_direct_resp, StatusCode::OK, "GET movie direct stream").await;
    let movie_bytes = movie_direct_resp.bytes().await.expect("read movie direct stream body");
    let movie_file_len = std::fs::metadata(&movie_path).unwrap().len() as usize;
    println!(
        "GET /playback/sessions/{}/direct -> 200, {} bytes (source file is {} bytes)",
        movie_session.id,
        movie_bytes.len(),
        movie_file_len
    );
    assert_eq!(movie_bytes.len(), movie_file_len, "direct stream must serve the real file's full bytes");

    // A random, never-issued session id must genuinely 404 — the contrast
    // that proves the 200 above is meaningful, not a route that always
    // succeeds regardless of session id.
    let bogus_direct_resp = auth(app.client.get(app.url(&format!(
        "/playback/sessions/{}/direct",
        Uuid::new_v4()
    ))))
    .send()
    .await
    .expect("GET /playback/sessions/{random-id}/direct");
    assert_eq!(bogus_direct_resp.status(), StatusCode::NOT_FOUND, "an unissued session id must 404");

    // =========================================================================
    // EPISODE — same replication of the frontend's episode Play button
    // (`pages/item_detail/episodes.rs`'s `play_episode` closure calls the
    // exact same `start_playback_and_navigate` helper with the episode's id).
    // =========================================================================
    let episode_detail_resp = auth(app.client.get(app.url(&format!("/items/{}", episode1.id))))
        .send()
        .await
        .expect("GET /items/{episode1.id}");
    let episode_detail_resp = expect_status(episode_detail_resp, StatusCode::OK, "GET episode detail").await;
    let episode_detail: MediaItemDetail = episode_detail_resp.json().await.expect("parse episode detail");
    let episode_primary_file = episode_detail
        .files
        .iter()
        .find(|f| f.is_primary)
        .or_else(|| episode_detail.files.first())
        .expect("episode detail must carry its primary file");
    assert_eq!(episode_primary_file.id, episode1_file.id);

    let episode_session_resp = auth(app.client.post(app.url("/playback/sessions")))
        .json(&StartPlaybackSessionRequest {
            media_item_id: episode_detail.item.id,
            media_file_id: episode_primary_file.id,
            incognito: false,
            capabilities: None,
        })
        .send()
        .await
        .expect("POST /playback/sessions (episode)");
    let episode_session_resp =
        expect_status(episode_session_resp, StatusCode::OK, "start episode playback session").await;
    let episode_session: ApiPlaybackSession = episode_session_resp.json().await.expect("parse episode playback session");

    println!("=== Episode PlaybackSession (real POST /playback/sessions) ===");
    println!("session.id:            {}", episode_session.id);
    println!("session.media_item_id: {}", episode_session.media_item_id);
    println!("session.media_file_id: {}", episode_session.media_file_id);
    println!("session.direct_play:   {}", episode_session.direct_play);

    assert_ne!(episode_session.id, Uuid::nil());
    assert_ne!(episode_session.id, movie_session.id, "each session must be genuinely distinct");
    assert_eq!(episode_session.media_item_id, episode1.id);
    assert_eq!(episode_session.media_file_id, episode1_file.id);
    assert!(episode_session.direct_play);

    let episode_direct_resp = auth(app.client.get(app.url(&format!(
        "/playback/sessions/{}/direct",
        episode_session.id
    ))))
    .send()
    .await
    .expect("GET /playback/sessions/{id}/direct (episode)");
    let episode_direct_resp = expect_status(episode_direct_resp, StatusCode::OK, "GET episode direct stream").await;
    let episode_bytes = episode_direct_resp.bytes().await.expect("read episode direct stream body");
    let episode_file_len = std::fs::metadata(&ep1_path).unwrap().len() as usize;
    println!(
        "GET /playback/sessions/{}/direct -> 200, {} bytes (source file is {} bytes)",
        episode_session.id,
        episode_bytes.len(),
        episode_file_len
    );
    assert_eq!(episode_bytes.len(), episode_file_len, "direct stream must serve the episode's full real bytes");

    // Cross-check: the episode's stream bytes must differ from the movie's
    // (different tone burned into a different real file) — proves the
    // session->file resolution isn't accidentally serving the same file
    // twice.
    assert_ne!(movie_bytes.as_ref(), episode_bytes.as_ref(), "movie and episode must stream distinct real files");

    let _ = PathBuf::new(); // (keep PathBuf import meaningful if unused paths trimmed above)
}
