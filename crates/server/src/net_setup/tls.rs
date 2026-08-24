//! TLS material for [`config::ServerMode::External`] — resolution *and*
//! the `rustls` server config the listener is actually built from.
//!
//! # Which listener does what
//!
//! `main.rs` binds exactly one listener, and its scheme is decided by the
//! *effective* server mode:
//!
//! * [`config::ServerMode::Local`] — **plain HTTP, no TLS at all.** This is
//!   the mode that serves the browser-hosted web admin UI on a LAN, and it
//!   stays plain deliberately: the only certificate available in that mode
//!   is self-signed, and a browser meeting a self-signed certificate shows
//!   a full-page interstitial that an admin has to click through on every
//!   new device. Trading a real security boundary for a warning people are
//!   trained to dismiss buys nothing. The desktop client's TOFU pinning
//!   ([`streamit_secure_transport`]) does not apply here either — it is a
//!   property of the client's own HTTP stack, not of the listener.
//! * [`config::ServerMode::External`] — **TLS, always**, from the material
//!   this module resolves. That is the mode where traffic can leave the
//!   LAN, so an unencrypted listener is not offered as an option.
//!
//! The server's TLS *identity* exists on disk in both modes (see
//! [`crate::pairing`]); local mode simply doesn't serve it. That is what
//! lets the fingerprint an admin reads off the pairing panel stay the same
//! value across a later switch to external mode.
//!
//! # Two sources, one generator
//!
//! 1. `config.server.tls.cert_path`/`key_path`, if both are set — an
//!    operator-supplied (usually CA-issued) pair, used as-is.
//! 2. Otherwise this server's own long-lived self-signed identity under
//!    `<data_dir>/tls`.
//!
//! Case 2 is delegated wholesale to
//! [`streamit_secure_transport::ServerIdentity`] rather than generated
//! here. This module used to carry its own `rcgen` self-signed generator
//! writing the same `<data_dir>/tls/{cert,key}.pem` files; keeping both
//! meant two pieces of code could disagree about the identity of one
//! server, and the fingerprint the admin UI shows (via
//! [`crate::pairing`], which already read the identity through
//! `ServerIdentity`) would then not be the one the listener presented —
//! the single worst possible failure for an out-of-band verification
//! check, since it reads exactly like an active attack. There is now one
//! generator, and the file layout is unchanged, so an already-deployed
//! server's identity survives the consolidation untouched.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use axum_server::tls_rustls::RustlsConfig;
use config::AppConfig;
use streamit_secure_transport::{Fingerprint, ServerIdentity};

/// Resolved TLS material for external mode, in whichever of the two forms
/// it was found.
pub enum TlsMaterial {
    /// Operator-supplied PEM pair. Not fingerprinted or parsed here —
    /// `RustlsConfig::from_pem_file` surfaces a clear error at bind time
    /// if either file is malformed.
    Configured {
        cert_path: PathBuf,
        key_path: PathBuf,
    },
    /// This server's own generated identity. Boxed because
    /// `ServerIdentity` carries the certificate chain and key inline and
    /// is much larger than the other variant.
    SelfSigned(Box<ServerIdentity>),
}

impl TlsMaterial {
    /// True when the certificate is this server's own self-signed one
    /// rather than operator-supplied — callers use it to decide whether to
    /// log the "browsers won't trust this" warning.
    pub fn self_signed(&self) -> bool {
        matches!(self, Self::SelfSigned(_))
    }

    /// The fingerprint clients will pin, when it is known cheaply.
    ///
    /// `None` for an operator-supplied certificate: that path deliberately
    /// does not parse the PEM (see the variant's note), and
    /// [`crate::pairing::server_fingerprint_string`] is the one place that
    /// does the parsing work for display.
    pub fn fingerprint(&self) -> Option<Fingerprint> {
        match self {
            Self::Configured { .. } => None,
            Self::SelfSigned(identity) => Some(identity.fingerprint()),
        }
    }

    /// The certificate path, for logging. Owned rather than borrowed
    /// because `ServerIdentity::certificate_path` composes its answer
    /// rather than storing it.
    pub fn cert_path(&self) -> PathBuf {
        match self {
            Self::Configured { cert_path, .. } => cert_path.clone(),
            Self::SelfSigned(identity) => identity.certificate_path(),
        }
    }

