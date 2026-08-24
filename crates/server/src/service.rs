//! Windows Service Control Manager (SCM) integration, via the
//! `windows-service` crate. Only compiled on Windows (`main.rs` declares
//! this module behind `#[cfg(windows)]`); every other platform never sees
//! this file at all and `main()` always takes the plain console path.
//!
//! # The two constants below
//!
//! [`SERVICE_NAME`] and [`SERVICE_DISPLAY_NAME`] are a fixed external
//! contract, not an implementation detail free to rename: a separate
//! tray-icon app (built in parallel, elsewhere) talks to this same Windows
//! Service by name — to start/stop/query it, and to register it via
//! `windows-service`'s `service_manager` APIs in the first place — so it
//! must use the byte-for-byte identical strings. **Do not change either
//! value without updating that app too.**
//!
//! # How "am I running as a service?" detection works
//!
//! [`try_run_as_service`] is the standard pattern shown in
//! `windows-service`'s own README/crate docs for every example that
//! implements a real service: call `service_dispatcher::start`, which
//! wraps the Win32 `StartServiceCtrlDispatcherW` call, and let *that*
//! determine which situation this process is in:
//!
//! - Launched by the SCM (a real service start): `StartServiceCtrlDispatcherW`
//!   never returns until the service has fully stopped — it calls our
//!   registered `service_main` entry point (here, [`service_main_entry`])
//!   on a background thread first, and only returns to `main()` after that
//!   entry point returns. So by the time `try_run_as_service` returns
//!   `Ok(true)`, the entire service lifecycle (init, run, control-event
//!   handling, shutdown) already happened.
//! - Launched any other way (double-click, terminal, `cargo run`, a `dx`
//!   dev session, ...): the SCM connection this call attempts immediately
//!   fails with `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT` (Win32 code
//!   1063) — no background thread is ever spawned, and
//!   `windows-service`'s own doc comment on `service_dispatcher::start` is
//!   explicit about this: "On failure: immediately returns an error, no
//!   threads are spawned." That's the "short check" the caller relies on
//!   to fall back to a normal console run in well under a millisecond.
//!
//! This module treats *any* error from that call (not just the specific
//! 1063 case) as "not running as a service" — an unrelated, unanticipated
//! OS-level failure here should never be able to block a normal console
//! launch from starting.

use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
    ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

/// The Windows Service's registered name (what `sc.exe`, `Get-Service
/// -Name`, and the SCM's own service database key on) — **must exactly
/// match** the name the installer registers this binary under and the name
/// the companion tray-icon app uses to control it. See this module's doc
/// comment.
pub const SERVICE_NAME: &str = "StreamItServer";

/// The Windows Service's human-readable display name, as shown in
/// `services.msc` and `Get-Service`'s `DisplayName` column. Purely
/// cosmetic to the SCM (lookups use [`SERVICE_NAME`], not this), but kept
/// as an exported constant for the same reason: the installer and the
/// tray-icon app both need this exact string too, for a consistent
/// user-facing identity across all three.
///
/// Nothing in this binary itself registers the service (that's the
/// installer's job, via `windows-service`'s `service_manager` APIs, or an
/// equivalent `sc create` invocation using this exact string as its
/// `DisplayName=`) — so this constant currently has no in-crate reader.
/// `#[allow(dead_code)]` rather than deleting it: it's the canonical,
/// single source of truth the installer/tray-app pull this string from,
/// not dead weight.
#[allow(dead_code)]
pub const SERVICE_DISPLAY_NAME: &str = "StreamIt Media Server";

/// This binary runs entirely in its own process (as opposed to
/// `SHARE_PROCESS`, where multiple services live inside one `svchost.exe`
/// -style host) — the only sensible choice for a service with no other
/// services designed to share a process with it.
const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

// Generates the low-level `extern "system"` FFI entry point
// (`ffi_service_main`) the SCM actually calls, which parses the raw
// `argc`/`argv` it's given into a `Vec<OsString>` and forwards to
// `service_main_entry` below. See `windows_service::define_windows_service!`'s
// own doc comment for exactly what this expands to.
define_windows_service!(ffi_service_main, service_main_entry);

