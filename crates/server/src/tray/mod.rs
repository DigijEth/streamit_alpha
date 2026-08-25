//! In-process tray icon for the normal (non-SCM) launch path on Windows —
//! see `main.rs`'s module doc comment for where this fits among the three
//! ways this binary can run.
//!
//! # History: merged in from the standalone `apps/tray` crate
//!
//! This used to be a separate binary (`apps/tray`, driving the
//! "StreamItServer" Windows Service from outside it via the SCM, since a
//! real service can show no UI at all). It's now merged directly into this
//! crate and runs the actual server in-process instead of merely
//! start/stop/restart-ing a separately-registered service: `apps/tray` is
//! no longer part of the default install (a later packaging stage retires
//! it there), though the crate itself hasn't been deleted. One consequence
//! worth calling out: the menu below no longer has a "Start Server" item —
//! running this process at all *is* the start action now, so it wouldn't
//! mean anything.
//!
//! # The thread split
//!
//! Most Rust tray-icon/GUI event-loop crates (`tray-icon` + `tao` here,
//! same as `apps/tray` used) want to own the main thread's event loop and
//! block on it until exit — Windows tray icons are implemented via a
//! hidden message-only window, which needs its message loop pumped on
//! whichever thread created it, and `tao`'s `EventLoop::run` is written
//! assuming that thread is the process's main thread (required on macOS;
//! merely conventional on Windows, but `tao`'s own docs recommend it
//! everywhere for portability). An axum server, meanwhile, needs a tokio
//! runtime. Rather than fight over which one owns `main()`, this follows
//! the standard pattern for this exact situation (also `tray-icon`'s own
//! README guidance for pairing it with async work): build the tokio
//! runtime on a dedicated background OS thread and let it run the real
//! server (`crate::run`) to completion there, while [`run_with_tray`]'s
//! caller (`main.rs`) lets `tao`'s event loop own the actual main thread.
//!
//! # The menu
//!
//! "Open Web UI", "View Logs", "Open Data Folder", "Restart", "Exit" — see
//! [`run_with_tray`]. "Restart" and "Exit" both shut the in-process axum
//! server down cleanly (via the same `extra_shutdown` `Notify` the SCM's
//! Stop/Shutdown control events use in `service.rs`) before the process
//! actually exits or relaunches, since tray and server are now one and the
//! same process — unlike old `apps/tray`, closing this can't leave a
//! server behind.

mod icon;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::sync::Mutex;
use std::thread::JoinHandle;

use anyhow::Context as _;
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tokio::sync::Notify;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::TrayIconBuilder;

use config::{AppConfig, ServerMode};

/// Forwarded onto `tao`'s event loop from two different background
/// sources: `tray-icon`/`muda`'s own menu-click channel (via
/// `MenuEvent::set_event_handler`, exactly as `apps/tray` did), and this
/// module's own shutdown-watcher thread reporting that the server has
/// actually finished stopping (see [`shutdown_and_then`]).
enum UserEvent {
    Menu(MenuEvent),
    /// The server bound its listener; the shared URL has been updated to the
    /// port and scheme actually in use, so the tooltip can be refreshed.
    ServerReady,
    ServerStopped,
}

/// What to do once the in-process server has finished shutting down —
/// shared by the "Restart" and "Exit" menu items, which differ only in
/// whether a fresh process gets spawned first.
enum AfterShutdown {
    Exit,
    Relaunch,
}

