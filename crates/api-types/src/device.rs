//! Connected-device DTOs — the admin "Devices" page
//! (`GET /admin/devices`, `DELETE /admin/devices/{id}`) and the client-side
//! registration/pairing call that creates the rows it lists.
//!
//! A device is a property of the server, not of an account: the same client
//! install can be used by several profiles, so there is no `user_id` here
//! and revoking one cuts off all of them at once.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// One row of the connected-devices list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSummary {
    /// Server-side handle. This — not `device_id` — is what admin routes
    /// take, so no route ever depends on a client-chosen string.
    pub id: Uuid,
    /// The client-generated identifier the device presents on every
    /// connection, stable for the life of that install.
    pub device_id: String,
    pub display_name: String,
    /// Free-form device class, e.g. `"desktop"`, `"tv"`, `"phone"`.
    pub device_type: String,
    /// OS/platform string, e.g. `"windows"`, `"linux"`, `"android"`.
    pub platform: String,
    /// Hex-encoded fingerprint of the device's pinned TLS certificate,
    /// `None` if it has not pinned one. Shown verbatim in the pairing UI so
    /// a user can compare it against what the client displays.
    pub cert_fingerprint: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub first_seen: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen: OffsetDateTime,
    pub last_seen_ip: Option<String>,
    pub revoked: bool,
}

/// `GET /admin/devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceListResponse {
    pub devices: Vec<DeviceSummary>,
}

/// Device registration / re-announcement, sent by the client itself (not an
/// admin) when it first connects to a server and on every subsequent
/// reconnect.
///
/// Re-registering an existing `device_id` refreshes the descriptive fields
/// and `last_seen` but never clears `revoked` — otherwise revoking a device
/// would be undone by that device simply reconnecting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterDeviceRequest {
    pub device_id: String,
    pub display_name: String,
    pub device_type: String,
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_fingerprint: Option<String>,
}

/// Response to a registration — the device as the server now holds it.
/// Callers must check `device.revoked`: registration succeeding does not
/// mean the device is allowed to stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterDeviceResponse {
    pub device: DeviceSummary,
}

/// `DELETE /admin/devices/{id}` — a revoke, not a delete: the row survives
/// so the admin list still shows it and so a reconnect is recognised as the
/// same (still-revoked) device instead of being readmitted as a new one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeDeviceResponse {
    pub device: DeviceSummary,
}

/// `PATCH /admin/devices/{id}` — the un-revoke path, and the only way a
/// revoked device is ever readmitted.
///
/// Revocation is deliberately one-way from the *device's* side (a reconnect
/// never clears the flag — see [`RegisterDeviceRequest`]), so restoring one
/// has to be an explicit admin action. Sparse for the same reason every
/// other `PATCH` in this crate is: a future second field must not be
/// clobbered by a caller that only meant to touch `revoked`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateDeviceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked: Option<bool>,
}

/// Response to [`UpdateDeviceRequest`] — the device as it now stands, so a
/// caller can re-render the row without a refetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceResponse {
    pub device: DeviceSummary,
}

/// Everything a *new* client needs to reach this server, plus the server's
/// own certificate fingerprint so the person setting that client up can
/// compare it against what the client shows on first pair.
///
/// That comparison is **optional by design**. The transport layer is
/// trust-on-first-use (`crates/streamit-secure-transport`): a client pins
/// whatever identity it sees on the first connection and refuses anything
/// different afterwards, with no user step required. Showing the
/// fingerprint here only lets someone who wants certainty get it — it is
/// never a gate, and a client that skips it is no less functional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePairingInfo {
    /// The name this server advertises (`server.name`), i.e. the label a
    /// client shows in its server picker.
    pub server_name: String,
    /// `"http"` or `"https"` — what the server is actually bound as right
    /// now, not what is configured. See [`Self::tls_enabled`].
    pub scheme: String,
    pub port: u16,
    /// Full base URLs a client can be pointed at, best guess first (the
    /// host's LAN address, then loopback). A client that finds the server
    /// over mDNS never needs these; they exist for the manual-entry path.
    pub base_urls: Vec<String>,
    /// Whether this server is currently serving TLS. When `false` the
    /// server is in LAN-only plain-HTTP mode and
    /// [`Self::server_fingerprint`] describes the identity it *would*
    /// present once TLS is turned on — still worth showing, but nothing is
    /// being pinned yet.
    pub tls_enabled: bool,
    /// SHA-256 of the server's certificate, colon-separated uppercase hex —
    /// the same rendering `openssl`, browsers, and the StreamIt client all
    /// use, so two screens can be compared character for character. `None`
    /// when the certificate could not be read or generated at all.
    pub server_fingerprint: Option<String>,
    /// DNS-SD service type this server advertises itself under, so the
    /// pairing screen can say what a client is looking for when it
    /// auto-discovers instead of being typed an address.
    pub discovery_service_type: String,
}

/// The client-generated device identifier, presented on every request.
/// Together with the four headers below this is exactly a
/// [`RegisterDeviceRequest`] in header form — see that type's doc comment.
///
/// Headers rather than a body field or a one-off registration call: the
/// server has to be able to recognise (and refuse) a revoked device on
/// *every* request, including the ones that carry no body at all
/// (`GET /items`, an HLS segment fetch), and a separate registration
/// endpoint would only be consulted at pairing time — exactly when a
/// revoked device would simply skip it. Lowercase because HTTP/2 requires
/// lowercase header names on the wire and `HeaderName::from_static`
/// rejects anything else.
pub const DEVICE_ID_HEADER: &str = "x-streamit-device-id";
/// Human-readable device name, e.g. `"Living Room PC"`.
pub const DEVICE_NAME_HEADER: &str = "x-streamit-device-name";
/// Device class, e.g. `"desktop"`, `"tv"`, `"phone"`.
pub const DEVICE_TYPE_HEADER: &str = "x-streamit-device-type";
/// OS/platform string, e.g. `"windows"`, `"linux"`, `"android"`.
pub const DEVICE_PLATFORM_HEADER: &str = "x-streamit-device-platform";
/// The fingerprint of the server certificate this client has pinned, as it
/// sees it. Reported by the client rather than derived server-side on
/// purpose: it is what makes "this device pinned an identity that is no
/// longer mine" visible in the admin list at all.
pub const DEVICE_FINGERPRINT_HEADER: &str = "x-streamit-device-fingerprint";

/// Every device header, for callers that need to enumerate them (a CORS
/// allow-list, a proxy configuration) rather than name one.
pub const DEVICE_HEADERS: [&str; 5] = [
    DEVICE_ID_HEADER,
    DEVICE_NAME_HEADER,
    DEVICE_TYPE_HEADER,
    DEVICE_PLATFORM_HEADER,
    DEVICE_FINGERPRINT_HEADER,
];
