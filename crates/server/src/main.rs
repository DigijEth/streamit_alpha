//! StreamIt server — axum binary. Wires every crate under `crates/` into
//! one HTTP API per `docs/PHASE1_DESIGN.md`'s "HTTP API surface".
//!
//! The actual route wiring / auth / conversion modules live in this
//! package's library target (`src/lib.rs`) so `crates/integration-tests`
//! can reuse the real `routes::build_router()` against a throwaway
//! database rather than re-implementing route paths.
//!
//! # Three ways this binary can be running
//!
//! All three ultimately call [`run`] exactly once — it's the only place
//! that connects/migrates the DB, resolves data directories, wires up
//! provider state, and starts axum; nothing about *how* the process was
//! launched changes that logic.
//!
//! 1. **A real Windows Service**, dispatched by the SCM (the advanced/
//!    optional deployment path). Detected via [`service::try_run_as_service`]
//!    on Windows (a no-op stub returning `Ok(false)` on every other
//!    platform — see `service.rs`). Headless: no tray, no browser-open,
//!    exactly as before this file grew tray support — a true SCM service
//!    still can't show any UI (Session 0 has none to show it in).
//! 2. **A normal desktop launch on Windows** (double-clicked, a terminal,
//!    a Startup-folder entry, ...) — anything `try_run_as_service` didn't
//!    claim. `main()` hands this straight to [`tray::run_with_tray`]: the
//!    axum server runs on a background OS thread (its own tokio runtime),
//!    while the tray icon's win32 message-loop event pump owns the main
//!    thread, exactly as `tray-icon`'s own docs recommend for this split.
//!    See `tray.rs` for the whole thing.
//! 3. **A normal launch on any non-Windows target** (mainly `cargo test`
//!    running this crate's non-Windows-gated unit tests, since the shipped
//!    product is Windows-only — installer, Windows Service, and tray all
//!    are). [`run_console`] below: build one tokio runtime on the main
//!    thread and block on [`run`], shutting down on Ctrl+C/SIGTERM.
//!
//! `main()` is deliberately a plain synchronous `fn`, not `#[tokio::main]`
//! — which tokio runtime ever gets constructed (console, tray-thread, or
//! service-worker-thread) depends on a decision (`try_run_as_service`) that
//! has to happen *before* any runtime exists, since
//! `StartServiceCtrlDispatcherW` (which it calls) must run on an otherwise
//! idle thread as close to process start as possible.
//!
//! # No console window on a normal launch
//!
//! `#![cfg_attr(windows, windows_subsystem = "windows")]` below (a
//! crate-level attribute — it has to sit here, before any item, not on
//! `main()` itself) picks the "windows" PE subsystem instead of Rust's
//! default "console" one on Windows builds, which is what stops a
//! double-clicked/Explorer-launched `streamit_server.exe` from popping up a
//! console window. `cfg_attr` rather than a bare `#![windows_subsystem =
//! "windows"]`: `rustc` rejects this attribute outright on non-Windows
//! targets (it's meaningless there — there's no PE subsystem field), so it
//! has to be conditional. One consequence: a GUI-subsystem binary has no
//! reliable visible stdout even when launched from an existing terminal —
//! see `logging.rs`, which is why every launch path (service, tray, console)
//! always writes to a log file, not just optionally to stdout.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod runtime_info;
mod service;
#[cfg(windows)]
mod tray;

mod logging;

use std::sync::Arc;

use anyhow::Context as _;
use axum::http::{header, Method};
use tokio::sync::Notify;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use config::{AppConfig, ServerMode};
use linked_accounts::EncryptionKey;
use plugin_api::providers::{build_provider_state, providers_cell};
use plugin_api::{AppState, PluginContext, PluginRegistry};
use server::net_setup;
use server::routes;
use storage::{ServerIdentityRepository, StreamitStorage, UserRepository};

