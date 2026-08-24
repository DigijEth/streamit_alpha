//! Best-effort resolution of the running server's web URL, data directory,
//! and log location.
//!
//! The web URL and data-dir *source values* are read via
//! [`config::AppConfig::load`] — the exact same layered
//! (defaults -> `streamit.toml` -> `STREAMIT_`-prefixed env vars)
//! resolution `crates/server`'s own `main()` uses — rather than
//! re-implementing that logic here.
//!
//! Open caveat, flagged both here and in this crate's build report: this
//! app was built concurrently with the parallel task that turns
//! `crates/server` into a real Windows Service, and at the time this was
//! written that task's `src/service.rs` (already referenced by
//! `crates/server/Cargo.toml`'s doc comment, but not yet present in the
//! tree) hadn't landed — so there's no documented convention yet for the
//! *installed service's* working directory, data-dir, or log-file layout.
//! That matters because `config`'s `data_dir` default (`"./data"`) is
//! documented as relative to the server process's working directory, and a
//! Windows service's default working directory is `%SystemRoot%\System32`
//! unless something sets it explicitly — plausibly something the service
//! task's own `service.rs` has to handle (e.g. `set_current_dir` to the
//! install directory before calling into `server`'s existing `main`
//! logic). The fallbacks below (co-located install layout, `<data_dir
//! >/logs`, the `server_stdout.log`/`server_stderr.log` naming observed at
//! the repo root from manual runs) are reasonable guesses, not confirmed
//! fact — re-check against that task's real report/code once available
//! and adjust `resolve_relative`/`resolve_log_target` if it documents a
//! different convention.

use std::path::{Path, PathBuf};

use config::{AppConfig, ServerMode};

pub struct ResolvedPaths {
    pub web_url: String,
    pub data_dir: PathBuf,
    pub log_target: PathBuf,
}

pub fn resolve() -> ResolvedPaths {
    let config = AppConfig::load().unwrap_or_default();

    // `host` is commonly a bind-all address ("0.0.0.0", config's own
    // default) which isn't something a browser can navigate to — swap it
    // for a loopback address for the "Open Web UI" link specifically.
    let browse_host = match config.server.host.as_str() {
        "0.0.0.0" | "" => "127.0.0.1",
        other => other,
    };
    let scheme = match config.server.mode {
        ServerMode::External => "https",
        ServerMode::Local => "http",
    };
    let web_url = format!("{scheme}://{browse_host}:{}", config.server.port);

    let data_dir = resolve_relative(&config.storage_dirs.data_dir);
    let log_target = resolve_log_target(&data_dir);

    ResolvedPaths {
        web_url,
        data_dir,
        log_target,
    }
}

/// Resolves a possibly-relative config path. Absolute paths (e.g. an
/// operator-set `STREAMIT_STORAGE_DIRS__DATA_DIR` pointing somewhere under
/// `ProgramData`) pass through untouched. Relative paths are tried against
/// this executable's own directory first (the assumed co-located install
/// layout: tray + server binaries, and `streamit.toml` if any, side by
/// side), then the current working directory, preferring whichever
/// candidate actually exists on disk.
fn resolve_relative(raw: &str) -> PathBuf {
    let raw_path = PathBuf::from(raw);
    if raw_path.is_absolute() {
        return raw_path;
    }

    let exe_dir_candidate = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&raw_path)));
    if let Some(candidate) = &exe_dir_candidate {
        if candidate.exists() {
            return candidate.clone();
        }
    }

    let cwd_candidate = std::env::current_dir().ok().map(|dir| dir.join(&raw_path));
    if let Some(candidate) = &cwd_candidate {
        if candidate.exists() {
            return candidate.clone();
        }
    }

    // Neither candidate exists yet (server may never have run from here) —
    // prefer the exe-dir-relative guess, since a normal installer layout
    // puts data next to the binaries more often than an arbitrary launch
    // cwd matches it.
    exe_dir_candidate.unwrap_or(raw_path)
}

/// Best-effort log file/folder discovery — see this module's doc comment
/// for why this is a guess rather than a confirmed convention.
fn resolve_log_target(data_dir: &Path) -> PathBuf {
    let data_dir_candidates = [data_dir.join("logs"), data_dir.join("server.log")];
    for candidate in &data_dir_candidates {
        if candidate.exists() {
            return candidate.clone();
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for name in ["server_stdout.log", "server_stderr.log", "logs"] {
                let candidate = exe_dir.join(name);
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }

    // Nothing found — fall back to the data directory itself so "View
    // Logs" still opens *something* useful in Explorer instead of erroring.
    data_dir.to_path_buf()
}
