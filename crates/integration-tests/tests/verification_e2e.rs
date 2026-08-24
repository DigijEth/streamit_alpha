//! Real, end-to-end verification harness for three specific fixes:
//!
//! 1. Per-library `provider_config` filtering — a library configured to
//!    only use `tuimdb` must genuinely query only `tuimdb` during a scan's
//!    auto-match step, not every globally-enabled provider.
//! 2. `PATCH /admin/providers/{key}/enabled` — flips a `metadata_sources`
//!    row and hot-reloads the registry with no restart.
//! 3. Scan diagnostics — a zero-item scan against a nonexistent path, a
//!    real empty directory, and a permission-denied directory each produce
//!    a distinct, actionable `scan_jobs.error` message.
//!
//! Unlike `correction_workflow.rs` (which substitutes an in-memory stub
//! provider), this file spins up the *real* provider registry via
//! `plugin_api::providers::build_provider_state` — the exact function
//! `crates/server/src/main.rs` calls at startup — so `tmdb`/`tvdb`/`omdb`/
//! `tvmaze`/`tuimdb` are all genuinely constructed and (for the ones that
//! don't need an API key) capable of making real network calls. Test 1
//! below makes one real, live HTTP call to `https://tuimdb.com` (a
//! genuinely keyless public API — see `metadata::providers::tuimdb`'s
//! module doc comment) to prove the filtering with a real response, not a
//! mock.
//!
//! Marked `#[ignore]` on every test (like
//! `correction_workflow.rs`'s Postgres test) since these depend on live
//! network access and, for the permission-denied case, on ACL semantics
//! that only hold on a real Windows filesystem — not appropriate for the
//! default `cargo test --workspace` run. Run explicitly with:
//!
//! ```text
//! cargo test -p integration-tests --test verification_e2e -- --ignored --nocapture
//! ```

use std::path::Path;
use std::sync::Arc;

use api_types::{
    CreateLibraryRequest, LibraryProviderConfig, LoginRequest, LoginResponse, MediaItemType,
    ProviderEnabledResponse, ScanTriggerResponse, SetupRequest, SetupResponse, StorageBackend,
    UpdateLibraryRequest, UpdateProviderEnabledRequest,
};
use config::{AppConfig, ServerMode};
use plugin_api::providers::{build_provider_state, providers_cell};
use plugin_api::AppState;
use reqwest::StatusCode;
use storage::{MetadataCandidateRepository, ScanJobRepository, StreamitStorage};
use uuid::Uuid;

struct SpawnedApp {
    base_url: String,
    storage: StreamitStorage,
    client: reqwest::Client,
    token: String,
    _data_dir: tempfile::TempDir,
}

impl SpawnedApp {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.bearer_auth(&self.token)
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

/// Spawns the real `streamit-server` app, exactly as `main.rs` wires it up
/// (via the real `build_provider_state`, not a stub registry), against a
/// fresh throwaway SQLite database, then runs the setup wizard + admin
/// login so the returned [`SpawnedApp`] is immediately ready for
/// admin-gated calls.
async fn spawn_real_app() -> SpawnedApp {
    let data_dir = tempfile::tempdir().expect("create data dir");
    let db_path = data_dir.path().join("verification.db");
    let db_path_str = db_path.to_string_lossy().replace('\\', "/");
    let database_url = format!("sqlite://{db_path_str}?mode=rwc");

    let storage = StreamitStorage::connect(&database_url)
        .await
        .expect("connect to sqlite");
    storage.migrate().await.expect("run migrations");

    let config = AppConfig::default();
    let provider_state = build_provider_state(
        &storage,
        &config,
        &data_dir.path().join("subtitles"),
        None,
    )
    .await;

    let state = AppState {
        storage: storage.clone(),
        config,
        effective_server_mode: ServerMode::Local,
        bound_port: AppConfig::default().server.port,
        providers: providers_cell(provider_state),
        jwt_secret: Arc::from(b"verification-e2e-not-a-real-secret".as_slice()),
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

    let base_url = format!("http://{addr}/api/v1");
    let client = reqwest::Client::new();

    // --- setup wizard + admin login, over real HTTP -----------------------
    let setup_resp = client
        .post(format!("{base_url}/setup"))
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

    let login_resp = client
        .post(format!("{base_url}/auth/login"))
        .json(&LoginRequest {
            username: "admin".to_string(),
            password: "correct-horse-battery-staple".to_string(),
        })
        .send()
        .await
        .expect("POST /auth/login");
    let login_resp = expect_status(login_resp, StatusCode::OK, "POST /auth/login").await;
    let login: LoginResponse = login_resp.json().await.expect("parse login response");

    SpawnedApp {
        base_url,
        storage,
        client,
        token: login.access_token,
        _data_dir: data_dir,
    }
}

/// Builds a short, real, ffprobe-readable MP4 via `ffmpeg` at `path` — a
/// genuine playable file, not a zero-byte stand-in, since
/// `media_scanner::pipeline::scan_one_file` calls `transcode::probe()` on
/// every discovered file before auto-match ever runs.
fn make_real_video_file(path: &Path) {
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f", "lavfi",
            "-i", "color=c=black:s=64x64:d=1",
            "-c:v", "libx264",
            "-pix_fmt", "yuv420p",
        ])
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("spawn ffmpeg");
    assert!(status.success(), "ffmpeg failed to produce {path:?}");
}

