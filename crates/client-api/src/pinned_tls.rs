//! Trust-on-first-use TLS for the desktop client's ordinary API traffic.
//!
//! Native (`reqwest`) transport only. The `wasm32` build is the
//! browser-hosted admin UI, whose TLS is the browser's business entirely —
//! a page has no access to the socket and cannot pin anything.
//!
//! # Why this exists rather than `reqwest`'s stock roots
//!
//! A StreamIt server's certificate is self-signed by design: there is no
//! CA, no domain, and no renewal path for a box on someone's LAN (see
//! `streamit-secure-transport`'s `lib.rs` for the full argument). Against
//! stock webpki roots every such server is simply untrusted, so the only
//! two ways to reach one are "verify nothing" — which is what
//! `danger_accept_invalid_certs` does, and which would make the TLS purely
//! decorative — or pin the identity on first contact and refuse anything
//! else afterwards. This module does the second.
//!
//! # One client per server, cached
//!
//! A [`TofuVerifier`] is bound to exactly one `server_id`, so the
//! `reqwest::Client` built around it is too. Clients are cached by
//! `server_id` and reused for the life of the process — `reqwest`'s own
//! guidance, and the reason connection/DNS/TLS state survives between
//! requests. `ApiClient` itself stays a small `Clone`-able value and just
//! looks its transport up.
//!
//! Because the cache outlives any single `PinStore::load`, a deliberate
//! re-pin has to evict it: see [`forget`], which the frontend's
//! `trust::repin` calls. Without that, a client would keep enforcing the
//! pin it was built with and the re-trust the user just confirmed would
//! appear to have done nothing.
//!
//! # Plain `http://` still works
//!
//! A pinned config is only reachable over TLS, and StreamIt's default
//! `local` mode serves plain HTTP (see the server's `net_setup::tls`).
//! Nothing here changes that: a `http://` base URL never negotiates TLS, so
//! the verifier is simply never consulted. The pinned client is used
//! unconditionally anyway, so there is one code path rather than a scheme
//! sniff that could disagree with the URL actually requested.
//!
//! # Until a pin store is configured
//!
//! [`use_pin_store`] must be called once at startup with the path to the
//! store. Until it is — and in this crate's own tests, which never call it
//! — every request falls back to a stock `reqwest::Client`. That fallback
//! is *not* a silent security downgrade for the desktop app: the app
//! configures the store before it builds its first `ApiClient`, and a
//! self-signed server would simply be rejected by the stock roots if it
//! somehow didn't.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use reqwest::Client;
use streamit_secure_transport::{
    client_config_for, normalize_server_id, Fingerprint, PinMismatch, PinStore, TofuVerifier,
};

/// Where the pinned-server store lives. Set once by the application; this
/// crate deliberately does not know the convention for a per-user config
/// directory (the frontend's `trust::pin_store_path` owns that, alongside
/// `server.json` and `client_prefs.json`).
static PIN_STORE_PATH: OnceLock<PathBuf> = OnceLock::new();

struct PinnedTransport {
    client: Client,
    verifier: std::sync::Arc<TofuVerifier>,
}

fn cache() -> &'static Mutex<HashMap<String, PinnedTransport>> {
    static CACHE: OnceLock<Mutex<HashMap<String, PinnedTransport>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Points this crate's native transport at `path` as the pinned-server
/// store. Call once, before the first request. Later calls are ignored
/// rather than racing — the first caller wins and the return value says
/// whether it was this one.
pub fn use_pin_store(path: PathBuf) -> bool {
    PIN_STORE_PATH.set(path).is_ok()
}

/// The pin-store key for a base URL. The same normalisation the frontend's
/// `trust` module uses, so both see one pin per server rather than two.
pub fn server_id_for(base_url: &str) -> String {
    normalize_server_id(base_url.trim().trim_end_matches('/'))
}

/// The most recent pin mismatch recorded while talking to `base_url`, if
/// any.
///
/// This is the authoritative signal, not the request error: `rustls`
/// flattens a custom verifier rejection into an opaque handshake failure by
/// the time `reqwest` hands it back, and `rustls::Error::source()` returns
/// `None`, so the error chain cannot be walked for it. Check this *first*
/// when a request fails, and only fall back to reporting an ordinary
/// connection problem when it is `None`.
pub fn last_mismatch(base_url: &str) -> Option<PinMismatch> {
    let id = server_id_for(base_url);
    let cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.get(&id)?.verifier.last_mismatch()
}

