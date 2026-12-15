//! Layered config (file + env), per `PHASE1_DESIGN.md`'s "Key third-party
//! crates" (`figment`) and cargo workspace layout entry: "layered config
//! (file/env), setup-wizard state".
//!
//! Resolution order (later layers override earlier ones):
//! 1. [`AppConfig::default`] — safe-but-not-production-ready baked-in
//!    defaults (SQLite under `<data_dir>`, a dev-only JWT secret, ...). See
//!    [`default_data_dir`] for exactly where `<data_dir>` resolves to and
//!    why.
//! 2. A TOML file, path taken from the `STREAMIT_CONFIG` env var, default
//!    `streamit.toml` in the working directory. Missing file is fine — this
//!    layer just contributes nothing.
//! 3. Environment variables prefixed `STREAMIT_`, nested fields addressed
//!    with a double underscore (e.g. `STREAMIT_SERVER__PORT=9000`,
//!    `STREAMIT_AUTH__JWT_SECRET=...`).
//!
//! Nothing in this crate touches a database connection or calls a provider
//! API — it only resolves configuration values for `server`'s startup path
//! to act on (running migrations, constructing provider clients, binding
//! the HTTP listener, ...).

use std::path::PathBuf;

use figment::providers::{Env, Format, Serialized, Toml};
use figment::Figment;
use serde::{Deserialize, Serialize};

/// Where server-managed data lives by default: `<directory containing this
/// executable>/data`, e.g. `C:\Program Files\StreamIt\data` for an
/// installed service, or `...\target\debug\data` for a plain `cargo run`.
///
/// **Why exe-relative, not the bare relative `"data"` this used to be:**
/// a relative path resolves against the process's *current working
/// directory*, which for a normal console launch (`cargo run`, a
/// double-clicked shortcut with "Start in" set, a terminal `cd`'d into the
/// install folder, ...) usually — but only *incidentally* — matches the
/// executable's own directory. Once this binary can also run as a Windows
/// Service (see `server`'s `service` module), that assumption breaks: the
/// Service Control Manager does not guarantee any particular working
/// directory for a service process (it defaults to `%SystemRoot%\System32`
/// unless a working directory is explicitly configured at install time,
/// which is one more thing that can silently drift out of sync with where
/// the binary actually lives). A relative `"data"` there would silently
/// create/read `data/` under whatever the SCM's default happens to be —
/// almost never what was intended, and the failure mode is *silent*
/// (writes/reads succeed, just in the wrong place, e.g. a fresh empty
/// `streamit.db` next to `System32` on every service start) rather than a
/// loud error.
///
/// Resolving against [`std::env::current_exe`]'s own directory instead
/// means the data directory always travels with the binary regardless of
/// what launched it or what its working directory happens to be — the same
/// "portable, install-directory-relative" layout an installer produces
/// naturally by just placing `streamit-server.exe` and a `data/` folder
/// side by side. **This is the contract the installer stage must honor**:
/// `streamit-server.exe` should live in its own directory (not share one
/// with unrelated binaries), since whatever directory it's launched from
/// is exactly where `data/` gets created.
///
/// Falls back to the bare relative `PathBuf::from("data")` (today's
/// behavior, resolved against whatever the working directory actually is
/// at the point each path derived from it gets used) only if
/// `current_exe()` itself fails — e.g. the executable file was deleted or
/// replaced out from under the running process, or the platform doesn't
/// support querying it — or its path unexpectedly has no parent directory.
/// Every normal launch (console or service) resolves to an absolute,
/// install-directory-anchored path instead.
pub fn default_data_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe_path| exe_path.parent().map(|exe_dir| exe_dir.join("data")))
        .unwrap_or_else(|| PathBuf::from("data"))
}

/// Where the built frontend static output lives by default: `<directory
/// containing this executable>/web`, e.g. `C:\Program Files\StreamIt
/// Server\web` for an installed server. Same exe-relative reasoning as
/// [`default_data_dir`] (see its doc comment) — a bare relative path only
/// happens to work when the working directory matches the install
/// directory, which nothing guarantees for a normal double-clicked launch,
/// let alone a Windows Service. **This is the contract the installer/release
/// build must honor**: `apps/frontend`'s `dx build --release` ("web"
/// platform target) output belongs in a `web/` folder placed directly next
/// to `streamit-server.exe`.
pub fn default_frontend_static_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe_path| exe_path.parent().map(|exe_dir| exe_dir.join("web")))
        .unwrap_or_else(|| PathBuf::from("web"))
}

