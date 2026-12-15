//! Finding a console on the LAN and waking it from rest mode
//! (`ps5-local-discovery.md` in the spec).
//!
//! Plain-text, HTTP-like datagrams on one UDP port: 9302 for a PS5, 987 for
//! a PS4. A `SRCH` broadcast gets `200 Ok` from an awake console and
//! `620 Server Standby` from one in rest mode; a `WAKEUP` (no reply) wakes
//! it, and polling `SRCH` again shows when it is up.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::Error;

/// PS4 and PS5 speak the same protocol with a few family parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsoleFamily {
    Ps4,
    Ps5,
}

impl ConsoleFamily {
    /// UDP port for `SRCH` and `WAKEUP`.
    pub fn discovery_port(self) -> u16 {
        match self {
            ConsoleFamily::Ps4 => 987,
            ConsoleFamily::Ps5 => 9302,
        }
    }

    /// `device-discovery-protocol-version`.
    pub fn protocol_version(self) -> &'static str {
        match self {
            ConsoleFamily::Ps4 => "00020020",
            ConsoleFamily::Ps5 => "00030010",
        }
    }

    /// The family segment of the `/sie/<ps4|ps5>/rp/sess/…` URLs.
    pub fn url_segment(self) -> &'static str {
        match self {
            ConsoleFamily::Ps4 => "ps4",
            ConsoleFamily::Ps5 => "ps5",
        }
    }

    /// `RP-Version` on `/sess/rgst`.
    pub fn rp_version(self) -> &'static str {
        match self {
            ConsoleFamily::Ps4 => "10.0",
            ConsoleFamily::Ps5 => "1.0",
        }
    }
}

/// The `SRCH` request: CRLF lines and a closing blank line.
pub fn srch_request(family: ConsoleFamily) -> Vec<u8> {
    format!("SRCH * HTTP/1.1\r\ndevice-discovery-protocol-version:{}\r\n\r\n", family.protocol_version()).into_bytes()
}

/// Whether the console is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleState {
    /// `200 Ok`.
    Awake,
    /// `620 Server Standby`: rest mode, can be woken.
    Standby,
    /// Any other status code.
    Other(u16),
}

/// A console's reply to `SRCH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryReply {
    pub state: ConsoleState,
    /// 12 hex digits, structurally the console's MAC. The stable key for a
    /// console: its address is rediscovered, not remembered.
    pub host_id: String,
    /// `PS4` or `PS5`.
    pub host_type: String,
    /// The name the owner gave the console.
    pub host_name: String,
    pub host_request_port: Option<u16>,
    pub protocol_version: String,
    /// 8-digit firmware version.
    pub system_version: String,
}

impl DiscoveryReply {
    pub fn family(&self) -> Option<ConsoleFamily> {
        match self.host_type.as_str() {
            "PS4" => Some(ConsoleFamily::Ps4),
            "PS5" => Some(ConsoleFamily::Ps5),
            _ => None,
        }
    }
}

/// Parses a `SRCH` reply. `None` for anything that isn't one.
pub fn parse_reply(datagram: &[u8]) -> Option<DiscoveryReply> {
    let text = std::str::from_utf8(datagram).ok()?;
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
    let status = lines.next()?;
    let mut parts = status.splitn(3, ' ');
    if parts.next()? != "HTTP/1.1" {
        return None;
    }
    let code: u16 = parts.next()?.parse().ok()?;
    let state = match code {
        200 => ConsoleState::Awake,
        620 => ConsoleState::Standby,
        other => ConsoleState::Other(other),
    };
    let mut reply = DiscoveryReply {
        state,
        host_id: String::new(),
        host_type: String::new(),
        host_name: String::new(),
        host_request_port: None,
        protocol_version: String::new(),
        system_version: String::new(),
    };
    for line in lines {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim().to_string();
        match key.trim().to_ascii_lowercase().as_str() {
            "host-id" => reply.host_id = value,
            "host-type" => reply.host_type = value,
            "host-name" => reply.host_name = value,
            "host-request-port" => reply.host_request_port = value.parse().ok(),
            "device-discovery-protocol-version" => reply.protocol_version = value,
            "system-version" => reply.system_version = value,
            _ => {}
        }
    }
    Some(reply)
}

