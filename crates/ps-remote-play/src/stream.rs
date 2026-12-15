//! The Takion stream's key agreement and per-packet crypto (spec §5).
//!
//! 1. Each side makes an ephemeral ECDH key and signs its public key with
//!    `HMAC-SHA256(handshakeKey, pubkey)` (§5.2). The curve depends on the
//!    negotiated protocol version: P-521 for 13..=17, P-256 below.
//! 2. The shared secret's X coordinate, used whole, keys an SP 800-108 KDF
//!    per direction into an AES key and a base IV (§5.3).
//! 3. Each packet is AES-CTR encrypted, then GMAC-authenticated with a key
//!    that rotates every 45000 keystream units (§5.4, §5.5).

use std::collections::HashMap;
use std::ops::Range;

use hmac::{Hmac, Mac};
use rand_core::OsRng;
use sha2::Sha256;

use crate::primitives::{ctr_xor, gmac, iv_add, sha256_fold};
use crate::Error;

/// Size of one GMAC key window, in keystream units (spec §5.4).
pub const GMAC_WINDOW: u64 = 45000;
/// The IV step between GMAC key windows (spec §5.4).
const WINDOW_IV_STEP: u128 = 0xAF6E;

// ---------------------------------------------------------------------------
// ECDH (spec §5.2)
// ---------------------------------------------------------------------------

/// The curve a session uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    P256,
    P521,
}

impl Curve {
    /// Protocol versions 13..=17 use P-521; earlier ones P-256.
    pub fn for_protocol_version(version: u32) -> Curve {
        if (0x0d..=0x11).contains(&version) {
            Curve::P521
        } else {
            Curve::P256
        }
    }

    /// Length of an uncompressed public key (`04 ‖ X ‖ Y`).
    pub fn public_key_len(self) -> usize {
        match self {
            Curve::P256 => 65,
            Curve::P521 => 133,
        }
    }
}

enum Secret {
    P256(p256::ecdh::EphemeralSecret),
    P521(p521::ecdh::EphemeralSecret),
}

/// This side's ephemeral ECDH key for one session.
pub struct EphemeralKey {
    secret: Secret,
    public: Vec<u8>,
}

impl EphemeralKey {
    pub fn generate(curve: Curve) -> Self {
        use p256::elliptic_curve::sec1::ToEncodedPoint;
        match curve {
            Curve::P256 => {
                let secret = p256::ecdh::EphemeralSecret::random(&mut OsRng);
                let public = secret.public_key().to_encoded_point(false).as_bytes().to_vec();
                Self { secret: Secret::P256(secret), public }
            }
            Curve::P521 => {
                let secret = p521::ecdh::EphemeralSecret::random(&mut OsRng);
                let public = secret.public_key().to_encoded_point(false).as_bytes().to_vec();
                Self { secret: Secret::P521(secret), public }
            }
        }
    }

    /// The uncompressed public key, `04 ‖ X ‖ Y`, sent as `ecdhPublicKey`.
    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    /// The shared secret's X coordinate (32 bytes for P-256, 66 for P-521),
    /// used unreduced as the KDF key (spec §5.2).
    pub fn shared_x(&self, peer_public: &[u8]) -> Result<Vec<u8>, Error> {
        match &self.secret {
            Secret::P256(secret) => {
                let peer = p256::PublicKey::from_sec1_bytes(peer_public).map_err(|_| Error::BadPublicKey)?;
                Ok(secret.diffie_hellman(&peer).raw_secret_bytes().to_vec())
            }
            Secret::P521(secret) => {
                let peer = p521::PublicKey::from_sec1_bytes(peer_public).map_err(|_| Error::BadPublicKey)?;
                Ok(secret.diffie_hellman(&peer).raw_secret_bytes().to_vec())
            }
        }
    }
}

/// `ecdhSignature = HMAC-SHA256(handshakeKey, ecdhPublicKey)` (spec §5.2).
pub fn ecdh_signature(handshake_key: &[u8; 16], public_key: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256>>::new_from_slice(handshake_key).expect("any key length");
    mac.update(public_key);
    mac.finalize().into_bytes().into()
}

