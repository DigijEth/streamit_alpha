//! The protocol's building blocks (spec §5.4, §5.5).

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::Aes128;
use aes_gcm::aead::consts::U16;
use aes_gcm::aead::AeadInPlace;
use aes_gcm::AesGcm;
use sha2::{Digest, Sha256};

/// `iv_add(iv, n)`: the IV read as a **little-endian** 128-bit integer, plus
/// `n`, modulo 2^128 (spec §5.4).
pub fn iv_add(iv: &[u8; 16], n: u128) -> [u8; 16] {
    u128::from_le_bytes(*iv).wrapping_add(n).to_le_bytes()
}

/// `sha256_fold(x) = SHA-256(x)[0:16] XOR SHA-256(x)[16:32]` (spec §5.4).
pub fn sha256_fold(input: &[u8]) -> [u8; 16] {
    let digest = Sha256::digest(input);
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = digest[i] ^ digest[i + 16];
    }
    out
}

/// AES-128-GCM used as a MAC: AAD only, empty plaintext, **16-byte IV**
/// (spec §5.5b). The 16-byte IV takes GCM's GHASH-derived `J0` path rather
/// than the 12-byte fast path.
pub fn gmac(key: &[u8; 16], iv: &[u8; 16], aad: &[u8]) -> [u8; 16] {
    let cipher = AesGcm::<Aes128, U16>::new(key.into());
    let tag = cipher
        .encrypt_in_place_detached(iv.into(), aad, &mut [])
        .expect("an empty plaintext is always within GCM's limits");
    tag.into()
}

/// The protocol's CTR keystream: block `k` is `AES(key, iv_add(base_iv, k))`,
/// so the counter is the **little-endian** `iv_add`, not standard big-endian
/// CTR. XORs the keystream starting at byte position `pos` into `data`.
pub fn ctr_xor(key: &[u8; 16], base_iv: &[u8; 16], pos: u64, data: &mut [u8]) {
    let cipher = Aes128::new(key.into());
    let mut block_index = pos / 16;
    let mut skip = (pos % 16) as usize;
    let mut done = 0;
    while done < data.len() {
        let mut block = aes::Block::from(iv_add(base_iv, block_index as u128));
        cipher.encrypt_block(&mut block);
        let take = (16 - skip).min(data.len() - done);
        for i in 0..take {
            data[done + i] ^= block[skip + i];
        }
        done += take;
        skip = 0;
        block_index += 1;
    }
}

/// AES-128-CFB (full 128-bit feedback), encrypt in place.
pub fn cfb_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    use cfb_mode::cipher::{AsyncStreamCipher, KeyIvInit};
    cfb_mode::Encryptor::<Aes128>::new(key.into(), iv.into()).encrypt(data);
}

/// AES-128-CFB (full 128-bit feedback), decrypt in place.
pub fn cfb_decrypt(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    use cfb_mode::cipher::{AsyncStreamCipher, KeyIvInit};
    cfb_mode::Decryptor::<Aes128>::new(key.into(), iv.into()).decrypt(data);
}

