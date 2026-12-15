//! Trust-on-first-use certificate pinning for the server this desktop
//! client talks to — the "Trust this server" step of the first-run wizard.
//!
//! All the actual security lives in `streamit-secure-transport`
//! (`PinStore`, `TofuVerifier`, `Fingerprint`); this module is only the
//! frontend's way of *asking the question* — open one TLS 1.3 connection to
//! the chosen server, let that crate's verifier decide, and turn the outcome
//! into something a wizard step can render.
//!
//! **This is not the only pinned path any more.** `client-api`'s native
//! transport now builds its `reqwest::Client` from the same
//! `client_config_for` + [`pin_store_path`] pair (see that crate's
//! `pinned_tls`), so *ordinary API traffic* is pinned too. Both read the
//! same `known_servers.json`, so the answer this module gives the wizard is
//! the same trust decision every later request gets.
//!
//! **Why a bare TLS handshake is still the right primitive here.** The pin
//! has to be established — or a mismatch caught and *explained* — before
//! the user is asked to sign in, i.e. before there is any API call worth
//! making. A `TcpStream` + `tokio_rustls::TlsConnector` handshake asks
//! exactly the question the wizard needs answered (which certificate is
//! this host presenting, and does it match what we pinned?) and nothing
//! else — no request, no body, no auth, and no 401 to disambiguate from a
//! trust failure. Doing it through an API call would answer the same
//! question wrapped in three others.
//!
//! **Server identity key.** Pins are scoped by a `server_id` string. The
//! transport crate recommends a stable server UUID so a DHCP/VPN address
//! change doesn't look like a new server — but nothing advertises one yet:
//! `crates/server/src/mdns.rs` publishes only `name`, `version` and `port`
//! in its TXT record, and `GET /setup/status` returns no instance id
//! either. So the normalised base URL is the key for now, with the
//! consequence spelled out rather than hidden: a server that moves to a new
//! address is treated as a new server and re-pinned on first use, and a
//! *renamed* server keeps its pin. Fixing that needs a server-side
//! instance id first; there is nothing this file can do about it alone.

use std::sync::Arc;

use streamit_secure_transport::{
    client_config_for, normalize_server_id, Fingerprint, PinStore, PIN_STORE_FILE_NAME,
};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

/// What one connection attempt established about the server's identity.
#[derive(Clone, Debug, PartialEq)]
pub enum TrustOutcome {
    /// The server was reached over plain `http://`. There is no certificate
    /// to pin and nothing to verify — the wizard says so plainly rather
    /// than showing a reassuring green tick for a connection that has none
    /// of the protection the tick implies.
    NotEncrypted,
    /// First contact: this certificate is now pinned for this server.
    NewlyPinned { fingerprint: Fingerprint },
    /// Already pinned, and the server presented the same certificate.
    AlreadyTrusted { fingerprint: Fingerprint },
    /// **Pinned before, different certificate now.** Either the server was
    /// reinstalled/rotated its key, or something is impersonating it. The
    /// connection was refused and nothing was written; only a deliberate
    /// [`repin`] can move the pin.
    Mismatch { pinned: Fingerprint, presented: Fingerprint },
    /// Couldn't get far enough to find out — wrong address, server down,
    /// firewall. Not a trust decision at all.
    Unreachable { error: String },
}

/// Splits a `scheme://host[:port]` base URL into the parts a socket needs.
/// Returns `None` for anything this client would not have stored in the
/// first place (`pages::connect` and the wizard's server step both require
/// an `http://`/`https://` prefix).
///
/// Hand-rolled rather than pulling in the `url` crate for one line of
/// parsing: the input shape is already constrained by the only two screens
/// that produce it, and a wrong answer here fails loudly as an unreachable
/// host rather than silently.
fn split_base_url(base_url: &str) -> Option<(bool, String, u16)> {
    let (scheme, rest) = base_url.trim().trim_end_matches('/').split_once("://")?;
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    // Strip any path/query the user pasted in — only the authority matters.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.is_empty() {
        return None;
    }

    // IPv6 literals are bracketed (`[::1]:8443`); everything else splits on
    // the last colon so a hostname with no port still works.
    let (host, port) = if let Some(end) = authority.strip_prefix('[').and_then(|_| authority.find(']')) {
        let host = &authority[1..end];
        let port = authority[end + 1..].strip_prefix(':').and_then(|p| p.parse().ok());
        (host.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), port.parse().ok()),
            None => (authority.to_string(), None),
        }
    };
    if host.is_empty() {
        return None;
    }
    Some((tls, host, port.unwrap_or(if tls { 443 } else { 80 })))
}

