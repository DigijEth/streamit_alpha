//! What a *new* client needs in order to connect to this server: the name
//! it will see, the addresses it can be pointed at, and this server's own
//! certificate fingerprint.
//!
//! # The fingerprint is an assurance, not a step
//!
//! `crates/streamit-secure-transport` is trust-on-first-use: a client pins
//! whatever server identity it sees on its first connection and refuses
//! anything different from then on. No user confirmation is involved and
//! none is wanted — requiring one would put a security dialog in front of
//! every first launch, which is how people learn to click through the one
//! dialog that ever matters. The single weakness of that model is an
//! attacker present *during* the very first connection, and the only cure
//! for it is an out-of-band comparison of the fingerprint. So this module
//! makes that comparison possible for someone who wants it, and the UI
//! presents it as exactly that — a way to be sure, never a required step.
//!
//! # Which certificate
//!
//! Whichever one this server would actually present, resolved the same way
//! `net_setup::tls::resolve` resolves it at bind time: an operator-supplied
//! `server.tls.cert_path` if configured, otherwise the self-signed identity
//! under `<data_dir>/tls`. A fingerprint for a certificate the server
//! doesn't serve would be worse than none at all — the person comparing it
//! would conclude they were being attacked.
//!
//! Note that this reads the identity in *plain* (`local`) mode too, where
//! no TLS is served at all. That is deliberate: the identity on disk is the
//! one the server will present the day external mode is turned on. Both
//! this module and the listener go through the single
//! `net_setup::tls::identity_fingerprint`/`resolve` entry points, which are
//! themselves thin wrappers over `ServerIdentity` — one generator, one
//! `<data_dir>/tls` layout — so the value shown here is stable across that
//! switchover rather than being invalidated by it.
//! `DevicePairingInfo::tls_enabled` is what tells the UI to say so.

use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};

use api_types::DevicePairingInfo;
use config::{AppConfig, ServerMode};
use plugin_api::AppState;
use storage::ServerIdentityRepository;
use streamit_secure_transport::Fingerprint;

use crate::error::ApiError;

/// Assembles the pairing payload for `GET /admin/devices/pairing`.
///
/// The certificate work (a file read, and key generation on the very first
/// call) happens on a blocking thread — it is synchronous filesystem and
/// RSA/ECDSA work, and `rcgen` keygen is not something to run on a tokio
/// worker.
pub async fn build_pairing_info(state: &AppState) -> Result<DevicePairingInfo, ApiError> {
    let server_name = state.storage.get_server_name().await?;
    // The port actually bound, never `config.server.port` — an
    // `app_settings` `network.port` row takes precedence at bind time, and
    // an address a client can't reach is worse than no address at all. See
    // `AppState::bound_port`.
    let port = state.bound_port;
    let tls_enabled = matches!(state.effective_server_mode, ServerMode::External);
    let scheme = if tls_enabled { "https" } else { "http" };

    let server_fingerprint = server_fingerprint_string(&state.config).await;

    Ok(DevicePairingInfo {
        server_name,
        scheme: scheme.to_string(),
        port,
        base_urls: base_urls(scheme, &state.config, port),
        tls_enabled,
        server_fingerprint,
        discovery_service_type: crate::mdns::SERVICE_TYPE.to_string(),
    })
}

/// The server's certificate fingerprint as `"AB:CD:…"`, or `None` if it
/// could not be resolved at all.
///
/// The one place in this crate that answers "what identity does this server
/// present?", so the pairing panel and the remote-access settings screen
/// can never show two different values for the same box — which would read
/// to an operator as evidence of tampering.
///
/// Failure is `None`, never an error: a missing fingerprint costs an
/// optional out-of-band check, and must not take down the screen (and with
/// it the device list, or the port field) that happens to display it.
///
/// Runs on a blocking thread — file I/O, plus genuinely CPU-bound key
/// generation on the very first call for a server that has never had a TLS
/// identity.
pub async fn server_fingerprint_string(config: &AppConfig) -> Option<String> {
    let config = config.clone();
    let result = tokio::task::spawn_blocking(move || server_fingerprint(&config)).await;

    match result {
        Ok(Ok(fingerprint)) => Some(fingerprint.to_string()),
        Ok(Err(err)) => {
            tracing::warn!(
                error = %err,
                "could not resolve this server's TLS certificate fingerprint; the admin UI will \
                 show it as unavailable"
            );
            None
        }
        Err(err) => {
            tracing::warn!(error = %err, "TLS fingerprint task panicked");
            None
        }
    }
}

