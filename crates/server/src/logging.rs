//! Log file path convention + tracing subscriber setup shared by every
//! launch path (console, `service.rs`'s real Windows Service, and
//! `tray.rs`'s in-process tray launch).
//!
//! # Why a file, unconditionally
//!
//! `main.rs` now sets `#![cfg_attr(windows, windows_subsystem = "windows")]`
//! so a normal launch doesn't pop up a console window — but a GUI-subsystem
//! binary has no reliable visible stdout even when it's launched from an
//! *existing* terminal, and a real Windows Service (`service.rs`) never had
//! a console to write to in the first place (see that module's
//! `service_main_entry` doc comment, which flagged this as an unaddressed
//! follow-up). Writing to a log file on every launch path — not just as a
//! fallback for the ones that need it — means the same file always has the
//! full picture, and nothing (console run included) becomes undebuggable.
//!
//! # The path convention
//!
//! [`log_file_path`] is the single source of truth: `<data_dir>/logs/
//! streamit-server.log`. [`init`] (called from `main.rs`'s `run`) and
//! `tray.rs`'s "View Logs" menu item both call it with the same
//! already-resolved `data_dir`, so the file the subscriber writes to and
//! the file "View Logs" opens can never drift apart.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use tracing_appender::non_blocking::WorkerGuard;

/// `<data_dir>/logs/streamit-server.log` — see this module's doc comment.
/// `data_dir` is expected to already exist (`main.rs`'s `run` creates it,
/// along with its sibling cache directories, before calling [`init`]); this
/// function only computes the path, it never touches the filesystem itself.
pub(crate) fn log_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("logs").join("streamit-server.log")
}

/// Initializes the global `tracing` subscriber: an `EnvFilter` (`RUST_LOG`,
/// falling back to `"info,sqlx=warn"`, identical to this crate's original
/// stdout-only setup) applied to two sinks at once — stdout, for whichever
/// launch paths still have one attached, and the file at
/// [`log_file_path`], which every launch path has.
///
/// Returns a [`WorkerGuard`] the caller must keep alive for the rest of the
/// process's lifetime: the file sink is a non-blocking writer backed by a
/// background flush thread, and dropping the guard shuts that thread down
/// (silently truncating any not-yet-flushed tail of log output). `main.rs`'s
/// `run` binds this to `_log_guard` and simply never drops it before `run`
/// itself returns at shutdown.
pub(crate) fn init(data_dir: &Path) -> anyhow::Result<WorkerGuard> {
    use tracing_subscriber::prelude::*;

    let log_path = log_file_path(data_dir);
    let log_dir = log_path
        .parent()
        .expect("log_file_path always has a `logs` parent component");
    std::fs::create_dir_all(log_dir)
        .with_context(|| format!("creating log directory {}", log_dir.display()))?;

    // `rolling::never` + an explicit full filename (rather than
    // `rolling::daily`/`hourly`'s date-stamped naming) keeps the "View Logs"
    // path in `tray.rs` a single fixed file, not a moving target — this is a
    // background service log, not something that needs daily rotation for
    // this app's scale.
    let file_appender = tracing_appender::rolling::never(log_dir, "streamit-server.log");
    let (non_blocking_file, guard) = tracing_appender::non_blocking(file_appender);

    let env_filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,sqlx=warn"))
    };

    let stdout_layer = tracing_subscriber::fmt::layer().with_filter(env_filter());
    // No ANSI color codes in the file — they're only meaningful in a
    // terminal, and would otherwise show up as raw escape-sequence noise
    // when the log is opened in Notepad (the "View Logs" default handler).
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking_file)
        .with_ansi(false)
        .with_filter(env_filter());

    tracing_subscriber::registry()
        .with(stdout_layer)
        .with(file_layer)
        .init();

    tracing::info!(path = %log_path.display(), "logging to file");

    Ok(guard)
}