/// `STREAMIT_CONFIG` env var: overrides the default `streamit.toml` config
/// file path.
pub const CONFIG_PATH_ENV_VAR: &str = "STREAMIT_CONFIG";
const DEFAULT_CONFIG_FILE: &str = "streamit.toml";
const ENV_PREFIX: &str = "STREAMIT_";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// Address the axum HTTP listener binds to.
    pub host: String,
    pub port: u16,
    /// "local" (default, current behavior — plain HTTP, LAN-only
    /// expectation) or "external" (opts into being reachable beyond the
    /// LAN: enforced TLS, best-effort UPnP/NAT-PMP port mapping — see
    /// `server`'s `net_setup` module, which acts on this value at startup).
    pub mode: ServerMode,
    /// TLS certificate/key, only consulted when `mode` is
    /// [`ServerMode::External`]. Both unset means "generate (or reuse) a
    /// self-signed cert under `<data_dir>/tls`" — see `net_setup::tls`.
    pub tls: TlsConfig,
    /// Optional user-provided DDNS hostname (e.g. `myhouse.duckdns.org`)
    /// for `external` mode. Purely descriptive at this layer — this crate
    /// just stores/exposes it; no DNS or reachability logic lives here.
    /// Shares the shape `docs/WATCHPARTY_DESIGN.md`'s `public_hint_host`
    /// will eventually reuse for friend-to-friend pairing.
    pub public_hostname: Option<String>,
    /// **Experimental.** Also serve HTTP/3 (QUIC) on the same port number
    /// over UDP, alongside HTTPS on TCP, and advertise it with `Alt-Svc`.
    /// Off by default; `STREAMIT_SERVER__HTTP3=true` or `http3 = true` under
    /// `[server]` turns it on. See `server`'s `net_setup::http3`.
    pub http3: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 8080,
            mode: ServerMode::default(),
            tls: TlsConfig::default(),
            public_hostname: None,
            http3: false,
        }
    }
}

/// [`ServerConfig::mode`]. `local` is the safe, no-op-vs-today default;
/// `external` is an explicit opt-in that changes startup behavior (TLS
/// enforcement, UPnP attempt) in `server`'s `net_setup` module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerMode {
    #[default]
    Local,
    External,
}

/// TLS cert/key file paths for `external` mode. Relative to the server
/// process's working directory, same convention as
/// [`StorageDirsConfig::data_dir`]. Leave both unset to have `server`
/// generate/reuse a self-signed certificate instead — see
/// `net_setup::tls::ensure_self_signed_cert`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TlsConfig {
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
}

/// Storage engine selection + connection string, per `PHASE1_DESIGN.md`'s
/// "Storage: must support both SQLite and PostgreSQL, selected by the user
/// at install/setup time, not compile time" — this is just the *resolved*
/// value the setup wizard writes/overrides; `storage::StreamitStorage::connect`
/// dispatches on the URL scheme at runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    /// `sqlite://<path>?mode=rwc` or `postgres://user:pass@host/db`.
    pub url: String,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: default_sqlite_url(),
        }
    }
}

/// `sqlite://<default_data_dir>/streamit.db?mode=rwc` — same
/// executable-relative resolution as [`default_data_dir`], and for the same
/// reason (see its doc comment): a bare relative `sqlite://data/streamit.db`
/// is only safe when the working directory happens to be the install
/// directory, which a Windows Service does not guarantee.
///
/// The resulting path (native separators, `\` on Windows included) is
/// embedded as-is with no forward-slash conversion needed: `sea_orm`
/// dispatches a `sqlite://` URL straight into
/// `sqlx::sqlite::SqliteConnectOptions::from_str`, which only ever
/// trims the `sqlite://`/`sqlite:` prefix and the `?...` query suffix by
/// plain string ops and hands the untouched remainder to `Path::new(..)` —
/// it never runs the string through a general-purpose URL parser (where a
/// Windows drive-letter colon or backslash separator could otherwise cause
/// trouble). See that crate's `options/parse.rs` for the exact logic this
/// relies on.
fn default_sqlite_url() -> String {
    let db_path = default_data_dir().join("streamit.db");
    format!("sqlite://{}?mode=rwc", db_path.display())
}