    /// Builds the `axum-server` TLS config this material serves.
    ///
    /// The self-signed branch goes through
    /// [`ServerIdentity::server_config`], so the listener negotiates
    /// exactly what `streamit-secure-transport`'s client verifier expects:
    /// TLS 1.3 only, ALPN `h2`/`http/1.1`, and the process-global `ring`
    /// crypto provider `main.rs` installs. Building the config from the
    /// PEM files instead would have re-parsed the same bytes into a
    /// default-configured `ServerConfig` — silently allowing TLS 1.2 and
    /// offering no ALPN, which costs HTTP/2 for every client.
    pub async fn into_rustls_config(self) -> anyhow::Result<RustlsConfig> {
        match self {
            Self::Configured {
                cert_path,
                key_path,
            } => RustlsConfig::from_pem_file(&cert_path, &key_path)
                .await
                .with_context(|| {
                    format!(
                        "loading configured TLS certificate {} / key {} into axum-server",
                        cert_path.display(),
                        key_path.display()
                    )
                }),
            Self::SelfSigned(identity) => {
                let server_config = identity
                    .server_config()
                    .context("building a rustls ServerConfig from this server's TLS identity")?;
                Ok(RustlsConfig::from_config(Arc::new(server_config)))
            }
        }
    }
}

/// Resolves the TLS material this server should use in `external` mode:
/// admin-configured `cert_path`/`key_path` if both are set, otherwise this
/// server's own identity under `data_dir`.
///
/// Synchronous, and genuinely CPU-bound on the very first call for a
/// server that has never had an identity (keygen) — `main.rs` calls it
/// once, before the listener binds, so there is no request latency to
/// protect.
pub fn resolve(config: &AppConfig, data_dir: &Path) -> anyhow::Result<TlsMaterial> {
    match (&config.server.tls.cert_path, &config.server.tls.key_path) {
        (Some(cert_path), Some(key_path)) => {
            let cert_path = PathBuf::from(cert_path);
            let key_path = PathBuf::from(key_path);
            anyhow::ensure!(
                cert_path.is_file(),
                "configured server.tls.cert_path {} does not exist",
                cert_path.display()
            );
            anyhow::ensure!(
                key_path.is_file(),
                "configured server.tls.key_path {} does not exist",
                key_path.display()
            );
            tracing::info!(
                cert = %cert_path.display(),
                key = %key_path.display(),
                "using configured TLS certificate"
            );
            Ok(TlsMaterial::Configured {
                cert_path,
                key_path,
            })
        }
        (None, None) => {
            let identity = ServerIdentity::load_or_generate(identity_dir(data_dir))
                .context("loading or generating this server's TLS identity")?;
            tracing::warn!(
                cert = %identity.certificate_path().display(),
                fingerprint = %identity.fingerprint(),
                "server.mode = \"external\" with no server.tls.cert_path/key_path configured; \
                 using this server's own self-signed certificate. This is NOT verified by any \
                 certificate authority — a browser will show a security warning and must be \
                 told to accept it. The StreamIt desktop client instead pins the fingerprint \
                 logged here on first connection and refuses anything else afterwards. Set \
                 server.tls.cert_path/key_path to a CA-issued certificate to avoid the browser \
                 warning."
            );
            Ok(TlsMaterial::SelfSigned(Box::new(identity)))
        }
        (Some(_), None) | (None, Some(_)) => {
            anyhow::bail!(
                "server.tls.cert_path and server.tls.key_path must both be set, or both left \
                 unset (to use this server's own self-signed certificate) — only one was \
                 configured"
            )
        }
    }
}

/// `<data_dir>/tls` — where this server's own `cert.pem`/`key.pem` live.
///
/// Under the existing data directory rather than a new top-level config
/// knob, same convention as `transcode-cache`/`trickplay-cache`/etc. in
/// `main.rs`. [`crate::pairing`] derives the same path independently from
/// `config.storage_dirs.data_dir`; both must agree, which is why the
/// layout is stated in exactly one sentence here and referenced there.
pub fn identity_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tls")
}