/// Checks the peer's signature, in constant time.
pub fn verify_ecdh_signature(handshake_key: &[u8; 16], public_key: &[u8], signature: &[u8]) -> Result<(), Error> {
    let mut mac = <Hmac<Sha256>>::new_from_slice(handshake_key).expect("any key length");
    mac.update(public_key);
    mac.verify_slice(signature).map_err(|_| Error::BadSignature)
}

// ---------------------------------------------------------------------------
// Key schedule (spec §5.3, §5.4)
// ---------------------------------------------------------------------------

/// Which way a packet travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    ClientToConsole = 2,
    ConsoleToClient = 3,
}

/// One direction's AES key and base IV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectionKeys {
    pub aes_key: [u8; 16],
    pub base_iv: [u8; 16],
}

/// SP 800-108 counter-mode KDF, one HMAC-SHA256 block (spec §5.3):
/// `info = 0x01 ‖ dir ‖ 0x00 ‖ handshakeKey ‖ 0x01 0x00`.
pub fn derive_direction(shared_x: &[u8], direction: Direction, handshake_key: &[u8; 16]) -> DirectionKeys {
    let mut info = Vec::with_capacity(21);
    info.extend_from_slice(&[0x01, direction as u8, 0x00]);
    info.extend_from_slice(handshake_key);
    info.extend_from_slice(&[0x01, 0x00]);
    let mut mac = <Hmac<Sha256>>::new_from_slice(shared_x).expect("any key length");
    mac.update(&info);
    let block = mac.finalize().into_bytes();
    DirectionKeys {
        aes_key: block[..16].try_into().expect("32-byte block"),
        base_iv: block[16..].try_into().expect("32-byte block"),
    }
}

/// The GMAC key window a keystream offset falls in. An exact multiple of
/// 45000 belongs to the window **below** it (spec §5.4).
pub fn gmac_window(keystream_offset: u64) -> u64 {
    if keystream_offset == 0 {
        0
    } else {
        (keystream_offset - 1) / GMAC_WINDOW
    }
}

impl DirectionKeys {
    /// The GMAC key for `window` (spec §5.4): window 0 is
    /// `sha256_fold(aes_key ‖ base_iv)`; later windows re-fold that key with
    /// `iv_add(base_iv, window × 0xAF6E)`.
    pub fn gmac_key(&self, window: u64) -> [u8; 16] {
        let mut first = Vec::with_capacity(32);
        first.extend_from_slice(&self.aes_key);
        first.extend_from_slice(&self.base_iv);
        let key0 = sha256_fold(&first);
        if window == 0 {
            return key0;
        }
        let mut next = Vec::with_capacity(32);
        next.extend_from_slice(&key0);
        next.extend_from_slice(&iv_add(&self.base_iv, window as u128 * WINDOW_IV_STEP));
        sha256_fold(&next)
    }
}

// ---------------------------------------------------------------------------
// Per-packet crypto (spec §5.5)
// ---------------------------------------------------------------------------

/// Where a packet class keeps its tag and keystream-offset fields, and
/// whether the offset is zeroed too when the tag is computed (spec §5.5b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketClass {
    /// Video `0x02`, audio `0x03`: tag @10, offset @14, tag zeroed only.
    Av,
    /// Control `0x00`/`0x08`: tag @5, offset @9, both zeroed.
    Control,
    /// Input `0x01`/`0x06`: offset @4, tag @8, tag zeroed only.
    Input,
    /// Loss report `0x05`: tag @7, offset @11, both zeroed (spec: by analogy).
    LossReport,
}

impl PacketClass {
    /// The class of a packet from its base-type byte (`byte0 & 0x0f`).
    pub fn of(base_type: u8) -> Option<PacketClass> {
        match base_type & 0x0f {
            0x00 | 0x08 => Some(PacketClass::Control),
            0x01 | 0x06 => Some(PacketClass::Input),
            0x02 | 0x03 => Some(PacketClass::Av),
            0x05 => Some(PacketClass::LossReport),
            _ => None,
        }
    }