/// Entry point — see this module's doc comment for the three paths this
/// dispatches between.
fn main() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        // `Ok(true)`: this process was launched by the Service Control
        // Manager, and has now run the entire service lifecycle to
        // completion (via `service::run_service`, which builds its own
        // tokio runtime and calls `run` on the SCM's worker thread) —
        // nothing left to do but exit cleanly.
        if service::try_run_as_service()? {
            return Ok(());
        }

        // `Ok(false)`: not launched by the SCM — the normal case for every
        // desktop launch (double-click, terminal, Startup-folder entry,
        // ...). This is the tray-owned path: see `tray.rs`'s doc comment.
        return tray::run_with_tray();
    }

    #[cfg(not(windows))]
    {
        run_console()
    }
}

/// The plain console-app entry point, taken only on non-Windows targets —
/// see this module's doc comment for why. Builds a tokio runtime here
/// (rather than via `#[tokio::main]`, which `main` can no longer use — see
/// its doc comment) and runs the real startup/serve logic in [`run`],
/// shutting down on Ctrl+C/SIGTERM like any other console app.
#[cfg(not(windows))]
fn run_console() -> anyhow::Result<()> {
    let rt = build_tokio_runtime("console")?;
    // No extra shutdown trigger beyond Ctrl+C/SIGTERM in console mode — see
    // `shutdown_signal`'s `extra` parameter, which only ever fires from
    // `service::run_service`'s SCM control handler (Windows only) or
    // `tray.rs`'s Restart/Exit menu handling (also Windows only) — neither
    // of which this path can ever reach.
    //
    // No `ready` signal either: only `tray.rs`'s browser-auto-open needs
    // one, and this path has no tray to open a browser from.
    rt.block_on(run(Arc::new(Notify::new()), None))
}

/// A fresh multi-thread tokio runtime, identically configured everywhere
/// it's built (console launch, the SCM's service-worker thread in
/// `service.rs`, and `tray.rs`'s background server thread) so [`run`]'s
/// behavior — spawned background tasks, `axum::serve`, ... — never depends
/// on which of the three constructed the runtime it's running on.
/// `context` only labels the `anyhow::Context` on a build failure.
pub(crate) fn build_tokio_runtime(context: &str) -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .with_context(|| format!("building the tokio runtime ({context})"))
}

