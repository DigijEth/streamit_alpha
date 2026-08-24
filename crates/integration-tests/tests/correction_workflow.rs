//! End-to-end HTTP test of the correction workflow described in
//! `docs/PHASE1_DESIGN.md`'s "Verification plan" and "Correction workflow
//! (end to end)" sections:
//!
//!   auto-match -> wrong match -> manual correction (all 3 paths) -> lock
//!   -> rescan-doesn't-clobber
//!
//! Runs the real `streamit-server` axum app (`server::routes::build_router`)
//! on an ephemeral TCP port, against a throwaway database, and drives it
//! entirely over HTTP with `reqwest` — no shortcuts through internal
//! handler functions. The only non-HTTP calls are (a) seeding fixture
//! `media_items`/`provider_matches` directly via `storage`, since the task
//! is the metadata/correction API surface, not the filesystem scanner, and
//! (b) directly invoking `metadata::apply_metadata_to_storage` — the exact
//! function `media_scanner::pipeline::run_auto_match` calls on every
//! rescan's auto-match step — to simulate a rescan re-applying provider
//! data. That second point deserves a callout: `media_scanner::scan_library`
//! only re-runs auto-match for a `media_items` row whose `match_status !=
//! "matched"` (see `pipeline.rs`'s `scan_one_file`), and it only ever
//! discovers items via a real filesystem walk of the library's configured
//! paths. Since these fixtures are DB-only (per the task: "no need for real
//! video files"), `POST /libraries/{id}/scan` structurally cannot reach
//! them once they're matched — it just returns a same-run to confirm the
//! route itself works (0 files found, nothing touched). The actual
//! lock-respecting behavior ("field-write step always checks locked first")
//! lives in `storage::MediaItemRepository::apply_provider_fields`, reached
//! from a rescan via `apply_metadata_to_storage` — calling that directly
//! with a fresh candidate is what genuinely exercises "does a rescan clobber
//! a locked field", without needing real media files on disk.

use std::sync::Arc;

use api_types::{
    CreateLibraryRequest, FieldChangeKind, LoginRequest, LoginResponse, ManualMatchSearchRequest,
    ManualMatchSearchResponse, MatchStatus, MediaItem, MediaItemDetail, MediaItemType,
    MetadataFieldHistoryEntry, MetadataFieldValue, Page, ProviderMatch, SetupRequest,
    SetupResponse, StorageBackend,
};
use async_trait::async_trait;
use config::{AppConfig, ServerMode};
use metadata::{MetadataError, MetadataProvider, NormalizedMediaMetadata, ProviderRegistry, SearchQuery};
use plugin_api::providers::{providers_cell, ProviderState};
use plugin_api::AppState;
use reqwest::StatusCode;
use serde_json::json;
use storage::{
    MediaItemRepository, MediaItemSeed, MetadataCandidateRepository, MetadataSourceRepository,
    StreamitStorage,
};
use subtitles::SubtitleProviderRegistry;
use uuid::Uuid;

/// Source key our manual-search fixture provider registers under. Deliberately
/// distinct from "tmdb"/"tvdb"/"omdb" so it's obvious in assertions which
/// path (auto-match seed vs. manual search) produced a given candidate.
const STUB_PROVIDER_KEY: &str = "stub_provider";

/// A minimal, in-memory [`MetadataProvider`] standing in for a real network
/// provider (TMDB/TVDB/OMDb) — exercises the real `POST
/// /items/{id}/matches/search` -> `ProviderRegistry::get` -> `search()` ->
/// `add_candidate` code path in `crates/server/src/routes/items.rs`
/// (`manual_search`) without making a live HTTP call, per the task's "mock/
/// stub the metadata provider call" allowance. Always returns the same
/// canned candidate regardless of query — good enough to prove the wiring,
/// since scoring/filtering isn't this provider's job.
struct StubProvider {
    canned: Vec<NormalizedMediaMetadata>,
}

/// The one candidate [`StubProvider`] returns from `search()` — correction
/// path (b)'s "manual provider search" result. Kept as a function (not a
/// spawn-time-only value) so the test's assertions and the provider's
/// canned response are provably the same data instead of two hand-typed
/// copies drifting apart.
fn manual_search_canned_metadata() -> NormalizedMediaMetadata {
    normalized(
        STUB_PROVIDER_KEY,
        "manual-external-id",
        "The Matrix",
        Some(1999),
        "Overview corrected via manual provider search.",
    )
}

