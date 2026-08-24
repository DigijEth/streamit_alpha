//! Server side: the long-lived self-signed identity, and the
//! `rustls::ServerConfig` / `tokio_rustls::TlsAcceptor` built from it.
//!
//! # Wiring this in (for the integration pass)
//!
//! ```ignore
//! // once, at startup, after the data directory is known:
//! let identity = ServerIdentity::load_or_generate(data_dir.join("tls"))?;
//! tracing::info!(fingerprint = %identity.fingerprint(), "TLS identity ready");
//! let acceptor = identity.tls_acceptor()?;      // hand to the listener loop
//! // ...or, with axum-server:
//! //   axum_server::bind_rustls(addr, RustlsConfig::from_config(Arc::new(identity.server_config()?)))
//! ```
//!
//! Expose `identity.fingerprint().to_string()` through the admin API so the
//! admin UI can display it for out-of-band verification.
//!
//! `<dir>` intentionally defaults to nothing — the caller passes the
//! directory. Passing `<data_dir>/tls` makes this crate read and write the
//! exact same `cert.pem`/`key.pem` the server's existing
//! `net_setup::tls::ensure_self_signed_cert` already produces, so switching
//! over does not invalidate an already-deployed server's identity.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use time::{Duration, OffsetDateTime};
use tokio_rustls::TlsAcceptor;

use crate::error::TransportError;
use crate::fingerprint::Fingerprint;
use crate::persist::{read_optional, write_atomically};
use crate::verifier::crypto_provider;

/// Filename of the certificate inside the identity directory.
pub const CERT_FILE_NAME: &str = "cert.pem";
/// Filename of the private key inside the identity directory.
pub const KEY_FILE_NAME: &str = "key.pem";

/// Knobs for the *first* generation of an identity. Once a keypair exists on
/// disk none of these have any effect — changing them cannot rewrite an
/// identity that clients have already pinned.
#[derive(Debug, Clone)]
pub struct IdentityOptions {
    /// Subject alternative names baked into the certificate.
    ///
    /// **These are decorative as far as this crate's own client is
    /// concerned**: [`crate::TofuVerifier`] identifies the server by pinned
    /// key and ignores names entirely, which is what lets a user reach the
    /// same server as `192.168.1.20`, `10.8.0.3` over their own VPN, and
    /// `media.local` without any of them being listed here. They exist for
    /// the *other* client: a web browser opening the admin UI, which does
    /// check names and will complain about a mismatch on top of the
    /// self-signed warning it already shows.
    pub subject_alt_names: Vec<String>,

    /// CN in the subject. Cosmetic — it shows up in browser certificate
    /// viewers and in `openssl x509 -text`.
    pub common_name: String,

    /// How long the certificate claims to be valid.
    ///
    /// Deliberately very long (default ~10 years). There is no CA and no
    /// renewal mechanism here, so an expiry is not a security control, it is
    /// a scheduled outage: the day it passes, every pinned client would break
    /// at once with no automated recovery. [`crate::TofuVerifier`] therefore
    /// does not enforce `notAfter` at all (identity is the pinned key, not
    /// the calendar), but browsers hitting the admin UI do, hence a date far
    /// enough out to be somebody else's problem.
    ///
    /// Known wrinkle on record: Apple and Chrome cap *publicly trusted*
    /// certificates at ~398 days. That policy applies to certificates
    /// chaining to a root in the system trust store, not to a self-signed one
    /// the user manually accepted, so it does not bite here — but if the
    /// admin UI is ever fronted by a real CA-issued certificate, this value
    /// is not the one to copy.
    pub validity_days: u32,
}

impl Default for IdentityOptions {
    fn default() -> Self {
        Self {
            subject_alt_names: vec![
                "localhost".to_string(),
                "127.0.0.1".to_string(),
                "::1".to_string(),
            ],
            common_name: "StreamIt Server".to_string(),
            validity_days: 3650,
        }
    }
}

