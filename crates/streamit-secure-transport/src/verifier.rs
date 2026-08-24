//! Client side: the trust-on-first-use certificate verifier and the
//! `rustls::ClientConfig` built around it.
//!
//! # Wiring this in (for the integration pass)
//!
//! ```ignore
//! let pins = PinStore::load(client_data_dir.join(PIN_STORE_FILE_NAME))?.shared();
//! let (tls, verifier) = client_config_for(&server_id, pins.clone())?;
//!
//! let http = reqwest::ClientBuilder::new()
//!     .use_preconfigured_tls(tls)
//!     .build()?;
//!
//! match http.get(url).send().await {
//!     Ok(response) => { /* if verifier.newly_pinned().is_some(), show the fingerprint */ }
//!     Err(e) => match verifier.last_mismatch() {
//!         Some(mismatch) => show_identity_changed_screen(mismatch), // loud, blocking
//!         None => show_ordinary_connection_error(e),
//!     },
//! }
//! ```
//!
//! Two things the integration must get right:
//!
//! 1. **One verifier per server, not one per process.** The verifier is bound
//!    to a single `server_id` at construction, because a `ServerCertVerifier`
//!    is handed only the certificate and the SNI name — not "which of the
//!    user's servers am I dialling". Build a `ClientConfig` per server
//!    connection (cheap; the expensive part is the handshake) rather than
//!    sharing one across servers.
//! 2. **Check `newly_pinned()` after a successful first connect** so the UI
//!    can show the fingerprint it just trusted. This is the "you can verify
//!    out of band if you want to" affordance; it must never block the
//!    connection.

use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};

use crate::error::{PinMismatch, TransportError};
use crate::fingerprint::Fingerprint;
use crate::pin_store::{normalize_server_id, SharedPinStore};

/// The cryptography backend every config in this crate is built with.
///
/// Resolved explicitly rather than via `ClientConfig::builder()`'s implicit
/// lookup. Cargo feature unification across this workspace compiles *both*
/// rustls providers (`ring`, pulled in by `crates/server`; `aws-lc-rs`,
/// pulled in by whatever takes rustls with default features) into one shared
/// rustls build, and in that situation rustls 0.23 refuses to guess — the
/// implicit path panics on first use unless a process-global provider has
/// been installed. `crates/server` does install one at startup, but this
/// crate must also work in a client process and in `cargo test`, where
/// nothing has.
///
/// So: use the process-global provider if one was installed (respecting the
/// server's existing `install_default` call), otherwise fall back to `ring`
/// directly. Never panics either way.
pub fn crypto_provider() -> Arc<CryptoProvider> {
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()))
}

/// What to do when a server has no pin yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TofuPolicy {
    /// Record the presented certificate and accept it. The default, and the
    /// thing that makes "the user configures nothing but a port" possible.
    #[default]
    TrustOnFirstUse,
    /// Refuse to connect to a server that is not already pinned.
    ///
    /// For a hardened deployment where pairing happened through some other
    /// channel, or for re-connect paths that should never be able to silently
    /// establish new trust (e.g. a background sync task, which has no user
    /// present to eyeball a fingerprint).
    RequirePinned,
}

/// Verifies a server certificate against the pin recorded for one specific
/// server, pinning it on first sight.
///
/// # What this deliberately does not check
///
/// * **Hostname / SAN matching.** The identity here is the key, not the name.
///   Enforcing names would break exactly the cases this design exists to
///   support: the same server reached as a LAN IP, as an mDNS `.local` name,
///   and as some other address over the user's own VPN, none of which the
///   server can know in advance to list in its certificate.
/// * **Chain building to a trust anchor.** There is no CA by construction; the
///   certificate is self-signed and `intermediates` is always empty.
/// * **`notBefore`/`notAfter`.** A pinned key does not become untrustworthy
///   because a date passed, and with no renewal mechanism an expiry check
///   would only convert a working setup into a total outage on a fixed date.
///   See [`crate::IdentityOptions::validity_days`].
///
/// What *is* checked is the only thing that carries information here: the
/// certificate hashes to the value this client recorded the first time, and
/// the peer proves possession of the matching private key (the signature
/// checks below, which use the real webpki/`ring` verification path — they
/// are not stubbed, and stubbing them would defeat pinning entirely by
/// letting anyone replay a copy of the server's public certificate).
#[derive(Debug)]
pub struct TofuVerifier {
    server_id: String,
    pins: SharedPinStore,
    policy: TofuPolicy,
    provider: Arc<CryptoProvider>,
    /// Set when a handshake is rejected for a fingerprint mismatch, so the UI
    /// can distinguish "someone may be intercepting this" from "the server is
    /// offline" without unwrapping somebody else's error chain.
    last_mismatch: Mutex<Option<PinMismatch>>,
    /// Set when this verifier established a *new* pin, so the UI can show the
    /// fingerprint it just decided to trust.
    newly_pinned: Mutex<Option<Fingerprint>>,
}

