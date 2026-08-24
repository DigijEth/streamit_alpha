//! LAN auto-discovery of StreamIt servers via mDNS/DNS-SD
//! (`_streamit._tcp.local.`), for `pages::connect`'s first-launch screen.
//!
//! **Desktop-only, deliberately — not a "worse" fallback on web, no
//! implementation at all:** raw mDNS needs a real OS UDP-multicast socket,
//! which a browser sandbox has no API for (unlike, say, the HLS player's
//! `web_sys`/`wasm-bindgen` bridge into real browser features — there's
//! simply nothing to bridge into here). So this module's real
//! implementation only compiles for `target_arch != "wasm32"` and uses
//! `mdns-sd` (a real native process browsing real network traffic, exactly
//! what a desktop app is and a browser tab isn't). `pages::connect` only
//! calls [`browse`] behind the same `#[cfg(not(target_arch = "wasm32"))]`
//! and always renders the manual "enter server address" field regardless
//! of target — that field is how the web build reaches a server at all.
//!
//! **TXT record contract, flagged clearly (no advertiser exists yet):**
//! nothing in this workspace advertises `_streamit._tcp.local.` yet — a
//! server-side mDNS *responder* is a separate piece of work, out of scope
//! for this frontend-only task. This module documents, and browses for,
//! the contract a future responder should publish: TXT keys `name` (a
//! human-readable display name for the picker) and `address` (the base
//! URL to hand straight to `client_api::ApiClient::set_base_url`, e.g.
//! `"http://192.168.1.42:8080"`). If either is missing from a resolved
//! record, this falls back to the service instance name / a
//! `http://<resolved-ipv4>:<port>` guess built from the record itself, so
//! discovery still surfaces *something* pickable rather than silently
//! dropping a server that didn't publish the ideal TXT shape.

/// One server found on the LAN, ready to show in `pages::connect`'s picker.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DiscoveredServer {
    pub name: String,
    pub address: String,
}

/// The DNS-SD service type StreamIt servers are expected to advertise.
/// Only referenced by the native `browse` implementation below — see this
/// module's doc comment for why nothing on `wasm32` ever calls into it.
#[cfg(not(target_arch = "wasm32"))]
pub const SERVICE_TYPE: &str = "_streamit._tcp.local.";

#[cfg(not(target_arch = "wasm32"))]
pub use native::browse;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use mdns_sd::{ServiceDaemon, ServiceEvent};

    use super::{DiscoveredServer, SERVICE_TYPE};

    /// Starts an mDNS browse for [`SERVICE_TYPE`] and calls `on_found` once
    /// per resolved server. Runs until the underlying event channel closes
    /// (i.e. effectively forever, since the daemon keeps listening) — the
    /// caller (`pages::connect`) is expected to run this inside a `spawn`ed
    /// task tied to the connect screen's own lifetime, and just let the
    /// task (and the `ServiceDaemon` it owns) drop when the screen unmounts
    /// or a server gets picked, rather than waiting for this to return.
    pub async fn browse(mut on_found: impl FnMut(DiscoveredServer)) -> Result<(), String> {
        let daemon = ServiceDaemon::new().map_err(|err| err.to_string())?;
        let receiver = daemon.browse(SERVICE_TYPE).map_err(|err| err.to_string())?;

        while let Ok(event) = receiver.recv_async().await {
            if let ServiceEvent::ServiceResolved(info) = event {
                let name = info
                    .get_property_val_str("name")
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        info.get_fullname()
                            .trim_end_matches(SERVICE_TYPE)
                            .trim_end_matches('.')
                            .to_string()
                    });
                let address = info
                    .get_property_val_str("address")
                    .map(str::to_string)
                    .or_else(|| {
                        info.get_addresses_v4()
                            .into_iter()
                            .next()
                            .map(|ip| format!("http://{ip}:{}", info.get_port()))
                    });
                if let Some(address) = address {
                    on_found(DiscoveredServer { name, address });
                }
            }
        }

        // Reached only once the channel closes (daemon shut down some other
        // way) — tidy up rather than leak the background mDNS threads.
        let _ = daemon.shutdown();
        Ok(())
    }
}
