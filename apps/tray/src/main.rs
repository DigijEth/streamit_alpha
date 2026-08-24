#![windows_subsystem = "windows"]
//! StreamIt tray control app — a small always-on background app that
//! shows a system tray icon and lets the user start/stop/restart the
//! "StreamItServer" Windows Service, open its web UI, and jump to its
//! data/log locations, all from the interactive desktop session.
//!
//! Why this exists as a separate binary rather than something the service
//! itself shows: Windows Services run in Session 0, which the OS never
//! renders any UI for (tray icons included) — a hard platform constraint,
//! not a design choice. `crates/server` registers itself as the
//! "StreamItServer" / "StreamIt Media Server" service and has no tray/UI
//! code at all; this app is the piece that runs in the user's own desktop
//! session and is allowed to show anything, controlling the service from
//! outside it via the Service Control Manager (see `service_ctl`).
//!
//! `#![windows_subsystem = "windows"]` above suppresses the console window
//! a plain Rust binary would otherwise pop up — appropriate for something
//! that's meant to live silently in the tray. One consequence: `eprintln!`
//! below has no console to write to and is effectively a no-op fallback,
//! not a real error-reporting path. That's an acceptable trade-off for a
//! first pass at this crate's scope; a future revision could surface
//! failures via the status menu item text instead (which already updates
//! after every action) or a small log file.

mod icon;
mod paths;
mod service_ctl;

use std::time::{Duration, Instant};

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

use service_ctl::ServiceState;

/// How often the tray polls the SCM for the service's current status when
/// nothing else has woken the event loop. Menu-driven actions (start/stop/
/// restart) also trigger an immediate refresh right after they run, so
/// this only governs how quickly externally-caused state changes (e.g.
/// someone runs `sc stop StreamItServer` from a terminal) show up here.
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Wakes the win32 message loop when `tray-icon`/`muda` fire an event on
/// their own background channel — per `tray-icon`'s own docs, forwarding
/// through an `EventLoopProxy` like this (rather than only polling the
/// receivers on a timer) is what keeps clicks feeling immediate instead of
/// laggy by up to `POLL_INTERVAL`.
enum UserEvent {
    Menu(MenuEvent),
}

/// Handles to the menu items whose text/enabled state reflects the
/// service's current status. Each `MenuItem` is a cheap `Rc` handle
/// internally (see `muda`'s `MenuItem`), so cloning these into this struct
/// is fine — it's the same underlying menu entries shown in the tray.
struct StatusItems {
    status: MenuItem,
    start: MenuItem,
    stop: MenuItem,
    restart: MenuItem,
}

impl StatusItems {
    /// Re-queries the service's status via the SCM and updates the status
    /// line, per-action enabled state (e.g. disable "Start" while already
    /// running, per the task's own instruction), and tray tooltip to
    /// match.
    fn refresh(&self, tray: Option<&TrayIcon>) {
        let state = service_ctl::query_state();
        let (label, can_start, can_stop_or_restart) = match state {
            Some(ServiceState::Running) => ("Status: Running", false, true),
            Some(ServiceState::Stopped) => ("Status: Stopped", true, false),
            Some(ServiceState::StartPending) => ("Status: Starting...", false, false),
            Some(ServiceState::StopPending) => ("Status: Stopping...", false, false),
            Some(ServiceState::Paused) => ("Status: Paused", true, true),
            Some(ServiceState::PausePending) | Some(ServiceState::ContinuePending) => {
                ("Status: Changing...", false, false)
            }
            None => ("Status: unknown (not installed?)", true, false),
        };

        self.status.set_text(label);
        self.start.set_enabled(can_start);
        self.stop.set_enabled(can_stop_or_restart);
        self.restart.set_enabled(can_stop_or_restart);

        if let Some(tray) = tray {
            let _ = tray.set_tooltip(Some(format!("StreamIt Server - {label}")));
        }
    }
}