#[async_trait]
impl MetadataProvider for StubProvider {
    fn key(&self) -> &'static str {
        STUB_PROVIDER_KEY
    }

    fn supports(&self, item_type: MediaItemType) -> bool {
        item_type == MediaItemType::Movie
    }

    async fn search(&self, _query: &SearchQuery) -> metadata::Result<Vec<NormalizedMediaMetadata>> {
        Ok(self.canned.clone())
    }

    async fn fetch(
        &self,
        external_id: &str,
        _item_type: MediaItemType,
    ) -> metadata::Result<NormalizedMediaMetadata> {
        self.canned
            .iter()
            .find(|c| c.external_id == external_id)
            .cloned()
            .ok_or_else(|| MetadataError::NotFound {
                provider: STUB_PROVIDER_KEY,
                external_id: external_id.to_string(),
            })
    }
}

fn normalized(
    source_key: &str,
    external_id: &str,
    title: &str,
    year: Option<i32>,
    overview: &str,
) -> NormalizedMediaMetadata {
    NormalizedMediaMetadata {
        source_key: source_key.to_string(),
        external_id: external_id.to_string(),
        item_type: MediaItemType::Movie,
        title: title.to_string(),
        original_title: None,
        overview: Some(overview.to_string()),
        year,
        runtime_minutes: Some(136),
        genres: vec!["Sci-Fi".to_string()],
        people: vec![],
        artwork: vec![],
        external_ids: vec![],
    }
}

/// A running instance of the real StreamIt axum app, bound to an ephemeral
/// port, plus the raw [`StreamitStorage`] handle for fixture setup /
/// assertions that have no corresponding read endpoint.
struct SpawnedApp {
    base_url: String,
    storage: StreamitStorage,
    client: reqwest::Client,
    // Held only to keep the tempdir alive for the app's lifetime.
    _data_dir: tempfile::TempDir,
}

impl SpawnedApp {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

/// Connects + migrates `database_url` (SQLite or Postgres, dispatched at
/// runtime by `StreamitStorage::connect` per PHASE1_DESIGN.md's "Storage
/// engine: SeaORM" decision), then spins up the real `server::routes`
/// router on `127.0.0.1:0` — mirroring `crates/server/src/main.rs`'s wiring
/// but with an in-memory `StubProvider` standing in for the real
/// TMDB/TVDB/OMDb providers, and every optional integration (linked
/// accounts/YouTube/Twitch) left unconfigured, exactly as the production
/// binary leaves them when their env vars aren't set.
async fn spawn_app(database_url: &str) -> SpawnedApp {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("sqlx=debug"))
        .with_test_writer()
        .try_init();

    let storage = StreamitStorage::connect(database_url)
        .await
        .expect("connect to database");

    // Unlike the SQLite path (a brand-new tempfile per test run), the
    // Postgres test points at one long-lived database (the task asks for a
    // `DATABASE_URL` env var, not a container spun up fresh per test), so
    // reset it to an empty schema first — otherwise a second run (or
    // `--include-ignored` running both tests back to back) sees the first
    // run's admin user already present and fails the "fresh DB needs setup"
    // assertion instead of exercising the setup wizard at all.
    if !database_url.starts_with("sqlite:") {
        reset_postgres_schema(&storage).await;
    }

    storage.migrate().await.expect("run migrations");

    let mut metadata_registry = ProviderRegistry::new();
    metadata_registry.register(Arc::new(StubProvider {
        canned: vec![manual_search_canned_metadata()],
    }));

    // Mirrors what `crates/server/src/main.rs` does for its real provider
    // registrations: every `metadata_sources.key` a `provider_matches`/
    // `metadata_field_values` row can reference must exist first (both
    // columns are FKs into `metadata_sources`) — see
    // `storage::MetadataSourceRepository`'s doc comment. `storage.migrate()`
    // already seeded "user"/"filename_parser"; this test additionally
    // writes rows under "tmdb" (seeded directly via `add_candidate` to
    // simulate auto-match) and the stub provider's own key.
    for provider in metadata_registry.all() {
        storage
            .ensure_metadata_source(provider.key(), provider.key())
            .await
            .expect("seed provider's metadata_sources row");
    }
    storage
        .ensure_metadata_source("tmdb", "tmdb")
        .await
        .expect("seed tmdb metadata_sources row");

