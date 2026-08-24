//! This install's stable device identity — the thing the server's
//! `devices` table lists and an administrator revokes.
//!
//! Attached to every request by `client_api::ApiClient::with_device` (see
//! `auth::use_provide_auth_context`, the one place it's wired), which is
//! also what makes revocation enforceable: a server that only heard from a
//! device at pairing time could flag it as revoked and never get another
//! chance to act on that.
//!
//! # Desktop only
//!
//! The web build returns `None` and sends no device headers at all. A
//! browser tab is not an install: it has no stable identity to report, it
//! comes and goes, and listing every browser that ever opened the admin UI
//! as a "connected device" would bury the actual clients in noise — which
//! would in turn make the revoke control useless. [`for_server`] is
//! therefore defined on both targets with the same signature (so callers
//! need no `#[cfg]`) but is a constant `None` on `wasm32`.
//!
//! # Why a generated id rather than a machine identifier
//!
//! A MAC address / Windows machine GUID / hostname hash would identify the
//! *machine*, and this needs to identify the *install*: two clients on one
//! machine (a test build alongside a real one) must be separately
//! revocable, and reinstalling should not silently inherit the trust — or
//! the revocation — of what came before. A random UUID persisted next to
//! the server choice gives exactly that, and leaks nothing about the host.

use api_types::RegisterDeviceRequest;

/// This install's device identity as it should be presented to the server
/// at `base_url`, creating and persisting the identity on first call.
///
/// `None` on a target with no durable identity to report (the browser
/// build), or when the per-user config directory couldn't be resolved or
/// written. That failure is deliberately silent and non-fatal: the app
/// works fine without a device identity — it just doesn't appear in the
/// admin Devices list, and refusing to start over it would trade a
/// management feature for the whole client.
///
/// The certificate half is per-server, which is why this takes the base
/// URL: it reports which certificate this install has *pinned* for that
/// server, read from the local pin store (`crate::trust`) and never from
/// the live connection. The question the admin page's "Pinned certificate"
/// column answers is "what does this device believe the server's identity
/// to be" — a server deriving that from its own certificate would only ever
/// be agreeing with itself, and a device still pinned to a rotated (or
/// forged) identity would be invisible.
pub fn for_server(base_url: &str) -> Option<RegisterDeviceRequest> {
    backend::for_server(base_url)
}

#[cfg(not(target_arch = "wasm32"))]
mod backend {
    use std::fs;
    use std::path::PathBuf;

    use api_types::RegisterDeviceRequest;
    use serde::{Deserialize, Serialize};

    /// Only the fields that are genuinely *persistent* are stored. The
    /// display name and platform are re-derived on every launch instead:
    /// renaming the machine, or moving the config between OSes, should be
    /// reflected in the admin list rather than frozen at whatever was true
    /// the first time the app ran.
    #[derive(Serialize, Deserialize)]
    struct StoredDeviceIdentity {
        device_id: String,
    }

    /// `%APPDATA%\StreamIt\device.json` (Windows) and the `dirs`
    /// equivalents elsewhere — the same directory `server_config` writes
    /// the chosen server to, since both are per-install state with the same
    /// lifetime.
    fn identity_path() -> Option<PathBuf> {
        let mut dir = dirs::config_dir()?;
        dir.push("StreamIt");
        Some(dir.join("device.json"))
    }

    pub fn load_or_create() -> Option<RegisterDeviceRequest> {
        let path = identity_path()?;

        let device_id = match fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<StoredDeviceIdentity>(&text).ok())
            .map(|stored| stored.device_id)
            .filter(|id| !id.trim().is_empty())
        {
            Some(existing) => existing,
            None => {
                // A corrupt or truncated file is replaced rather than
                // treated as fatal: the cost of a fresh id is one extra row
                // in the admin list, and refusing to run over it would be
                // absurd for a file this cosmetic.
                let generated = uuid::Uuid::new_v4().to_string();
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).ok()?;
                }
                let text = serde_json::to_string_pretty(&StoredDeviceIdentity {
                    device_id: generated.clone(),
                })
                .ok()?;
                // If this write fails the id would be different on the next
                // launch, which would litter the admin list with a new row
                // per launch — worse than not appearing at all.
                fs::write(&path, text).ok()?;
                generated
            }
        };

        Some(RegisterDeviceRequest {
            display_name: host_label().unwrap_or_else(|| "StreamIt Client".to_string()),
            device_type: "desktop".to_string(),
            // `std::env::consts::OS` — "windows", "linux", "macos" — is
            // exactly the vocabulary `api_types::DeviceSummary::platform`
            // documents, and needs no dependency to obtain.
            platform: std::env::consts::OS.to_string(),
            // Per-server, so it can't be filled in here — see
            // `super::for_server`, which is what every caller actually
            // uses. `None` is also the honest answer whenever the server is
            // plain HTTP (its default `local` mode): nothing has been
            // pinned, and the admin list says "not pinned" for exactly that.
            cert_fingerprint: None,
            device_id,
        })
    }

    pub fn for_server(base_url: &str) -> Option<RegisterDeviceRequest> {
        let mut device = load_or_create()?;
        device.cert_fingerprint = crate::trust::pinned_fingerprint(base_url)
            .map(|fingerprint| fingerprint.to_string());
        Some(device)
    }

    /// A human-recognisable name for this machine, so the admin list reads
    /// "Living Room PC" rather than a UUID.
    ///
    /// Read from the environment rather than through a `hostname` crate:
    /// this is a cosmetic label with a perfectly good fallback, and it is
    /// not worth a dependency (or a `libc`/`GetComputerNameW` FFI call) to
    /// get it. `COMPUTERNAME` is set by Windows itself for every process;
    /// `HOSTNAME` is the common Unix shell equivalent, with
    /// `/etc/hostname` as the backstop for a non-shell launch.
    fn host_label() -> Option<String> {
        for var in ["COMPUTERNAME", "HOSTNAME"] {
            if let Ok(value) = std::env::var(var) {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        let from_file = fs::read_to_string("/etc/hostname").ok()?;
        let trimmed = from_file.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}

#[cfg(target_arch = "wasm32")]
mod backend {
    use api_types::RegisterDeviceRequest;

    /// See this module's "desktop only" note — the web admin UI is not a
    /// device and deliberately reports none. There is no pin store in a
    /// browser tab either; TLS there is the browser's business, not the
    /// app's, so the `base_url` this takes for signature parity with the
    /// desktop backend is genuinely unused.
    pub fn for_server(_base_url: &str) -> Option<RegisterDeviceRequest> {
        None
    }
}