/// The real startup/serve logic — connects/migrates the DB, resolves data
/// directories, wires up provider state, starts axum — identical whether
/// called from [`run_console`], `service::run_service`, or `tray.rs`'s
/// background server thread.
///
/// `extra_shutdown` is notified (via [`Notify::notify_one`]) to request a
/// graceful shutdown from *outside* the normal Ctrl+C/SIGTERM path — used by
/// `service::run_service` to forward the SCM's Stop/Shutdown control events
/// here, and by `tray.rs`'s Restart/Exit menu handling to shut down the
/// in-process server before the tray event loop exits. It's otherwise just
/// left unnotified for the lifetime of a console run.
///
/// `ready`, if given, carries `(bound_port, tls)` — the port actually bound
/// and whether it is being served over TLS — so a caller can build a URL that
/// matches reality rather than re-deriving one from configuration defaults.
/// It is sent on (a plain, non-blocking [`std::sync::mpsc`]
/// so `tray.rs`'s plain `std::thread` browser-open watcher can `recv()` it
/// with no tokio runtime of its own) the moment the HTTP listener has
/// actually bound and is ready to accept connections — `tray.rs` uses this
/// to auto-open the browser at exactly the right time, never before the
/// server can actually answer the request. `None` for every path that
/// doesn't need it (console, service).
pub(crate) async fn run(
    extra_shutdown: Arc<Notify>,
    ready: Option<std::sync::mpsc::SyncSender<(u16, bool)>>,
) -> anyhow::Result<()> {
    // Rustls 0.23 requires exactly one `CryptoProvider` to be installed
    // process-wide before any TLS connection (client or server) is
    // established. With both the "ring" and "aws-lc-rs" provider features
    // unified into the build (pulled in independently by different
    // dependencies), rustls can no longer pick one automatically and
    // panics on first use instead — see the doc comment on the `rustls`
    // dependency in this crate's `Cargo.toml`. This has to run before
    // anything that might touch TLS: `reqwest` clients built during
    // provider-state setup below, and (in `ServerMode::External`)
    // `axum_server::bind_rustls` itself.
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("install rustls ring CryptoProvider (must be the first attempt)");

    // Config has to load before logging is set up (the log file lives under
    // `<data_dir>/logs` — see `logging.rs`) and before the data directory
    // itself is created (the log file's parent has to exist before
    // `tracing_appender` can open it). Neither of those depend on tracing
    // being initialized yet, so this ordering is safe.
    let config = AppConfig::load()?;

    let data_dir = std::path::PathBuf::from(&config.storage_dirs.data_dir);
    let transcode_cache_dir = data_dir.join("transcode-cache");
    let trickplay_cache_dir = data_dir.join("trickplay-cache");
    let subtitle_download_dir = data_dir.join("subtitles");
    let analysis_scratch_dir = data_dir.join("analysis-scratch");
    for dir in [
        &data_dir,
        &transcode_cache_dir,
        &trickplay_cache_dir,
        &subtitle_download_dir,
        &analysis_scratch_dir,
    ] {
        tokio::fs::create_dir_all(dir).await?;
    }

    // Always writes to `<data_dir>/logs/streamit-server.log` (see
    // `logging.rs` for the exact path convention `tray.rs`'s "View Logs"
    // menu item also uses), in addition to stdout — the file sink is the
    // one that actually matters now that a normal launch has no visible
    // console attached (`#![windows_subsystem = "windows"]` above), and for
    // a real Windows Service, which never had a console to begin with (see
    // `service.rs`'s `service_main_entry` doc comment — this is the
    // "follow-up for the installer stage" it flagged as not yet addressed).
    // The returned guard has to stay alive for the rest of the process —
    // dropping it stops the non-blocking writer's background flush thread —
    // so it's bound here and simply never dropped until `run` itself
    // returns at shutdown.
    let _log_guard = logging::init(&data_dir)?;

    // Storage backend (SQLite vs. Postgres) is selected by `config.database.url`'s
    // scheme, resolved at runtime by `StreamitStorage::connect` — no compile-time
    // backend selection, per PHASE1_DESIGN.md's "Storage engine: SeaORM" decision.
    // Migrations are safe to run on every boot (`StreamitStorage::migrate`'s own
    // doc comment).
    if let Some(parent) = sqlite_file_parent(&config.database.url) {
        tokio::fs::create_dir_all(parent).await.ok();
    }
    let storage = StreamitStorage::connect(&config.database.url).await?;
    storage.migrate().await?;
    tracing::info!(url = %redact_db_url(&config.database.url), "connected and migrated");

    // Zero-friction bootstrap: a fresh install must never make the user go
    // through a wizard or type a username/password before the server is
    // usable — that's exactly the friction the "admin off by default,
    // turned on in server settings" design (server::auth's doc comment)
    // exists to avoid. If no admin exists yet, silently create one with no
    // password (implicit_admin_auth_user resolves to this account while
    // auth.multi_user_enabled stays off, per that module's doc comment) —
    // there is no interactive setup step in the default path at all. An
    // admin who later wants a real login turns on Multi-User in settings
    // and can then set a real password on this same account via the
    // existing self-service PATCH /me/password, rather than being forced
    // to choose one on day one.
    if !storage.any_admin_exists().await? {
        storage.create_user("admin", None, true).await?;
        tracing::info!("no admin existed yet; auto-created a default passwordless admin account");
    }

    // External-mode safeguard: `server.mode = "external"` opts into enforced
    // TLS and being reachable beyond the LAN (see `ServerConfig::mode`'s doc
    // comment) — but per-account passwords are now optional and default off
    // (see `server::auth`'s doc comment), so it's entirely possible for
    // *every* admin account to have no password set. Binding externally in
    // that state would serve a fully open, unauthenticated server to the
    // internet, which must never happen silently. Rather than hard-failing
    // the whole process (`net_setup::tls::resolve`'s own failure mode for a
    // *broken* TLS config, a few lines below) this falls back to
    // `ServerMode::Local` instead: the same "keep the box usable, degrade
    // the specific unsafe capability, warn loudly" shape this function
    // already uses for a missing `linked_accounts` encryption key just
    // above — a misconfigured/forgotten admin password is a same-network
    // operator mistake, not a reason to take down LAN access to the whole
    // server. See `resolve_effective_server_mode`'s doc comment and this
    // module's tests for the exact decision table.
    let any_admin_has_password = storage.any_admin_with_password_exists().await?;

    // The setup wizard's remote-access step writes its port / "reachable
    // from outside" choice into `app_settings`, because the config layer it
    // would otherwise have to edit is resolved before this process starts
    // and may not even be a file (`STREAMIT_SERVER__PORT` is just as valid
    // a source). Those rows win over config here — database-beats-config,
    // the same precedence the provider credentials use — and this is the
    // only place that decision is applied to the listener. A read failure
    // degrades to the config values rather than refusing to start: an
    // unreadable settings row must not be able to take the whole server
    // down, and the config layer is a complete, valid answer on its own.
    // See `routes::network_settings`'s module doc.
    let network = match routes::network_settings::resolve_network_settings(&storage, &config).await
    {
        Ok(network) => network,
        Err(err) => {
            tracing::warn!(error = %err, "could not read stored network settings; \
                 falling back to the configured host/port/mode");
            api_types::NetworkSettings {
                remote_access_enabled: config.server.mode == ServerMode::External,
                port: config.server.port,
                public_hostname: config.server.public_hostname.clone().unwrap_or_default(),
            }
        }
    };
    let requested_mode = if network.remote_access_enabled {
        ServerMode::External
    } else {
        ServerMode::Local
    };
    let effective_mode = resolve_effective_server_mode(requested_mode, any_admin_has_password);
    let bound_port = network.port;

    // Linked-accounts token encryption is optional — the server starts fine
    // without it, and the routes that need it (plus YouTube/Twitch, which
    // require it to store OAuth tokens at all) report "not configured"
    // per-request instead.
    let linked_accounts_key = match EncryptionKey::from_env() {
        Ok(key) => Some(Arc::new(key)),
        Err(err) => {
            tracing::warn!(error = %err, "linked-accounts encryption key not configured; \
                /linked-accounts, /youtube, /twitch routes will report not-configured");
            None
        }
    };

    // Metadata/subtitle provider registries + YouTube/Twitch services, all
    // built from currently-effective settings (an `app_settings` DB row
    // first, falling back to the env vars/`AppConfig` fields resolved
    // above if unset — see `plugin_api::providers`'s doc comment for the
    // full precedence chain). This exact construction path runs again,
    // unchanged, on every `PATCH /admin/providers/{providerKey}/settings`
    // via `AppState::reload_providers`, so startup and hot-reload can never
    // drift apart.
    let provider_state = build_provider_state(
        &storage,
        &config,
        &subtitle_download_dir,
        linked_accounts_key.clone(),
    )
    .await;

    let jwt_secret: Arc<[u8]> = Arc::from(config.auth.jwt_secret.as_bytes());

    let state = AppState {
        storage: storage.clone(),
        config: config.clone(),
        effective_server_mode: effective_mode,
        bound_port,
        providers: providers_cell(provider_state),
        jwt_secret,
        access_token_ttl_seconds: config.auth.access_token_ttl_seconds,
        refresh_token_ttl_seconds: config.auth.refresh_token_ttl_seconds,
        transcode_cache_dir: transcode_cache_dir.clone(),
        trickplay_cache_dir,
        subtitle_download_dir,
        analysis_scratch_dir,
        linked_accounts_key,
    };

    // Zero plugins registered in this run — no plugin crates exist yet
    // (ChannelNow/Watch Party land later) — but the registry is wired up
    // and ready per PHASE1_DESIGN.md's Phase C instruction: "Build the
    // plugin-api's PluginRegistry at startup with zero plugins registered."
    // Each `register(...)` call belongs behind its own `#[cfg(feature =
    // "...")]`, per CHANNELNOW_DESIGN.md's compile-time gating.
    let plugin_registry = PluginRegistry::new();

    // Reconcile the registry against the `plugins` table before anything
    // asks what is enabled: registration creates a missing row (enabled by
    // default — compiling the plugin in is the opt-in) while leaving an
    // admin's later on/off and settings choices alone, and hands back the
    // keys that are both compiled in and switched on. That DB flag, not a
    // config file, is what the admin Apps page writes, so it has to be what
    // startup consults — otherwise the page's switch would be decorative.
    let enabled_plugin_keys =
        server::plugin_seed::register_compiled_plugins(&storage, &plugin_registry).await?;
    let plugin_ctx = PluginContext {
        db: storage.conn.clone(),
        http: reqwest::Client::new(),
        jobs: Default::default(),
    };
    for plugin in plugin_registry.enabled_plugins(|key| enabled_plugin_keys.iter().any(|k| k == key))
    {
        plugin.on_startup(&plugin_ctx).await?;
    }

    // HLS transcode cache eviction sweep (default 4h TTL, PHASE1_DESIGN.md's
    // "Transcode/HLS cache" decision).
    let _eviction_handle = streaming::spawn_eviction_loop(
        transcode_cache_dir,
        std::time::Duration::from_secs(config.storage_dirs.transcode_cache_ttl_seconds),
        std::time::Duration::from_secs(60 * 15),
    );

    // Local-network self-advertisement via mDNS/DNS-SD, so StreamIt clients
    // on the same LAN can discover this server without the user typing an
    // IP/port in by hand. Fire-and-forget: `spawn_advertiser` returns
    // immediately and does its (fallible) registration work on a background
    // task for the rest of the process's lifetime — see `server::mdns`'s
    // doc comment for why a registration failure here is only ever a
    // `tracing::warn!`, never a startup error.
    if config.mdns.enabled {
        // The name comes from `app_settings` (`ServerIdentityRepository`),
        // not `config.mdns.server_name`, with the configured value only as
        // the fallback when an admin has never set one. Everything else
        // that shows this server's name — the pairing panel, the server
        // settings page, the setup wizard — already reads the stored one,
        // and a client's discovery picker listing a *different* name than
        // the admin typed is how someone connects to the wrong box on a
        // network with two servers on it.
        //
        // `bound_port`, not `config.server.port`: advertising a port this
        // process isn't listening on would point every discovering client
        // at a closed socket.
        let advertised_name = match state.storage.get_server_name().await {
            Ok(name) => name,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "could not read the stored server name; advertising the configured one \
                     over mDNS instead"
                );
                config.mdns.server_name.clone()
            }
        };
        server::mdns::spawn_advertiser(advertised_name, bound_port);
    }

    // The `X-StreamIt-Device-*` headers are allow-listed alongside the two
    // standard ones so a browser-hosted client could send them at all
    // (`server::device_context` reads them to register and revocation-check
    // the calling device). The desktop client is a native process and is
    // unaffected by CORS either way; this is only so a future browser-side
    // caller doesn't fail preflight for a reason that would be very hard to
    // spot. `from_static` panics on a non-lowercase name — every constant
    // in `api_types::DEVICE_HEADERS` is lowercase precisely for this.
    let mut allowed_headers = vec![header::AUTHORIZATION, header::CONTENT_TYPE];
    allowed_headers.extend(
        api_types::DEVICE_HEADERS
            .iter()
            .map(|name| header::HeaderName::from_static(name)),
    );
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers(allowed_headers);

    // `apps/frontend`'s built static output (`dx build`), served at `/`.
    // `not_found_service` is the SPA fallback: any path `ServeDir` can't
    // resolve to a real file on disk (i.e. every client-side route —
    // `/browse/movies`, `/item/:id`, ...) serves `index.html` instead of a
    // 404, so a refresh or deep-link still lands in the app and
    // `dioxus_router` takes it from there. `/api/v1/*` is unaffected: the
    // `.nest(...)` below always matches first, so this fallback only ever
    // triggers for paths that fall outside the API entirely.
    let static_dir = std::path::PathBuf::from(&config.frontend.static_dir);
    let index_html = static_dir.join("index.html");
    if !index_html.is_file() {
        tracing::warn!(
            path = %index_html.display(),
            "frontend static build not found at startup; the default static_dir is \
             '<directory containing this exe>/web' — build it with `dx build --release` \
             (the \"web\" platform target) from apps/frontend and copy its output there, \
             or point STREAMIT_FRONTEND__STATIC_DIR at an existing build — `/` will 404 \
             until it exists"
        );
    }
    let spa = ServeDir::new(&static_dir).not_found_service(ServeFile::new(&index_html));

    let app = axum::Router::new()
        .nest("/api/v1", routes::build_router())
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        .with_state(state)
        .fallback_service(spa);

    // `bound_port`, not `config.server.port` — the stored override already
    // won above, and `AppState::bound_port` was populated from the same
    // value, so what the admin UI reports as "running on" is by
    // construction what this line binds.
    let addr = format!("{}:{}", config.server.host, bound_port);

    match effective_mode {
        ServerMode::Local => {
            // Plain HTTP, LAN-only expectation. No TLS, no UPnP attempt —
            // see `net_setup::tls`'s "which listener does what" note for
            // why this mode stays plain even though the identity below
            // exists and could be served: this is the listener the
            // browser-hosted web admin UI is fetched from, and putting a
            // self-signed certificate in front of it would replace a real
            // boundary with a click-through interstitial.
            //
            // The identity is still resolved (and generated on a first
            // boot) so its fingerprint is in the log and on the pairing
            // panel from day one, unchanged by a later switch to external
            // mode. Failure here is never fatal in this mode — nothing is
            // being served from it.
            match net_setup::tls::identity_fingerprint(&data_dir) {
                Ok(fingerprint) => tracing::info!(
                    %addr,
                    mode = "local",
                    tls = false,
                    %fingerprint,
                    "starting streamit_server (plain HTTP; the TLS identity shown is what this \
                     server would present in external mode and is what the pairing panel \
                     reports)"
                ),
                Err(err) => tracing::warn!(
                    %addr,
                    mode = "local",
                    error = %err,
                    "starting streamit_server (plain HTTP); this server's TLS identity could \
                     not be prepared, so the pairing panel will show no fingerprint"
                ),
            }
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            // The bind above already succeeded — the listener is ready to
            // accept connections right now, so this is the right moment to
            // fire `ready` (see `run`'s doc comment for who's waiting on
            // it), before `axum::serve` (which runs for the rest of the
            // server's lifetime) is even called.
            if let Some(ready) = &ready {
                // `bound_port`, not `config.server.port`: the stored
                // override already won above, and the tray builds the URL
                // it opens from exactly what was bound here. Sending the
                // config value instead is what made the tray open :8080
                // while the server listened on the admin's chosen port.
                let _ = ready.send((bound_port, false));
            }
            // Recorded for any tray in ANOTHER process — installing the
            // optional service and also launching the app normally leaves two
            // instances, and only the one that binds ever learns the port.
            runtime_info::write(
                &data_dir,
                &runtime_info::RuntimeInfo {
                    port: bound_port,
                    tls: false,
                    host: config.server.host.clone(),
                    pid: std::process::id(),
                },
            );
            // `into_make_service_with_connect_info` (rather than a plain
            // `app`) puts the peer's `SocketAddr` into each request's
            // extensions. `server::device_context::client_ip` reads it to
            // fill `devices.last_seen_ip` — the admin Devices page's "last
            // seen from" column — from the actual connection instead of
            // trusting a client-supplied `X-Forwarded-For`, which a device
            // could otherwise use to choose what an administrator sees.
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal(extra_shutdown))
            .await?;
        }
        ServerMode::External => {
            if let Some(hostname) = &config.server.public_hostname {
                tracing::info!(
                    public_hostname = %hostname,
                    "server.mode = \"external\": configured public hostname (informational only \
                     — no DNS/reachability check is performed here)"
                );
            }

            // TLS is enforced in external mode: an operator-supplied
            // cert/key, or this server's own long-lived self-signed
            // identity. `net_setup::tls::resolve` logs the appropriate
            // info/warning either way, and the self-signed branch builds
            // its `rustls` config through
            // `streamit_secure_transport::ServerIdentity` so the listener
            // presents exactly the certificate whose fingerprint the admin
            // Devices page's pairing panel shows, and negotiates exactly
            // what the desktop client's TOFU verifier expects (TLS 1.3,
            // ALPN h2/http1.1).
            let resolved_tls = net_setup::tls::resolve(&config, &data_dir)
                .context("resolving TLS certificate for server.mode = \"external\"")?;
            let self_signed_cert = resolved_tls.self_signed();
            let served_fingerprint = resolved_tls.fingerprint();
            let cert_path = resolved_tls.cert_path();
            let tls_config = resolved_tls.into_rustls_config().await?;

            // Best-effort UPnP/NAT-PMP port mapping. Spawned rather than
            // awaited so a slow or absent gateway — the common case on
            // plenty of networks — can never delay the listener coming up;
            // failure only ever produces a `tracing::warn!` from within
            // `attempt_port_mapping` itself, never a startup error. Direct
            // reachability without a mapped port, and any relay fallback if
            // that's also unavailable, are both out of scope here — see
            // `net_setup`'s doc comment.
            tokio::spawn(net_setup::upnp::attempt_port_mapping(bound_port));

            let socket_addr: std::net::SocketAddr = addr
                .parse()
                .with_context(|| format!("parsing server bind address {addr:?}"))?;
            tracing::info!(
                %socket_addr,
                mode = "external",
                self_signed_cert,
                cert = %cert_path.display(),
                fingerprint = served_fingerprint
                    .map(|f| f.to_string())
                    .unwrap_or_else(|| "(operator-supplied certificate)".to_string()),
                "starting streamit_server over TLS"
            );

            let handle = axum_server::Handle::new();
            let shutdown_handle = handle.clone();
            tokio::spawn(async move {
                shutdown_signal(extra_shutdown).await;
                // Mirrors `axum::serve`'s graceful-shutdown behavior above:
                // stop accepting new connections and give in-flight ones a
                // grace period before the process exits.
                shutdown_handle.graceful_shutdown(Some(std::time::Duration::from_secs(10)));
            });

            // Unlike `ServerMode::Local`'s explicit `TcpListener::bind`
            // above, `axum_server::bind_rustls` doesn't hand back a bound
            // listener before `.serve()` runs — the actual bind happens
            // lazily inside it. `Handle::listening()` is `axum-server`'s own
            // hook for exactly this: it resolves once the server is
            // genuinely listening, so `ready` still only fires once
            // connections can actually be accepted (see `run`'s doc
            // comment), the same guarantee `ServerMode::Local` gives.
            if let Some(ready) = ready {
                let ready_handle = handle.clone();
                tokio::spawn(async move {
                    if ready_handle.listening().await.is_some() {
                        let _ = ready.send((bound_port, true));
                    }
                });
            }

            runtime_info::write(
                &data_dir,
                &runtime_info::RuntimeInfo {
                    port: bound_port,
                    tls: true,
                    host: config.server.host.clone(),
                    pid: std::process::id(),
                },
            );

            axum_server::bind_rustls(socket_addr, tls_config)
                .handle(handle)
                // Same peer-address wiring as the `Local` arm above — see
                // the comment there.
                .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .await?;
        }
    }

    Ok(())
}