/// AES-128-OFB, in place (encrypt and decrypt are the same operation).
pub fn ofb_apply(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    use ofb::cipher::{KeyIvInit, StreamCipher};
    ofb::Ofb::<Aes128>::new(key.into(), iv.into()).apply_keystream(data);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }
    fn h16(s: &str) -> [u8; 16] {
        h(s).try_into().unwrap()
    }

    // NIST SP 800-38A, appendix F: AES-128 key and IV shared by F.3.13 / F.4.1.
    const KEY: &str = "2b7e151628aed2a6abf7158809cf4f3c";
    const IV: &str = "000102030405060708090a0b0c0d0e0f";
    const P: &str = "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51";

    #[test]
    fn cfb128_matches_sp800_38a_f_3_13() {
        let mut data = h(P);
        cfb_encrypt(&h16(KEY), &h16(IV), &mut data);
        assert_eq!(hex::encode(&data), "3b3fd92eb72dad20333449f8e83cfb4ac8a64537a0b3a93fcde3cdad9f1ce58b");
        cfb_decrypt(&h16(KEY), &h16(IV), &mut data);
        assert_eq!(data, h(P));
    }

    #[test]
    fn ofb_matches_sp800_38a_f_4_1() {
        let mut data = h(P);
        ofb_apply(&h16(KEY), &h16(IV), &mut data);
        assert_eq!(hex::encode(&data), "3b3fd92eb72dad20333449f8e83cfb4a7789508d16918f03f53c52dac54ed825");
        ofb_apply(&h16(KEY), &h16(IV), &mut data);
        assert_eq!(data, h(P));
    }

    #[test]
    fn iv_add_is_little_endian_with_carry_and_wraps() {
        let mut iv = [0u8; 16];
        iv[0] = 0xff;
        let added = iv_add(&iv, 1);
        assert_eq!(added[0], 0x00);
        assert_eq!(added[1], 0x01, "carry moves to the next byte up, little-endian");
        assert_eq!(iv_add(&[0xff; 16], 1), [0u8; 16], "mod 2^128");
    }

    #[test]
    fn sha256_fold_xors_the_two_digest_halves() {
        // SHA-256("abc") = ba7816bf8f01cfea414140de5dae2223 b00361a396177a9cb410ff61f20015ad
        let expected: Vec<u8> = h("ba7816bf8f01cfea414140de5dae2223")
            .iter()
            .zip(h("b00361a396177a9cb410ff61f20015ad"))
            .map(|(a, b)| a ^ b)
            .collect();
        assert_eq!(sha256_fold(b"abc").to_vec(), expected);
    }

    /// The CTR keystream's first block is AES-ECB of the IV itself; checked
    /// against SP 800-38A F.1.1 (ECB-AES128, block 1).
    #[test]
    fn ctr_keystream_uses_the_little_endian_counter() {
        let key = h16(KEY);
        let iv = h16(P.get(0..32).unwrap()); // 6bc1… as the counter block
        let mut zeros = [0u8; 32];
        ctr_xor(&key, &iv, 0, &mut zeros);
        assert_eq!(hex::encode(&zeros[..16]), "3ad77bb40d7a3660a89ecaf32466ef97");

        // Block 1 uses iv_add(iv, 1), and a mid-block start skips into it.
        let cipher = Aes128::new((&key).into());
        let mut second = aes::Block::from(iv_add(&iv, 1));
        cipher.encrypt_block(&mut second);
        assert_eq!(&zeros[16..], second.as_slice());
        let mut tail = [0u8; 4];
        ctr_xor(&key, &iv, 20, &mut tail);
        assert_eq!(&tail, &second[4..8]);
    }

    /// Our GMAC (via the GCM crate, 16-byte IV) against a second, direct
    /// construction from GHASH, so the non-96-bit IV path is checked by
    /// two independent routes.
    #[test]
    fn gmac_with_a_16_byte_iv_matches_a_direct_ghash_construction() {
        use ghash::universal_hash::UniversalHash;
        let key = h16("feffe9928665731c6d6a8f9467308308");
        let iv = h16("cafebabefacedbaddecaf888deadbeef");
        let aad = h("feedfacedeadbeeffeedfacedeadbeefabaddad2");

        let cipher = Aes128::new((&key).into());
        let mut hkey = aes::Block::default();
        cipher.encrypt_block(&mut hkey);
        // J0 = GHASH(IV ‖ pad ‖ 0^64 ‖ [len(IV)]_64)
        let mut g = ghash::GHash::new(&hkey);
        g.update_padded(&iv);
        let mut lens = [0u8; 16];
        lens[8..].copy_from_slice(&(128u64).to_be_bytes());
        g.update(&[lens.into()]);
        let mut j0 = g.finalize();
        // S = GHASH(A ‖ pad ‖ [len(A)]_64 ‖ [0]_64)
        let mut s = ghash::GHash::new(&hkey);
        s.update_padded(&aad);
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        s.update(&[lens.into()]);
        let s = s.finalize();
        cipher.encrypt_block(&mut j0);
        let expected: Vec<u8> = j0.iter().zip(s.iter()).map(|(a, b)| a ^ b).collect();

        assert_eq!(gmac(&key, &iv, &aad).to_vec(), expected);
    }
}