/// The base URLs a person could reasonably type into a client, best guess
/// first.
///
/// A configured `public_hostname` wins when there is one — that is the
/// operator explicitly saying how this server is reached. Otherwise the
/// host's own LAN address leads, since StreamIt's normal case is a client
/// on the same network, with loopback kept as the "the client is on this
/// same machine" option. A configured bind host that isn't a wildcard is
/// included too: an operator who bound one specific interface meant it.
fn base_urls(scheme: &str, config: &AppConfig, port: u16) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();

    if let Some(hostname) = config
        .server
        .public_hostname
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        hosts.push(hostname.to_string());
    }

    let bind_host = config.server.host.trim();
    if !matches!(bind_host, "" | "0.0.0.0" | "::" | "[::]" | "localhost" | "127.0.0.1") {
        hosts.push(bind_host.to_string());
    }

    if let Some(ip) = local_lan_address() {
        hosts.push(ip);
    }
    hosts.push("127.0.0.1".to_string());

    hosts.dedup();
    hosts
        .into_iter()
        .map(|host| {
            // An IPv6 literal has to be bracketed before a port can be
            // appended to it, or the result isn't a parseable URL.
            if host.contains(':') && !host.starts_with('[') {
                format!("{scheme}://[{host}]:{port}")
            } else {
                format!("{scheme}://{host}:{port}")
            }
        })
        .collect()
}

/// The address this host would use to reach the rest of the LAN.
///
/// Connecting a UDP socket sends nothing — it only asks the OS routing
/// table which local interface would be chosen for that destination, and
/// then reports that interface's address. That is exactly the question
/// being asked ("what address should a client on my network use for me?"),
/// it needs no capabilities and no network to actually be reachable, and it
/// avoids pulling in an interface-enumeration dependency for one string.
/// `None` on a host with no route out at all, in which case only loopback
/// is offered.
fn local_lan_address() -> Option<String> {
    // Any routable address works as the probe destination; nothing is sent
    // to it. 192.0.2.1 is TEST-NET-1 (RFC 5737) — reserved for
    // documentation, so this can never be mistaken for real traffic to a
    // real host the way a public DNS resolver's address could be.
    let probe: SocketAddr = "192.0.2.1:9".parse().ok()?;
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(probe).ok()?;
    let addr = socket.local_addr().ok()?;
    let ip = addr.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then(|| ip.to_string())
}

/// The fingerprint of the certificate this server presents (or would
/// present) — see this module's "which certificate" note.
fn server_fingerprint(config: &AppConfig) -> anyhow::Result<Fingerprint> {
    if let Some(cert_path) = config
        .server
        .tls
        .cert_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        return fingerprint_of_pem_file(Path::new(cert_path));
    }

    let data_dir = PathBuf::from(&config.storage_dirs.data_dir);
    Ok(crate::net_setup::tls::identity_fingerprint(&data_dir)?)
}

