//! Session control: the encrypted HTTP header fields of `/sess/ctrl`
//! (spec §2.1) and the streaminfo cipher (spec §4.3).
//!
//! The session key pair `(out1, out2)` comes from [`session_keys`], a
//! table-driven derivation over `RP-Nonce` and the pairing's companion key.
//! The tables are Sony's and come from the user's constants file.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::constants::{entry, InteropConstants};
use crate::discovery::ConsoleFamily;
use crate::primitives::{cfb_decrypt, cfb_encrypt, ofb_apply};
use crate::Error;

/// The session keys for one connection.
///
/// `out1` (the AES key) comes from the companion and `out2` (IV material)
/// from the nonce. Swapping them passes every self-test and fails against a
/// console, so they are named, not paired.
///
/// The tables are picked by nonce bytes: table 1 by `nonce[7] >> 3`, table 2
/// by `nonce[0] >> 3`. The two families differ in their tables and in the
/// order of the add and the XOR:
///
/// ```text
/// PS5: out1[i] = (companion[i] + 0x18 + i) ^ t1[i] ^ nonce[i]
///      out2[i] = (nonce[i] - i - 0x2d) ^ t2[i]
/// PS4: out1[i] = ((t1[i] ^ companion[i]) + 0x21 + i) ^ nonce[i]
///      out2[i] = (nonce[i] + 0x36 + i) ^ t2[i]
/// ```
///
/// `None` when the constants file lacks this family's tables.
pub fn session_keys(
    family: ConsoleFamily,
    nonce: &[u8; 16],
    companion: &[u8; 16],
    constants: &InteropConstants,
) -> Option<SessionKeys> {
    let (i1, i2) = (usize::from(nonce[7] >> 3), usize::from(nonce[0] >> 3));
    let mut keys = SessionKeys { out1: [0; 16], out2: [0; 16] };
    match family {
        ConsoleFamily::Ps5 => {
            let t1 = entry(constants.kdf_table1.as_ref()?, i1);
            let t2 = entry(constants.kdf_table2.as_ref()?, i2);
            for i in 0..16 {
                let n = i as u8;
                keys.out1[i] = companion[i].wrapping_add(0x18).wrapping_add(n) ^ t1[i] ^ nonce[i];
                keys.out2[i] = nonce[i].wrapping_sub(n).wrapping_sub(0x2d) ^ t2[i];
            }
        }
        ConsoleFamily::Ps4 => {
            let t1 = entry(constants.ps4_kdf_table1.as_ref()?, i1);
            let t2 = entry(constants.ps4_kdf_table2.as_ref()?, i2);
            for i in 0..16 {
                let n = i as u8;
                keys.out1[i] = (t1[i] ^ companion[i]).wrapping_add(0x21).wrapping_add(n) ^ nonce[i];
                keys.out2[i] = nonce[i].wrapping_add(0x36).wrapping_add(n) ^ t2[i];
            }
        }
    }
    Some(keys)
}

/// The per-field IV's context key. Codec selectors 8 and 9 take their own
/// key whatever the family; otherwise PS5 (version selector 1) and PS4
/// (selector 0) each have one, and any other selector a fallback.
pub fn context_key(codec_selector: i32, family: ConsoleFamily, constants: &InteropConstants) -> Option<ContextKey> {
    let key = match codec_selector {
        8 | 9 => constants.ctx_codec_in_high,
        _ => match family {
            ConsoleFamily::Ps5 => constants.ctx_selector_one,
            ConsoleFamily::Ps4 => constants.ctx_selector_zero,
        },
    };
    key.map(ContextKey)
}

/// One of the 16-byte context keys the per-field IV is keyed with (spec
/// §2.1). These are Sony's values and are **user-supplied**, never shipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextKey(pub [u8; 16]);

/// The session key pair from the session-key KDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionKeys {
    /// The AES key (`out1`).
    pub out1: [u8; 16],
    /// IV material (`out2`).
    pub out2: [u8; 16],
}

/// `IV = HMAC-SHA256(context_key, out2 ‖ be64(counter))[0:16]` (spec §2.1).
pub fn field_iv(context_key: &ContextKey, out2: &[u8; 16], counter: u64) -> [u8; 16] {
    let mut mac = <Hmac<Sha256>>::new_from_slice(&context_key.0).expect("HMAC takes any key length");
    mac.update(out2);
    mac.update(&counter.to_be_bytes());
    let full = mac.finalize().into_bytes();
    full[..16].try_into().expect("32-byte digest")
}

/// Encrypts the `/sess/ctrl` header fields in order. One counter per
/// connection, incremented once per field (spec §2.1: `RP-Auth` is 0,
/// `RP-Did` 1, `RP-OSType` 2, `RP-StartBitrate` 3, `RP-StreamingType` 4).
pub struct ControlFieldCipher {
    keys: SessionKeys,
    context_key: ContextKey,
    counter: u64,
}