/// `<config dir>/StreamIt/known_servers.json` — the pinned-server store,
/// alongside `server.json` and `client_prefs.json`. Hand-editable JSON by
/// design (see `streamit-secure-transport`'s `pin_store`), which is how a
/// user recovers from a lost machine without a reinstall.
pub fn pin_store_path() -> Option<std::path::PathBuf> {
    let mut dir = dirs::config_dir()?;
    dir.push("StreamIt");
    Some(dir.join(PIN_STORE_FILE_NAME))
}

/// The pin-store key for a server, given the base URL it is reached at.
/// See the module doc for why the URL is the key and what that costs.
pub fn server_id_for(base_url: &str) -> String {
    normalize_server_id(base_url.trim().trim_end_matches('/'))
}

/// The fingerprint currently pinned for `base_url`, if any — read without
/// touching the network, for showing the trusted certificate on the
/// settings page.
pub fn pinned_fingerprint(base_url: &str) -> Option<Fingerprint> {
    let store = PinStore::load(pin_store_path()?).ok()?;
    store.get(&server_id_for(base_url)).map(|entry| entry.fingerprint)
}

/// Opens one TLS connection to `base_url` and reports what that says about
/// the server's identity.
///
/// `last_mismatch()` is checked *before* the handshake error is inspected,
/// per the transport crate's own guidance: a mismatch surfaces as an
/// ordinary I/O error once it has been through `rustls` and `tokio-rustls`,
/// and the typed signal is the dependable one.
pub async fn probe(base_url: &str) -> TrustOutcome {
    let Some((tls, host, port)) = split_base_url(base_url) else {
        return TrustOutcome::Unreachable {
            error: format!("'{base_url}' isn't a usable server address."),
        };
    };
    if !tls {
        return TrustOutcome::NotEncrypted;
    }

    let Some(path) = pin_store_path() else {
        return TrustOutcome::Unreachable {
            error: "Couldn't resolve a per-user config directory to store trusted servers in."
                .to_string(),
        };
    };
    let pins = match PinStore::load(path) {
        Ok(store) => store.shared(),
        Err(err) => return TrustOutcome::Unreachable { error: err.to_string() },
    };

    let server_id = server_id_for(base_url);
    let already_pinned = pins
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&server_id)
        .map(|entry| entry.fingerprint);

    let (config, verifier) = match client_config_for(&server_id, pins) {
        Ok(pair) => pair,
        Err(err) => return TrustOutcome::Unreachable { error: err.to_string() },
    };

    // The certificate is pinned by its hash, not validated against a name,
    // so the SNI value is only what gets sent on the wire — `TofuVerifier`
    // ignores it entirely. A host that isn't a valid DNS name or IP literal
    // still needs *something* here, hence the fallback.
    let server_name = ServerName::try_from(host.clone())
        .or_else(|_| ServerName::try_from("streamit.local".to_string()))
        .map(|name| name.to_owned());
    let server_name = match server_name {
        Ok(name) => name,
        Err(err) => return TrustOutcome::Unreachable { error: err.to_string() },
    };

    let stream = match tokio::net::TcpStream::connect((host.as_str(), port)).await {
        Ok(stream) => stream,
        Err(err) => return TrustOutcome::Unreachable { error: err.to_string() },
    };

    match TlsConnector::from(Arc::new(config)).connect(server_name, stream).await {
        Ok(_) => match verifier.newly_pinned() {
            Some(fingerprint) => TrustOutcome::NewlyPinned { fingerprint },
            // Already pinned and matched — the verifier records nothing new
            // in that case, so the fingerprint comes from the store.
            None => match already_pinned {
                Some(fingerprint) => TrustOutcome::AlreadyTrusted { fingerprint },
                // Shouldn't happen (a successful TOFU handshake either pins
                // or matches), but reporting an unreachable server is a
                // safer wrong answer than inventing a fingerprint.
                None => TrustOutcome::Unreachable {
                    error: "The handshake succeeded but no certificate was recorded.".to_string(),
                },
            },
        },
        Err(err) => match verifier.last_mismatch() {
            Some(mismatch) => TrustOutcome::Mismatch {
                pinned: mismatch.pinned,
                presented: mismatch.presented,
            },
            None => TrustOutcome::Unreachable { error: err.to_string() },
        },
    }
}

