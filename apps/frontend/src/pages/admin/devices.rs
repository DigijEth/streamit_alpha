//! `/admin/devices` — every client that has connected to this server, with
//! its pinned TLS certificate fingerprint and the revoke control, plus the
//! "connect a new device" panel.
//!
//! Backs onto `GET /api/v1/admin/devices`,
//! `DELETE /api/v1/admin/devices/{id}` (revoke),
//! `PATCH /api/v1/admin/devices/{id}` (restore), and
//! `GET /api/v1/admin/devices/pairing` — `client_api::ApiClient`'s
//! `list_devices` / `revoke_device` / `set_device_revoked` /
//! `device_pairing_info`.
//!
//! Two things about this page are load-bearing rather than stylistic:
//!
//! 1. **Revoked devices stay in the list.** The delete control is a
//!    *revoke*: the row survives so a reconnect from that device is
//!    recognised as the same, still-revoked device instead of being
//!    readmitted as a new one (the server refuses it on every request — see
//!    `crates/server/src/device_context.rs`). An admin therefore has to be
//!    able to see what they cut off, and to put it back.
//! 2. **Fingerprint verification is offered, never demanded.** The
//!    transport is trust-on-first-use, so a client pins the server by
//!    itself with no user step. The fingerprint on the pairing panel exists
//!    so that someone who wants certainty about the *first* connection can
//!    compare it against what their client shows. The copy says "if you
//!    want to be sure", and nothing on this page treats skipping it as an
//!    incomplete setup — because it isn't one.

use dioxus::prelude::*;
use uuid::Uuid;

use api_types::{DevicePairingInfo, DeviceSummary};

use crate::auth::use_auth;

/// `2026-08-24 14:05` — enough to answer "when was this last used" without
/// a timezone library. Rendered from the RFC 3339 value the server sent, in
/// UTC, and labelled as such in the column header rather than pretending to
/// be local time (the web build has no `std::time` to convert with anyway —
/// see `auth.rs`'s note on `wasm32`).
fn fmt_dt(dt: &time::OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute()
    )
}

/// Renders a certificate fingerprint as colon-separated uppercase byte
/// pairs — `AB:CD:EF:…` — whatever separator style it arrived in.
///
/// The server already emits that form, but a *device*'s fingerprint is
/// whatever the client reported for the identity it pinned, and normalising
/// here means the two columns on this page are always directly comparable
/// character for character. That comparability is the entire point of
/// displaying a fingerprint; a value shown in a different grouping to the
/// one on the other screen is worse than useless, because a mismatch in
/// formatting reads as a mismatch in identity.
///
/// Anything that isn't a hex digit is dropped first, so `:`/`-`/space
/// separated and bare input all normalise to the same string. A value with
/// no hex in it at all is passed through untouched rather than rendered as
/// an empty cell, so an unexpected format is visible instead of silently
/// blank.
fn fmt_fingerprint(raw: &str) -> String {
    let hex: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if hex.is_empty() {
        return raw.to_string();
    }
    hex.as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair).to_string())
        .collect::<Vec<_>>()
        .join(":")
}