/// Attempts to hand this process off to the Windows Service Control
/// Manager. Must be called as close to the top of `main()` as possible —
/// see this module's doc comment for why, and exactly what each return
/// value means.
///
/// Returns `Ok(true)` once this process has run the *entire* service
/// lifecycle to completion as an SCM-launched service; the caller should
/// exit immediately afterward rather than falling through to a console
/// startup. Returns `Ok(false)` if this process was not launched by the
/// SCM (or any other dispatch error occurred) — the caller should proceed
/// with normal console startup exactly as if this function didn't exist.
pub fn try_run_as_service() -> anyhow::Result<bool> {
    match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        Ok(()) => Ok(true),
        Err(_not_started_by_the_scm_or_other_dispatch_error) => Ok(false),
    }
}

/// The high-level service entry point the SCM calls (via
/// `ffi_service_main`) on a background thread once `try_run_as_service`'s
/// `service_dispatcher::start` call succeeds. This function's signature is
/// fixed by `define_windows_service!` — it can't return a `Result` (there's
/// no caller left across the FFI boundary to propagate one to), so any
/// error from [`run_service`] is only ever logged, never surfaced further.
/// A non-panicking return here still leaves the process's exit code up to
/// whatever `run_service` last reported to the SCM via
/// `ServiceStatusHandle::set_service_status` — see `run_service` itself.
fn service_main_entry(_arguments: Vec<OsString>) {
    if let Err(err) = run_service() {
        // A real Windows Service has no console/stderr attached, so this
        // can only ever reach wherever the `tracing` subscriber's writer
        // points (stdout, by default in `main.rs`'s `run` — effectively
        // nowhere for a service, since stdout isn't captured anywhere
        // without extra configuration). Logging destination for a running
        // service is a follow-up for the installer stage, not addressed
        // here; this call is still the correct thing to do; it's simply
        // best-effort until that lands.
        tracing::error!(error = %err, "StreamItServer service worker exited with an error");
    }
}

/// Registers this process's SCM control handler, reports `Running`, runs
/// the real server (`main::run`, the same async fn a console launch calls)
/// to completion, and reports `Stopped` (with an appropriate exit code)
/// once it returns. Everything between the two `set_service_status` calls
/// — the entire server lifetime — happens on a tokio runtime built fresh
/// here, on the SCM's worker thread; nothing on this path shares a runtime
/// with a console launch (there never is one, since only one of
/// `run_service`/`run_console` ever executes per process).
fn run_service() -> anyhow::Result<()> {
    // Notified by the control handler below on `Stop`/`Shutdown`, and
    // awaited inside `main::run`'s `shutdown_signal` exactly like a
    // console run's Ctrl+C/SIGTERM — see `main.rs`'s `run` and
    // `shutdown_signal` doc comments.
    let shutdown_notify = Arc::new(Notify::new());
    let shutdown_notify_for_handler = Arc::clone(&shutdown_notify);

    // Every windows service must accept `Interrogate` even as a no-op (see
    // `windows-service`'s own doc comment on this point) — the SCM uses it
    // to check the service is still alive/responsive.
    let event_handler = move |control_event| -> ServiceControlHandlerResult {
        match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                shutdown_notify_for_handler.notify_one();
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };
    let status_handle = service_control_handler::register(SERVICE_NAME, event_handler)?;

    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    // A fresh multi-thread tokio runtime, built here rather than reusing
    // `#[tokio::main]` (which `main()` can no longer use — see its doc
    // comment) — the exact same runtime flavor `run_console` builds for a
    // console launch, so `crate::run`'s behavior (spawned background
    // tasks, `axum::serve`, ...) is identical either way.
    let rt = crate::build_tokio_runtime("service worker thread")?;
    // `None`: a real SCM-dispatched service never has a browser-open to
    // signal for — see `run`'s doc comment on its `ready` parameter.
    let run_result = rt.block_on(crate::run(shutdown_notify, None));

    let (final_state, exit_code) = match &run_result {
        Ok(()) => (ServiceState::Stopped, ServiceExitCode::NO_ERROR),
        Err(err) => {
            tracing::error!(error = %err, "StreamItServer: run() returned an error; reporting service as stopped");
            (ServiceState::Stopped, ServiceExitCode::ServiceSpecific(1))
        }
    };

    // Always report `Stopped` back to the SCM, even on the error path —
    // otherwise the SCM (and `services.msc`/`Get-Service`) would keep
    // showing this service as "Running" forever after the process has
    // actually exited, which would in turn block a clean restart.
    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: final_state,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code,
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    run_result
}