/// Entry point for the normal (non-SCM) desktop launch path, called from
/// `main()` on Windows once `service::try_run_as_service` has confirmed
/// this process was *not* dispatched by the SCM. Runs until the user picks
/// "Exit" (or "Restart", which relaunches then exits this instance) —
/// `tao`'s `EventLoop::run` never returns normally (see its own docs: it
/// takes over the process's exit on `ControlFlow::Exit`), so in practice
/// this function's `Ok(())` tail is reachable only if `run_with_tray`
/// diverges via `?` during setup, before the event loop ever starts.
///
/// `#[allow(unused_assignments)]`: the closure below reassigns `tray_icon`
/// purely for its `Drop` side effect (removing the tray icon) — it's never
/// read back afterward, which `rustc`'s `unused_assignments` lint flags as
/// though the writes were dead, but they're exactly the point.
#[allow(unused_assignments, unused_variables)]
pub fn run_with_tray() -> anyhow::Result<()> {
    // A second, independent `AppConfig::load()` — not the one `crate::run`
    // performs on the server thread below. Cheap and side-effect-free (see
    // `config`'s own doc comment on its layered file/env resolution), and
    // needed here regardless: the tray menu has to know the web UI URL,
    // data directory, and log file path *before* (and independently of)
    // the server thread finishing its own startup, and duplicating this
    // tiny bit of resolution is far simpler than plumbing values back out
    // of `crate::run` across the thread boundary. Falls back to
    // `AppConfig::default()` on a config-file parse error rather than
    // failing the whole tray/process launch over it — the server thread's
    // own `AppConfig::load()` will surface the same error properly (via
    // `tracing::error!` to the log file) moments later.
    let config = AppConfig::load().unwrap_or_default();
    let data_dir = PathBuf::from(&config.storage_dirs.data_dir);
    let log_path = crate::logging::log_file_path(&data_dir);
    // A best guess until the server reports what it actually bound: the
    // authoritative port lives in the database (an admin can change it in
    // the settings page), not in the config file this thread just read, so
    // this value is deliberately replaced the moment `ready` fires below.
    // Prefer what a running server actually recorded over anything derived
    // from the config file. The port an administrator chose lives in the
    // database, not in the config, so `config.server.port` is only ever a
    // default — and when THIS process is the second instance (the service
    // already holds the port), its own bind fails and `ready` never fires, so
    // the recorded value is the only correct answer available.
    let web_url = Arc::new(Mutex::new(
        match crate::runtime_info::read_live(&data_dir) {
            Some(info) => browse_url(&config, info.port, info.tls),
            None => browse_url(
                &config,
                config.server.port,
                matches!(config.server.mode, ServerMode::External),
            ),
        },
    ));

    let extra_shutdown = Arc::new(Notify::new());
    // Capacity 1, not 0: `run`'s `ready.send(())` call happens on the
    // server thread's tokio runtime and must never block on this channel
    // having a receiver ready that instant (see `run`'s doc comment on its
    // `ready` parameter) — a rendezvous (0-capacity) channel would make
    // that send block until this module's watcher thread below actually
    // calls `recv()`.
    let (ready_tx, ready_rx) = sync_channel::<(u16, bool)>(1);

    let shutdown_for_server = Arc::clone(&extra_shutdown);
    let server_thread = std::thread::Builder::new()
        .name("streamit_server".to_string())
        .spawn(move || -> anyhow::Result<()> {
            let rt = crate::build_tokio_runtime("tray server thread")?;
            rt.block_on(crate::run(shutdown_for_server, Some(ready_tx)))
        })
        .context("spawning the background server thread")?;


    let status_item = MenuItem::with_id("status", "StreamIt Server", false, None);
    let open_web_item = MenuItem::with_id("open_web", "Open Web UI", true, None);
    let open_data_item = MenuItem::with_id("open_data", "Open Data Folder", true, None);
    let view_logs_item = MenuItem::with_id("view_logs", "View Logs", true, None);
    let restart_item = MenuItem::with_id("restart", "Restart", true, None);
    let exit_item = MenuItem::with_id("exit", "Exit", true, None);

    let tray_menu = Menu::new();
    tray_menu
        .append_items(&[
            &status_item,
            &PredefinedMenuItem::separator(),
            &open_web_item,
            &open_data_item,
            &view_logs_item,
            &PredefinedMenuItem::separator(),
            &restart_item,
            &exit_item,
        ])
        .context("building tray context menu")?;

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    // Forwards `tray-icon`/`muda`'s own menu-click channel onto the win32
    // message loop `tao` pumps on this (the main) thread — per `tray-icon`'s
    // own docs, this is what keeps clicks feeling immediate rather than
    // laggy, same as `apps/tray` did.
    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    }));

    let shutdown_proxy = event_loop.create_proxy();

    // Auto-open the browser the moment (and only the moment) the server
    // has actually bound its listener — see `run`'s doc comment on
    // `ready`. A plain blocking `std::thread` + `mpsc::Receiver::recv()`
    // rather than an async task: nothing here needs a tokio runtime of its
    // own for a single blocking wait.
    let web_url_for_open = Arc::clone(&web_url);
    let config_for_open = config.clone();
    let ready_proxy = event_loop.create_proxy();
    std::thread::spawn(move || {
        if let Ok((port, tls)) = ready_rx.recv() {
            // What the server actually bound wins over anything derived from
            // configuration, so the URL is rebuilt here before it is used.
            let url = browse_url(&config_for_open, port, tls);
            if let Ok(mut shared) = web_url_for_open.lock() {
                *shared = url.clone();
            }
            // Refresh the tooltip, which was built from the guess above.
            let _ = ready_proxy.send_event(UserEvent::ServerReady);
            if let Err(err) = open::that(&url) {
                tracing::warn!(error = %err, url = %url, "failed to auto-open browser");
            }
        }
        // A `RecvError` (the sender dropped without ever sending) means
        // the server thread exited before binding its listener at all —
        // e.g. it failed to start. Nothing to open in that case; the
        // failure itself is already logged by `crate::run`'s own error
        // handling.
    });
    let mut tray_icon: Option<tray_icon::TrayIcon> = None;
    // Taken (via `Option::take`) the moment a shutdown is triggered, so the
    // watcher thread in `shutdown_and_then` uniquely owns joining it — the
    // event loop closure below never touches `server_thread` again after
    // that point.
    let mut server_thread = Some(server_thread);

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            // Built on `Init` (rather than before `run`) per `tray-icon`'s
            // own cross-platform guidance — required on macOS, harmless on
            // Windows.
            Event::NewEvents(StartCause::Init) => {
                let tray = TrayIconBuilder::new()
                    .with_menu(Box::new(tray_menu.clone()))
                    .with_tooltip(tooltip(&web_url))
                    .with_icon(icon::placeholder_icon())
                    .build()
                    .expect("build tray icon");
                tray_icon = Some(tray);
            }
            Event::UserEvent(UserEvent::ServerReady) => {
                if let Some(tray) = &tray_icon {
                    let _ = tray.set_tooltip(Some(tooltip(&web_url)));
                }
            }
            Event::UserEvent(UserEvent::Menu(menu_event)) => {
                match menu_event.id.0.as_str() {
                    "open_web" => {
                        let url = web_url
                            .lock()
                            .map(|url| url.clone())
                            .unwrap_or_default();
                        let _ = open::that(&url);
                    }
                    "open_data" => {
                        let _ = open::that(&data_dir);
                    }
                    "view_logs" => {
                        let _ = open::that(&log_path);
                    }
                    "restart" => {
                        if let Some(handle) = server_thread.take() {
                            shutdown_and_then(
                                Arc::clone(&extra_shutdown),
                                handle,
                                shutdown_proxy.clone(),
                                AfterShutdown::Relaunch,
                            );
                        }
                    }
                    "exit" => {
                        if let Some(handle) = server_thread.take() {
                            shutdown_and_then(
                                Arc::clone(&extra_shutdown),
                                handle,
                                shutdown_proxy.clone(),
                                AfterShutdown::Exit,
                            );
                        }
                    }
                    _ => {}
                }
            }
            Event::UserEvent(UserEvent::ServerStopped) => {
                // The background watcher thread spawned by
                // `shutdown_and_then` has already joined the server thread
                // (and relaunched a fresh process first, for "Restart") by
                // the time this arrives — nothing left to do but let `tao`
                // tear the tray icon down and exit.
                tray_icon = None;
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });

    #[allow(unreachable_code)]
    Ok(())
}