    /// Where this class keeps its 4-byte GMAC tag.
    pub fn tag_at(self) -> usize {
        match self {
            PacketClass::Av => 10,
            PacketClass::Control => 5,
            PacketClass::Input => 8,
            PacketClass::LossReport => 7,
        }
    }

    /// Where this class keeps its 4-byte big-endian keystream offset.
    pub fn offset_at(self) -> usize {
        match self {
            PacketClass::Av => 14,
            PacketClass::Control => 9,
            PacketClass::Input => 4,
            PacketClass::LossReport => 11,
        }
    }

    fn zeroes_offset(self) -> bool {
        matches!(self, PacketClass::Control | PacketClass::LossReport)
    }

    /// The shortest packet of this class that holds both fields.
    pub fn min_len(self) -> usize {
        self.tag_at().max(self.offset_at()) + 4
    }
}

/// One direction's packet crypto, with the GMAC keys cached per window.
pub struct PacketCrypto {
    keys: DirectionKeys,
    /// `false` when the streaminfo sets `disableRPEncryption`: payloads are
    /// sent in the clear but still authenticated (spec §5.5).
    encrypt_payload: bool,
    gmac_keys: HashMap<u64, [u8; 16]>,
}

impl PacketCrypto {
    pub fn new(keys: DirectionKeys, encrypt_payload: bool) -> Self {
        Self { keys, encrypt_payload, gmac_keys: HashMap::new() }
    }

    fn gmac_key(&mut self, keystream_offset: u64) -> [u8; 16] {
        let window = gmac_window(keystream_offset);
        let keys = self.keys;
        *self.gmac_keys.entry(window).or_insert_with(|| keys.gmac_key(window))
    }

    /// The 4-byte tag over `packet` with its tag field (and, for control and
    /// loss reports, its offset field) zeroed.
    fn tag(&mut self, packet: &[u8], class: PacketClass, keystream_offset: u64) -> [u8; 4] {
        let mut aad = packet.to_vec();
        aad[class.tag_at()..class.tag_at() + 4].fill(0);
        if class.zeroes_offset() {
            aad[class.offset_at()..class.offset_at() + 4].fill(0);
        }
        let nonce = iv_add(&self.keys.base_iv, (keystream_offset >> 4) as u128);
        let key = self.gmac_key(keystream_offset);
        gmac(&key, &nonce, &aad)[..4].try_into().expect("16-byte tag")
    }

    /// The payload cipher: the CTR keystream at `keystream_offset + 16`
    /// (spec §5.5a, protocol version ≥ 7).
    fn crypt_payload(&self, payload: &mut [u8], keystream_offset: u64) {
        if self.encrypt_payload {
            ctr_xor(&self.keys.aes_key, &self.keys.base_iv, keystream_offset + 16, payload);
        }
    }

    /// Encrypts `packet[payload]`, then writes the tag (encrypt-then-MAC).
    pub fn seal(
        &mut self,
        packet: &mut [u8],
        class: PacketClass,
        keystream_offset: u64,
        payload: Range<usize>,
    ) -> Result<(), Error> {
        if packet.len() < class.min_len() || payload.end > packet.len() {
            return Err(Error::Truncated);
        }
        self.crypt_payload(&mut packet[payload], keystream_offset);
        let tag = self.tag(packet, class, keystream_offset);
        packet[class.tag_at()..class.tag_at() + 4].copy_from_slice(&tag);
        Ok(())
    }

