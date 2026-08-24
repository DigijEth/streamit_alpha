//! Client-device identification on the live request path: who is this
//! connection, is it still allowed, and keep `devices.last_seen` honest.
//!
//! # Why this is on the request path rather than a pairing endpoint
//!
//! Revocation has to be enforceable, not advisory. A device that registers
//! once at pairing time and is then trusted for the rest of its life can be
//! revoked in the admin UI and carry on streaming until it happens to pair
//! again — which is to say, never. So the identity travels on *every*
//! request as headers (`api_types::DEVICE_*_HEADER`), and this module is
//! consulted from the extractors every authenticated route already runs:
//! [`crate::auth::AuthUser`], plus [`ClientDeviceGate`] on the three
//! `/auth` endpoints that hand out tokens (those are unauthenticated, so
//! `AuthUser` never runs there, and a revoked device must not be able to
//! obtain a fresh token either).
//!
//! Headers, not a body field: the requests that matter most for cutting a
//! device off — an HLS segment fetch, a range request against
//! `/playback/sessions/{id}/direct` — have no body to put it in.
//!
//! # Devices are optional
//!
//! The browser-hosted admin UI is not a device and sends none of these
//! headers; neither does `curl`, nor any older client build. Absent headers
//! mean "no device context", which is a no-op here, never an error. Only a
//! client that *claims* a device identity is held to it.
//!
//! # Write volume
//!
//! Stamping `last_seen` on literally every request would turn a playing
//! client (heartbeats, segment fetches) into a steady stream of UPDATEs for
//! a column nobody reads at that resolution. So a write only happens when
//! something actually changed — a descriptive field, the pinned
//! fingerprint, the source address — or when the stored `last_seen` is
//! older than [`LAST_SEEN_WRITE_INTERVAL`]. The lookup itself still runs on
//! every request, because that is what the revocation check needs.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::HeaderMap;
use time::{Duration, OffsetDateTime};

use api_types::{
    DEVICE_FINGERPRINT_HEADER, DEVICE_ID_HEADER, DEVICE_NAME_HEADER, DEVICE_PLATFORM_HEADER,
    DEVICE_TYPE_HEADER,
};
use plugin_api::AppState;
use storage::entities::devices;
use storage::{DeviceRegistration, DeviceRepository};

use crate::error::ApiError;

/// How stale `devices.last_seen` is allowed to get before an otherwise
/// unchanged device is written back. A minute is far finer than the "when
/// was this last used" column it feeds ever needs, and coarse enough that a
/// playing client's heartbeat/segment traffic doesn't write per request.
const LAST_SEEN_WRITE_INTERVAL: Duration = Duration::minutes(1);

/// Upper bound on any single device header. A device name is a label for a
/// table cell, not a payload; anything longer is either a mistake or an
/// attempt to bloat the row, and truncating is friendlier than a 400 for a
/// value this cosmetic. `device_id` is capped by the same rule, which still
/// leaves room for any UUID/ULID form a client might use.
const MAX_HEADER_VALUE_LEN: usize = 200;

const UNKNOWN: &str = "unknown";

/// What a client says it is, as read off the request headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientDevice {
    pub device_id: String,
    pub display_name: String,
    pub device_type: String,
    pub platform: String,
    pub cert_fingerprint: Option<String>,
}

/// Reads one header as a trimmed, length-capped `String`. A value that
/// isn't valid ASCII/UTF-8 (`to_str` fails) or is blank reads as absent
/// rather than as an error — a malformed cosmetic header must not be able
/// to fail a playback request.
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?.trim();
    if value.is_empty() {
        return None;
    }
    // `chars().take(..)` rather than slicing by byte index: a cap landing
    // mid-codepoint would panic.
    Some(value.chars().take(MAX_HEADER_VALUE_LEN).collect())
}