impl IdentityOptions {
    /// Adds subject alt names on top of the defaults (a LAN hostname, a
    /// static LAN IP, a dynamic-DNS name, ...). Duplicates are dropped.
    pub fn with_subject_alt_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for name in names {
            let name = name.into();
            if !self.subject_alt_names.contains(&name) {
                self.subject_alt_names.push(name);
            }
        }
        self
    }
}

/// The server's persisted TLS identity: one self-signed certificate and its
/// private key, plus the fingerprint clients pin.
#[derive(Debug)]
pub struct ServerIdentity {
    cert_pem: String,
    cert_chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    fingerprint: Fingerprint,
    dir: PathBuf,
}

impl ServerIdentity {
    /// Loads `<dir>/cert.pem` + `<dir>/key.pem`, generating them first if
    /// either is missing.
    ///
    /// Reusing an existing pair is the whole point — regenerating on every
    /// start would make every client see a fingerprint mismatch on every
    /// start, i.e. would train users to click through the one warning that
    /// matters.
    pub fn load_or_generate(dir: impl AsRef<Path>) -> Result<Self, TransportError> {
        Self::load_or_generate_with(dir, &IdentityOptions::default())
    }

    /// [`Self::load_or_generate`] with non-default generation options. The
    /// options apply only if nothing is on disk yet.
    pub fn load_or_generate_with(
        dir: impl AsRef<Path>,
        options: &IdentityOptions,
    ) -> Result<Self, TransportError> {
        let dir = dir.as_ref().to_path_buf();
        let cert_path = dir.join(CERT_FILE_NAME);
        let key_path = dir.join(KEY_FILE_NAME);

        let cert_bytes = read_optional(&cert_path)?;
        let key_bytes = read_optional(&key_path)?;

        match (cert_bytes, key_bytes) {
            (Some(cert), Some(key)) => {
                let identity = Self::from_pem(&dir, cert, key)?;
                tracing::debug!(
                    dir = %dir.display(),
                    fingerprint = %identity.fingerprint,
                    "loaded existing TLS identity"
                );
                Ok(identity)
            }
            // A half-present pair is never something to paper over: the
            // surviving half is useless without its partner, and quietly
            // generating a replacement pair would change the server's
            // identity without anyone asking.
            (Some(_), None) => Err(TransportError::MalformedIdentity {
                path: dir,
                detail: format!("{CERT_FILE_NAME} exists but {KEY_FILE_NAME} is missing"),
            }),
            (None, Some(_)) => Err(TransportError::MalformedIdentity {
                path: dir,
                detail: format!("{KEY_FILE_NAME} exists but {CERT_FILE_NAME} is missing"),
            }),
            (None, None) => {
                let identity = Self::generate(&dir, options)?;
                tracing::info!(
                    dir = %dir.display(),
                    fingerprint = %identity.fingerprint,
                    "generated a new TLS identity"
                );
                Ok(identity)
            }
        }
    }

    /// Mints a brand-new identity and overwrites whatever is in `dir`.
    ///
    /// **Every client that has already pinned this server will refuse to
    /// connect afterwards** until its user deliberately re-pins. Never call
    /// this as error recovery; it exists for an explicit operator-initiated
    /// "rotate the server key" action (e.g. after a suspected key
    /// compromise), where breaking every client is the intended outcome.
    pub fn regenerate(
        dir: impl AsRef<Path>,
        options: &IdentityOptions,
    ) -> Result<Self, TransportError> {
        let dir = dir.as_ref().to_path_buf();
        tracing::warn!(
            dir = %dir.display(),
            "rotating the server TLS identity; every already-paired client will report a \
             fingerprint mismatch until it re-pins"
        );
        Self::generate(&dir, options)
    }