    /// Checks the tag, then decrypts `packet[payload]` in place. A packet
    /// that fails authentication is left untouched.
    pub fn open(
        &mut self,
        packet: &mut [u8],
        class: PacketClass,
        keystream_offset: u64,
        payload: Range<usize>,
    ) -> Result<(), Error> {
        if packet.len() < class.min_len() || payload.end > packet.len() {
            return Err(Error::Truncated);
        }
        let expected = self.tag(packet, class, keystream_offset);
        let received = &packet[class.tag_at()..class.tag_at() + 4];
        // Constant-time comparison.
        if expected.iter().zip(received).fold(0u8, |acc, (a, b)| acc | (a ^ b)) != 0 {
            return Err(Error::BadTag);
        }
        self.crypt_payload(&mut packet[payload], keystream_offset);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HANDSHAKE: [u8; 16] = [0x5a; 16];

    #[test]
    fn the_curve_follows_the_protocol_version() {
        assert_eq!(Curve::for_protocol_version(17), Curve::P521);
        assert_eq!(Curve::for_protocol_version(13), Curve::P521);
        assert_eq!(Curve::for_protocol_version(12), Curve::P256);
        assert_eq!(Curve::for_protocol_version(7), Curve::P256);
    }

    #[test]
    fn both_sides_agree_and_keys_are_the_documented_sizes() {
        for curve in [Curve::P256, Curve::P521] {
            let client = EphemeralKey::generate(curve);
            let console = EphemeralKey::generate(curve);
            assert_eq!(client.public_key().len(), curve.public_key_len());
            assert_eq!(client.public_key()[0], 0x04, "uncompressed point");
            let a = client.shared_x(console.public_key()).unwrap();
            let b = console.shared_x(client.public_key()).unwrap();
            assert_eq!(a, b);
            assert_eq!(a.len(), if curve == Curve::P256 { 32 } else { 66 }, "X used whole, not reduced");
        }
        let p256 = EphemeralKey::generate(Curve::P256);
        assert_eq!(p256.shared_x(&[0x04; 65]), Err(Error::BadPublicKey));
    }

    #[test]
    fn the_peer_signature_is_checked() {
        let key = EphemeralKey::generate(Curve::P256);
        let sig = ecdh_signature(&HANDSHAKE, key.public_key());
        assert_eq!(verify_ecdh_signature(&HANDSHAKE, key.public_key(), &sig), Ok(()));
        let mut forged = sig;
        forged[0] ^= 1;
        assert_eq!(verify_ecdh_signature(&HANDSHAKE, key.public_key(), &forged), Err(Error::BadSignature));
        assert_eq!(verify_ecdh_signature(&[0; 16], key.public_key(), &sig), Err(Error::BadSignature));
    }

    #[test]
    fn the_kdf_uses_the_documented_info_block() {
        let shared = [0x77u8; 66];
        let mut mac = <Hmac<Sha256>>::new_from_slice(&shared).unwrap();
        let mut info = vec![0x01, 0x02, 0x00];
        info.extend_from_slice(&HANDSHAKE);
        info.extend_from_slice(&[0x01, 0x00]); // 256 bits, big-endian (spec correction)
        assert_eq!(info.len(), 21);
        mac.update(&info);
        let block = mac.finalize().into_bytes();
        let keys = derive_direction(&shared, Direction::ClientToConsole, &HANDSHAKE);
        assert_eq!(keys.aes_key.to_vec(), block[..16].to_vec());
        assert_eq!(keys.base_iv.to_vec(), block[16..].to_vec());
        assert_ne!(keys, derive_direction(&shared, Direction::ConsoleToClient, &HANDSHAKE));
    }

    #[test]
    fn gmac_windows_change_one_unit_after_each_multiple_of_45000() {
        assert_eq!(gmac_window(0), 0);
        assert_eq!(gmac_window(1), 0);
        assert_eq!(gmac_window(45000), 0, "a boundary belongs to the window below");
        assert_eq!(gmac_window(45001), 1);
        assert_eq!(gmac_window(90000), 1);
        assert_eq!(gmac_window(90001), 2);
    }

    #[test]
    fn later_window_keys_chain_from_the_window_0_key() {
        let keys = DirectionKeys { aes_key: [1; 16], base_iv: [2; 16] };
        let mut first = keys.aes_key.to_vec();
        first.extend_from_slice(&keys.base_iv);
        let key0 = sha256_fold(&first);
        assert_eq!(keys.gmac_key(0), key0);
        let mut chained = key0.to_vec();
        chained.extend_from_slice(&iv_add(&keys.base_iv, 3 * 0xAF6E));
        assert_eq!(keys.gmac_key(3), sha256_fold(&chained));
    }

    fn packet(class: PacketClass) -> Vec<u8> {
        let mut p: Vec<u8> = (0..64u8).collect();
        p[0] = match class {
            PacketClass::Av => 0x02,
            PacketClass::Control => 0x00,
            PacketClass::Input => 0x01,
            PacketClass::LossReport => 0x05,
        };
        p
    }

    #[test]
    fn every_class_seals_and_opens_and_tampering_is_caught() {
        let keys = derive_direction(&[9; 32], Direction::ConsoleToClient, &HANDSHAKE);
        for class in [PacketClass::Av, PacketClass::Control, PacketClass::Input, PacketClass::LossReport] {
            assert_eq!(PacketClass::of(packet(class)[0]), Some(class));
            for offset in [0u64, 1234, 45000, 45001, 1_000_000] {
                let original = packet(class);
                let mut wire = original.clone();
                let mut sender = PacketCrypto::new(keys, true);
                sender.seal(&mut wire, class, offset, 24..64).unwrap();
                assert_ne!(wire[24..], original[24..], "payload is encrypted");

                let mut receiver = PacketCrypto::new(keys, true);
                let mut opened = wire.clone();
                receiver.open(&mut opened, class, offset, 24..64).unwrap();
                assert_eq!(opened[24..], original[24..], "{class:?} at {offset}");

                let mut tampered = wire.clone();
                tampered[30] ^= 0x01;
                assert_eq!(receiver.open(&mut tampered, class, offset, 24..64), Err(Error::BadTag));
                let mut wrong_offset = wire.clone();
                assert_eq!(
                    receiver.open(&mut wrong_offset, class, offset + 16, 24..64),
                    Err(Error::BadTag),
                    "the nonce depends on the offset"
                );
            }
        }
    }

    #[test]
    fn control_tags_ignore_the_offset_field_but_av_tags_do_not() {
        let keys = derive_direction(&[3; 32], Direction::ClientToConsole, &HANDSHAKE);
        let mut crypto = PacketCrypto::new(keys, true);

        let mut control = packet(PacketClass::Control);
        crypto.seal(&mut control, PacketClass::Control, 500, 20..64).unwrap();
        control[9] ^= 0xff; // the in-packet offset field is outside the control MAC
        assert_eq!(crypto.open(&mut control, PacketClass::Control, 500, 20..64), Ok(()));

        let mut av = packet(PacketClass::Av);
        crypto.seal(&mut av, PacketClass::Av, 500, 20..64).unwrap();
        av[14] ^= 0xff;
        assert_eq!(crypto.open(&mut av, PacketClass::Av, 500, 20..64), Err(Error::BadTag));
    }

    #[test]
    fn disabling_encryption_still_authenticates() {
        let keys = derive_direction(&[4; 32], Direction::ConsoleToClient, &HANDSHAKE);
        let original = packet(PacketClass::Av);
        let mut wire = original.clone();
        PacketCrypto::new(keys, false).seal(&mut wire, PacketClass::Av, 64, 24..64).unwrap();
        assert_eq!(wire[24..], original[24..], "payload left in the clear");
        assert_ne!(wire[10..14], original[10..14], "tag still written");
        wire[40] ^= 1;
        assert_eq!(PacketCrypto::new(keys, false).open(&mut wire, PacketClass::Av, 64, 24..64), Err(Error::BadTag));
    }

    #[test]
    fn short_packets_are_rejected() {
        let keys = derive_direction(&[4; 32], Direction::ConsoleToClient, &HANDSHAKE);
        let mut tiny = vec![0x02u8; 10];
        assert_eq!(PacketCrypto::new(keys, true).seal(&mut tiny, PacketClass::Av, 0, 0..10), Err(Error::Truncated));
    }
}