impl ControlFieldCipher {
    pub fn new(keys: SessionKeys, context_key: ContextKey) -> Self {
        Self { keys, context_key, counter: 0 }
    }

    /// The counter the next field will use.
    pub fn counter(&self) -> u64 {
        self.counter
    }

    /// AES-128-CFB with `out1` and the next field IV, then base64.
    pub fn encrypt_field(&mut self, plaintext: &[u8]) -> String {
        let iv = field_iv(&self.context_key, &self.keys.out2, self.counter);
        self.counter += 1;
        let mut data = plaintext.to_vec();
        cfb_encrypt(&self.keys.out1, &iv, &mut data);
        B64.encode(data)
    }

    /// The reverse of [`encrypt_field`](Self::encrypt_field). Uses and
    /// advances the same counter.
    pub fn decrypt_field(&mut self, field: &str) -> Result<Vec<u8>, Error> {
        let mut data = B64.decode(field.trim()).map_err(|_| Error::BadBase64)?;
        let iv = field_iv(&self.context_key, &self.keys.out2, self.counter);
        self.counter += 1;
        cfb_decrypt(&self.keys.out1, &iv, &mut data);
        Ok(data)
    }
}

/// `RP-Auth` plaintext: `registkey(8) ‖ 0x00×8` (spec §2.1).
pub fn rp_auth_plaintext(registkey: &[u8; 8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(registkey);
    out
}

/// `RP-Did` plaintext (32 bytes, spec §2.1):
/// `be16(24) ‖ be16(0) ‖ be16(7) ‖ be16(0x40) ‖ be16(0x80) ‖ machine id(16) ‖ 0×6`.
/// `machine_guid` is the Windows MachineGuid; dashes and braces are allowed.
pub fn rp_did_plaintext(machine_guid: &str) -> Result<[u8; 32], Error> {
    let hex: String = machine_guid.chars().filter(|c| !matches!(c, '-' | '{' | '}')).collect();
    if hex.len() != 32 {
        return Err(Error::BadMachineGuid);
    }
    let mut out = [0u8; 32];
    for (i, word) in [24u16, 0, 7, 0x40, 0x80].iter().enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&word.to_be_bytes());
    }
    for i in 0..16 {
        out[10 + i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| Error::BadMachineGuid)?;
    }
    Ok(out)
}

/// `RP-OSType` plaintext: `"Win<major>.<minor>"` and a NUL (spec §2.1,
/// e.g. `"Win10.0\0"`).
pub fn rp_os_type_plaintext(major: u32, minor: u32) -> Vec<u8> {
    let mut out = format!("Win{major}.{minor}").into_bytes();
    out.push(0);
    out
}