/// Decides the mode `run` actually binds in, applying the External-mode
/// password safeguard documented at this function's call site in [`run`]:
/// `ServerMode::External` is only honored when `any_admin_has_password` is
/// true; otherwise it's downgraded to `ServerMode::Local` (never a hard
/// process failure) and a clear `tracing::error!` explains why, so the
/// operator can fix it (set a password on an admin account, e.g. via
/// `PATCH /me/password`) and restart into external mode. `ServerMode::Local`
/// is always passed through unchanged — the safeguard only ever *restricts*
/// external exposure, never local behavior.
fn resolve_effective_server_mode(configured_mode: ServerMode, any_admin_has_password: bool) -> ServerMode {
    match configured_mode {
        ServerMode::External if !any_admin_has_password => {
            tracing::error!(
                "server.mode = \"external\" but no admin account has a password set — refusing to \
                 bind externally, since that would otherwise serve a fully open, unauthenticated \
                 server to the internet. Set a password on an admin account (authenticate as that \
                 admin and call PATCH /me/password) and restart to actually enable external mode. \
                 Falling back to server.mode = \"local\" (plain HTTP, LAN-only) for this run."
            );
            ServerMode::Local
        }
        other => other,
    }
}

/// `sqlite://data/streamit.db?mode=rwc` -> `Some("data")` so the parent
/// directory can be created before `Database::connect` (which errors if
/// the containing folder doesn't exist for `mode=rwc`). `None` for a
/// Postgres URL, or a SQLite URL with no parent directory component.
fn sqlite_file_parent(database_url: &str) -> Option<std::path::PathBuf> {
    let rest = database_url.strip_prefix("sqlite://")?;
    let path_part = rest.split('?').next().unwrap_or(rest);
    if path_part.is_empty() || path_part == ":memory:" {
        return None;
    }
    std::path::Path::new(path_part)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
}

