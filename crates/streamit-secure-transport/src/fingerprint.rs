//! The certificate fingerprint humans read and the pin store records.

use std::fmt;
use std::str::FromStr;

use rustls::pki_types::CertificateDer;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// SHA-256 over the server certificate's DER encoding.
///
/// **Why hash the whole certificate rather than just the public key (SPKI).**
/// Hashing the SPKI would let the server re-issue a certificate — new
/// validity dates, extra subject alt names for a newly-assigned LAN address —
/// while keeping the same identity, which is genuinely nicer. It is not done
/// here because the whole point of this design is that the server never has
/// to re-issue anything: the identity is generated once and reused verbatim
/// for a decade (see [`crate::IdentityOptions`]). Hashing the full DER keeps
/// the fingerprint identical to what `openssl x509 -fingerprint -sha256` and
/// every browser certificate viewer print, so a user verifying out of band
/// compares strings that actually match. If certificate re-issuance ever
/// becomes a requirement, this is the thing to revisit.
///
/// Comparison is not constant-time. It does not need to be: both operands are
/// public values (a certificate is transmitted in the clear during the
/// handshake) and there is no secret for a timing side channel to leak.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// Hashes a certificate as presented on the wire.
    pub fn of_certificate(der: &CertificateDer<'_>) -> Self {
        Self::of_der(der.as_ref())
    }

    /// Hashes raw DER bytes.
    pub fn of_der(der: &[u8]) -> Self {
        let digest = Sha256::digest(der);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&digest);
        Self(bytes)
    }

    /// The raw 32 bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Unseparated lowercase hex, for logs and URLs.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// The first four bytes, colon-separated — a glanceable abbreviation for
    /// dense UI (a server list row). Never use this for a security decision;
    /// 32 bits is trivially collidable on purpose.
    pub fn short(&self) -> String {
        self.0[..4]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }
}

/// Colon-separated uppercase hex — the format `openssl`, browsers, and SSH
/// tooling print, so a user comparing two screens is comparing like with
/// like.
impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(":")?;
            }
            write!(f, "{byte:02X}")?;
        }
        Ok(())
    }
}

/// Debug prints the readable form too — a `Debug`-formatted 32-element byte
/// array in a log line is unusable for the one thing fingerprints are for
/// (eyeballing whether two of them match).
impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

/// Error from parsing a fingerprint string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "not a SHA-256 certificate fingerprint: expected 64 hex digits (separators `:`, `-` and \
     spaces are ignored), got {found:?}"
)]
pub struct ParseFingerprintError {
    found: String,
}

/// Accepts the `Display` form, the bare-hex form, and the `-`-separated and
/// space-separated forms, in either case — because a user pasting a
/// fingerprint from somewhere else should not have to care which tool printed
/// it.
impl FromStr for Fingerprint {
    type Err = ParseFingerprintError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let cleaned: String = s
            .chars()
            .filter(|c| !matches!(c, ':' | '-' | ' ' | '\t' | '\n' | '\r'))
            .collect();
        let decoded = hex::decode(&cleaned).map_err(|_| ParseFingerprintError {
            found: s.to_string(),
        })?;
        let bytes: [u8; 32] = decoded
            .try_into()
            .map_err(|_| ParseFingerprintError {
                found: s.to_string(),
            })?;
        Ok(Self(bytes))
    }
}

/// Serialized as the readable `Display` string, so the on-disk pin store is
/// something a user can open, read, and hand-edit if they ever need to.
impl Serialize for Fingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Fingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_colon_separated_uppercase_hex_of_the_right_length() {
        let fingerprint = Fingerprint::of_der(b"some certificate bytes");
        let rendered = fingerprint.to_string();

        // 32 bytes -> 64 hex digits + 31 separators.
        assert_eq!(rendered.len(), 95);
        assert_eq!(rendered.matches(':').count(), 31);
        assert!(rendered
            .chars()
            .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c) || c == ':'));
    }

    #[test]
    fn hashing_is_deterministic_and_input_sensitive() {
        assert_eq!(Fingerprint::of_der(b"abc"), Fingerprint::of_der(b"abc"));
        assert_ne!(Fingerprint::of_der(b"abc"), Fingerprint::of_der(b"abd"));
    }

    #[test]
    fn matches_the_known_sha256_of_a_known_input() {
        // sha256("abc"), the canonical NIST test vector — proves the digest
        // really is SHA-256 and not something that merely looks like it.
        assert_eq!(
            Fingerprint::of_der(b"abc").to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn round_trips_through_every_accepted_text_form() {
        let fingerprint = Fingerprint::of_der(b"round trip me");
        let canonical = fingerprint.to_string();

        for variant in [
            canonical.clone(),
            canonical.to_lowercase(),
            canonical.replace(':', ""),
            canonical.replace(':', "-"),
            canonical.replace(':', " "),
        ] {
            assert_eq!(
                variant.parse::<Fingerprint>().expect("should parse"),
                fingerprint,
                "failed to parse variant {variant}"
            );
        }
    }

    #[test]
    fn rejects_strings_that_are_not_fingerprints() {
        assert!("".parse::<Fingerprint>().is_err());
        assert!("not hex at all".parse::<Fingerprint>().is_err());
        // Right alphabet, wrong length — the dangerous case, since a
        // truncated fingerprint must never silently zero-extend.
        assert!("AB:CD".parse::<Fingerprint>().is_err());
    }

    #[test]
    fn serde_uses_the_human_readable_form() {
        let fingerprint = Fingerprint::of_der(b"serde me");
        let json = serde_json::to_string(&fingerprint).expect("serialize");

        assert_eq!(json, format!("\"{fingerprint}\""));
        assert_eq!(
            serde_json::from_str::<Fingerprint>(&json).expect("deserialize"),
            fingerprint
        );
    }
}