/// The fingerprint pinned on *this* run's first connection to `base_url`,
/// if that is what happened. `None` for a server that was already pinned.
/// The UI shows it once, non-blockingly, so someone who wants to compare it
/// out of band can.
pub fn newly_pinned(base_url: &str) -> Option<Fingerprint> {
    let id = server_id_for(base_url);
    let cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.get(&id)?.verifier.newly_pinned()
}

/// Drops the cached transport for `base_url` so the next request rebuilds
/// it from the pin store as it stands on disk *now*.
///
/// Must be called after any deliberate re-pin — see this module's doc
/// comment for what goes wrong otherwise.
pub fn forget(base_url: &str) {
    let id = server_id_for(base_url);
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
}

/// A stock `reqwest::Client`, shared. Used only before [`use_pin_store`]
/// has been called, and when building a pinned one fails.
fn fallback_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(Client::new)
}

/// The HTTP client to use for `base_url`: pinned when a pin store has been
/// configured, stock otherwise.
///
/// Returns an owned `Client` — `reqwest::Client` is an `Arc` internally, so
/// this clones a handle to the same pool rather than the pool itself, and
/// it lets the cache lock be released before the request is built.
///
/// A failure to build the pinned config (an unreadable or corrupt store,
/// most likely) is logged once per server and then degrades to the stock
/// client rather than taking every request down. A self-signed StreamIt
/// server is untrusted by stock roots, so this fails *closed* in practice —
/// the connection is refused, not silently accepted unverified.
pub fn client_for(base_url: &str) -> Client {
    let Some(store_path) = PIN_STORE_PATH.get() else {
        return fallback_client().clone();
    };
    let id = server_id_for(base_url);

    let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.get(&id) {
        return existing.client.clone();
    }

    match build_pinned(store_path.clone(), &id) {
        Ok(transport) => {
            let client = transport.client.clone();
            cache.insert(id, transport);
            client
        }
        Err(err) => {
            tracing::warn!(
                server = %id,
                error = %err,
                "could not build a certificate-pinning HTTP client; falling back to the \
                 system trust store, which will refuse a self-signed StreamIt server"
            );
            fallback_client().clone()
        }
    }
}

/// The pinned rustls config for `base_url`, for transports other than this
/// crate's HTTP client — the player's experimental HTTP/3 media path. Same
/// pin store and verifier, so a server trusted over HTTPS is trusted here
/// and a changed certificate is refused here too. `None` when no pin store
/// is configured or it can't be read.
pub fn pinned_rustls_config(base_url: &str) -> Option<rustls::ClientConfig> {
    let store_path = PIN_STORE_PATH.get()?.clone();
    let pins = PinStore::load(store_path).ok()?.shared();
    client_config_for(&server_id_for(base_url), pins).ok().map(|(config, _)| config)
}

fn build_pinned(store_path: PathBuf, server_id: &str) -> Result<PinnedTransport, String> {
    let pins = PinStore::load(store_path)
        .map_err(|err| err.to_string())?
        .shared();
    let (tls, verifier) = client_config_for(server_id, pins).map_err(|err| err.to_string())?;
    let client = Client::builder()
        .use_preconfigured_tls(tls)
        .build()
        .map_err(|err| err.to_string())?;
    Ok(PinnedTransport { client, verifier })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both this crate and the frontend's `trust` module key the same
    /// store; if they normalised differently a server would be pinned
    /// twice and the wizard's "already trusted" answer would not apply to
    /// real API traffic.
    #[test]
    fn the_pin_key_ignores_a_trailing_slash_and_case() {
        assert_eq!(
            server_id_for("https://Media.LAN:8443/"),
            server_id_for("https://media.lan:8443")
        );
    }

    /// With no store configured (this crate's tests, and the browser build)
    /// every request still has a transport.
    #[test]
    fn there_is_always_a_client() {
        let _ = client_for("http://127.0.0.1:8080");
    }

    /// Evicting a server that was never cached is a no-op, not a panic —
    /// `trust::repin` calls it unconditionally.
    #[test]
    fn forgetting_an_unknown_server_is_harmless() {
        forget("https://never-seen.invalid");
    }
}