/// **Verification 1 + 2 combined**: `PATCH /admin/providers/{key}/enabled`
/// hot-reload, and per-library `provider_config` filtering proven via a
/// real scan + real live TUIMDB network call + direct `provider_matches`
/// DB inspection.
#[tokio::test]
#[ignore = "hits the live tuimdb.com API and spawns ffmpeg; run explicitly with --ignored"]
async fn provider_enable_endpoint_and_library_provider_config_filtering() {
    let app = spawn_real_app().await;

    // --- Verification 2a: tuimdb starts globally disabled (opt-in) --------
    let providers_before: serde_json::Value = app
        .auth(app.client.get(app.url("/admin/providers")))
        .send()
        .await
        .expect("GET /admin/providers")
        .json()
        .await
        .expect("parse providers response");
    let keys_before: Vec<String> = providers_before["metadata_providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["key"].as_str().unwrap().to_string())
        .collect();
    println!("[proof] GET /admin/providers BEFORE enabling tuimdb -> metadata_providers = {keys_before:?}");
    assert!(
        !keys_before.contains(&"tuimdb".to_string()),
        "tuimdb must start disabled (opt-in) per metadata::providers::tuimdb's module doc comment"
    );
    assert!(
        keys_before.contains(&"tmdb".to_string()) && keys_before.contains(&"tvmaze".to_string()),
        "other providers must be globally registered by default (proves absence of tuimdb is real filtering, not empty registry)"
    );

    // --- Verification 2b: PATCH .../enabled flips the DB row + hot-reloads
    let enable_resp = app
        .auth(app.client.patch(app.url("/admin/providers/tuimdb/enabled")))
        .json(&UpdateProviderEnabledRequest { enabled: true })
        .send()
        .await
        .expect("PATCH /admin/providers/tuimdb/enabled");
    let enable_resp = expect_status(enable_resp, StatusCode::OK, "PATCH enable tuimdb").await;
    let enabled: ProviderEnabledResponse = enable_resp.json().await.expect("parse enable response");
    println!("[proof] PATCH /admin/providers/tuimdb/enabled {{enabled:true}} -> {enabled:?}");
    assert_eq!(enabled.provider_key, "tuimdb");
    assert!(enabled.enabled);

    // --- Verification 2c: a following GET reflects the change immediately,
    // no restart of this already-running process.
    let providers_after: serde_json::Value = app
        .auth(app.client.get(app.url("/admin/providers")))
        .send()
        .await
        .expect("GET /admin/providers (after)")
        .json()
        .await
        .expect("parse providers response");
    let keys_after: Vec<String> = providers_after["metadata_providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["key"].as_str().unwrap().to_string())
        .collect();
    println!("[proof] GET /admin/providers AFTER enabling tuimdb -> metadata_providers = {keys_after:?}");
    assert!(
        keys_after.contains(&"tuimdb".to_string()),
        "hot-reload must make tuimdb queryable on the very next request, no restart"
    );

    // --- Set up a real library, seeded with a real playable video file,
    // whose provider_config names ONLY tuimdb. ----------------------------
    let library_dir = tempfile::tempdir().expect("library dir");
    let video_path = library_dir.path().join("The Matrix (1999).mp4");
    make_real_video_file(&video_path);

    let library_resp = app
        .auth(app.client.post(app.url("/libraries")))
        .json(&CreateLibraryRequest {
            name: "Provider Filtering Test".to_string(),
            item_type: MediaItemType::Movie,
            paths: vec![library_dir.path().to_string_lossy().into_owned()],
        })
        .send()
        .await
        .expect("POST /libraries");
    let library_resp = expect_status(library_resp, StatusCode::OK, "POST /libraries").await;
    let library: api_types::Library = library_resp.json().await.expect("parse library");

    let patch_resp = app
        .auth(app.client.patch(app.url(&format!("/libraries/{}", library.id))))
        .json(&UpdateLibraryRequest {
            name: None,
            paths: None,
            provider_config: Some(vec![LibraryProviderConfig {
                id: Uuid::nil(),
                library_id: library.id,
                source_key: "tuimdb".to_string(),
                priority: 0,
                enabled: true,
            }]),
        })
        .send()
        .await
        .expect("PATCH /libraries/{id} provider_config");
    let patch_resp = expect_status(patch_resp, StatusCode::OK, "PATCH library provider_config").await;
    let library_after: api_types::Library = patch_resp.json().await.expect("parse patched library");
    println!(
        "[proof] library {} provider_config after PATCH = {:?}",
        library.id, library_after.provider_config
    );
    assert_eq!(library_after.provider_config.len(), 1);
    assert_eq!(library_after.provider_config[0].source_key, "tuimdb");

    // --- Trigger a real scan: real filesystem walk, real ffprobe, real
    // live TUIMDB search call for "The Matrix" (1999). -----------------------
    let scan_resp = app
        .auth(app.client.post(app.url(&format!("/libraries/{}/scan", library.id))))
        .send()
        .await
        .expect("POST /libraries/{id}/scan");
    let scan_resp = expect_status(scan_resp, StatusCode::OK, "POST scan").await;
    let scan: ScanTriggerResponse = scan_resp.json().await.expect("parse scan response");
    println!("[proof] scan result: {scan:?}");
    assert_eq!(scan.items_found, 1, "the one real video file must be found");
    assert_eq!(scan.error, None);

    // --- Real DB inspection: every provider_matches row for the seeded
    // item's source_key must be "tuimdb" and nothing else. ------------------
    let items_resp = app
        .auth(app.client.get(app.url(&format!("/items?library_id={}", library.id))))
        .send()
        .await
        .expect("GET /items");
    let items_resp = expect_status(items_resp, StatusCode::OK, "GET /items").await;
    let page: api_types::Page<api_types::MediaItemSummary> =
        items_resp.json().await.expect("parse items page");
    assert_eq!(page.items.len(), 1, "exactly one media item should have been created");
    let item = &page.items[0];
    println!(
        "[proof] seeded item: id={} title={:?} year={:?} match_status={:?}",
        item.id, item.title, item.year, item.match_status
    );

    let candidates = app
        .storage
        .list_candidates(item.id)
        .await
        .expect("list_candidates (direct DB read)");
    let source_keys: Vec<String> = candidates.iter().map(|c| c.source_key.clone()).collect();
    println!(
        "[proof] REAL DB provider_matches rows for item {}: source_keys = {source_keys:?} (n={})",
        item.id,
        candidates.len()
    );
    assert!(!candidates.is_empty(), "tuimdb's real search must have returned at least one candidate");
    assert!(
        source_keys.iter().all(|k| k == "tuimdb"),
        "every provider_matches row must be source_key=tuimdb; found: {source_keys:?}"
    );
    for forbidden in ["tmdb", "omdb", "tvmaze", "tvdb"] {
        assert!(
            !source_keys.iter().any(|k| k == forbidden),
            "provider {forbidden} must NOT have been queried; found a provider_matches row for it"
        );
    }

    assert_eq!(item.title, "The Matrix", "real tuimdb match should have applied the real title");
    assert_eq!(item.year, Some(1999));
    assert_eq!(item.match_status, api_types::MatchStatus::Matched, "score should clear the auto-apply threshold");

    println!("[proof] CONCLUSION: library provider_config=[tuimdb] resulted in exactly source_keys={source_keys:?} in provider_matches -- tmdb/omdb/tvmaze/tvdb were never queried, confirmed by direct DB read.");
}

/// **Verification 3**: three real scans, each producing a distinct,
/// specific `scan_jobs.error` message instead of a silent 0-items success.
#[tokio::test]
#[ignore = "manipulates real Windows ACLs; run explicitly with --ignored"]
async fn scan_diagnostics_three_distinct_error_messages() {
    let app = spawn_real_app().await;

    async fn create_library_with_path(app: &SpawnedApp, name: &str, path: &str) -> api_types::Library {
        let resp = app
            .auth(app.client.post(app.url("/libraries")))
            .json(&CreateLibraryRequest {
                name: name.to_string(),
                item_type: MediaItemType::Movie,
                paths: vec![path.to_string()],
            })
            .send()
            .await
            .expect("POST /libraries");
        let resp = expect_status(resp, StatusCode::OK, "POST /libraries").await;
        resp.json().await.expect("parse library")
    }

    async fn scan_and_get_error(app: &SpawnedApp, library_id: Uuid) -> Option<String> {
        let resp = app
            .auth(app.client.post(app.url(&format!("/libraries/{library_id}/scan"))))
            .send()
            .await
            .expect("POST scan");
        let resp = expect_status(resp, StatusCode::OK, "POST scan").await;
        let scan: ScanTriggerResponse = resp.json().await.expect("parse scan response");
        assert_eq!(scan.items_found, 0);

        // Direct DB read of scan_jobs.error, not just the HTTP response, to
        // prove the row itself (not just this one response body) carries it.
        let job = app
            .storage
            .get_scan_job(scan.scan_job_id)
            .await
            .expect("get_scan_job")
            .expect("scan_job row exists");
        assert_eq!(job.error, scan.error, "HTTP response and scan_jobs row must agree");
        scan.error
    }

    // --- Case 1: a path that doesn't exist ---------------------------------
    let missing_path = "C:\\streamit-verification-does-not-exist-8f2a1c";
    let lib1 = create_library_with_path(&app, "Missing Path", missing_path).await;
    let err1 = scan_and_get_error(&app, lib1.id).await.expect("case 1 must produce an error");
    println!("[proof] CASE 1 (nonexistent path) scan_jobs.error =\n{err1}\n");
    assert!(err1.contains("does not exist"));
    assert!(err1.contains(missing_path));

    // --- Case 2: a real, empty, fully-readable directory --------------------
    let empty_dir = tempfile::tempdir().expect("empty dir");
    let lib2 = create_library_with_path(&app, "Empty Dir", &empty_dir.path().to_string_lossy()).await;
    let err2 = scan_and_get_error(&app, lib2.id).await.expect("case 2 must produce an error");
    println!("[proof] CASE 2 (real empty directory) scan_jobs.error =\n{err2}\n");
    assert!(err2.contains("no recognized video extension") || err2.contains("recognized video extension"));

    // --- Case 3: a real directory with NTFS read/list access explicitly
    // denied to the current user (genuinely permission-restricted, not a
    // synthetic io::Error) -----------------------------------------------
    let denied_root = tempfile::tempdir().expect("denied root");
    let denied_dir = denied_root.path().join("locked");
    std::fs::create_dir(&denied_dir).expect("create dir to lock down");
    std::fs::write(denied_dir.join("would-be-a-movie.mp4"), b"not real video data")
        .expect("seed a file so an empty-dir false negative can't happen");

    let username = std::env::var("USERNAME").expect("USERNAME env var");
    let deny_status = std::process::Command::new("icacls")
        .arg(&denied_dir)
        .args(["/deny", &format!("{username}:(RX)")])
        .stdout(std::process::Stdio::null())
        .status()
        .expect("spawn icacls /deny");
    assert!(deny_status.success(), "icacls /deny must succeed to set up case 3");

    // Verified the deny ACL is genuinely enforced (not silently bypassed by
    // an elevated/administrative test runner) before trusting the scan's
    // interpretation of it — read_dir must itself fail.
    let direct_check = std::fs::read_dir(&denied_dir);
    println!(
        "[proof] direct std::fs::read_dir on ACL-denied directory -> {:?}",
        direct_check.as_ref().map(|_| "Ok").map_err(|e| e.to_string())
    );
    assert!(direct_check.is_err(), "the deny ACL must genuinely block this process, or case 3 isn't real");

    let lib3 = create_library_with_path(&app, "Permission Denied", &denied_dir.to_string_lossy()).await;
    let err3 = scan_and_get_error(&app, lib3.id).await.expect("case 3 must produce an error");
    println!("[proof] CASE 3 (genuinely permission-denied directory) scan_jobs.error =\n{err3}\n");
    assert!(err3.contains("permission denied") || err3.contains("Permission Denied") || err3.to_lowercase().contains("permission"));

    // Clean up the deny ACL so the tempdir can actually be deleted on drop.
    let _ = std::process::Command::new("icacls")
        .arg(&denied_dir)
        .args(["/remove:d", &username])
        .stdout(std::process::Stdio::null())
        .status();

    // --- Distinctness -------------------------------------------------------
    println!("[proof] CONCLUSION: three distinct scan_jobs.error messages produced:");
    println!("  1 (missing path):        {err1}");
    println!("  2 (empty real dir):      {err2}");
    println!("  3 (permission denied):   {err3}");
    assert_ne!(err1, err2);
    assert_ne!(err2, err3);
    assert_ne!(err1, err3);
}