    let subtitle_registry = SubtitleProviderRegistry::new();

    let data_dir = tempfile::tempdir().expect("create data dir");

    let provider_state = ProviderState {
        metadata_registry: Arc::new(metadata_registry),
        subtitle_registry: Arc::new(subtitle_registry),
        youtube: None,
        twitch: None,
    };

    let state = AppState {
        storage: storage.clone(),
        config: AppConfig::default(),
        effective_server_mode: ServerMode::Local,
        bound_port: AppConfig::default().server.port,
        providers: providers_cell(provider_state),
        jwt_secret: Arc::from(b"integration-test-not-a-real-secret".as_slice()),
        access_token_ttl_seconds: 3600,
        refresh_token_ttl_seconds: 86_400,
        transcode_cache_dir: data_dir.path().join("transcode-cache"),
        trickplay_cache_dir: data_dir.path().join("trickplay-cache"),
        subtitle_download_dir: data_dir.path().join("subtitles"),
        analysis_scratch_dir: data_dir.path().join("analysis-scratch"),
        linked_accounts_key: None,
    };

    // Exactly what `crates/server/src/main.rs` mounts: the whole app under
    // `/api/v1`, using the crate's real, production route wiring.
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

/// Drops and recreates the `public` schema so a shared Postgres database
/// (identified once via `DATABASE_URL`, not spun up fresh per run) starts
/// every test run genuinely empty — mirroring what a brand-new SQLite
/// tempfile already gives the SQLite test for free.
async fn reset_postgres_schema(storage: &StreamitStorage) {
    use sea_orm::ConnectionTrait;
    storage
        .conn
        .execute_unprepared("DROP SCHEMA public CASCADE; CREATE SCHEMA public;")
        .await
        .expect("reset postgres public schema");
}

async fn expect_status(resp: reqwest::Response, expected: StatusCode, ctx: &str) -> reqwest::Response {
    let status = resp.status();
    if status != expected {
        let body = resp.text().await.unwrap_or_default();
        panic!("{ctx}: expected {expected}, got {status}: {body}");
    }
    resp
}

/// Runs the entire "Correction workflow (end to end)" sequence against an
/// already-spawned app, per `docs/PHASE1_DESIGN.md`'s "Verification plan":
/// setup wizard -> admin login -> create library -> seed fixture items ->
/// simulate a wrong auto-match -> correct it via all three paths -> lock a
/// field -> rescan -> assert the locked field survives.
async fn run_correction_workflow(app: &SpawnedApp, database_url: &str) {
    // --- Setup wizard: fresh DB, no admin yet. ---------------------------
    let status: serde_json::Value = app
        .client
        .get(app.url("/setup/status"))
        .send()
        .await
        .expect("GET /setup/status")
        .json()
        .await
        .expect("parse setup status");
    assert_eq!(status["needs_setup"], true, "fresh DB should need setup");

    let storage_backend = if database_url.starts_with("sqlite:") {
        StorageBackend::Sqlite
    } else {
        StorageBackend::Postgres
    };

    let setup_resp = app
        .client
        .post(app.url("/setup"))
        .json(&SetupRequest {
            storage_backend,
            connection_string: database_url.to_string(),
            admin_username: "admin".to_string(),
            admin_password: "correct-horse-battery-staple".to_string(),
        })
        .send()
        .await
        .expect("POST /setup");
    let setup_resp = expect_status(setup_resp, StatusCode::OK, "POST /setup").await;
    let setup: SetupResponse = setup_resp.json().await.expect("parse setup response");
    assert_eq!(setup.admin.username, "admin");
    assert!(setup.admin.is_admin);

    // A second setup call must be rejected now that an admin exists.
    let second_setup = app
        .client
        .post(app.url("/setup"))
        .json(&SetupRequest {
            storage_backend,
            connection_string: database_url.to_string(),
            admin_username: "admin2".to_string(),
            admin_password: "another-password-123".to_string(),
        })
        .send()
        .await
        .expect("POST /setup (second)");
    assert_eq!(second_setup.status(), StatusCode::CONFLICT);

    let status_after: serde_json::Value = app
        .client
        .get(app.url("/setup/status"))
        .send()
        .await
        .expect("GET /setup/status (after)")
        .json()
        .await
        .expect("parse setup status");
    assert_eq!(status_after["needs_setup"], false);

    // --- Admin login -------------------------------------------------------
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

    // --- Create a library ---------------------------------------------------
    let library_dir = tempfile::tempdir().expect("library dir");
    let library_resp = auth(app.client.post(app.url("/libraries")))
        .json(&CreateLibraryRequest {
            name: "Movies".to_string(),
            item_type: MediaItemType::Movie,
            paths: vec![library_dir.path().to_string_lossy().into_owned()],
        })
        .send()
        .await
        .expect("POST /libraries");
    let library_resp = expect_status(library_resp, StatusCode::OK, "POST /libraries").await;
    let library: api_types::Library = library_resp.json().await.expect("parse library");

    // --- Seed fixture media_items directly via storage ----------------------
    // Per the task: no real video files needed — the scanner/filename-parsing
    // surface isn't under test here, the correction API is. This mirrors
    // correction-workflow step 1 ("filename_parser seeds title/year,
    // unlocked, so it's browsable immediately").
    let matrix = app
        .storage
        .upsert_from_scan(
            library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "The Matrix".to_string(),
                year: Some(1999),
                ..Default::default()
            },
        )
        .await
        .expect("seed The Matrix");
    let inception = app
        .storage
        .upsert_from_scan(
            library.id,
            "movie",
            None,
            None,
            None,
            MediaItemSeed {
                title: "Inception".to_string(),
                year: Some(2010),
                ..Default::default()
            },
        )
        .await
        .expect("seed Inception");
    assert_ne!(matrix.id, inception.id);