impl TofuVerifier {
    /// A verifier for one server, with [`TofuPolicy::TrustOnFirstUse`].
    pub fn new(server_id: &str, pins: SharedPinStore) -> Arc<Self> {
        Self::with_policy(server_id, pins, TofuPolicy::default())
    }

    /// A verifier for one server with an explicit policy.
    pub fn with_policy(server_id: &str, pins: SharedPinStore, policy: TofuPolicy) -> Arc<Self> {
        Arc::new(Self {
            server_id: normalize_server_id(server_id),
            pins,
            policy,
            provider: crypto_provider(),
            last_mismatch: Mutex::new(None),
            newly_pinned: Mutex::new(None),
        })
    }

    /// The server id this verifier is bound to.
    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    /// The mismatch that caused the most recent rejection, if any.
    ///
    /// This is the reliable way to detect the case — unlike
    /// [`crate::error::find_pin_mismatch`], it does not depend on every HTTP
    /// layer in between preserving the error chain.
    pub fn last_mismatch(&self) -> Option<PinMismatch> {
        self.last_mismatch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Clears the recorded mismatch (call before a retry so a stale value
    /// cannot be mistaken for a fresh rejection).
    pub fn clear_last_mismatch(&self) {
        *self.last_mismatch.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// The fingerprint this verifier pinned on a first connection, if it did.
    /// Show it to the user; do not make them confirm it.
    pub fn newly_pinned(&self) -> Option<Fingerprint> {
        *self.newly_pinned.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The decision logic, factored out of the trait method so tests can call
    /// it directly with a certificate built by `rcgen` — no socket needed.
    fn check(&self, presented: Fingerprint) -> Result<(), TransportError> {
        // One lock for the whole decision: two connections racing on a first
        // connect must not both conclude they are the first and both write.
        let mut pins = self.pins.lock().unwrap_or_else(|e| e.into_inner());

        match pins.get(&self.server_id).map(|entry| entry.fingerprint) {
            Some(pinned) if pinned == presented => {
                if pins.touch(&self.server_id) {
                    // A failed "last seen" update is not worth failing a
                    // connection over — the pin itself is unchanged and still
                    // on disk. Log and carry on.
                    if let Err(e) = pins.save() {
                        tracing::warn!(
                            server_id = %self.server_id,
                            error = %e,
                            "could not update the last-seen time in the pinned-server store"
                        );
                    }
                }
                Ok(())
            }
            Some(pinned) => {
                let mismatch = PinMismatch {
                    server_id: self.server_id.clone(),
                    pinned,
                    presented,
                };
                tracing::error!(
                    server_id = %self.server_id,
                    pinned = %pinned,
                    presented = %presented,
                    "REFUSED: the server presented a certificate that does not match the pinned one"
                );
                *self
                    .last_mismatch
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(mismatch.clone());
                Err(mismatch.into())
            }
            None => match self.policy {
                TofuPolicy::RequirePinned => Err(TransportError::NotPinned {
                    server_id: self.server_id.clone(),
                }),
                TofuPolicy::TrustOnFirstUse => {
                    pins.pin(&self.server_id, presented);
                    // Fail the connection if the pin cannot be persisted.
                    // Continuing would leave the client permanently in
                    // "first use" mode: every later connection would accept
                    // whatever certificate it was handed, so an attacker who
                    // shows up on day thirty would be treated exactly like
                    // the legitimate server. A broken pin file is a security
                    // problem, not a cosmetic one.
                    pins.save()?;
                    tracing::info!(
                        server_id = %self.server_id,
                        fingerprint = %presented,
                        "trust on first use: pinned this server's certificate"
                    );
                    *self.newly_pinned.lock().unwrap_or_else(|e| e.into_inner()) = Some(presented);
                    Ok(())
                }
            },
        }
    }
}

/// Carries a [`TransportError`] into `rustls::CertificateError::Other`, with
/// a `Debug` impl that renders the *human* message.
///
/// Not gratuitous: `rustls::Error`'s own `Display` formats an
/// `InvalidCertificate` payload with `{:?}`, not `{}`. Handing rustls a bare
/// `TransportError` therefore produces
/// `invalid peer certificate: Other(OtherError(PinMismatch(PinMismatch { .. })))`
/// — a struct dump — in every log line and every UI that stringifies the
/// error, while the carefully-worded explanation is never seen. Rendering the
/// `Display` text from `Debug` is what actually gets it through.
///
/// `source()` still exposes the real `TransportError`, so
/// [`crate::error::find_pin_mismatch`] can walk past this wrapper.
struct LoudPayload(TransportError);

impl std::fmt::Debug for LoudPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::fmt::Display for LoudPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for LoudPayload {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl ServerCertVerifier for TofuVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = Fingerprint::of_certificate(end_entity);

        match self.check(presented) {
            Ok(()) => Ok(ServerCertVerified::assertion()),
            // Wrapped in `CertificateError::Other` so the concrete
            // `PinMismatch`/`TransportError` survives as far down the error
            // chain as the layers above bother to preserve, and so the
            // explanation ends up in whatever string a generic HTTP error
            // eventually renders. `last_mismatch()` remains the dependable
            // signal; this is belt and braces.
            Err(e) => Err(rustls::Error::InvalidCertificate(CertificateError::Other(
                rustls::OtherError(Arc::new(LoudPayload(e))),
            ))),
        }
    }

    /// TLS 1.2 is never negotiated by the configs this crate builds (they are
    /// pinned to `TLS13`), so this is unreachable in practice. It is still
    /// implemented properly rather than left as `unimplemented!()` — the
    /// verifier is a public type someone could reasonably plug into a
    /// differently-built config, and an accidentally-permissive or panicking
    /// signature check there would be a real vulnerability.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Builds a TLS 1.3-only `ClientConfig` that authenticates the server with
/// `verifier`.
pub fn client_config(verifier: Arc<TofuVerifier>) -> Result<ClientConfig, TransportError> {
    let mut config = ClientConfig::builder_with_provider(crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        // `dangerous()` is rustls making sure a custom verifier is a
        // deliberate act. It is deliberate: the whole design replaces CA
        // validation with key pinning, which for this threat model is
        // stronger, not weaker — a pinned client rejects a certificate that
        // any public CA would happily have issued.
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = crate::alpn_vec();
    Ok(config)
}

/// The common case: a config plus the verifier it was built with, so the
/// caller can query [`TofuVerifier::last_mismatch`] and
/// [`TofuVerifier::newly_pinned`] after the connection attempt.
pub fn client_config_for(
    server_id: &str,
    pins: SharedPinStore,
) -> Result<(ClientConfig, Arc<TofuVerifier>), TransportError> {
    let verifier = TofuVerifier::new(server_id, pins);
    let config = client_config(verifier.clone())?;
    Ok((config, verifier))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::ServerIdentity;
    use crate::pin_store::{PinStore, PIN_STORE_FILE_NAME};
    use rustls::pki_types::pem::PemObject;

    /// Builds a real self-signed identity and returns the certificate exactly
    /// as it would appear on the wire, plus its fingerprint.
    fn wire_certificate(dir: &std::path::Path) -> (CertificateDer<'static>, Fingerprint) {
        let identity = ServerIdentity::load_or_generate(dir).expect("identity");
        let der = CertificateDer::from_pem_slice(identity.certificate_pem().as_bytes())
            .expect("parse the PEM back into DER");
        let fingerprint = identity.fingerprint();
        assert_eq!(
            Fingerprint::of_certificate(&der),
            fingerprint,
            "the fingerprint the server reports must equal the hash of the certificate it sends"
        );
        (der, fingerprint)
    }

    fn verifier_over_empty_store(server_id: &str, dir: &std::path::Path) -> Arc<TofuVerifier> {
        let pins = PinStore::load(dir.join(PIN_STORE_FILE_NAME))
            .expect("load")
            .shared();
        TofuVerifier::new(server_id, pins)
    }

    fn verify(verifier: &TofuVerifier, cert: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        verifier
            .verify_server_cert(
                cert,
                &[],
                &ServerName::try_from("streamit.invalid").expect("server name"),
                &[],
                UnixTime::now(),
            )
            .map(|_| ())
    }

    #[test]
    fn a_first_connection_pins_the_certificate_and_persists_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (cert, fingerprint) = wire_certificate(&dir.path().join("server"));
        let pin_path = dir.path().join(PIN_STORE_FILE_NAME);
        let pins = PinStore::load(&pin_path).expect("load").shared();
        let verifier = TofuVerifier::new("media.local:8443", pins);

        verify(&verifier, &cert).expect("first connection should be accepted");

        assert_eq!(verifier.newly_pinned(), Some(fingerprint));
        assert!(verifier.last_mismatch().is_none());

        let reloaded = PinStore::load(&pin_path).expect("reload from disk");
        assert_eq!(
            reloaded.get("media.local:8443").expect("pinned").fingerprint,
            fingerprint,
            "the pin must survive a process restart, or every connection is a first connection"
        );
    }

    #[test]
    fn a_matching_certificate_verifies_on_later_connections() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (cert, fingerprint) = wire_certificate(&dir.path().join("server"));
        let pin_path = dir.path().join(PIN_STORE_FILE_NAME);

        // First connection, one "process".
        let first = TofuVerifier::new("s", PinStore::load(&pin_path).expect("load").shared());
        verify(&first, &cert).expect("first connection");

        // A second, independent verifier reading the same file — this is the
        // real "app restarted" path, not a shared in-memory cache.
        let second = TofuVerifier::new("s", PinStore::load(&pin_path).expect("reload").shared());
        verify(&second, &cert).expect("a matching certificate must verify");

        assert!(
            second.newly_pinned().is_none(),
            "an already-pinned server is not a first use"
        );
        assert!(second.last_mismatch().is_none());
        assert_eq!(
            PinStore::load(&pin_path).expect("reload").get("s").expect("pin").fingerprint,
            fingerprint
        );
    }

    #[test]
    fn a_mismatched_certificate_is_rejected_with_the_specific_mismatch_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (real_cert, real_fingerprint) = wire_certificate(&dir.path().join("real-server"));
        let (impostor_cert, impostor_fingerprint) = wire_certificate(&dir.path().join("impostor"));
        assert_ne!(real_fingerprint, impostor_fingerprint);

        let pin_path = dir.path().join(PIN_STORE_FILE_NAME);
        let verifier = TofuVerifier::new("s", PinStore::load(&pin_path).expect("load").shared());
        verify(&verifier, &real_cert).expect("pin the real server");

        let error = verify(&verifier, &impostor_cert)
            .expect_err("a different certificate must not be accepted");

        // The typed signal the UI branches on.
        let mismatch = verifier
            .last_mismatch()
            .expect("the mismatch must be recorded for the UI");
        assert_eq!(mismatch.server_id, "s");
        assert_eq!(mismatch.pinned, real_fingerprint);
        assert_eq!(mismatch.presented, impostor_fingerprint);

        // The same information also survives inside the rustls error, both as
        // a downcastable value and in the rendered text.
        assert!(matches!(
            error,
            rustls::Error::InvalidCertificate(CertificateError::Other(_))
        ));
        let found = crate::error::find_pin_mismatch(&error).expect("recoverable from the chain");
        assert_eq!(found, &mismatch);
        let rendered = error.to_string();
        assert!(rendered.contains("HAS CHANGED"), "got: {rendered}");
        assert!(rendered.contains(&real_fingerprint.to_string()));
        assert!(rendered.contains(&impostor_fingerprint.to_string()));

        // And the stored pin is untouched — a rejected handshake must never
        // overwrite the good pin with the attacker's.
        assert_eq!(
            PinStore::load(&pin_path).expect("reload").get("s").expect("pin").fingerprint,
            real_fingerprint
        );
    }

    #[test]
    fn a_deliberate_repin_lets_a_rotated_server_back_in() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (old_cert, _) = wire_certificate(&dir.path().join("old"));
        let (new_cert, new_fingerprint) = wire_certificate(&dir.path().join("new"));
        let pin_path = dir.path().join(PIN_STORE_FILE_NAME);

        let pins = PinStore::load(&pin_path).expect("load").shared();
        let verifier = TofuVerifier::new("s", pins.clone());
        verify(&verifier, &old_cert).expect("pin the old identity");
        verify(&verifier, &new_cert).expect_err("the rotated identity must be refused first");

        // What the UI does after the user reads both fingerprints and agrees.
        {
            let mut guard = pins.lock().expect("lock");
            guard.repin("s", new_fingerprint);
            guard.save().expect("save");
        }

        let after = TofuVerifier::new("s", PinStore::load(&pin_path).expect("reload").shared());
        verify(&after, &new_cert).expect("the re-pinned identity must now verify");
    }

    #[test]
    fn require_pinned_refuses_an_unknown_server_instead_of_trusting_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (cert, _) = wire_certificate(&dir.path().join("server"));
        let pin_path = dir.path().join(PIN_STORE_FILE_NAME);
        let verifier = TofuVerifier::with_policy(
            "s",
            PinStore::load(&pin_path).expect("load").shared(),
            TofuPolicy::RequirePinned,
        );

        verify(&verifier, &cert).expect_err("an unpinned server must be refused under this policy");

        assert!(
            PinStore::load(&pin_path).expect("reload").is_empty(),
            "a refused connection must not have written a pin"
        );
        assert!(
            verifier.last_mismatch().is_none(),
            "'never pinned' is not a mismatch and must not be reported as an attack"
        );
    }

