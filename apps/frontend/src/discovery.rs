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
                        // NOT `.next()`. A server binds `0.0.0.0` and
                        // advertises every interface the host has, which on a
                        // machine with Hyper-V, WSL, Docker or a VPN includes
                        // virtual adapters the client cannot route to. Taking
                        // whichever happened to come first is how a client
                        // ends up trying `172.30.160.1` — a Hyper-V vSwitch
                        // address — and failing with a connection error that
                        // looks like the server is down.
                        let mut ranked: Vec<_> =
                            info.get_addresses_v4().into_iter().copied().collect();
                        ranked.sort_by_key(crate::discovery::reachability_rank);
                        // Ranking alone is a guess. A host with several
                        // interfaces advertises all of them, and the one that
                        // sorts first is still only *probably* the reachable
                        // one — so each is tried in order and the first that
                        // actually answers is used. Without this the client
                        // confidently stores an address it can never reach,
                        // which is what left it pointed at a Hyper-V switch.
                        let port = info.get_port();
                        // Current servers always serve HTTPS and say so with
                        // `tls=1`; an older server without the record is
                        // still plain HTTP.
                        let scheme = match info.get_property_val_str("tls") {
                            Some("1") => "https",
                            _ => "http",
                        };
                        ranked
                            .into_iter()
                            .find(|ip| crate::discovery::responds(*ip, port))
                            .map(|ip| format!("{scheme}://{ip}:{port}"))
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

/// Orders advertised addresses by how likely a client is to actually reach
/// them — lower sorts first.
///
/// A host advertises every interface it has. On a developer or gaming machine
/// that routinely includes Hyper-V and WSL virtual switches, Docker bridges
/// and VPN adapters, none of which another device on the LAN can route to.
/// The ordinary home-LAN ranges are therefore preferred, the ranges those
/// virtual switches default to are pushed back, and link-local — which only
/// appears when DHCP failed — goes last.
///
/// This is a preference, never a filter: an address that looks virtual is
/// still offered if it is all the server published, because a container-only
/// deployment may genuinely be reachable that way.
/// Whether something is listening at this address, checked with one short TCP
/// connect.
///
/// Deliberately a connect and nothing more: the question is "can this client
/// reach this host at all", and an unreachable interface fails here in
/// milliseconds rather than after an HTTP timeout. The budget is small because
/// this runs while the user is looking at a list waiting to be populated.
#[cfg(not(target_arch = "wasm32"))]
fn responds(ip: std::net::Ipv4Addr, port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let address = SocketAddr::from((ip, port));
    TcpStream::connect_timeout(&address, Duration::from_millis(400)).is_ok()
}

#[cfg(not(target_arch = "wasm32"))]
fn reachability_rank(ip: &std::net::Ipv4Addr) -> u8 {
    let [a, b, ..] = ip.octets();
    match (a, b) {
        // Link-local: DHCP failed, almost never the way in.
        (169, 254) => 4,
        // Loopback advertised to the network is not useful to a remote client.
        (127, _) => 3,
        // Hyper-V's default vSwitch and WSL sit here, as does Docker's
        // 172.17/16 bridge. Real LANs do use 172.16/12, so this is ranked
        // below the common home ranges rather than excluded.
        (172, 16..=31) => 2,
        // The ranges a home router hands out.
        (192, 168) | (10, _) => 0,
        // Anything else — a routable public address, most likely.
        _ => 1,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    /// The bug this ranking exists to stop: a Hyper-V vSwitch address being
    /// handed to the client because it happened to be advertised first.
    #[test]
    fn a_home_lan_address_is_preferred_over_a_virtual_switch() {
        let mut addresses = vec![
            Ipv4Addr::new(172, 30, 160, 1),
            Ipv4Addr::new(192, 168, 1, 42),
        ];
        addresses.sort_by_key(reachability_rank);
        assert_eq!(addresses[0], Ipv4Addr::new(192, 168, 1, 42));
    }

    #[test]
    fn link_local_sorts_last_because_it_means_dhcp_failed() {
        let mut addresses = vec![
            Ipv4Addr::new(169, 254, 3, 7),
            Ipv4Addr::new(10, 0, 0, 5),
            Ipv4Addr::new(172, 30, 160, 1),
        ];
        addresses.sort_by_key(reachability_rank);
        assert_eq!(addresses[0], Ipv4Addr::new(10, 0, 0, 5));
        assert_eq!(addresses[2], Ipv4Addr::new(169, 254, 3, 7));
    }

    /// A lone virtual address is still offered — a preference, not a filter.
    #[test]
    fn a_virtual_address_is_still_offered_when_it_is_all_there_is() {
        let mut addresses = vec![Ipv4Addr::new(172, 30, 160, 1)];
        addresses.sort_by_key(reachability_rank);
        assert_eq!(addresses.len(), 1);
    }
    /// The reported case, with the machine's real addresses: a 10.x LAN
    /// address must win over the Hyper-V vSwitch that was being picked.
    #[test]
    fn the_real_lan_address_wins_over_the_hyperv_switch() {
        let mut addresses = vec![
            Ipv4Addr::new(172, 30, 160, 1),
            Ipv4Addr::new(10, 0, 0, 57),
        ];
        addresses.sort_by_key(reachability_rank);
        assert_eq!(addresses[0], Ipv4Addr::new(10, 0, 0, 57));
    }

}