    let list_resp = auth(app
        .client
        .get(app.url(&format!("/items?library_id={}", library.id))))
        .send()
        .await
        .expect("GET /items");
    let list_resp = expect_status(list_resp, StatusCode::OK, "GET /items").await;
    let page: Page<api_types::MediaItemSummary> = list_resp.json().await.expect("parse items page");
    assert_eq!(page.total, 2, "both fixture items should be listed");

    // --- Simulate auto-match producing a deliberately WRONG top candidate ---
    // Seeds `provider_matches` directly (as the task allows) for both a
    // wrong and a correct candidate, then applies the wrong one exactly as
    // `media_scanner::pipeline::run_auto_match` would for a score >= 0.85
    // ("AutoApply"): `apply_metadata_to_storage` + `set_primary_match`.
    let wrong_metadata = normalized(
        "tmdb",
        "wrong-external-id",
        "The Matrix Reloaded",
        Some(1999),
        "Wrong sequel mistakenly picked as the top auto-match candidate.",
    );
    let correct_metadata = normalized(
        "tmdb",
        "correct-external-id",
        "The Matrix",
        Some(1999),
        "A hacker discovers reality is a simulation.",
    );

    let wrong_payload = serde_json::to_value(&wrong_metadata).unwrap();
    let wrong_candidate = app
        .storage
        .add_candidate(
            matrix.id,
            "tmdb",
            "wrong-external-id",
            "movie",
            0.9,
            wrong_payload.clone(),
            wrong_payload,
        )
        .await
        .expect("seed wrong candidate");

    let correct_payload = serde_json::to_value(&correct_metadata).unwrap();
    let correct_candidate = app
        .storage
        .add_candidate(
            matrix.id,
            "tmdb",
            "correct-external-id",
            "movie",
            0.95,
            correct_payload.clone(),
            correct_payload,
        )
        .await
        .expect("seed correct candidate");

    metadata::apply_metadata_to_storage(&app.storage, matrix.id, wrong_candidate.id, &wrong_metadata)
        .await
        .expect("apply wrong auto-match");
    app.storage
        .set_primary_match(matrix.id, wrong_candidate.id)
        .await
        .expect("select wrong candidate as primary");

