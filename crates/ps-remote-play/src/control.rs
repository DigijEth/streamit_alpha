//! Session control: the encrypted HTTP header fields of `/sess/ctrl`
//! (spec §2.1) and the streaminfo cipher (spec §4.3).
//!
//! The session key pair `(out1, out2)` comes from the session-key KDF over
//! `RP-Nonce ‖ companion`. That KDF runs over tables from Sony's client,
//! which StreamIt does not ship; this module starts from `(out1, out2)`.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::primitives::{cfb_decrypt, cfb_encrypt, ofb_apply};
use crate::Error;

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

/// The streaminfo (`launchSpecJson`) cipher: AES-128-OFB keyed with `out1`
/// (spec §4.3). Symmetric. The published spec does not state the IV, so the
/// caller supplies it.
pub fn streaminfo_crypt(keys: &SessionKeys, iv: &[u8; 16], data: &mut [u8]) {
    ofb_apply(&keys.out1, iv, data);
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
    fn streaminfo_round_trips() {
        let json = br#"{"sessionId":"sessionId4321","handshakeKey":"AAAAAAAAAAAAAAAAAAAAAA=="}"#;
        let mut data = json.to_vec();
        streaminfo_crypt(&keys(), &[0x44; 16], &mut data);
        assert_ne!(&data[..], &json[..]);
        streaminfo_crypt(&keys(), &[0x44; 16], &mut data);
        assert_eq!(&data[..], &json[..]);
    }
}