/// JWT session token configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    /// HMAC signing secret. The baked-in default is intentionally obvious
    /// and unsafe for production — set `STREAMIT_AUTH__JWT_SECRET` (or the
    /// config file equivalent) for any real deployment.
    pub jwt_secret: String,
    pub access_token_ttl_seconds: i64,
    pub refresh_token_ttl_seconds: i64,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            jwt_secret: "development-only-insecure-secret-change-me".to_string(),
            access_token_ttl_seconds: 60 * 60,
            refresh_token_ttl_seconds: 60 * 60 * 24 * 30,
        }
    }
}

/// Filesystem locations for server-managed caches, per `PHASE1_DESIGN.md`'s
/// "Transcode/HLS cache lives under a configurable data directory
/// (`<data_dir>/transcode-cache`)" decision — trickplay sprites and
/// downloaded subtitles get their own subdirectories the same way.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageDirsConfig {
    pub data_dir: String,
    /// TTL, in seconds, for evicting idle HLS transcode-cache segments.
    /// Default 4h per `PHASE1_DESIGN.md`.
    pub transcode_cache_ttl_seconds: u64,
}

impl Default for StorageDirsConfig {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir().to_string_lossy().into_owned(),
            transcode_cache_ttl_seconds: 60 * 60 * 4,
        }
    }
}

/// OAuth2 client credentials for linking a YouTube account, per
/// `PHASE1_DESIGN.md`'s "YouTube & Twitch integration". All optional —
/// absent means the `/linked-accounts/youtube/*` and `/youtube/search`
/// routes report "not configured" instead of the server failing to start.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct YouTubeConfigValues {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub redirect_url: Option<String>,
    pub api_key: Option<String>,
}

/// OAuth2 client credentials for linking a Twitch account. Same
/// optional-everything shape and reasoning as [`YouTubeConfigValues`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TwitchConfigValues {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub redirect_url: Option<String>,
}

/// Where the built `apps/frontend` static output (`dx build`'s output
/// directory — an `index.html` + `assets/`/`wasm/` alongside it) lives on
/// disk, per `docs/FRONTEND_DESIGN.md`. Served at `/` with an SPA fallback
/// (see `server::main` — any unmatched non-`/api/v1` path serves
/// `index.html` so client-side routing survives a refresh/deep-link).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FrontendConfig {
    /// **Exe-relative by default**, same convention (and same reasoning —
    /// see [`default_data_dir`]'s doc comment) as
    /// [`StorageDirsConfig::data_dir`]: `<directory containing this
    /// executable>/web`. This is the convention the installer/release build
    /// honors — `dx build --release`'s "web" platform output (from
    /// `apps/frontend`) gets copied into a `web/` folder placed directly
    /// next to `streamit-server.exe`, so a zero-config installed server
    /// finds its frontend with no env var required. Still overridable via
    /// `STREAMIT_FRONTEND__STATIC_DIR` for a dev workflow (e.g. pointing at
    /// `target/dx/frontend/debug/web/public`, `dx build`'s non-`--release`
    /// output) or an unusual deployment layout.
    pub static_dir: String,
}

impl Default for FrontendConfig {
    fn default() -> Self {
        Self {
            static_dir: default_frontend_static_dir().to_string_lossy().into_owned(),
        }
    }
}

/// Local-network self-advertisement via mDNS/DNS-SD ("Bonjour"/zero-conf),
/// so StreamIt clients on the same LAN can discover a running server
/// without the user typing an IP/port in by hand. See `server::mdns` for
/// the registration logic itself; this struct only holds the
/// user-configurable bits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MdnsConfig {
    /// Whether to advertise this server on startup at all. Registration
    /// failures (no usable network interface, etc.) never stop the server
    /// from serving HTTP traffic regardless of this flag — this only
    /// controls whether registration is attempted in the first place.
    pub enabled: bool,
    /// Human-readable server name published in the mDNS TXT record's
    /// `name` key (and slugified into the DNS-SD instance name).
    pub server_name: String,
}

impl Default for MdnsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            server_name: "StreamIt Server".to_string(),
        }
    }
}

/// The fully-resolved server configuration, per `PHASE1_DESIGN.md`'s cargo
/// workspace layout entry for `config`: "layered config (file/env),
/// setup-wizard state".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub auth: AuthConfig,
    pub storage_dirs: StorageDirsConfig,
    pub frontend: FrontendConfig,
    pub youtube: YouTubeConfigValues,
    pub twitch: TwitchConfigValues,
    pub mdns: MdnsConfig,
}