    let detail_resp = auth(app.client.get(app.url(&format!("/items/{}", matrix.id))))
        .send()
        .await
        .expect("GET /items/{id} after wrong auto-match");
    let detail_resp = expect_status(detail_resp, StatusCode::OK, "GET /items/{id}").await;
    let detail: MediaItemDetail = detail_resp.json().await.expect("parse item detail");
    assert_eq!(detail.item.title, "The Matrix Reloaded", "wrong match should have applied");
    assert_eq!(detail.item.match_status, MatchStatus::Matched);

    // --- Correction path (a): pick a different stored candidate -------------
    let select_resp = auth(app.client.post(app.url(&format!(
        "/items/{}/matches/{}/select",
        matrix.id, correct_candidate.id
    ))))
    .send()
    .await
    .expect("POST select correct candidate");
    let select_resp = expect_status(select_resp, StatusCode::OK, "select correct candidate").await;
    let item_after_select: MediaItem = select_resp.json().await.expect("parse selected item");
    assert_eq!(item_after_select.title, "The Matrix");
    assert_eq!(item_after_select.overview.as_deref(), Some("A hacker discovers reality is a simulation."));
    assert_eq!(item_after_select.match_status, MatchStatus::Matched);

    let matches_resp = auth(app.client.get(app.url(&format!("/items/{}/matches", matrix.id))))
        .send()
        .await
        .expect("GET matches");
    let matches_resp = expect_status(matches_resp, StatusCode::OK, "GET matches").await;
    let candidates: Vec<ProviderMatch> = matches_resp.json().await.expect("parse candidates");
    assert_eq!(candidates.len(), 2);
    let selected: Vec<_> = candidates.iter().filter(|c| c.is_selected).collect();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, correct_candidate.id);

    // --- Correction path (b): manual provider search + select ---------------
    // Simulates "auto-search picked the wrong title entirely (e.g. a
    // remake)" by searching a *different* provider (the stub, registered at
    // spawn time with the canned candidate from `manual_search_canned_metadata`)
    // that the auto-match step never queried, then selecting its result.
    let manual_search_resp = auth(app.client.post(app.url(&format!(
        "/items/{}/matches/search",
        matrix.id
    ))))
    .json(&ManualMatchSearchRequest {
        source_key: STUB_PROVIDER_KEY.to_string(),
        query: "The Matrix".to_string(),
        year: Some(1999),
        item_type: MediaItemType::Movie,
    })
    .send()
    .await
    .expect("POST manual search");
    let manual_search_resp = expect_status(manual_search_resp, StatusCode::OK, "manual search").await;
    let manual_search: ManualMatchSearchResponse =
        manual_search_resp.json().await.expect("parse manual search response");
    assert_eq!(manual_search.candidates.len(), 1, "stub provider should return its one canned candidate");
    let manual_candidate = &manual_search.candidates[0];
    assert_eq!(manual_candidate.source_key, STUB_PROVIDER_KEY);
    assert_eq!(manual_candidate.normalized.overview.as_deref(), Some("Overview corrected via manual provider search."));

    let manual_select_resp = auth(app.client.post(app.url(&format!(
        "/items/{}/matches/{}/select",
        matrix.id, manual_candidate.id
    ))))
    .send()
    .await
    .expect("POST select manual candidate");
    let manual_select_resp = expect_status(manual_select_resp, StatusCode::OK, "select manual candidate").await;
    let item_after_manual: MediaItem = manual_select_resp.json().await.expect("parse item after manual select");
    assert_eq!(item_after_manual.overview.as_deref(), Some("Overview corrected via manual provider search."));

    // --- Correction path (c): direct field edit with default locking --------
    // Deliberately omits `lock` from the JSON body to prove
    // `PatchFieldRequest`'s `#[serde(default = "default_true")]` really
    // locks by default, per PHASE1_DESIGN.md decision #6 ("Manual field
    // edits lock by default").
    let patch_resp = auth(app.client.patch(app.url(&format!(
        "/items/{}/fields/title",
        matrix.id
    ))))
    .json(&json!({ "value": "The Matrix (1999)" }))
    .send()
    .await
    .expect("PATCH field title");
    let patch_resp = expect_status(patch_resp, StatusCode::OK, "PATCH field title").await;
    let patched_field: MetadataFieldValue = patch_resp.json().await.expect("parse patched field");
    assert_eq!(patched_field.value, json!("The Matrix (1999)"));
    assert!(patched_field.locked, "direct field edit must lock by default");

    let detail_after_patch_resp = auth(app.client.get(app.url(&format!("/items/{}", matrix.id))))
        .send()
        .await
        .expect("GET item after patch");
    let detail_after_patch_resp = expect_status(detail_after_patch_resp, StatusCode::OK, "GET item after patch").await;
    let detail_after_patch: MediaItemDetail = detail_after_patch_resp.json().await.expect("parse detail after patch");
    assert_eq!(detail_after_patch.item.title, "The Matrix (1999)");

    // Verify the underlying storage row directly: locked = true, origin = manual.
    let title_field = app
        .storage
        .get_field_value(matrix.id, "title")
        .await
        .expect("get title field value")
        .expect("title field value exists");
    assert!(title_field.locked);
    assert_eq!(title_field.origin, "manual");

    // --- Lock the item (item-level convenience lock) -------------------------
    let lock_resp = auth(app.client.post(app.url(&format!("/items/{}/lock", matrix.id))))
        .send()
        .await
        .expect("POST lock item");
    expect_status(lock_resp, StatusCode::OK, "POST lock item").await;

    let locked_item = app
        .storage
        .get_item(matrix.id)
        .await
        .expect("get item after lock")
        .expect("item exists");
    assert!(locked_item.locked, "item-level locked flag should be set");

    // --- Trigger a rescan via the real HTTP route ----------------------------
    // The library's only configured path is an empty tempdir (no real
    // video files), so `discover_video_files` finds nothing and this scan
    // is a structural no-op for our fixtures — see this file's top comment.
    // Still worth calling: proves the route itself is wired correctly and
    // doesn't error out, and that it doesn't touch anything it shouldn't.
    let scan_resp = auth(app.client.post(app.url(&format!("/libraries/{}/scan", library.id))))
        .send()
        .await
        .expect("POST scan library");
    let scan_resp = expect_status(scan_resp, StatusCode::OK, "POST scan library").await;
    let scan: api_types::ScanTriggerResponse = scan_resp.json().await.expect("parse scan response");
    assert_ne!(scan.scan_job_id, Uuid::nil());

    let detail_after_noop_scan_resp = auth(app.client.get(app.url(&format!("/items/{}", matrix.id))))
        .send()
        .await
        .expect("GET item after no-op scan");
    let detail_after_noop_scan_resp =
        expect_status(detail_after_noop_scan_resp, StatusCode::OK, "GET item after no-op scan").await;
    let detail_after_noop_scan: MediaItemDetail =
        detail_after_noop_scan_resp.json().await.expect("parse detail after no-op scan");
    assert_eq!(detail_after_noop_scan.item.title, "The Matrix (1999)", "file-less scan must not touch fixtures");

    // --- Rescan-doesn't-clobber: replay what a real rescan's auto-match -----
    // step would do (`metadata::apply_metadata_to_storage`, the exact
    // function `run_auto_match` calls) with a fresh candidate carrying a
    // *different* title, and confirm the locked "title" field survives
    // while the still-unlocked "overview" field legitimately updates.
    let history_before = app
        .storage
        .list_field_history(matrix.id)
        .await
        .expect("history before rescan");

    let rescan_metadata = normalized(
        "tmdb",
        "rescan-external-id",
        "The Matrix Revisited (Should Not Apply)",
        Some(1999),
        "Overview from a hypothetical rescan; title is locked so only this should apply.",
    );
    let rescan_payload = serde_json::to_value(&rescan_metadata).unwrap();
    let rescan_candidate = app
        .storage
        .add_candidate(
            matrix.id,
            "tmdb",
            "rescan-external-id",
            "movie",
            0.97,
            rescan_payload.clone(),
            rescan_payload,
        )
        .await
        .expect("seed rescan candidate");

    metadata::apply_metadata_to_storage(&app.storage, matrix.id, rescan_candidate.id, &rescan_metadata)
        .await
        .expect("apply rescan metadata");

    // Locked field ("title") must be untouched.
    let title_field_after_rescan = app
        .storage
        .get_field_value(matrix.id, "title")
        .await
        .expect("get title field after rescan")
        .expect("title field exists");
    assert_eq!(title_field_after_rescan.value, json!("The Matrix (1999)"), "locked title must survive rescan");
    assert!(title_field_after_rescan.locked);

    // Unlocked field ("overview") should legitimately update — proves the
    // skip is genuinely field-level, not a blanket no-op on a locked item.
    let overview_field_after_rescan = app
        .storage
        .get_field_value(matrix.id, "overview")
        .await
        .expect("get overview field after rescan")
        .expect("overview field exists");
    assert_eq!(
        overview_field_after_rescan.value,
        json!("Overview from a hypothetical rescan; title is locked so only this should apply.")
    );
    assert!(!overview_field_after_rescan.locked);

    let detail_final_resp = auth(app.client.get(app.url(&format!("/items/{}", matrix.id))))
        .send()
        .await
        .expect("GET item final");
    let detail_final_resp = expect_status(detail_final_resp, StatusCode::OK, "GET item final").await;
    let detail_final: MediaItemDetail = detail_final_resp.json().await.expect("parse final detail");
    assert_eq!(detail_final.item.title, "The Matrix (1999)", "denormalized title must also survive rescan");

    // `metadata_field_history` must record *why* the title didn't update.
    let history_resp = auth(app.client.get(app.url(&format!("/items/{}/history", matrix.id))))
        .send()
        .await
        .expect("GET history");
    let history_resp = expect_status(history_resp, StatusCode::OK, "GET history").await;
    let history: Vec<MetadataFieldHistoryEntry> = history_resp.json().await.expect("parse history");
    assert!(history.len() > history_before.len(), "rescan must append history entries");

    let skipped_entry = history
        .iter()
        .find(|h| h.field_name == "title" && h.change_kind == FieldChangeKind::RescanSkippedLocked)
        .expect("expected a rescan_skipped_locked history entry for the locked title field");
    assert_eq!(skipped_entry.old_value, Some(json!("The Matrix (1999)")));
    assert_eq!(
        skipped_entry.new_value,
        Some(json!("The Matrix Revisited (Should Not Apply)"))
    );
    assert_eq!(skipped_entry.source_key.as_deref(), Some("tmdb"));

    let updated_overview_entry = history
        .iter()
        .find(|h| h.field_name == "overview" && h.change_kind == FieldChangeKind::Updated)
        .expect("expected an 'updated' history entry for the unlocked overview field");
    assert_eq!(
        updated_overview_entry.new_value,
        Some(json!("Overview from a hypothetical rescan; title is locked so only this should apply."))
    );
}