    fn generate(dir: &Path, options: &IdentityOptions) -> Result<Self, TransportError> {
        let mut params = rcgen::CertificateParams::new(options.subject_alt_names.clone())?;

        let mut distinguished_name = rcgen::DistinguishedName::new();
        distinguished_name.push(rcgen::DnType::CommonName, options.common_name.clone());
        params.distinguished_name = distinguished_name;

        // Backdated an hour so a client whose clock is slightly behind the
        // server's does not reject a certificate that was valid the moment it
        // was written. (This crate's own verifier ignores validity, but the
        // browser opening the admin UI does not, and "generated 30 seconds
        // ago, not valid yet" is a genuinely confusing first-run failure.)
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::hours(1);
        params.not_after = now + Duration::days(i64::from(options.validity_days));

        let key_pair = rcgen::KeyPair::generate()?;
        let certificate = params.self_signed(&key_pair)?;

        let cert_pem = certificate.pem();
        let key_pem = key_pair.serialize_pem();

        write_atomically(&dir.join(CERT_FILE_NAME), cert_pem.as_bytes(), false)?;
        write_atomically(&dir.join(KEY_FILE_NAME), key_pem.as_bytes(), true)?;

        Self::from_pem(dir, cert_pem.into_bytes(), key_pem.into_bytes())
    }

    fn from_pem(dir: &Path, cert: Vec<u8>, key: Vec<u8>) -> Result<Self, TransportError> {
        let cert_path = dir.join(CERT_FILE_NAME);
        let key_path = dir.join(KEY_FILE_NAME);

        let cert_pem = String::from_utf8(cert).map_err(|_| TransportError::MalformedIdentity {
            path: cert_path.clone(),
            detail: "not valid UTF-8, so not a PEM file".to_string(),
        })?;

        let cert_chain = rustls_pemfile::certs(&mut cert_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| TransportError::MalformedIdentity {
                path: cert_path.clone(),
                detail: format!("could not parse as PEM certificates: {e}"),
            })?;

        let leaf = cert_chain
            .first()
            .ok_or_else(|| TransportError::MalformedIdentity {
                path: cert_path.clone(),
                detail: "contains no CERTIFICATE block".to_string(),
            })?;
        let fingerprint = Fingerprint::of_certificate(leaf);

        let key = rustls_pemfile::private_key(&mut key.as_slice())
            .map_err(|e| TransportError::MalformedIdentity {
                path: key_path.clone(),
                detail: format!("could not parse as a PEM private key: {e}"),
            })?
            .ok_or_else(|| TransportError::MalformedIdentity {
                path: key_path,
                detail: "contains no PRIVATE KEY block".to_string(),
            })?;

        Ok(Self {
            cert_pem,
            cert_chain,
            key,
            fingerprint,
            dir: dir.to_path_buf(),
        })
    }