/// `user-credential` for `WAKEUP`: the registration key's ASCII hex digits
/// read as a base-16 integer, written as a **signed** 32-bit decimal (a PS4
/// credential can be negative). `registkey_ascii` is the key as the hex text
/// it decodes to, e.g. `"a1b2c3d4"`.
pub fn user_credential(registkey_ascii: &str) -> Result<i32, Error> {
    let value = u32::from_str_radix(registkey_ascii.trim(), 16).map_err(|_| Error::BadRegistKey)?;
    Ok(value as i32)
}

/// The `WAKEUP` request. Unlike `SRCH` its lines end in LF, not CRLF.
pub fn wakeup_request(family: ConsoleFamily, registkey_ascii: &str) -> Result<Vec<u8>, Error> {
    let credential = user_credential(registkey_ascii)?;
    Ok(format!(
        "WAKEUP * HTTP/1.1\n\
         client-type:vr\n\
         auth-type:R\n\
         model:w\n\
         app-type:r\n\
         user-credential:{credential}\n\
         device-discovery-protocol-version:{}\n",
        family.protocol_version()
    )
    .into_bytes())
}

/// Broadcasts `SRCH` for `family` and collects replies for `wait`.
pub fn discover(family: ConsoleFamily, wait: Duration) -> std::io::Result<Vec<(SocketAddr, DiscoveryReply)>> {
    discover_at(family, SocketAddr::from((Ipv4Addr::BROADCAST, family.discovery_port())), wait)
}

/// The broadcast address of every real IPv4 network this PC is on (not
/// loopback, not link-local), plus `255.255.255.255`. Sending to each
/// network's own broadcast address reaches the LAN even when a VPN or
/// virtual adapter would take the all-networks broadcast elsewhere.
pub fn broadcast_targets() -> Vec<Ipv4Addr> {
    let mut targets = vec![Ipv4Addr::BROADCAST];
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for iface in interfaces {
            if let if_addrs::IfAddr::V4(v4) = iface.addr {
                if v4.ip.is_loopback() || v4.ip.is_link_local() {
                    continue;
                }
                let broadcast = v4.broadcast.unwrap_or_else(|| directed_broadcast(v4.ip, v4.netmask));
                if !targets.contains(&broadcast) {
                    targets.push(broadcast);
                }
            }
        }
    }
    targets
}

/// `ip | !netmask`: a network's own broadcast address.
pub fn directed_broadcast(ip: Ipv4Addr, netmask: Ipv4Addr) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(ip) | !u32::from(netmask))
}

/// [`discover`] on every network this PC is on ([`broadcast_targets`]).
/// This is what the app uses.
pub fn discover_all(family: ConsoleFamily, wait: Duration) -> std::io::Result<Vec<(SocketAddr, DiscoveryReply)>> {
    let targets: Vec<SocketAddr> =
        broadcast_targets().into_iter().map(|ip| SocketAddr::from((ip, family.discovery_port()))).collect();
    discover_targets(family, &targets, wait)
}

/// Sends `SRCH` to `target` (a broadcast or one console's address) and
/// collects replies for `wait`.
pub fn discover_at(
    family: ConsoleFamily,
    target: SocketAddr,
    wait: Duration,
) -> std::io::Result<Vec<(SocketAddr, DiscoveryReply)>> {
    discover_targets(family, &[target], wait)
}