#[component]
pub fn AdminDevicesPage() -> Element {
    let auth = use_auth();

    let mut devices = use_signal(Vec::<DeviceSummary>::new);
    let mut pairing = use_signal(|| None::<DevicePairingInfo>);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut reload = use_signal(|| 0u32);

    let mut confirm_revoke = use_signal(|| None::<Uuid>);
    let mut row_busy = use_signal(|| None::<Uuid>);
    let mut row_error = use_signal(|| None::<String>);

    use_effect(move || {
        let _ = *reload.read();
        let client = auth.client.read().clone();
        spawn(async move {
            loading.set(true);
            match client.list_devices().await {
                Ok(list) => {
                    devices.set(list.devices);
                    load_error.set(None);
                }
                Err(e) => load_error.set(Some(e.to_string())),
            }
            // Best-effort, and deliberately not folded into the error above:
            // the pairing panel failing (e.g. the certificate couldn't be
            // read) must not blank out the device list, which is the part
            // of this page an admin came for.
            match client.device_pairing_info().await {
                Ok(info) => pairing.set(Some(info)),
                Err(_) => pairing.set(None),
            }
            loading.set(false);
        });
    });

    let device_rows = devices.read().clone();
    let has_devices = !device_rows.is_empty();

    rsx! {
        div { class: "page page-admin-devices",
            h1 { "Devices" }
            p { class: "devices-intro",
                "Every client that has connected to this server with the StreamIt app. \
                 The browser you are reading this in is not a device and is not listed."
            }

            ConnectNewDevice { pairing: pairing.read().clone() }

            section { class: "admin-card",
                h2 { "Connected devices" }

                if let Some(err) = load_error.read().as_ref() {
                    div { class: "banner banner-error", "Failed to load devices: {err}" }
                }
                if let Some(err) = row_error.read().as_ref() {
                    div { class: "banner banner-error", "{err}" }
                }

                if *loading.read() && !has_devices {
                    p { class: "loading", "Loading..." }
                } else if !has_devices {
                    p { class: "devices-empty",
                        "No devices yet. A device appears here the first time it connects with \
                         the StreamIt app — there is nothing to approve."
                    }
                } else {
                    div { class: "devices-table-scroll",
                        table { class: "admin-table devices-table",
                            thead {
                                tr {
                                    th { "Device" }
                                    th { "Type" }
                                    th { "First seen (UTC)" }
                                    th { "Last seen (UTC)" }
                                    th { "Last address" }
                                    th { "Pinned certificate" }
                                    th { "Actions" }
                                }
                            }
                            tbody {
                                for device in device_rows.iter().cloned() {
                                    tr {
                                        key: "{device.id}",
                                        class: if device.revoked { "devices-row-revoked" } else { "" },
                                        td {
                                            div { class: "devices-name", "{device.display_name}" }
                                            div { class: "devices-id", title: "Device identifier reported by the client",
                                                "{device.device_id}"
                                            }
                                            if device.revoked {
                                                span { class: "badge devices-badge-revoked", "Revoked" }
                                            }
                                        }
                                        td {
                                            div { "{device.device_type}" }
                                            div { class: "devices-platform", "{device.platform}" }
                                        }
                                        td { class: "devices-when", "{fmt_dt(&device.first_seen)}" }
                                        td { class: "devices-when", "{fmt_dt(&device.last_seen)}" }
                                        td {
                                            match device.last_seen_ip.as_deref() {
                                                Some(ip) => rsx! { span { class: "devices-ip", "{ip}" } },
                                                None => rsx! { span { class: "hint", "unknown" } },
                                            }
                                        }
                                        td {
                                            match device.cert_fingerprint.as_deref() {
                                                Some(fp) => rsx! {
                                                    code { class: "devices-fingerprint", "{fmt_fingerprint(fp)}" }
                                                },
                                                None => rsx! {
                                                    span {
                                                        class: "hint",
                                                        title: "This device has not reported a pinned server certificate. Expected while the server is running without TLS.",
                                                        "not pinned"
                                                    }
                                                },
                                            }
                                        }
                                        td { class: "devices-actions",
                                            if device.revoked {
                                                button {
                                                    r#type: "button",
                                                    disabled: row_busy.read().as_ref() == Some(&device.id),
                                                    onclick: move |_| {
                                                        let id = device.id;
                                                        let client = auth.client.read().clone();
                                                        row_busy.set(Some(id));
                                                        row_error.set(None);
                                                        spawn(async move {
                                                            match client.set_device_revoked(id, false).await {
                                                                Ok(_) => { let next = *reload.read() + 1; reload.set(next); }
                                                                Err(e) => row_error.set(Some(e.to_string())),
                                                            }
                                                            row_busy.set(None);
                                                        });
                                                    },
                                                    "Restore access"
                                                }
                                            } else if confirm_revoke.read().as_ref() == Some(&device.id) {
                                                span { class: "devices-confirm",
                                                    "Revoke \"{device.display_name}\"? It is signed out immediately and refused until you restore it."
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "danger",
                                                    disabled: row_busy.read().as_ref() == Some(&device.id),
                                                    onclick: move |_| {
                                                        let id = device.id;
                                                        let client = auth.client.read().clone();
                                                        row_busy.set(Some(id));
                                                        row_error.set(None);
                                                        spawn(async move {
                                                            match client.revoke_device(id).await {
                                                                Ok(_) => {
                                                                    confirm_revoke.set(None);
                                                                    let next = *reload.read() + 1;
                                                                    reload.set(next);
                                                                }
                                                                Err(e) => row_error.set(Some(e.to_string())),
                                                            }
                                                            row_busy.set(None);
                                                        });
                                                    },
                                                    "Confirm revoke"
                                                }
                                                button {
                                                    r#type: "button",
                                                    onclick: move |_| confirm_revoke.set(None),
                                                    "Cancel"
                                                }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    onclick: move |_| confirm_revoke.set(Some(device.id)),
                                                    "Revoke"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The "connect a new device" panel: what to type into a client, and — for
/// anyone who wants it — this server's certificate fingerprint to compare
/// against what that client shows on first pair.
///
/// Split into its own component purely so the page body above stays
/// readable; it holds no state of its own.
#[component]
fn ConnectNewDevice(pairing: Option<DevicePairingInfo>) -> Element {
    let Some(info) = pairing else {
        return rsx! {
            section { class: "admin-card devices-pairing",
                h2 { "Connect a new device" }
                p { class: "hint",
                    "Connection details are unavailable right now. Reload the page to try again."
                }
            }
        };
    };

    rsx! {
        section { class: "admin-card devices-pairing",
            h2 { "Connect a new device" }
            p {
                "Install the StreamIt app on the new device and pick this server. \
                 There is nothing to approve here — a device shows up in the list below \
                 the first time it connects."
            }

            dl { class: "devices-pairing-facts",
                dt { "Server name" }
                dd { "{info.server_name}" }

                dt { "Address" }
                dd {
                    if info.base_urls.is_empty() {
                        span { class: "hint", "No reachable address could be determined." }
                    } else {
                        for url in info.base_urls.iter() {
                            code { class: "devices-address", "{url}" }
                        }
                        div { class: "hint",
                            "Only needed if the device can't find the server by itself. \
                             The app looks for servers on the local network automatically \
                             ({info.discovery_service_type})."
                        }
                    }
                }

                dt { "Port" }
                dd { code { class: "devices-address", "{info.port}" } }
            }

            div { class: "devices-verify",
                h3 { "Optional: check the fingerprint" }
                match info.server_fingerprint.as_deref() {
                    Some(fingerprint) => rsx! {
                        p {
                            "Your device remembers this server's identity the first time it \
                             connects, and refuses to connect if it ever changes — you don't \
                             have to do anything for that. If you want to be certain about \
                             that very first connection, compare the code below with the one \
                             the app shows while pairing. "
                            strong { "They should match exactly." }
                        }
                        code { class: "devices-fingerprint devices-fingerprint-server",
                            "{fmt_fingerprint(fingerprint)}"
                        }
                        if !info.tls_enabled {
                            p { class: "hint",
                                "This server is currently running without encryption on the local \
                                 network, so nothing is being checked against this code yet. It is \
                                 the identity the server will present once remote access is turned on."
                            }
                        }
                    },
                    None => rsx! {
                        p { class: "hint",
                            "This server's certificate fingerprint could not be read. \
                             Devices can still connect and pair normally."
                        }
                    },
                }
            }
        }
    }
}
