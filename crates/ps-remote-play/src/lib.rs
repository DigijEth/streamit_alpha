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
//! # Sony's constants
//!
//! The protocols compute against fixed tables and keys from Sony's own
//! clients, identical for every console and account. They are built in
//! (the default `bundled-constants` feature) and a user can override them
//! with a file of their own ([`constants`]).
//!
//! PS3 Remote Play ([`ps3`]) is a separate, older protocol, learned from
//! Open Remote Play's source.
//!
//! # Layout
//!
//! - [`primitives`]: the protocol's arithmetic (`iv_add`, `sha256_fold`), its
//!   16-byte-IV GMAC, and the AES modes it uses.
//! - [`discovery`]: finding consoles on the LAN (`SRCH`) and waking one
//!   from rest mode (`WAKEUP`), for PS5 and PS4.
//! - [`control`]: the encrypted HTTP header fields of session control
//!   (spec §2.1) and the streaminfo cipher (§4.3).
//! - [`psn`]: "Sign in with PlayStation", which gives pairing the account id.
//! - [`pairing`]: pairing with a console (`/sess/rgst`), by PIN or account.
//! - [`session`]: the `/sess/init` and `/sess/ctrl` handshake on TCP 9295
//!   and the binary control channel after it.
//! - [`stream`]: ephemeral ECDH, the per-direction key schedule and the
//!   per-packet encrypt-then-MAC of the Takion stream (spec §5).
//! - [`proto`]: the Takion control-plane protobuf messages (spec §4).
//! - [`takion`]: the Takion transport over UDP: framing, the INIT/COOKIE
//!   handshake, reliable DATA with SACK and retransmission (spec §3, §8).
//! - [`stream_session`]: the stream connect sequence on top of Takion:
//!   protocol version, SESSION_REQUEST/REPLY key agreement, STREAM_INFO,
//!   heartbeats and loss reports (spec §4.1, §8.2), and a blocking UDP driver.
//! - [`av`]: the A/V packet header (spec §6.1) and per-frame reassembly of
//!   video and audio, with FEC recovery.
//! - [`fec`]: the Cauchy Reed-Solomon erasure code over GF(2⁸) (spec §6.2).

pub mod av;
pub mod constants;
pub mod control;
pub mod discovery;
pub mod fec;
pub mod pairing;
pub mod proto;
pub mod registration;
pub mod session;
pub mod primitives;
pub mod ps3;
pub mod psn;
pub mod stream;
pub mod stream_session;
pub mod takion;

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
    #[error("the stream is not in the expected format")]
    BadStream,
    #[error("a key frame did not decrypt: the session keys are wrong")]
    BadKey,
    #[error("network error: {0}")]
    Io(String),
    #[error("not a valid control-plane message")]
    BadMessage,
    #[error("the Takion association is not established")]
    NotEstablished,
    #[error("message too large for the Takion transport")]
    TooLarge,
    #[error("FEC cannot recover this frame: {0}")]
    Fec(&'static str),
    #[error("the console refused the session: {0}")]
    Refused(String),
    #[error("timed out: {0}")]
    Timeout(&'static str),
}