    #[test]
    fn pins_are_scoped_per_server_id() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (cert_a, fp_a) = wire_certificate(&dir.path().join("a"));
        let (cert_b, fp_b) = wire_certificate(&dir.path().join("b"));
        let pin_path = dir.path().join(PIN_STORE_FILE_NAME);
        let pins = PinStore::load(&pin_path).expect("load").shared();

        verify(&TofuVerifier::new("server-a", pins.clone()), &cert_a).expect("pin a");
        verify(&TofuVerifier::new("server-b", pins.clone()), &cert_b).expect("pin b");

        // Server B's certificate must not satisfy server A's pin.
        verify(&TofuVerifier::new("server-a", pins.clone()), &cert_b)
            .expect_err("one server's certificate must not authenticate another");

        let reloaded = PinStore::load(&pin_path).expect("reload");
        assert_eq!(reloaded.get("server-a").expect("a").fingerprint, fp_a);
        assert_eq!(reloaded.get("server-b").expect("b").fingerprint, fp_b);
    }

    #[test]
    fn the_client_config_carries_the_shared_alpn_list() {
        let dir = tempfile::tempdir().expect("temp dir");
        let verifier = verifier_over_empty_store("s", dir.path());

        let config = client_config(verifier).expect("client config");

        assert_eq!(config.alpn_protocols, crate::alpn_vec());
        // rustls keeps its supported-version set private, so "TLS 1.3 only"
        // is asserted where it is actually observable: the loopback handshake
        // in `tests/handshake.rs` checks the negotiated protocol version.
    }

    #[test]
    fn clearing_the_recorded_mismatch_works() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (real, _) = wire_certificate(&dir.path().join("real"));
        let (fake, _) = wire_certificate(&dir.path().join("fake"));
        let verifier = verifier_over_empty_store("s", dir.path());

        verify(&verifier, &real).expect("pin");
        verify(&verifier, &fake).expect_err("reject");
        assert!(verifier.last_mismatch().is_some());

        verifier.clear_last_mismatch();

        assert!(verifier.last_mismatch().is_none());
    }
}