/// Parses the `X-StreamIt-Device-*` headers. `None` when no device id was
/// sent — the other four are meaningless without it, since `device_id` is
/// the only one anything is keyed on.
pub fn device_from_headers(headers: &HeaderMap) -> Option<ClientDevice> {
    let device_id = header(headers, DEVICE_ID_HEADER)?;
    Some(ClientDevice {
        display_name: header(headers, DEVICE_NAME_HEADER).unwrap_or_else(|| device_id.clone()),
        device_type: header(headers, DEVICE_TYPE_HEADER).unwrap_or_else(|| UNKNOWN.to_string()),
        platform: header(headers, DEVICE_PLATFORM_HEADER).unwrap_or_else(|| UNKNOWN.to_string()),
        cert_fingerprint: header(headers, DEVICE_FINGERPRINT_HEADER),
        device_id,
    })
}

/// The address this request actually came from.
///
/// The peer address (`ConnectInfo`, wired up in `main.rs` via
/// `into_make_service_with_connect_info`) is authoritative and is preferred
/// whenever it's there. `X-Forwarded-For` is only consulted as a fallback,
/// because a client can put anything it likes in that header — trusting it
/// first would let a device choose what the admin sees in the "last seen
/// from" column, which is the one thing that column is for. The fallback
/// exists for the reverse-proxy deployment, where `ConnectInfo` is the
/// proxy and therefore useless, and for `Router::oneshot` in tests (no
/// connection at all).
pub fn client_ip(parts: &Parts) -> Option<String> {
    if let Some(ConnectInfo(addr)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() {
        return Some(addr.ip().to_string());
    }
    let forwarded = parts.headers.get("x-forwarded-for")?.to_str().ok()?;
    let first = forwarded.split(',').next()?.trim();
    (!first.is_empty()).then(|| first.chars().take(MAX_HEADER_VALUE_LEN).collect())
}

/// The message a revoked device is turned away with. Deliberately says what
/// happened and what to do about it: the alternative is a client showing a
/// bare 403 for a state only an administrator can clear.
fn revoked_message(display_name: &str) -> String {
    format!(
        "this device (\"{display_name}\") has been revoked by an administrator and can no longer \
         connect to this server; ask an administrator to restore it from Settings > Devices"
    )
}

/// The whole request-path job in one call: identify the device, refuse it if
/// it has been revoked, and register/refresh it otherwise.
///
/// `Ok(None)` means the caller sent no device headers at all (the browser
/// admin UI, `curl`, an integration test) — not an error, and nothing is
/// written. `Err(ApiError::Forbidden)` is the revocation refusal, and it is
/// returned *before* anything is written: a revoked device must not be able
/// to keep refreshing its own `last_seen`, and answering it with a
/// database write per rejected request would be free amplification.
pub async fn identify(
    state: &AppState,
    parts: &Parts,
) -> Result<Option<devices::Model>, ApiError> {
    let Some(claimed) = device_from_headers(&parts.headers) else {
        return Ok(None);
    };

    let existing = state
        .storage
        .get_device_by_device_id(&claimed.device_id)
        .await?;

    if let Some(row) = &existing {
        if row.revoked {
            tracing::warn!(
                device_id = %row.device_id,
                display_name = %row.display_name,
                "refused a request from a revoked device"
            );
            return Err(ApiError::Forbidden(revoked_message(&row.display_name)));
        }
    }

    let last_seen_ip = client_ip(parts);

    if let Some(row) = existing {
        if !needs_write(&row, &claimed, last_seen_ip.as_deref()) {
            return Ok(Some(row));
        }
    }

    // `register_device` is an upsert that never clears `revoked` (see its
    // own doc comment) — which is exactly why the revocation check above
    // can be a plain read: nothing on this path can un-revoke a row.
    let model = state
        .storage
        .register_device(DeviceRegistration {
            device_id: claimed.device_id,
            display_name: claimed.display_name,
            device_type: claimed.device_type,
            platform: claimed.platform,
            cert_fingerprint: claimed.cert_fingerprint,
            last_seen_ip,
        })
        .await?;
    Ok(Some(model))
}

/// Whether the stored row is out of date with respect to what this request
/// claims — see this module's "write volume" note.
fn needs_write(row: &devices::Model, claimed: &ClientDevice, last_seen_ip: Option<&str>) -> bool {
    if row.display_name != claimed.display_name
        || row.device_type != claimed.device_type
        || row.platform != claimed.platform
        || row.cert_fingerprint != claimed.cert_fingerprint
    {
        return true;
    }
    // Only a *known* address that differs counts: `None` here means this
    // deployment can't observe one, which is not evidence the device moved.
    if let Some(ip) = last_seen_ip {
        if row.last_seen_ip.as_deref() != Some(ip) {
            return true;
        }
    }
    OffsetDateTime::now_utc() - row.last_seen >= LAST_SEEN_WRITE_INTERVAL
}

/// Extractor form of [`identify`], for the handlers that need the check but
/// have no `AuthUser` to hang it off — the three `/auth` endpoints that
/// issue tokens. Without it a revoked device could still log in, get a
/// perfectly valid token, and only discover its fate on the next request;
/// worse, it would keep a working refresh token indefinitely.
///
/// Yields the device row when one was identified, so a handler that wants
/// to log or branch on it can, and `None` for the ordinary
/// no-device-headers caller.
pub struct ClientDeviceGate(pub Option<devices::Model>);

#[axum::async_trait]
impl FromRequestParts<AppState> for ClientDeviceGate {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(ClientDeviceGate(identify(state, parts).await?))
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Request;

    use crate::test_support::test_app_state;

    use super::*;

    fn parts_with(headers: &[(&str, &str)]) -> Parts {
        let mut builder = Request::builder().uri("/");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(()).expect("build request").into_parts().0
    }

    fn desktop_headers() -> Vec<(&'static str, &'static str)> {
        vec![
            (DEVICE_ID_HEADER, "dev-abc"),
            (DEVICE_NAME_HEADER, "Living Room PC"),
            (DEVICE_TYPE_HEADER, "desktop"),
            (DEVICE_PLATFORM_HEADER, "windows"),
            (DEVICE_FINGERPRINT_HEADER, "AB:CD:EF"),
        ]
    }

    #[test]
    fn no_device_id_means_no_device_even_when_the_other_headers_are_present() {
        let parts = parts_with(&[(DEVICE_NAME_HEADER, "Living Room PC")]);
        assert!(device_from_headers(&parts.headers).is_none());
    }

    #[test]
    fn missing_descriptive_headers_fall_back_rather_than_failing() {
        let parts = parts_with(&[(DEVICE_ID_HEADER, "dev-abc")]);
        let device = device_from_headers(&parts.headers).expect("a device id is enough");
        assert_eq!(device.display_name, "dev-abc");
        assert_eq!(device.device_type, UNKNOWN);
        assert_eq!(device.platform, UNKNOWN);
        assert!(device.cert_fingerprint.is_none());
    }

    #[test]
    fn over_long_header_values_are_truncated_not_rejected() {
        let long = "x".repeat(MAX_HEADER_VALUE_LEN * 3);
        let parts = parts_with(&[(DEVICE_ID_HEADER, "dev-abc"), (DEVICE_NAME_HEADER, &long)]);
        let device = device_from_headers(&parts.headers).expect("still a valid device");
        assert_eq!(device.display_name.chars().count(), MAX_HEADER_VALUE_LEN);
    }

    /// A first request from an unknown device registers it — this is what
    /// makes the admin Devices page populate at all.
    #[tokio::test]
    async fn a_first_request_registers_the_device() {
        let (state, _db_dir) = test_app_state().await;

        let parts = parts_with(&desktop_headers());
        let device = identify(&state, &parts)
            .await
            .expect("identify")
            .expect("headers were present");

        assert_eq!(device.device_id, "dev-abc");
        assert_eq!(device.display_name, "Living Room PC");
        assert_eq!(device.platform, "windows");
        assert!(!device.revoked);
        assert_eq!(state.storage.list_devices().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_request_without_device_headers_registers_nothing() {
        let (state, _db_dir) = test_app_state().await;

        let parts = parts_with(&[]);
        assert!(identify(&state, &parts).await.expect("identify").is_none());
        assert!(state.storage.list_devices().await.unwrap().is_empty());
    }

    /// The whole point: once revoked, the device is refused on the request
    /// path, not merely flagged in a list.
    #[tokio::test]
    async fn a_revoked_device_is_refused() {
        let (state, _db_dir) = test_app_state().await;
        let parts = parts_with(&desktop_headers());
        let device = identify(&state, &parts).await.unwrap().unwrap();
        state.storage.revoke_device(device.id).await.expect("revoke");

        let err = identify(&state, &parts)
            .await
            .expect_err("a revoked device must be refused");
        assert!(matches!(err, ApiError::Forbidden(_)));
    }

    /// A refusal must not write anything — in particular it must not
    /// refresh the revoked device's own `last_seen`.
    #[tokio::test]
    async fn refusing_a_revoked_device_does_not_touch_the_row() {
        let (state, _db_dir) = test_app_state().await;
        let parts = parts_with(&desktop_headers());
        let device = identify(&state, &parts).await.unwrap().unwrap();
        let revoked = state.storage.revoke_device(device.id).await.expect("revoke");

        let _ = identify(&state, &parts).await.expect_err("refused");

        let after = state
            .storage
            .get_device(device.id)
            .await
            .unwrap()
            .expect("row survives");
        assert_eq!(after.last_seen, revoked.last_seen);
        assert!(after.revoked, "a refused request must not un-revoke");
    }

    /// Restoring a device (the admin `PATCH`) lets it straight back in —
    /// the check is a live read, not a cached decision.
    #[tokio::test]
    async fn restoring_a_device_lets_it_connect_again() {
        let (state, _db_dir) = test_app_state().await;
        let parts = parts_with(&desktop_headers());
        let device = identify(&state, &parts).await.unwrap().unwrap();
        state.storage.revoke_device(device.id).await.expect("revoke");
        state
            .storage
            .set_device_revoked(device.id, false)
            .await
            .expect("restore");

        let after = identify(&state, &parts)
            .await
            .expect("a restored device connects again")
            .expect("device");
        assert!(!after.revoked);
    }

    /// An unchanged, recently-seen device must not produce a write per
    /// request — a playing client would otherwise hammer the row.
    #[tokio::test]
    async fn an_unchanged_recent_device_is_not_rewritten() {
        let (state, _db_dir) = test_app_state().await;
        let parts = parts_with(&desktop_headers());
        let first = identify(&state, &parts).await.unwrap().unwrap();

        let second = identify(&state, &parts).await.unwrap().unwrap();
        assert_eq!(
            first.last_seen, second.last_seen,
            "a second immediate request should reuse the stored row untouched"
        );
    }

    /// ...but a device that renamed itself, moved, or re-pinned is written
    /// back immediately rather than waiting out the interval.
    #[tokio::test]
    async fn a_changed_device_is_rewritten_immediately() {
        let (state, _db_dir) = test_app_state().await;
        let mut headers = desktop_headers();
        identify(&state, &parts_with(&headers)).await.unwrap();

        headers[1] = (DEVICE_NAME_HEADER, "Renamed PC");
        let after = identify(&state, &parts_with(&headers))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.display_name, "Renamed PC");
        assert_eq!(
            state.storage.list_devices().await.unwrap().len(),
            1,
            "a rename must update the row, not create a second one"
        );
    }

    /// `X-Forwarded-For` is a fallback for the reverse-proxy case; with no
    /// `ConnectInfo` present (as in every `oneshot` test) it is what fills
    /// the "last seen from" column.
    #[tokio::test]
    async fn forwarded_for_fills_in_the_last_seen_address() {
        let (state, _db_dir) = test_app_state().await;
        let mut headers = desktop_headers();
        headers.push(("x-forwarded-for", "192.168.1.55, 10.0.0.1"));

        let device = identify(&state, &parts_with(&headers)).await.unwrap().unwrap();
        assert_eq!(device.last_seen_ip.as_deref(), Some("192.168.1.55"));
    }
}