impl AppConfig {
    /// Resolves config from defaults -> config file -> `STREAMIT_`-prefixed
    /// env vars, per this module's doc comment. `STREAMIT_CONFIG` picks the
    /// config file path; the file itself is optional (figment's `Toml`
    /// provider contributes nothing if the file doesn't exist).
    pub fn load() -> figment::error::Result<Self> {
        let config_path =
            std::env::var(CONFIG_PATH_ENV_VAR).unwrap_or_else(|_| DEFAULT_CONFIG_FILE.to_string());

        Figment::new()
            .merge(Serialized::defaults(AppConfig::default()))
            .merge(Toml::file(config_path))
            .merge(Env::prefixed(ENV_PREFIX).split("__"))
            .extract()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::io::Write;
    use std::sync::Mutex;

    // `AppConfig::load` reads process-wide env state (`STREAMIT_CONFIG` plus
    // any `STREAMIT_`-prefixed override), so tests that set env vars can't
    // run concurrently with each other under the default multi-threaded test
    // runner without racing. Serialize them behind one lock, and clear every
    // `STREAMIT_`-prefixed var both before and after each test so a failed
    // assertion can't leak state into whichever test runs next.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn acquire() -> Self {
            let lock = ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let guard = EnvGuard { _lock: lock };
            guard.clear_streamit_vars();
            guard
        }

        fn clear_streamit_vars(&self) {
            let keys: Vec<String> = env::vars()
                .map(|(k, _)| k)
                .filter(|k| k == CONFIG_PATH_ENV_VAR || k.starts_with(ENV_PREFIX))
                .collect();
            for k in keys {
                // SAFETY: serialized by ENV_LOCK, so no other thread in this
                // process is reading/writing env vars concurrently.
                unsafe { env::remove_var(k) };
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            self.clear_streamit_vars();
        }
    }

    /// Writes `contents` to a fresh temp file and returns it (kept alive for
    /// the caller so the path stays valid). Using an absolute temp-file path
    /// rather than a relative fixture path avoids any dependence on the
    /// test binary's current working directory.
    fn write_fixture(contents: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().expect("create temp fixture file");
        f.write_all(contents.as_bytes()).expect("write fixture contents");
        f.flush().expect("flush fixture contents");
        f
    }