/// Notifies `extra_shutdown` (waking `crate::run`'s `shutdown_signal`
/// exactly like the SCM's Stop/Shutdown control events do in
/// `service.rs`), then — on a dedicated watcher thread, so the event loop
/// above stays responsive rather than blocking on the join — waits for the
/// server thread to fully stop, relaunches a fresh process first if
/// `after` is [`AfterShutdown::Relaunch`] (only *after* the old listener
/// has actually closed, so the new instance's own bind can't race it), and
/// finally reports completion back to the event loop via `proxy` so it can
/// exit cleanly.
fn shutdown_and_then(
    extra_shutdown: Arc<Notify>,
    server_thread: JoinHandle<anyhow::Result<()>>,
    proxy: tao::event_loop::EventLoopProxy<UserEvent>,
    after: AfterShutdown,
) {
    std::thread::spawn(move || {
        extra_shutdown.notify_one();

        match server_thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::error!(error = %err, "server thread exited with an error during shutdown");
            }
            Err(_panic) => {
                tracing::error!("server thread panicked during shutdown");
            }
        }

        if matches!(after, AfterShutdown::Relaunch) {
            match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).spawn())
            {
                Ok(_child) => {}
                Err(err) => {
                    tracing::error!(error = %err, "failed to relaunch streamit_server for Restart");
                }
            }
        }

        let _ = proxy.send_event(UserEvent::ServerStopped);
    });
}

/// The web UI URL to auto-open / put in "Open Web UI" and the tray
/// tooltip — ported from the now-retired `apps/tray` crate's own
/// `paths.rs`. `host` is commonly a bind-all address ("0.0.0.0", `config`'s
/// own default) which isn't something a browser can navigate to, so that
/// (and an empty host) is swapped for a loopback address here specifically
/// for this display/navigation purpose.
fn browse_url(config: &AppConfig, port: u16, tls: bool) -> String {
    let browse_host = match config.server.host.as_str() {
        "0.0.0.0" | "" => "127.0.0.1",
        other => other,
    };
    // `tls` is what the server reports it actually served with, which is not
    // always what the mode asked for: external mode falls back to plain
    // local HTTP when no admin password is set, and a tray offering an
    // `https://` link in that state sends the browser somewhere that will
    // never answer.
    let scheme = if tls { "https" } else { "http" };
    format!("{scheme}://{browse_host}:{port}")
}

/// The tray tooltip, read from the shared URL so it reflects the port in use.
fn tooltip(web_url: &Arc<Mutex<String>>) -> String {
    let url = web_url.lock().map(|url| url.clone()).unwrap_or_default();
    format!("StreamIt Server - {url}")
}
