//! Client-side control of the "StreamItServer" Windows service via the
//! Service Control Manager (SCM), using the `windows-service` crate's
//! `service_manager`/`service` client API rather than shelling out to
//! `sc.exe`.
//!
//! Why the SCM API over `sc.exe`: `sc query`'s human-readable output is
//! locale-dependent text (the "STATE" line's wording changes with the OS
//! display language), so parsing it reliably means either fragile string
//! matching or reaching for `sc.exe`'s clunkier machine-parseable flags
//! anyway. The `windows-service` crate instead calls `OpenSCManagerW` /
//! `OpenServiceW` / `QueryServiceStatus` / `StartServiceW` /
//! `ControlService` directly and hands back a typed [`ServiceState`] and
//! structured `windows_service::Error`s, with no subprocess spawn (and no
//! console-window flash) per status check — and it's the exact same crate
//! `crates/server` itself already depends on server-side to register as a
//! service in the first place, so there's no second SCM-access pattern to
//! keep in sync.

use std::ffi::OsStr;
use std::time::{Duration, Instant};

use windows_service::service::{Service, ServiceAccess};
pub use windows_service::service::ServiceState;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

/// Must match the service name `crates/server` registers with the SCM —
/// see the task background: service name "StreamItServer" / display name
/// "StreamIt Media Server".
pub const SERVICE_NAME: &str = "StreamItServer";

fn open_service(access: ServiceAccess) -> windows_service::Result<Service> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    manager.open_service(SERVICE_NAME, access)
}

/// Current state of the service, or `None` if it can't be determined
/// (service not installed yet, SCM connect denied, ...). Callers treat
/// `None` as "unknown" rather than assuming "stopped", so the tray menu
/// never claims a definite state it didn't actually observe.
pub fn query_state() -> Option<ServiceState> {
    open_service(ServiceAccess::QUERY_STATUS)
        .ok()?
        .query_status()
        .ok()
        .map(|status| status.current_state)
}

pub fn start() -> windows_service::Result<()> {
    open_service(ServiceAccess::START)?.start(&[] as &[&OsStr])
}

pub fn stop() -> windows_service::Result<()> {
    open_service(ServiceAccess::STOP)?.stop().map(|_| ())
}

/// Stops then starts the service, polling for `Stopped` (up to ~15s)
/// before issuing the start — an immediate start-right-after-stop can race
/// the SCM and fail with "service is already in the process of being
/// stopped" otherwise.
pub fn restart() -> windows_service::Result<()> {
    stop()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if !matches!(query_state(), Some(ServiceState::StopPending)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    start()
}
