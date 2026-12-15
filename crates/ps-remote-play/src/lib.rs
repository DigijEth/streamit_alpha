//! StreamIt's own PlayStation Remote Play client: stream from your own PS4 or
//! PS5 to StreamIt.
//!
//! # Where the protocol comes from
//!
//! The Remote Play protocol is Sony's. StreamIt's implementation is its own
//! Rust code. The protocol was learned from ripcord's published protocol
//! notes (<https://github.com/altrhombus/ripcord>, `docs/protocol/`); section
//! numbers in these docs (`spec §5.3`) refer to `ps5-remoteplay-v1-spec.md`
//! there. No code from chiaki, chiaki-ng or any other client is used.
//!
//! # What is not in this crate
//!
//! The protocol computes against fixed tables and keys from Sony's own
//! client. They are **not shipped**; the user supplies them in a file
//! ([`constants`]).
//!
//! # Layout
//!
//! - [`primitives`]: the protocol's arithmetic (`iv_add`, `sha256_fold`), its
//!   16-byte-IV GMAC, and the AES modes it uses.
//! - [`discovery`]: finding consoles on the LAN (`SRCH`) and waking one
//!   from rest mode (`WAKEUP`), for PS5 and PS4.
//! - [`control`]: the encrypted HTTP header fields of session control
//!   (spec §2.1) and the streaminfo cipher (§4.3).
//! - [`stream`]: ephemeral ECDH, the per-direction key schedule and the
//!   per-packet encrypt-then-MAC of the Takion stream (spec §5).

pub mod constants;
pub mod control;
pub mod discovery;
pub mod registration;
pub mod primitives;
pub mod stream;

/// Everything that can go wrong in this crate.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("the peer's ECDH public key is not a valid point on the expected curve")]
    BadPublicKey,
    #[error("the peer's ECDH signature does not match its public key")]
    BadSignature,
    #[error("packet authentication failed")]
    BadTag,
    #[error("packet too short for its type")]
    Truncated,
    #[error("not valid base64")]
    BadBase64,
    #[error("not a valid machine GUID (expected 32 hex digits)")]
    BadMachineGuid,
    #[error("not a valid registration key (expected 8 hex digits)")]
    BadRegistKey,
    #[error("network error: {0}")]
    Io(String),
}