/// SHA-256 of the *first* certificate in a PEM file — the leaf, by
/// convention, which is the one a client's TOFU pin is taken over. Any
/// intermediates that follow it in the same file are irrelevant here.
fn fingerprint_of_pem_file(path: &Path) -> anyhow::Result<Fingerprint> {
    let pem = std::fs::read(path)
        .map_err(|err| anyhow::anyhow!("reading TLS certificate {}: {err}", path.display()))?;
    let mut reader = std::io::BufReader::new(pem.as_slice());
    let first = rustls_pemfile::certs(&mut reader)
        .next()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "TLS certificate {} contains no CERTIFICATE block",
                path.display()
            )
        })?
        .map_err(|err| anyhow::anyhow!("parsing TLS certificate {}: {err}", path.display()))?;
    Ok(Fingerprint::of_certificate(&first))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with(host: &str, public_hostname: Option<&str>) -> AppConfig {
        let mut config = AppConfig::default();
        config.server.host = host.to_string();
        config.server.public_hostname = public_hostname.map(str::to_string);
        config
    }

    #[test]
    fn wildcard_bind_host_is_never_offered_as_an_address() {
        let urls = base_urls("http", &config_with("0.0.0.0", None), 8080);
        assert!(
            !urls.iter().any(|u| u.contains("0.0.0.0")),
            "a client cannot connect to the wildcard address: {urls:?}"
        );
        assert!(urls.iter().any(|u| u == "http://127.0.0.1:8080"));
    }

    #[test]
    fn a_configured_public_hostname_leads() {
        let urls = base_urls("https", &config_with("0.0.0.0", Some("media.example.com")), 443);
        assert_eq!(urls.first().unwrap(), "https://media.example.com:443");
    }

    #[test]
    fn a_specific_bind_host_is_offered() {
        let urls = base_urls("http", &config_with("192.168.1.50", None), 8080);
        assert!(urls.iter().any(|u| u == "http://192.168.1.50:8080"));
    }

    /// An IPv6 literal has to be bracketed or the resulting string isn't a
    /// URL a client can parse.
    #[test]
    fn ipv6_hosts_are_bracketed() {
        let urls = base_urls("http", &config_with("fd00::1", None), 8080);
        assert!(urls.iter().any(|u| u == "http://[fd00::1]:8080"), "{urls:?}");
    }

    /// The self-signed path must be stable: two calls against the same data
    /// directory report the same fingerprint, because the second one
    /// reuses what the first wrote. A client that pinned the value shown on
    /// the pairing panel would otherwise be locked out by the next page
    /// load.
    #[test]
    fn the_self_signed_fingerprint_is_stable_across_calls() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = AppConfig::default();
        config.storage_dirs.data_dir = tmp.path().to_string_lossy().to_string();

        let first = server_fingerprint(&config).expect("first call generates");
        let second = server_fingerprint(&config).expect("second call reuses");
        assert_eq!(first, second);
    }

    /// The value shown to an admin has to be the value the client will see
    /// on the wire, so it must be taken over the same `cert.pem`
    /// `net_setup::tls` already writes and serves.
    #[test]
    fn it_reads_the_same_cert_file_net_setup_writes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cert_path = crate::net_setup::tls::identity_dir(tmp.path()).join("cert.pem");
        crate::net_setup::tls::identity_fingerprint(tmp.path()).expect("generate");

        let mut config = AppConfig::default();
        config.storage_dirs.data_dir = tmp.path().to_string_lossy().to_string();

        let from_identity = server_fingerprint(&config).expect("via ServerIdentity");
        let from_file = fingerprint_of_pem_file(&cert_path).expect("via the PEM file");
        assert_eq!(
            from_identity, from_file,
            "the pairing panel must describe the certificate that is actually served"
        );
    }

    /// A configured (CA-issued) certificate takes precedence, matching
    /// `net_setup::tls::resolve`'s own ordering.
    #[test]
    fn a_configured_certificate_wins_over_the_self_signed_one() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let configured_dir = tmp.path().join("configured");
        std::fs::create_dir_all(&configured_dir).expect("mkdir");
        let configured_cert = crate::net_setup::tls::identity_dir(&configured_dir).join("cert.pem");
        crate::net_setup::tls::identity_fingerprint(&configured_dir).expect("generate");

        let mut config = AppConfig::default();
        config.storage_dirs.data_dir = tmp.path().to_string_lossy().to_string();
        config.server.tls.cert_path = Some(configured_cert.to_string_lossy().to_string());

        let resolved = server_fingerprint(&config).expect("configured cert");
        let expected = fingerprint_of_pem_file(&configured_cert).expect("direct read");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn a_missing_configured_certificate_is_an_error_not_a_wrong_fingerprint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = AppConfig::default();
        config.storage_dirs.data_dir = tmp.path().to_string_lossy().to_string();
        config.server.tls.cert_path =
            Some(tmp.path().join("nope.pem").to_string_lossy().to_string());

        assert!(
            server_fingerprint(&config).is_err(),
            "silently falling back to the self-signed identity here would show an admin a \
             fingerprint no client will ever present"
        );
    }
}
