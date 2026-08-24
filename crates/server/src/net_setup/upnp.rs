//! Best-effort UPnP/NAT-PMP automatic port mapping for
//! [`config::ServerMode::External`], via the `igd-next` crate.
//!
//! No UPnP-capable gateway is a very common, fully expected case (most
//! consumer routers either don't support it or have it disabled, and
//! plenty of deployments aren't behind a router that could forward a port
//! at all — CGNAT, cloud VPS, etc.). [`attempt_port_mapping`] therefore
//! never returns an error to its caller: every failure path — discovery
//! timeout, no gateway found, gateway present but refuses the mapping —
//! is caught internally and logged as a `tracing::warn!`, never a crash
//! or a value the caller has to `?`-propagate.
//!
//! Callers should `tokio::spawn` this rather than `.await` it inline, so a
//! slow/absent gateway can't delay the HTTP listener coming up — see
//! `main.rs`.
//!
//! Deliberately out of scope: any fallback (relay, manual instructions
//! beyond the log line, retry loop) when this fails. Per the task this
//! implements, that's deferred to the relay service described in
//! `docs/WATCHPARTY_DESIGN.md`.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use igd_next::aio::tokio::search_gateway;
use igd_next::{PortMappingProtocol, SearchOptions};

/// How long to wait for gateway discovery before giving up and logging a
/// warning. UPnP discovery is normally sub-second on a LAN; a few seconds
/// comfortably covers a slow router without meaningfully delaying startup
/// (this runs in a spawned task anyway — see this module's doc comment).
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

/// UPnP IGD lease duration of `0` means "no expiry" per the spec — the
/// mapping lives until explicitly removed or the router reboots/resets it,
/// which is the right default for a long-running server.
const LEASE_DURATION_SECONDS: u32 = 0;

const MAPPING_DESCRIPTION: &str = "streamit-server";

/// Attempts to add a TCP port mapping for `port` (external == internal) on
/// whatever UPnP/NAT-PMP-capable gateway is discovered on the LAN, so an
/// `external`-mode server behind a home router becomes reachable without
/// the admin manually configuring port forwarding. Always resolves — see
/// this module's doc comment for why failure never propagates as an
/// error.
pub async fn attempt_port_mapping(port: u16) {
    let local_ip = match local_ipv4_addr() {
        Ok(ip) => ip,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "could not determine a local IPv4 address; skipping UPnP port mapping"
            );
            return;
        }
    };

    match tokio::time::timeout(DISCOVERY_TIMEOUT, map_port(local_ip, port)).await {
        Ok(Ok(external_ip)) => match external_ip {
            Some(ip) => tracing::info!(
                port, local_ip = %local_ip, external_ip = %ip,
                "UPnP: mapped external port to this server"
            ),
            None => tracing::info!(
                port, local_ip = %local_ip,
                "UPnP: mapped external port to this server (gateway didn't report an external IP)"
            ),
        },
        Ok(Err(err)) => tracing::warn!(
            error = %err, port,
            "UPnP port mapping failed (no UPnP-capable gateway found, or it refused the \
             request) — this is common and expected on many networks. This port won't be \
             automatically reachable from outside the LAN; forward it manually on your router, \
             or configure server.public_hostname with a host that's already reachable."
        ),
        Err(_) => tracing::warn!(
            port,
            timeout_secs = DISCOVERY_TIMEOUT.as_secs(),
            "UPnP gateway discovery timed out; skipping automatic port mapping"
        ),
    }
}

/// Discovers a gateway and requests the mapping, returning the gateway's
/// reported external IP (if it offers one) on success.
async fn map_port(local_ip: Ipv4Addr, port: u16) -> anyhow::Result<Option<Ipv4Addr>> {
    let gateway = search_gateway(SearchOptions::default())
        .await
        .map_err(|err| anyhow::anyhow!("gateway discovery: {err}"))?;

    gateway
        .add_port(
            PortMappingProtocol::TCP,
            port,
            std::net::SocketAddr::V4(SocketAddrV4::new(local_ip, port)),
            LEASE_DURATION_SECONDS,
            MAPPING_DESCRIPTION,
        )
        .await
        .map_err(|err| anyhow::anyhow!("add_port: {err}"))?;

    // The gateway's reported external IP is usually IPv4 (this whole
    // module only ever maps an IPv4 address in the first place); an IPv6
    // response here would be unexpected, so treat it the same as "didn't
    // report one" rather than erroring the whole mapping attempt out.
    Ok(gateway.get_external_ip().await.ok().and_then(|ip| match ip {
        std::net::IpAddr::V4(v4) => Some(v4),
        std::net::IpAddr::V6(_) => None,
    }))
}

/// The local IPv4 address this machine would use to reach the wider
/// internet — needed to tell the gateway where to forward the mapped
/// port. `UdpSocket::connect` on a UDP socket only consults the kernel's
/// routing table to pick a source address; per POSIX/Winsock semantics
/// for `connect(2)` on `SOCK_DGRAM`, it sends no packets, so this is safe
/// to call even with no real route to `8.8.8.8` (it simply fails, which
/// `attempt_port_mapping` treats as "skip UPnP").
fn local_ipv4_addr() -> anyhow::Result<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    socket.connect("8.8.8.8:80")?;
    match socket.local_addr()?.ip() {
        std::net::IpAddr::V4(ip) => Ok(ip),
        std::net::IpAddr::V6(_) => anyhow::bail!("resolved a local IPv6 address, expected IPv4"),
    }
}