/// This server's own identity fingerprint, generating the identity if this
/// is the first boot.
///
/// Ignores `config.server.tls.cert_path` on purpose — this answers "what is
/// *this server's* identity", not "what will be served". The latter is
/// [`crate::pairing::server_fingerprint_string`], which honours the
/// operator-supplied certificate. Used by `main.rs`'s plain-HTTP
/// (`ServerMode::Local`) arm, where nothing is served over TLS at all but
/// the identity is still worth logging once.
pub fn identity_fingerprint(data_dir: &Path) -> anyhow::Result<Fingerprint> {
    let identity = ServerIdentity::load_or_generate(identity_dir(data_dir))
        .context("loading or generating this server's TLS identity")?;
    Ok(identity.fingerprint())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_an_identity_on_first_resolve_and_reuses_it_after() {
        let tmp = tempfile::tempdir().expect("create temp data dir");
        let config = AppConfig::default();

        let first = resolve(&config, tmp.path()).expect("first resolve generates");
        assert!(first.self_signed());
        assert_eq!(first.cert_path(), tmp.path().join("tls").join("cert.pem"));
        let first_fingerprint = first.fingerprint().expect("self-signed is fingerprintable");

        let second = resolve(&config, tmp.path()).expect("second resolve reuses");
        assert_eq!(
            second.fingerprint().expect("self-signed is fingerprintable"),
            first_fingerprint,
            "regenerating on every boot would lock out every client that already pinned us"
        );
    }

    #[test]
    fn resolve_uses_configured_cert_and_key_when_both_set() {
        let tmp = tempfile::tempdir().expect("create temp data dir");
        let cert_path = tmp.path().join("my-cert.pem");
        let key_path = tmp.path().join("my-key.pem");
        std::fs::write(&cert_path, b"fake cert contents").unwrap();
        std::fs::write(&key_path, b"fake key contents").unwrap();

        let mut config = AppConfig::default();
        config.server.tls.cert_path = Some(cert_path.to_string_lossy().to_string());
        config.server.tls.key_path = Some(key_path.to_string_lossy().to_string());

        let resolved = resolve(&config, tmp.path()).expect("resolve should succeed");

        assert!(!resolved.self_signed());
        assert_eq!(resolved.cert_path(), cert_path);
        assert!(
            resolved.fingerprint().is_none(),
            "the configured path deliberately does not parse the PEM"
        );
    }

    #[test]
    fn resolve_errors_when_only_one_of_cert_key_is_configured() {
        let tmp = tempfile::tempdir().expect("create temp data dir");
        let mut config = AppConfig::default();
        config.server.tls.cert_path = Some("/some/cert.pem".to_string());
        // key_path intentionally left unset.

        let result = resolve(&config, tmp.path());

        assert!(result.is_err(), "half-configured TLS paths must be rejected");
    }

    #[test]
    fn resolve_errors_when_configured_cert_file_is_missing() {
        let tmp = tempfile::tempdir().expect("create temp data dir");
        let mut config = AppConfig::default();
        config.server.tls.cert_path = Some(
            tmp.path()
                .join("nope-cert.pem")
                .to_string_lossy()
                .to_string(),
        );
        config.server.tls.key_path = Some(
            tmp.path()
                .join("nope-key.pem")
                .to_string_lossy()
                .to_string(),
        );

        let result = resolve(&config, tmp.path());

        assert!(
            result.is_err(),
            "a configured but missing cert/key file must not be silently ignored"
        );
    }

    /// The whole point of the consolidation: the certificate the listener
    /// would serve is byte-identical to the one `crate::pairing` reports a
    /// fingerprint for, because there is only one generator now.
    #[tokio::test]
    async fn the_served_certificate_is_the_one_the_pairing_panel_describes() {
        let tmp = tempfile::tempdir().expect("create temp data dir");
        let mut config = AppConfig::default();
        config.storage_dirs.data_dir = tmp.path().to_string_lossy().to_string();

        let material = resolve(&config, tmp.path()).expect("resolve");
        let served = material.fingerprint().expect("self-signed");
        // Proves the material can actually be turned into a live config,
        // not just that the files parse.
        material
            .into_rustls_config()
            .await
            .expect("build a rustls config from the identity");

        let reported = crate::pairing::server_fingerprint_string(&config)
            .await
            .expect("the pairing panel resolves a fingerprint");
        assert_eq!(served.to_string(), reported);
    }
}