fn main() {
    let paths = paths::resolve();

    let status_item = MenuItem::with_id("status", "Status: checking...", false, None);
    let start_item = MenuItem::with_id("start", "Start Server", true, None);
    let stop_item = MenuItem::with_id("stop", "Stop Server", false, None);
    let restart_item = MenuItem::with_id("restart", "Restart Server", false, None);
    let open_web_item = MenuItem::with_id("open_web", "Open Web UI", true, None);
    let open_data_item = MenuItem::with_id("open_data", "Open Data Folder", true, None);
    let view_logs_item = MenuItem::with_id("view_logs", "View Logs", true, None);
    // Label spells out the distinction explicitly, per the task's own
    // instruction: this only closes this tray helper process, it never
    // touches the "StreamItServer" service itself.
    let exit_item = MenuItem::with_id("exit", "Exit Tray (server keeps running)", true, None);

    let status_items = StatusItems {
        status: status_item.clone(),
        start: start_item.clone(),
        stop: stop_item.clone(),
        restart: restart_item.clone(),
    };

    let tray_menu = Menu::new();
    tray_menu
        .append_items(&[
            &status_item,
            &PredefinedMenuItem::separator(),
            &start_item,
            &stop_item,
            &restart_item,
            &PredefinedMenuItem::separator(),
            &open_web_item,
            &open_data_item,
            &view_logs_item,
            &PredefinedMenuItem::separator(),
            &exit_item,
        ])
        .expect("build tray context menu");

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    }));

    let mut tray_icon: Option<TrayIcon> = None;

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::WaitUntil(Instant::now() + POLL_INTERVAL);

        match event {
            // Built on `Init` (rather than before `run`) per tray-icon's
            // own cross-platform guidance in its README — required on
            // macOS, harmless on Windows, so following it keeps this code
            // portable if this ever grows a non-Windows build target.
            Event::NewEvents(StartCause::Init) => {
                let tray = TrayIconBuilder::new()
                    .with_menu(Box::new(tray_menu.clone()))
                    .with_tooltip("StreamIt Server")
                    .with_icon(icon::placeholder_icon())
                    .build()
                    .expect("build tray icon");
                status_items.refresh(Some(&tray));
                tray_icon = Some(tray);
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                status_items.refresh(tray_icon.as_ref());
            }
            Event::UserEvent(UserEvent::Menu(menu_event)) => {
                handle_menu_event(
                    menu_event.id.0.as_str(),
                    &paths,
                    &status_items,
                    tray_icon.as_ref(),
                    control_flow,
                );
            }
            _ => {}
        }
    });
}

/// Dispatches one menu-item click. Service start/stop/restart run
/// synchronously on the event-loop thread (deliberately not spawned onto a
/// worker thread, to keep this first pass simple) — the tray briefly stops
/// responding to further clicks for the duration of the SCM call, which
/// for start/stop is normally sub-second and acceptable for a small
/// control utility like this one.
fn handle_menu_event(
    id: &str,
    paths: &paths::ResolvedPaths,
    status_items: &StatusItems,
    tray: Option<&TrayIcon>,
    control_flow: &mut ControlFlow,
) {
    match id {
        "start" => {
            if let Err(err) = service_ctl::start() {
                eprintln!("failed to start StreamItServer: {err}");
            }
            status_items.refresh(tray);
        }
        "stop" => {
            if let Err(err) = service_ctl::stop() {
                eprintln!("failed to stop StreamItServer: {err}");
            }
            status_items.refresh(tray);
        }
        "restart" => {
            if let Err(err) = service_ctl::restart() {
                eprintln!("failed to restart StreamItServer: {err}");
            }
            status_items.refresh(tray);
        }
        "open_web" => {
            let _ = open::that(&paths.web_url);
        }
        "open_data" => {
            let _ = open::that(&paths.data_dir);
        }
        "view_logs" => {
            let _ = open::that(&paths.log_target);
        }
        "exit" => {
            // Only closes this tray helper process — the "StreamItServer"
            // service (if running) is left exactly as it was, per the
            // menu label above.
            *control_flow = ControlFlow::Exit;
        }
        _ => {}
    }
}