/// Never logs Postgres credentials embedded in a connection URL.
fn redact_db_url(url: &str) -> String {
    if url.starts_with("sqlite://") {
        url.to_string()
    } else if let Some(scheme_end) = url.find("://") {
        format!("{}://<redacted>", &url[..scheme_end])
    } else {
        "<redacted>".to_string()
    }
}

/// Resolves once any of the following happens: Ctrl+C, SIGTERM (Unix only),
/// or `extra` being notified — the last of these is how `service.rs`'s SCM
/// control handler (Stop/Shutdown) requests a graceful shutdown when this
/// process is running as a Windows Service, where there's no console to
/// send Ctrl+C to in the first place. Console runs never notify `extra`, so
/// this is byte-for-byte the original Ctrl+C/SIGTERM-only behavior for
/// them.
async fn shutdown_signal(extra: Arc<Notify>) {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
        _ = extra.notified() => {},
    }
    tracing::info!("shutdown signal received");
}

#[cfg(test)]
mod tests {
    use storage::StreamitStorage;

    use super::*;

    #[test]
    fn resolve_effective_server_mode_falls_back_to_local_without_admin_password() {
        assert_eq!(
            resolve_effective_server_mode(ServerMode::External, false),
            ServerMode::Local,
            "external mode with no admin password must fall back to local, not stay external"
        );
    }

