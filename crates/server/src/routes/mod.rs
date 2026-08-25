//! Route module wiring — one module per API surface group from
//! `PHASE1_DESIGN.md`'s "HTTP API surface (axum, high level)".

pub mod admin;
pub mod admin_settings;
pub mod auth;
pub mod devices;
pub mod events;
pub mod items;
pub mod libraries;
pub mod linked_accounts;
pub mod livetv;
pub mod me;
pub mod network_settings;
pub mod playback;
pub mod plugins;
pub mod review_queue;
pub mod roms;
pub mod setup;
pub mod subtitles;
pub mod users;

use axum::routing::{delete, get, patch, post};
use axum::Router;

use plugin_api::AppState;

pub fn build_router() -> Router<AppState> {
    let setup_routes = Router::new()
        .route("/", post(setup::setup))
        .route("/status", get(setup::setup_status));

    let auth_routes = Router::new()
        .route("/profiles", get(auth::list_profiles))
        .route("/select-profile", post(auth::select_profile))
        .route("/login", post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/refresh", post(auth::refresh));

    let users_routes = Router::new()
        .route("/", post(users::create_user).get(users::list_users))
        .route("/:id", delete(users::delete_user));

    let libraries_routes = Router::new()
        .route("/", post(libraries::create_library).get(libraries::list_libraries))
        .route(
            "/:id",
            get(libraries::get_library)
                .patch(libraries::update_library)
                .delete(libraries::delete_library),
        )
        .route("/:id/scan", post(libraries::scan_library))
        .route("/:id/paths/:path_id", delete(libraries::remove_library_path));

    let items_routes = Router::new()
        .route("/", get(items::list_items))
        .route("/:id", get(items::get_item))
        .route("/:id/matches", get(items::list_matches))
        .route("/:id/matches/search", post(items::manual_search))
        .route("/:id/matches/:match_id/select", post(items::select_match))
        .route("/:id/fields/:field", patch(items::patch_field))
        .route(
            "/:id/files/:file_id/stereo-format",
            patch(items::patch_stereo_format),
        )
        .route("/:id/history", get(items::list_history))
        .route("/:id/lock", post(items::lock_item))
        .route("/:id/unlock", post(items::unlock_item))
        .route(
            "/:id/skip-segments",
            get(items::get_skip_segments).patch(items::set_skip_segment),
        )
        .route("/:id/next", get(items::next_item))
        .route("/:id/random-episode", get(items::random_episode))
        .route("/:id/trickplay", get(items::trickplay))
        .route("/:id/watch-state/bulk", post(items::bulk_watch_state));

    let review_queue_routes = Router::new().route("/", get(review_queue::list_review_queue));

    let subtitles_routes = Router::new()
        .route("/:item_id", get(subtitles::list_subtitles))
        .route("/:item_id/search", post(subtitles::search_subtitles))
        .route("/:item_id/download", post(subtitles::download_subtitle))
        .route("/:item_id/upload", post(subtitles::upload_subtitle))
        .route("/:item_id/:subtitle_id", delete(subtitles::delete_subtitle));

    let me_routes = Router::new()
        .route(
            "/watchlist",
            get(me::list_watchlist).post(me::add_to_watchlist),
        )
        .route("/watchlist/:item_id", delete(me::remove_from_watchlist))
        .route("/watch-state", get(me::list_watch_state))
        .route(
            "/watch-state/:item_id",
            get(me::get_watch_state)
                .patch(me::patch_watch_state)
                .delete(me::delete_watch_state),
        )
        .route(
            "/preferences",
            get(me::get_preferences).patch(me::patch_preferences),
        )
        .route("/stats", get(me::get_stats))
        .route("/password", patch(me::patch_password));

    let playback_routes = Router::new()
        .route("/sessions", post(playback::start_session))
        .route("/sessions/:id/heartbeat", post(playback::heartbeat))
        .route("/sessions/:id/stop", post(playback::stop_session))
        .route("/sessions/:id/direct", get(playback::direct_stream))
        .route("/sessions/:id/hls/stream.m3u8", get(playback::hls_playlist))
        .route("/sessions/:id/hls/:segment", get(playback::hls_segment));

    let linked_accounts_routes = Router::new()
        .route("/", get(linked_accounts::list_linked_accounts))
        .route("/:service/authorize", get(linked_accounts::authorize))
        .route("/:service/callback", get(linked_accounts::callback))
        .route("/:service", delete(linked_accounts::unlink));

    let admin_routes = Router::new()
        .route("/health", get(admin::health))
        .route(
            "/auth/multi-user",
            get(admin::get_multi_user_setting).patch(admin::update_multi_user_setting),
        )
        .route("/providers", get(admin::providers))
        .route("/providers/settings", get(admin::provider_settings))
        .route(
            "/providers/:provider_key/settings",
            patch(admin::update_provider_settings),
        )
        .route(
            "/providers/:provider_key/enabled",
            patch(admin::update_provider_enabled),
        )
        .route("/system/dependencies", get(admin::dependencies))
        .route("/system/browse-directory", get(admin::browse_directory))
        // Server-wide streaming defaults and server identity — see
        // `admin_settings`'s module doc. Both admin-gated to read as well as
        // to write, same reasoning as `/auth/multi-user`.
        .route(
            "/settings/streaming",
            get(admin_settings::get_streaming_settings)
                .patch(admin_settings::update_streaming_settings),
        )
        .route(
            "/settings/server",
            get(admin_settings::get_server_settings).patch(admin_settings::update_server_settings),
        )
        // Listener port / remote-access opt-in / TLS fingerprint. Stored
        // as `app_settings` overrides that beat config at *bind* time, so
        // nothing here changes the running listener — see
        // `network_settings`'s module doc.
        .route(
            "/settings/network",
            get(network_settings::get_network_settings)
                .patch(network_settings::update_network_settings),
        )
        // `DELETE` here is a revoke, not a row deletion — see `devices`'s
        // module doc for why revocation has to be sticky. `PATCH` is the
        // matching un-revoke, and `/devices/pairing` is the read-only
        // "what does a new client need to connect" payload (a literal
        // segment, so it can never be mistaken for a `:id`).
        .route("/devices", get(devices::list_devices))
        .route("/devices/pairing", get(devices::pairing_info))
        .route(
            "/devices/:id",
            delete(devices::revoke_device).patch(devices::update_device),
        )
        .route("/plugins", get(plugins::list_plugins))
        // `DELETE` here only ever removes a *registry row* whose plugin this
        // build no longer ships — it is not an uninstall, because plugins are
        // compiled in. See `plugins::delete_plugin`.
        .route(
            "/plugins/:plugin_key",
            patch(plugins::update_plugin).delete(plugins::delete_plugin),
        );

    Router::new()
        .nest("/setup", setup_routes)
        .nest("/auth", auth_routes)
        .nest("/users", users_routes)
        .nest("/libraries", libraries_routes)
        .nest("/items", items_routes)
        .nest("/review-queue", review_queue_routes)
        .nest("/roms", roms::router())
        .nest("/subtitles", subtitles_routes)
        .nest("/me", me_routes)
        .nest("/playback", playback_routes)
        .nest("/linked-accounts", linked_accounts_routes)
        .route("/youtube/search", post(linked_accounts::youtube_search))
        .route("/twitch/search", post(linked_accounts::twitch_search))
        .nest("/livetv", livetv::router())
        .nest("/admin", admin_routes)
        .route("/events", get(events::events))
}