/// The `https://` form of an `http://` base URL; `None` for anything else.
fn https_variant(base_url: &str) -> Option<String> {
    let rest = base_url.trim().strip_prefix("http://")?;
    Some(format!("https://{rest}"))
}

/// Moves a saved `http://` server address to `https://`.
///
/// Servers now always serve HTTPS (plain HTTP on the same port only
/// redirects), so a client set up against an older server would otherwise
/// keep sending requests to an address that no longer serves the API. The
/// saved address is only changed once a TLS handshake to the same host and
/// port succeeds (pinning the certificate on first contact, exactly like the
/// wizard's trust step). An older server that still speaks plain HTTP leaves
/// the saved address untouched.
///
/// Runs once at startup, before the app builds its first API client.
pub fn upgrade_saved_server_to_https() {
    let Some(mut stored) = crate::server_config::load() else {
        return;
    };
    let Some(https_url) = https_variant(&stored.base_url) else {
        return;
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(_) => return,
    };
    let outcome = runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(4), probe(&https_url)).await
    });
    if let Ok(TrustOutcome::NewlyPinned { .. } | TrustOutcome::AlreadyTrusted { .. }) = outcome {
        stored.base_url = https_url;
        let _ = crate::server_config::save(&stored);
    }
}

/// Replaces the pin for `base_url` with `fingerprint` — the deliberate
/// re-trust action behind the identity-changed warning, and the *only* way
/// a mismatch is ever resolved. Never called automatically: a user who
/// didn't just reinstall their server needs the connection to keep failing.
pub fn repin(base_url: &str, fingerprint: Fingerprint) -> Result<(), String> {
    let path = pin_store_path()
        .ok_or_else(|| "couldn't resolve a per-user config directory".to_string())?;
    let mut store = PinStore::load(path).map_err(|err| err.to_string())?;
    store.repin(&server_id_for(base_url), fingerprint);
    store.save().map_err(|err| err.to_string())?;

    // `client-api` caches one pinned `reqwest::Client` per server for the
    // life of the process, built from the store as it stood when the first
    // request went out. Without this eviction that cached client would keep
    // enforcing the *old* pin and the re-trust the user just confirmed
    // would look like it did nothing. Ordering matters: the store is on
    // disk before the cache is dropped, so a request racing this rebuilds
    // from the new pin, never the old one.
    client_api::forget_pinned_transport(base_url);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls_split_into_scheme_host_and_port() {
        assert_eq!(
            split_base_url("https://192.168.1.42:8443"),
            Some((true, "192.168.1.42".to_string(), 8443))
        );
        assert_eq!(
            split_base_url("http://media.lan/"),
            Some((false, "media.lan".to_string(), 80))
        );
        assert_eq!(
            split_base_url("https://media.lan"),
            Some((true, "media.lan".to_string(), 443))
        );
    }

    #[test]
    fn ipv6_literals_keep_their_brackets_out_of_the_host() {
        assert_eq!(split_base_url("https://[::1]:8443"), Some((true, "::1".to_string(), 8443)));
        assert_eq!(split_base_url("https://[::1]"), Some((true, "::1".to_string(), 443)));
    }

    #[test]
    fn a_pasted_path_is_ignored() {
        assert_eq!(
            split_base_url("https://media.lan:8443/api/v1"),
            Some((true, "media.lan".to_string(), 8443))
        );
    }

    #[test]
    fn unsupported_schemes_are_rejected_rather_than_guessed_at() {
        assert_eq!(split_base_url("ftp://media.lan"), None);
        assert_eq!(split_base_url("media.lan:8443"), None);
        assert_eq!(split_base_url("https://"), None);
    }

    #[test]
    fn the_pin_key_ignores_a_trailing_slash() {
        assert_eq!(server_id_for("https://media.lan:8443/"), server_id_for("https://media.lan:8443"));
    }
}