    /// The fingerprint clients pin. Show this in the admin UI.
    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }

    /// The certificate in PEM form — useful for an "export/inspect" affordance
    /// and for tests. The private key is deliberately not exposed.
    pub fn certificate_pem(&self) -> &str {
        &self.cert_pem
    }

    /// Directory the identity was loaded from / written to.
    pub fn directory(&self) -> &Path {
        &self.dir
    }

    /// Path of the certificate file, for tooling that wants the PEM directly.
    pub fn certificate_path(&self) -> PathBuf {
        self.dir.join(CERT_FILE_NAME)
    }

    /// Path of the private key file.
    pub fn key_path(&self) -> PathBuf {
        self.dir.join(KEY_FILE_NAME)
    }

    /// Builds a TLS 1.3-only `rustls::ServerConfig` with ALPN set for
    /// `h2`/`http/1.1`.
    ///
    /// No client certificate is requested: see the crate docs for why mutual
    /// TLS is out of scope (it would put a per-device enrollment step in front
    /// of "the user configures nothing but a port").
    pub fn server_config(&self) -> Result<ServerConfig, TransportError> {
        let mut config = ServerConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(self.cert_chain.clone(), self.key.clone_key())?;
        config.alpn_protocols = crate::alpn_vec();
        Ok(config)
    }

    /// [`Self::server_config`] wrapped in a `tokio_rustls::TlsAcceptor`, the
    /// form a tokio listener loop wants.
    pub fn tls_acceptor(&self) -> Result<TlsAcceptor, TransportError> {
        Ok(TlsAcceptor::from(Arc::new(self.server_config()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_an_identity_on_first_use() {
        let dir = tempfile::tempdir().expect("temp dir");

        let identity = ServerIdentity::load_or_generate(dir.path()).expect("generate");

        assert!(identity.certificate_path().is_file());
        assert!(identity.key_path().is_file());
        assert!(identity.certificate_pem().contains("BEGIN CERTIFICATE"));
        assert_eq!(identity.fingerprint().to_string().len(), 95);
    }

    #[test]
    fn fingerprint_is_stable_across_reloads() {
        let dir = tempfile::tempdir().expect("temp dir");

        let first = ServerIdentity::load_or_generate(dir.path()).expect("generate");
        let second = ServerIdentity::load_or_generate(dir.path()).expect("reload");
        let third = ServerIdentity::load_or_generate(dir.path()).expect("reload again");

        assert_eq!(
            first.fingerprint(),
            second.fingerprint(),
            "reloading a persisted identity must not change the fingerprint — every pinned \
             client depends on it"
        );
        assert_eq!(first.fingerprint(), third.fingerprint());
        assert_eq!(first.certificate_pem(), second.certificate_pem());
    }

    #[test]
    fn distinct_directories_get_distinct_identities() {
        let a = tempfile::tempdir().expect("temp dir a");
        let b = tempfile::tempdir().expect("temp dir b");

        let one = ServerIdentity::load_or_generate(a.path()).expect("generate a");
        let two = ServerIdentity::load_or_generate(b.path()).expect("generate b");

        assert_ne!(one.fingerprint(), two.fingerprint());
    }

    #[test]
    fn regenerate_replaces_the_identity() {
        let dir = tempfile::tempdir().expect("temp dir");

        let before = ServerIdentity::load_or_generate(dir.path()).expect("generate");
        let after =
            ServerIdentity::regenerate(dir.path(), &IdentityOptions::default()).expect("rotate");
        let reloaded = ServerIdentity::load_or_generate(dir.path()).expect("reload");

        assert_ne!(before.fingerprint(), after.fingerprint());
        assert_eq!(
            after.fingerprint(),
            reloaded.fingerprint(),
            "the rotated identity must be the one that persists"
        );
    }

    #[test]
    fn a_half_present_pair_is_an_error_not_a_silent_regeneration() {
        let dir = tempfile::tempdir().expect("temp dir");
        let identity = ServerIdentity::load_or_generate(dir.path()).expect("generate");
        std::fs::remove_file(identity.key_path()).expect("remove key");

        let result = ServerIdentity::load_or_generate(dir.path());

        assert!(matches!(
            result,
            Err(TransportError::MalformedIdentity { .. })
        ));
    }

    #[test]
    fn a_corrupt_certificate_is_an_error_not_a_silent_regeneration() {
        let dir = tempfile::tempdir().expect("temp dir");
        let identity = ServerIdentity::load_or_generate(dir.path()).expect("generate");
        std::fs::write(identity.certificate_path(), b"-----BEGIN NONSENSE-----\n").expect("clobber");

        let result = ServerIdentity::load_or_generate(dir.path());

        assert!(matches!(
            result,
            Err(TransportError::MalformedIdentity { .. })
        ));
    }

    #[test]
    fn builds_a_usable_tls13_server_config() {
        let dir = tempfile::tempdir().expect("temp dir");
        let identity = ServerIdentity::load_or_generate(dir.path()).expect("generate");

        let config = identity.server_config().expect("server config");

        assert_eq!(config.alpn_protocols, crate::alpn_vec());
        // A ServerConfig that accepted the cert/key pair proves they match;
        // rustls rejects a mismatched pair at build time.
        identity.tls_acceptor().expect("acceptor");
    }

    #[test]
    fn extra_subject_alt_names_are_deduplicated() {
        let options = IdentityOptions::default()
            .with_subject_alt_names(["media.local", "192.168.1.20", "localhost"]);

        assert_eq!(
            options.subject_alt_names,
            vec!["localhost", "127.0.0.1", "::1", "media.local", "192.168.1.20"]
        );
    }
}