/// The streaminfo (`launchSpecJson`) cipher (spec §4.3): AES-128-OFB keyed
/// with `out1`, its IV the same per-field IV as the header fields at
/// `counter`. Symmetric.
pub fn streaminfo_crypt(keys: &SessionKeys, context_key: &ContextKey, counter: u64, data: &mut [u8]) {
    let iv = field_iv(context_key, &keys.out2, counter);
    ofb_apply(&keys.out1, &iv, data);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> SessionKeys {
        SessionKeys { out1: [0x11; 16], out2: [0x22; 16] }
    }
    const CTX: ContextKey = ContextKey([0x33; 16]);

    #[test]
    fn field_iv_is_hmac_over_out2_and_the_big_endian_counter() {
        let mut mac = <Hmac<Sha256>>::new_from_slice(&CTX.0).unwrap();
        let mut msg = [0x22u8; 24];
        msg[16..].copy_from_slice(&5u64.to_be_bytes());
        mac.update(&msg);
        assert_eq!(field_iv(&CTX, &[0x22; 16], 5).to_vec(), mac.finalize().into_bytes()[..16].to_vec());
        assert_ne!(field_iv(&CTX, &[0x22; 16], 0), field_iv(&CTX, &[0x22; 16], 1));
    }

    /// HMAC-SHA256 itself, against RFC 4231 test case 2.
    #[test]
    fn hmac_sha256_matches_rfc_4231() {
        let mut mac = <Hmac<Sha256>>::new_from_slice(b"Jefe").unwrap();
        mac.update(b"what do ya want for nothing?");
        assert_eq!(
            hex::encode(mac.finalize().into_bytes()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn fields_use_one_counter_in_order_and_round_trip() {
        let mut send = ControlFieldCipher::new(keys(), CTX);
        let auth = send.encrypt_field(&rp_auth_plaintext(&[1, 2, 3, 4, 5, 6, 7, 8]));
        let did = send.encrypt_field(&rp_did_plaintext("12345678-9abc-def0-1234-56789abcdef0").unwrap());
        assert_eq!(send.counter(), 2);

        let mut recv = ControlFieldCipher::new(keys(), CTX);
        assert_eq!(recv.decrypt_field(&auth).unwrap(), rp_auth_plaintext(&[1, 2, 3, 4, 5, 6, 7, 8]));
        assert_eq!(recv.decrypt_field(&did).unwrap().len(), 32);

        let mut a = ControlFieldCipher::new(keys(), CTX);
        assert_ne!(a.encrypt_field(b"same"), a.encrypt_field(b"same"), "each field gets its own IV");
    }

    #[test]
    fn rp_did_has_the_documented_layout() {
        let did = rp_did_plaintext("{00112233-4455-6677-8899-AABBCCDDEEFF}").unwrap();
        assert_eq!(&did[..10], &[0, 24, 0, 0, 0, 7, 0, 0x40, 0, 0x80]);
        assert_eq!(hex::encode(&did[10..26]), "00112233445566778899aabbccddeeff");
        assert_eq!(&did[26..], &[0; 6]);
        assert_eq!(rp_did_plaintext("not a guid"), Err(Error::BadMachineGuid));
    }

    #[test]
    fn os_type_and_auth_plaintexts() {
        assert_eq!(rp_os_type_plaintext(10, 0), b"Win10.0\0");
        assert_eq!(rp_auth_plaintext(&[9; 8])[8..], [0; 8]);
    }

    #[test]
    fn streaminfo_round_trips_with_the_field_iv() {
        let json = br#"{"sessionId":"sessionId4321","handshakeKey":"AAAAAAAAAAAAAAAAAAAAAA=="}"#;
        let mut data = json.to_vec();
        streaminfo_crypt(&keys(), &CTX, 0, &mut data);
        assert_ne!(&data[..], &json[..]);
        let mut expected = json.to_vec();
        ofb_apply(&keys().out1, &field_iv(&CTX, &keys().out2, 0), &mut expected);
        assert_eq!(data, expected);
        streaminfo_crypt(&keys(), &CTX, 0, &mut data);
        assert_eq!(&data[..], &json[..]);
    }

    #[test]
    fn session_keys_follow_each_familys_formula() {
        let c = crate::constants::tests::synthetic();
        let nonce: [u8; 16] = std::array::from_fn(|i| (i * 17 + 3) as u8);
        let companion: [u8; 16] = std::array::from_fn(|i| (i * 29 + 7) as u8);
        let (i1, i2) = (usize::from(nonce[7] >> 3), usize::from(nonce[0] >> 3));

        let ps5 = session_keys(ConsoleFamily::Ps5, &nonce, &companion, &c).unwrap();
        let t1 = entry(c.kdf_table1.as_ref().unwrap(), i1);
        let t2 = entry(c.kdf_table2.as_ref().unwrap(), i2);
        for i in 0..16 {
            let n = i as u8;
            assert_eq!(ps5.out1[i], companion[i].wrapping_add(0x18 + n) ^ t1[i] ^ nonce[i]);
            assert_eq!(ps5.out2[i], nonce[i].wrapping_sub(n + 0x2d) ^ t2[i]);
        }

        let ps4 = session_keys(ConsoleFamily::Ps4, &nonce, &companion, &c).unwrap();
        let t1 = entry(c.ps4_kdf_table1.as_ref().unwrap(), i1);
        let t2 = entry(c.ps4_kdf_table2.as_ref().unwrap(), i2);
        for i in 0..16 {
            let n = i as u8;
            assert_eq!(ps4.out1[i], (t1[i] ^ companion[i]).wrapping_add(0x21 + n) ^ nonce[i]);
            assert_eq!(ps4.out2[i], nonce[i].wrapping_add(0x36 + n) ^ t2[i]);
        }
        assert_ne!(ps4, ps5);

        let none = crate::constants::InteropConstants::default();
        assert_eq!(session_keys(ConsoleFamily::Ps5, &nonce, &companion, &none), None);
    }

    #[test]
    fn context_keys_are_chosen_by_codec_then_family() {
        let c = crate::constants::tests::synthetic();
        assert_eq!(context_key(2, ConsoleFamily::Ps5, &c), Some(ContextKey([0xb1; 16])));
        assert_eq!(context_key(2, ConsoleFamily::Ps4, &c), Some(ContextKey([0xc1; 16])));
        assert_eq!(context_key(8, ConsoleFamily::Ps4, &c), Some(ContextKey([0xa1; 16])));
        assert_eq!(context_key(9, ConsoleFamily::Ps5, &c), Some(ContextKey([0xa1; 16])));
    }
}
