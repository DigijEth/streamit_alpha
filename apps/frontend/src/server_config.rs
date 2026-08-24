//! Persisted "which StreamIt server does this app talk to" choice.
//!
//! `pages::connect` (the first-launch "connect to server" screen) writes
//! this once a server is picked (auto-discovered on desktop) or typed in
//! manually (either target); `AuthContext` reads it back once at startup
//! (`auth::use_provide_auth_context`) so the connect screen only appears
//! when nothing is stored yet, and `app::App` uses [`load`] the same way to
//! decide whether to show the connect screen at all before the router ever
//! mounts — same "check a signal once at the root, gate what renders"
//! pattern `AuthContext`'s own session gate (`layout::AppShell`) already
//! uses, just one level higher (server chosen, not just logged in).
//!
//! Storage backend is target-split, matching `client-api`'s web/native HTTP
//! transport split and `discovery`'s web/native split:
//! - **desktop (native):** a small JSON file under the OS's per-user config
//!   directory (`dirs::config_dir()`), e.g.
//!   `%APPDATA%\StreamIt\server.json` on Windows,
//!   `~/.config/streamit/server.json` on Linux/macOS.
//! - **web (wasm32):** `localStorage`, via `gloo-storage` — a browser tab
//!   has no filesystem of its own to write to.
//!
//! Both backends expose the same `load`/`save` signatures so `pages::connect`
//! and `auth.rs` call this module without ever needing their own `#[cfg]`.

use serde::{Deserialize, Serialize};

/// The server chosen on the first-launch connect screen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredServerConfig {
    /// Scheme+host(+port), e.g. `"http://192.168.1.42:8080"` — handed
    /// straight to `client_api::ApiClient::set_base_url`. No trailing slash
    /// required (mirrors `ApiClient::new`'s own contract).
    pub base_url: String,
    /// Display name shown back to the user on later visits to the connect
    /// screen (the desktop discovery TXT record's `name`, or just the
    /// address itself for a manual entry) — cosmetic only, never sent to
    /// the server or used to build any request.
    pub display_name: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
mod backend {
    use std::fs;
    use std::path::PathBuf;

    use super::StoredServerConfig;

    /// `%APPDATA%\StreamIt\server.json` (Windows) / `~/.config/streamit/
    /// server.json` (Linux) / `~/Library/Application Support/StreamIt/
    /// server.json` (macOS) — wherever `dirs::config_dir()` resolves to for
    /// the current platform/user.
    fn config_path() -> Option<PathBuf> {
        let mut dir = dirs::config_dir()?;
        dir.push("StreamIt");
        Some(dir.join("server.json"))
    }

    pub fn load() -> Option<StoredServerConfig> {
        let text = fs::read_to_string(config_path()?).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(config: &StoredServerConfig) -> Result<(), String> {
        let path = config_path()
            .ok_or_else(|| "couldn't resolve a per-user config directory on this system".to_string())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let text = serde_json::to_string_pretty(config).map_err(|err| err.to_string())?;
        fs::write(path, text).map_err(|err| err.to_string())
    }
}

#[cfg(target_arch = "wasm32")]
mod backend {
    use gloo_storage::{LocalStorage, Storage};

    use super::StoredServerConfig;

    const STORAGE_KEY: &str = "streamit.server_config";

    pub fn load() -> Option<StoredServerConfig> {
        LocalStorage::get(STORAGE_KEY).ok()
    }

    pub fn save(config: &StoredServerConfig) -> Result<(), String> {
        LocalStorage::set(STORAGE_KEY, config).map_err(|err| err.to_string())
    }
}

/// The persisted server choice, if this install has completed the connect
/// screen before. `None` is exactly "first launch" (or the equivalent —
/// browser storage cleared, config file deleted, ...).
pub fn load() -> Option<StoredServerConfig> {
    backend::load()
}

/// Persists `config` as the server this app talks to from now on.
pub fn save(config: &StoredServerConfig) -> Result<(), String> {
    backend::save(config)
}
