//! Server self-advertisement via mDNS/DNS-SD ("Bonjour"/zero-conf), so
//! StreamIt clients on the local network can discover a running server
//! without the user typing an IP/port in by hand.
//!
//! [`spawn_advertiser`] is called once from `main` at startup and returns
//! immediately — registration itself happens on a background task for the
//! lifetime of the process. Per that function's doc comment, a failure to
//! register (no usable network interface, the daemon's background thread
//! failing to start, ...) is logged as a warning and never prevents the
//! server from serving HTTP traffic; discovery is a nice-to-have; the API
//! isn't.

use mdns_sd::{ServiceDaemon, ServiceInfo};

/// DNS-SD service type StreamIt advertises itself under.
pub const SERVICE_TYPE: &str = "_streamit._tcp.local.";

/// Builds the TXT record key/value pairs advertised alongside the service:
/// the configured server name, this crate's own version
/// (`CARGO_PKG_VERSION`), and the port clients should connect to.
///
/// Pure and deterministic on its inputs — kept separate from the actual
/// `mdns_sd` registration call (which needs a real network stack and isn't
/// practical to unit test) so the record contents are unit-testable in
/// isolation.
pub fn build_txt_records(server_name: &str, port: u16) -> Vec<(String, String)> {
    vec![
        ("name".to_string(), server_name.to_string()),
        ("version".to_string(), env!("CARGO_PKG_VERSION").to_string()),
        ("port".to_string(), port.to_string()),
    ]
}

/// Derives a DNS-SD instance name from `server_name`: lowercased, runs of
/// whitespace/underscores collapsed to a single `-`, anything else outside
/// `[a-z0-9-]` dropped, falling back to `"streamit-server"` if that leaves
/// nothing usable. Keeps the advertised instance/host name legal even when
/// `server_name` is configured to something with punctuation or unicode in
/// it (mDNS instance names aren't required to be ASCII-only, but keeping
/// this one boring avoids any encoding surprises across client platforms).
fn instance_name(server_name: &str) -> String {
    let mut slug = String::with_capacity(server_name.len());
    let mut last_was_dash = false;
    for c in server_name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            last_was_dash = false;
        } else if (c.is_whitespace() || c == '-' || c == '_') && !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "streamit-server".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Kicks off mDNS/DNS-SD self-advertisement in the background and returns
/// immediately — startup never blocks on (or fails because of) network
/// discovery. `server_name` is the human-readable name to publish (the
/// configured [`config::MdnsConfig::server_name`]); `port` is the port the
/// HTTP listener is bound to.
///
/// The actual `mdns-sd` daemon creation + registration runs inside
/// `spawn_blocking`, since `ServiceDaemon::new`/`register` are synchronous
/// calls that hand a message to the daemon's own background thread and
/// touch the network — running them directly on a tokio worker thread
/// would risk blocking it. Any failure along the way (daemon creation,
/// building `ServiceInfo`, or `register` itself) is logged as a `warn` and
/// swallowed; it's never propagated to the caller and never panics.
pub fn spawn_advertiser(server_name: String, port: u16) {
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || register(&server_name, port)).await;

        match result {
            Ok(Ok(daemon)) => {
                tracing::info!(
                    service_type = SERVICE_TYPE,
                    port,
                    "mDNS/DNS-SD self-advertisement registered"
                );
                // Keep the daemon (and its background thread) alive for the
                // rest of the process's lifetime — dropping it would tear
                // the registration down. The server process itself is the
                // only thing that ever "shuts this down", by exiting.
                let _: &'static ServiceDaemon = Box::leak(Box::new(daemon));
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "mDNS/DNS-SD self-advertisement failed to register; continuing without \
                     local-network discovery"
                );
            }
            Err(join_err) => {
                tracing::warn!(
                    error = %join_err,
                    "mDNS/DNS-SD registration task panicked; continuing without local-network \
                     discovery"
                );
            }
        }
    });
}

/// The actual (fallible, blocking, network-touching) registration work.
/// Split out from [`spawn_advertiser`] only so the latter's error-handling
/// stays flat; not meant to be called directly outside this module.
fn register(server_name: &str, port: u16) -> anyhow::Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new()?;
    let instance = instance_name(server_name);
    let host_name = format!("{instance}.local.");
    let properties = build_txt_records(server_name, port);

    // Empty `ip` + `enable_addr_auto()` tells mdns-sd to fill in (and keep
    // up to date) the addresses from whatever interfaces the host actually
    // has, rather than requiring this code to enumerate them itself — the
    // server doesn't otherwise know or care which local IP(s) it's
    // reachable on (it binds `config.server.host`, typically `0.0.0.0`).
    let service = ServiceInfo::new(SERVICE_TYPE, &instance, &host_name, "", port, &properties[..])?
        .enable_addr_auto();

    daemon.register(service)?;
    Ok(daemon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_records_carry_name_version_and_port() {
        let records = build_txt_records("My Server", 9090);

        assert_eq!(records.len(), 3);
        assert_eq!(records[0], ("name".to_string(), "My Server".to_string()));
        assert_eq!(
            records[1],
            ("version".to_string(), env!("CARGO_PKG_VERSION").to_string())
        );
        assert_eq!(records[2], ("port".to_string(), "9090".to_string()));
    }

    #[test]
    fn txt_records_reflect_a_different_name_and_port() {
        let records = build_txt_records("Living Room Box", 12345);

        assert_eq!(records[0].1, "Living Room Box");
        assert_eq!(records[2].1, "12345");
    }

    #[test]
    fn instance_name_slugifies_default_server_name() {
        assert_eq!(instance_name("StreamIt Server"), "streamit-server");
    }

    #[test]
    fn instance_name_collapses_whitespace_and_punctuation() {
        assert_eq!(instance_name("  My  Cool!! Server  "), "my-cool-server");
        assert_eq!(instance_name("Living_Room--Box"), "living-room-box");
    }

    #[test]
    fn instance_name_falls_back_when_nothing_usable_remains() {
        assert_eq!(instance_name(""), "streamit-server");
        assert_eq!(instance_name("!!!"), "streamit-server");
        assert_eq!(instance_name("   "), "streamit-server");
    }

    #[test]
    fn instance_name_is_lowercased() {
        assert_eq!(instance_name("UPPERCASE"), "uppercase");
    }
}