#[tokio::test]
async fn sqlite_correction_workflow_end_to_end() {
    let db_dir = tempfile::tempdir().expect("db dir");
    let db_path = db_dir.path().join("streamit-integration-test.db");
    // Forward slashes regardless of host OS path separator, since this is
    // parsed as a URL by `sqlx`/`sea-orm`, not a native filesystem path.
    let db_path_str = db_path.to_string_lossy().replace('\\', "/");
    let database_url = format!("sqlite://{db_path_str}?mode=rwc");

    let app = spawn_app(&database_url).await;
    run_correction_workflow(&app, &database_url).await;
}

/// Requires a reachable Postgres instance. Not run by default — see the
/// integration-tests report from the agent that built this suite for
/// whether Docker was available in the environment this was authored in.
/// To run:
///
/// ```text
/// $env:DATABASE_URL = "postgres://postgres:postgres@127.0.0.1:5433/streamit_test"
/// cargo test -p integration-tests -- --ignored
/// ```
#[tokio::test]
#[ignore = "requires a live Postgres reachable via DATABASE_URL; run with `cargo test -p integration-tests -- --ignored` after setting DATABASE_URL"]
async fn postgres_correction_workflow_end_to_end() {
    let database_url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL must be set (e.g. postgres://postgres:postgres@127.0.0.1:5433/streamit_test) to run this test");
    assert!(
        database_url.starts_with("postgres://") || database_url.starts_with("postgresql://"),
        "DATABASE_URL must be a postgres:// connection string, got {database_url:?}"
    );

    let app = spawn_app(&database_url).await;
    run_correction_workflow(&app, &database_url).await;
}
