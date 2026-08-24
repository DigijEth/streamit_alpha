//! Error types.
//!
//! The one that matters operationally is [`PinMismatch`]: it is split out of
//! [`TransportError`] as its own concrete, cloneable type precisely so the UI
//! can special-case it. "The server's key changed" and "the server is down"
//! must not look the same to a user — the first is a security event that
//! needs a deliberate decision, the second is a shrug.

use std::path::PathBuf;

use crate::fingerprint::Fingerprint;

/// The server presented a certificate that does not match the one previously
/// pinned for it.
///
/// Two causes, and the UI must not guess between them:
/// * the server was reinstalled / its data directory was wiped / its identity
///   was deliberately rotated — benign, and the fix is to re-pin;
/// * someone is intercepting the connection — not benign, and re-pinning is
///   exactly what the attacker wants.
///
/// So the recovery path is deliberately manual: [`crate::PinStore::repin`]
/// exists, nothing calls it automatically, and the message below is written
/// to be read out loud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinMismatch {
    /// Which entry in the pin store this was checked against.
    pub server_id: String,
    /// What was recorded on the first (or last deliberately re-pinned)
    /// connection.
    pub pinned: Fingerprint,
    /// What the server just presented.
    pub presented: Fingerprint,
}

impl std::fmt::Display for PinMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "THE IDENTITY OF SERVER \"{}\" HAS CHANGED. This could mean someone is intercepting \
             the connection, or it could mean the server was reinstalled or its identity was \
             reset. Previously trusted fingerprint:\n  {}\nFingerprint offered now:\n  {}\nThe \
             connection was refused. If you know why the server's identity changed, compare the \
             fingerprint above against the one shown in the server's admin UI and then trust the \
             new one deliberately; otherwise do not connect.",
            self.server_id, self.pinned, self.presented
        )
    }
}

impl std::error::Error for PinMismatch {}

/// Everything this crate can fail with.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// A file under the identity directory or the pin store could not be read
    /// or written. The path is always included because "permission denied" on
    /// an unnamed file is useless in a bug report.
    #[error("{operation} {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Generating a fresh self-signed identity failed.
    #[error("generating a self-signed server identity failed: {0}")]
    CertGeneration(#[from] rcgen::Error),

    /// A persisted identity exists but cannot be used. Never auto-healed by
    /// regenerating: silently minting a new identity would break every client
    /// that already pinned the old one, and would do it at the worst possible
    /// moment (a partially-corrupt data directory). The operator gets a loud
    /// error and decides.
    #[error(
        "the stored server identity at {path} is unusable ({detail}). It was NOT regenerated \
         automatically, because a new identity invalidates every client that has already pinned \
         this server. Restore the file from a backup, or delete {path} deliberately to mint a new \
         identity and re-pair every client."
    )]
    MalformedIdentity { path: PathBuf, detail: String },

    /// The client's known-servers file exists but could not be parsed.
    #[error(
        "the pinned-server store at {path} is unreadable ({detail}). It was NOT reset \
         automatically, because discarding pins silently downgrades every server back to \
         trust-on-first-use. Delete it deliberately to re-pair from scratch."
    )]
    MalformedPinStore { path: PathBuf, detail: String },

    /// rustls rejected the configuration itself (bad key/cert pairing,
    /// unsupported version list, ...).
    #[error("building the TLS configuration failed: {0}")]
    Tls(#[from] rustls::Error),

    /// The server's certificate did not match the pin. See [`PinMismatch`].
    #[error(transparent)]
    PinMismatch(#[from] PinMismatch),

    /// [`crate::TofuPolicy::RequirePinned`] was in force and no pin exists.
    #[error(
        "no certificate has been pinned for server \"{server_id}\" and trust-on-first-use is \
         disabled for this connection; pair with the server first"
    )]
    NotPinned { server_id: String },
}

impl TransportError {
    /// Convenience for the call sites that build [`TransportError::Io`].
    pub(crate) fn io(
        operation: &'static str,
        path: impl Into<PathBuf>,
        source: std::io::Error,
    ) -> Self {
        Self::Io {
            operation,
            path: path.into(),
            source,
        }
    }

    /// `Some` if this is the fingerprint-mismatch case, for UI code that
    /// wants to branch without matching on the whole enum.
    pub fn as_pin_mismatch(&self) -> Option<&PinMismatch> {
        match self {
            Self::PinMismatch(mismatch) => Some(mismatch),
            _ => None,
        }
    }
}

/// Digs a [`PinMismatch`] out of an arbitrary error chain.
///
/// A pin failure that happens *during a handshake* does not come back as a
/// [`TransportError`] — it comes back as whatever the HTTP client wrapped it
/// in (`reqwest::Error` -> `hyper` -> `std::io::Error` -> `rustls::Error` ->
/// `rustls::CertificateError::Other` -> this). This walks
/// [`std::error::Error::source`] looking for it.
///
/// **This is the fallback, not the primary mechanism.** The chain depends on
/// every intermediate layer implementing `source()` faithfully, and some do
/// not — `rustls::Error` itself is one of them, which is why the
/// `InvalidCertificate(Other(..))` payload has to be unwrapped by hand below
/// rather than being reached by `source()`. Any layer between here and the
/// caller with the same gap breaks the walk in a way this function cannot
/// compensate for. The reliable check is
/// [`crate::TofuVerifier::last_mismatch`], which the verifier records
/// directly at the moment of rejection; use that first and treat this helper
/// as a convenience for call sites that only have an error value in hand.
pub fn find_pin_mismatch<'a>(
    err: &'a (dyn std::error::Error + 'static),
) -> Option<&'a PinMismatch> {
    let mut current = Some(err);
    while let Some(e) = current {
        if let Some(mismatch) = e.downcast_ref::<PinMismatch>() {
            return Some(mismatch);
        }
        if let Some(transport) = e.downcast_ref::<TransportError>() {
            if let Some(mismatch) = transport.as_pin_mismatch() {
                return Some(mismatch);
            }
        }
        // `rustls::Error` returns `None` from `source()` for every variant,
        // so the custom-verifier payload it carries is only reachable by
        // matching the variant directly.
        if let Some(rustls::Error::InvalidCertificate(rustls::CertificateError::Other(other))) =
            e.downcast_ref::<rustls::Error>()
        {
            current = Some(other.0.as_ref() as &(dyn std::error::Error + 'static));
            continue;
        }
        current = e.source();
    }
    None
}