fn discover_targets(
    family: ConsoleFamily,
    targets: &[SocketAddr],
    wait: Duration,
) -> std::io::Result<Vec<(SocketAddr, DiscoveryReply)>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    let mut sent = false;
    for target in targets {
        // One unreachable network must not stop the others.
        sent |= socket.send_to(&srch_request(family), target).is_ok();
    }
    if !sent {
        return Err(std::io::Error::new(std::io::ErrorKind::NetworkUnreachable, "no network to search"));
    }
    let deadline = Instant::now() + wait;
    let mut found = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(left))?;
        match socket.recv_from(&mut buf) {
            Ok((len, from)) => {
                if let Some(reply) = parse_reply(&buf[..len]) {
                    if !found.iter().any(|(_, r): &(SocketAddr, DiscoveryReply)| r.host_id == reply.host_id) {
                        found.push((from, reply));
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// Sends `WAKEUP` to a console in rest mode. There is no reply; poll with
/// [`discover_at`] until it answers `200 Ok` (about 20 s on a PS4).
pub fn wake(family: ConsoleFamily, console: std::net::IpAddr, registkey_ascii: &str) -> Result<(), Error> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| Error::Io(e.to_string()))?;
    socket
        .send_to(&wakeup_request(family, registkey_ascii)?, (console, family.discovery_port()))
        .map_err(|e| Error::Io(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srch_is_crlf_with_a_closing_blank_line() {
        assert_eq!(
            srch_request(ConsoleFamily::Ps5),
            b"SRCH * HTTP/1.1\r\ndevice-discovery-protocol-version:00030010\r\n\r\n"
        );
        assert!(String::from_utf8(srch_request(ConsoleFamily::Ps4)).unwrap().contains("00020020"));
    }

    #[test]
    fn family_parameters_match_the_spec() {
        assert_eq!(ConsoleFamily::Ps5.discovery_port(), 9302);
        assert_eq!(ConsoleFamily::Ps4.discovery_port(), 987);
        assert_eq!(ConsoleFamily::Ps4.url_segment(), "ps4");
        assert_eq!(ConsoleFamily::Ps4.rp_version(), "10.0");
        assert_eq!(ConsoleFamily::Ps5.rp_version(), "1.0");
    }

    #[test]
    fn an_awake_reply_parses() {
        let reply = parse_reply(
            b"HTTP/1.1 200 Ok\r\nhost-id:0123456789AB\r\nhost-type:PS5\r\nhost-name:Living Room\r\n\
              host-request-port:997\r\ndevice-discovery-protocol-version:00030010\r\nsystem-version:09400000\r\n\r\n",
        )
        .unwrap();
        assert_eq!(reply.state, ConsoleState::Awake);
        assert_eq!(reply.host_id, "0123456789AB");
        assert_eq!(reply.host_name, "Living Room");
        assert_eq!(reply.host_request_port, Some(997));
        assert_eq!(reply.system_version, "09400000");
        assert_eq!(reply.family(), Some(ConsoleFamily::Ps5));
    }

    #[test]
    fn a_resting_console_reports_standby() {
        let reply = parse_reply(b"HTTP/1.1 620 Server Standby\r\nhost-id:0123456789AB\r\nhost-type:PS4\r\n\r\n").unwrap();
        assert_eq!(reply.state, ConsoleState::Standby);
        assert_eq!(reply.family(), Some(ConsoleFamily::Ps4));
        assert_eq!(parse_reply(b"not a reply"), None);
        assert_eq!(parse_reply(&[0xff, 0xfe]), None);
    }

    #[test]
    fn directed_broadcasts_and_targets() {
        assert_eq!(
            directed_broadcast(Ipv4Addr::new(192, 168, 1, 23), Ipv4Addr::new(255, 255, 255, 0)),
            Ipv4Addr::new(192, 168, 1, 255)
        );
        assert_eq!(
            directed_broadcast(Ipv4Addr::new(10, 5, 0, 2), Ipv4Addr::new(255, 255, 0, 0)),
            Ipv4Addr::new(10, 5, 255, 255)
        );
        let targets = broadcast_targets();
        assert_eq!(targets[0], Ipv4Addr::BROADCAST);
        assert!(targets.iter().all(|t| !t.is_loopback()));
    }

    #[test]
    fn the_wake_credential_is_the_key_as_a_signed_32_bit_decimal() {
        assert_eq!(user_credential("0000002a").unwrap(), 42);
        assert_eq!(user_credential("ffffffff").unwrap(), -1, "a PS4 credential can be negative");
        assert_eq!(user_credential("not hex"), Err(Error::BadRegistKey));
    }

    #[test]
    fn wakeup_is_lf_terminated_with_the_documented_fields() {
        let text = String::from_utf8(wakeup_request(ConsoleFamily::Ps5, "0000002a").unwrap()).unwrap();
        assert!(!text.contains('\r'), "LF only");
        assert_eq!(
            text,
            "WAKEUP * HTTP/1.1\nclient-type:vr\nauth-type:R\nmodel:w\napp-type:r\nuser-credential:42\n\
             device-discovery-protocol-version:00030010\n"
        );
    }

    /// Talks to a real console. Run with `cargo test -p ps-remote-play -- --ignored`
    /// on a network with a PS5.
    #[test]
    #[ignore = "needs a PS5 on the LAN"]
    fn finds_a_ps5_on_the_lan() {
        let found = discover(ConsoleFamily::Ps5, Duration::from_secs(3)).unwrap();
        assert!(!found.is_empty(), "no PS5 answered");
        for (addr, reply) in found {
            eprintln!("{addr}: {reply:?}");
        }
    }
}