    #[test]
    fn resolve_effective_server_mode_stays_external_with_admin_password() {
        assert_eq!(
            resolve_effective_server_mode(ServerMode::External, true),
            ServerMode::External,
            "external mode must be honored once at least one admin has a password"
        );
    }

    /// `ServerMode::Local` is always passed through unchanged — the
    /// safeguard only ever restricts *external* exposure.
    #[test]
    fn resolve_effective_server_mode_never_touches_local() {
        assert_eq!(resolve_effective_server_mode(ServerMode::Local, false), ServerMode::Local);
        assert_eq!(resolve_effective_server_mode(ServerMode::Local, true), ServerMode::Local);
    }

    /// End-to-end through the real storage layer (mirrors `run`'s actual
    /// call site): no admin, then an admin with no password, both trip the
    /// safeguard down to `Local`; giving that admin a password clears it
    /// back to `External`.
    #[tokio::test]
    async fn safeguard_trips_and_clears_against_a_real_database() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("safeguard-test.db");
        let url = format!(
            "sqlite://{}?mode=rwc",
            db_path.to_string_lossy().replace('\\', "/")
        );
        let storage = StreamitStorage::connect(&url).await.expect("connect to sqlite");
        storage.migrate().await.expect("run migrations");

        // No admin at all yet (fresh install, setup not run).
        let has_password = storage
            .any_admin_with_password_exists()
            .await
            .expect("any_admin_with_password_exists");
        assert_eq!(
            resolve_effective_server_mode(ServerMode::External, has_password),
            ServerMode::Local,
            "no admin at all must trip the safeguard"
        );

        // An admin exists, but with no password.
        storage
            .create_user("admin", None, true)
            .await
            .expect("create passwordless admin");
        let has_password = storage
            .any_admin_with_password_exists()
            .await
            .expect("any_admin_with_password_exists");
        assert_eq!(
            resolve_effective_server_mode(ServerMode::External, has_password),
            ServerMode::Local,
            "an admin with no password must still trip the safeguard"
        );

        // Give that admin a password.
        let admin = storage
            .get_user_by_username("admin")
            .await
            .expect("get_user_by_username")
            .expect("admin exists");
        storage
            .set_password_hash(admin.id, Some("a-real-argon2-hash"))
            .await
            .expect("set_password_hash");
        let has_password = storage
            .any_admin_with_password_exists()
            .await
            .expect("any_admin_with_password_exists");
        assert_eq!(
            resolve_effective_server_mode(ServerMode::External, has_password),
            ServerMode::External,
            "once an admin has a password, external mode must be honored"
        );
    }
}