    #[test]
    fn loads_expected_struct_from_fixture_file() {
        let _env = EnvGuard::acquire();
        let fixture = write_fixture(
            r#"
            [server]
            host = "127.0.0.1"
            port = 9090

            [database]
            url = "postgres://user:pass@localhost/streamit"

            [auth]
            jwt_secret = "fixture-secret"
            access_token_ttl_seconds = 120
            refresh_token_ttl_seconds = 3600

            [storage_dirs]
            data_dir = "/var/lib/streamit"
            transcode_cache_ttl_seconds = 999

            [youtube]
            client_id = "yt-client"

            [twitch]
            client_id = "tw-client"
            "#,
        );
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, fixture.path());
        }

        let cfg = AppConfig::load().expect("config should load from fixture file");

        assert_eq!(cfg.server.host, "127.0.0.1");
        assert_eq!(cfg.server.port, 9090);
        assert_eq!(cfg.database.url, "postgres://user:pass@localhost/streamit");
        assert_eq!(cfg.auth.jwt_secret, "fixture-secret");
        assert_eq!(cfg.auth.access_token_ttl_seconds, 120);
        assert_eq!(cfg.auth.refresh_token_ttl_seconds, 3600);
        assert_eq!(cfg.storage_dirs.data_dir, "/var/lib/streamit");
        assert_eq!(cfg.storage_dirs.transcode_cache_ttl_seconds, 999);
        assert_eq!(cfg.youtube.client_id.as_deref(), Some("yt-client"));
        // Fields absent from the fixture's [youtube]/[twitch] tables should
        // fall back to their (None) defaults, not panic or get coerced.
        assert_eq!(cfg.youtube.client_secret, None);
        assert_eq!(cfg.twitch.client_id.as_deref(), Some("tw-client"));
        assert_eq!(cfg.twitch.client_secret, None);
    }

    #[test]
    fn env_var_overrides_file_value() {
        let _env = EnvGuard::acquire();
        let fixture = write_fixture(
            r#"
            [server]
            host = "127.0.0.1"
            port = 9090
            "#,
        );
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, fixture.path());
            env::set_var("STREAMIT_SERVER__PORT", "9500");
        }

        let cfg = AppConfig::load().expect("config should load with env override applied");

        // The env var layer is merged last, so it must win over the file's
        // value for the field it touches...
        assert_eq!(cfg.server.port, 9500);
        // ...while a field only the file sets is unaffected.
        assert_eq!(cfg.server.host, "127.0.0.1");
    }

    #[test]
    fn malformed_field_type_produces_error_not_panic_or_wrong_default() {
        let _env = EnvGuard::acquire();
        // `port` is a `u16`; a non-numeric value is a type mismatch that
        // figment must reject during extraction rather than paper over.
        let fixture = write_fixture(
            r#"
            [server]
            host = "127.0.0.1"
            port = "not-a-port"
            "#,
        );
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, fixture.path());
        }

        let err = AppConfig::load().expect_err("a non-numeric port must not load successfully");

        let message = err.to_string().to_lowercase();
        assert!(
            message.contains("port") || message.contains("u16") || message.contains("integer"),
            "expected the error to identify the offending field/type, got: {message}"
        );
        // And it must not have silently fallen back to the baked-in default.
        assert!(
            !message.is_empty(),
            "error should carry a description, not an empty message"
        );
    }

    #[test]
    fn malformed_toml_syntax_produces_error_not_panic() {
        let _env = EnvGuard::acquire();
        let fixture = write_fixture("this is not [valid toml");
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, fixture.path());
        }

        let result = AppConfig::load();

        assert!(
            result.is_err(),
            "malformed TOML must surface as an error, not parse into a default config"
        );
    }

    #[test]
    fn server_mode_defaults_to_local_with_no_tls_or_hostname() {
        let _env = EnvGuard::acquire();
        let cfg = AppConfig::load().expect("config should load with defaults only");

        assert_eq!(cfg.server.mode, ServerMode::Local);
        assert_eq!(cfg.server.tls.cert_path, None);
        assert_eq!(cfg.server.tls.key_path, None);
        assert_eq!(cfg.server.public_hostname, None);
    }

    #[test]
    fn server_mode_external_parses_from_file_with_tls_and_hostname() {
        let _env = EnvGuard::acquire();
        let fixture = write_fixture(
            r#"
            [server]
            mode = "external"
            public_hostname = "myhouse.duckdns.org"

            [server.tls]
            cert_path = "/etc/streamit/cert.pem"
            key_path = "/etc/streamit/key.pem"
            "#,
        );
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, fixture.path());
        }

        let cfg = AppConfig::load().expect("config should load external-mode fixture");

        assert_eq!(cfg.server.mode, ServerMode::External);
        assert_eq!(cfg.server.public_hostname.as_deref(), Some("myhouse.duckdns.org"));
        assert_eq!(cfg.server.tls.cert_path.as_deref(), Some("/etc/streamit/cert.pem"));
        assert_eq!(cfg.server.tls.key_path.as_deref(), Some("/etc/streamit/key.pem"));
    }

    #[test]
    fn server_mode_env_var_overrides_file_value() {
        let _env = EnvGuard::acquire();
        let fixture = write_fixture(
            r#"
            [server]
            mode = "local"
            "#,
        );
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, fixture.path());
            env::set_var("STREAMIT_SERVER__MODE", "external");
        }

        let cfg = AppConfig::load().expect("config should load with env override applied");

        assert_eq!(cfg.server.mode, ServerMode::External);
    }

    #[test]
    fn invalid_server_mode_value_produces_error_not_panic() {
        let _env = EnvGuard::acquire();
        let fixture = write_fixture(
            r#"
            [server]
            mode = "not-a-real-mode"
            "#,
        );
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, fixture.path());
        }

        let result = AppConfig::load();

        assert!(
            result.is_err(),
            "an unrecognized server.mode value must not silently coerce to a default"
        );
    }

    #[test]
    fn missing_config_file_is_not_an_error_and_uses_defaults() {
        // Per this module's doc comment, an absent config file is a
        // documented no-op layer (unlike a malformed one, which errors
        // above) — confirm that's really what happens rather than a panic
        // or a value silently diverging from `AppConfig::default()`.
        let _env = EnvGuard::acquire();
        let missing_path = std::env::temp_dir().join("streamit-config-does-not-exist.toml");
        assert!(!missing_path.exists());
        // SAFETY: serialized by EnvGuard/ENV_LOCK.
        unsafe {
            env::set_var(CONFIG_PATH_ENV_VAR, &missing_path);
        }

        let cfg = AppConfig::load().expect("a missing config file must not be an error");

        assert_eq!(cfg.server.port, ServerConfig::default().port);
        assert_eq!(cfg.server.host, ServerConfig::default().host);
    }
}
