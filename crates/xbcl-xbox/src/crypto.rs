//! The three cryptographic helpers the Xbox kernel exports to games: SHA-1, HMAC-SHA-1 and RC4
//! (`XcSHA*`, `XcHMAC`, `XcRC4*`). The dashboard and many games use them to check signatures
//! and save-game integrity. Written from the published algorithm descriptions (FIPS 180-1,
//! RFC 2104, and the RC4 key-scheduling/stream steps), with the standard test vectors as tests.

#[derive(Clone, Debug)]
pub struct Sha1 {
    h: [u32; 5],
    block: [u8; 64],
    filled: usize,
    length: u64,
}

impl Default for Sha1 {
    fn default() -> Self {
        Self { h: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0], block: [0; 64], filled: 0, length: 0 }
    }
}

impl Sha1 {
    pub fn new() -> Self {
        Self::default()
    }

    fn compress(&mut self) {
        let mut w = [0u32; 80];
        for (i, c) in self.block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (h, v) in self.h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length += data.len() as u64;
        while !data.is_empty() {
            let n = (64 - self.filled).min(data.len());
            self.block[self.filled..self.filled + n].copy_from_slice(&data[..n]);
            self.filled += n;
            data = &data[n..];
            if self.filled == 64 {
                self.compress();
                self.filled = 0;
            }
        }
    }

    pub fn finish(mut self) -> [u8; 20] {
        let bits = self.length * 8;
        self.update(&[0x80]);
        while self.filled != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0u8; 20];
        for (o, h) in out.chunks_exact_mut(4).zip(self.h) {
            o.copy_from_slice(&h.to_be_bytes());
        }
        out
    }
}

/// HMAC-SHA-1 over the concatenation of `parts`.
pub fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let mut s = Sha1::new();
        s.update(key);
        k[..20].copy_from_slice(&s.finish());
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    inner.update(&k.map(|b| b ^ 0x36));
    for p in parts {
        inner.update(p);
    }
    let mut outer = Sha1::new();
    outer.update(&k.map(|b| b ^ 0x5C));
    outer.update(&inner.finish());
    outer.finish()
}

/// RC4 state as the Xbox kernel keeps it in the caller's buffer: 256 bytes of S, then i and j.
pub const RC4_STATE: usize = 258;

pub fn rc4_key(state: &mut [u8; RC4_STATE], key: &[u8]) {
    for (i, s) in state[..256].iter_mut().enumerate() {
        *s = i as u8;
    }
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len().max(1)]);
        state.swap(i, j as usize);
    }
    state[256] = 0;
    state[257] = 0;
}

pub fn rc4_crypt(state: &mut [u8; RC4_STATE], data: &mut [u8]) {
    let (mut i, mut j) = (state[256], state[257]);
    for b in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(state[i as usize]);
        state.swap(i as usize, j as usize);
        let k = state[state[i as usize].wrapping_add(state[j as usize]) as usize];
        *b ^= k;
    }
    state[256] = i;
    state[257] = j;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha1_matches_the_standard_vectors() {
        let mut s = Sha1::new();
        s.update(b"abc");
        assert_eq!(hex(&s.finish()), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&Sha1::new().finish()), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        let mut s = Sha1::new();
        s.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(hex(&s.finish()), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
    }

    #[test]
    fn hmac_sha1_matches_rfc_2202() {
        assert_eq!(hex(&hmac_sha1(&[0x0b; 20], &[b"Hi ", b"There"])), "b617318655057264e28bc0b6fb378c8ef146be00");
    }

    #[test]
    fn rc4_matches_the_classic_vector_and_round_trips() {
        let mut st = [0u8; RC4_STATE];
        rc4_key(&mut st, b"Key");
        let mut data = *b"Plaintext";
        rc4_crypt(&mut st, &mut data);
        assert_eq!(hex(&data), "bbf316e8d940af0ad3");
        let mut st2 = [0u8; RC4_STATE];
        rc4_key(&mut st2, b"Key");
        rc4_crypt(&mut st2, &mut data);
        assert_eq!(&data, b"Plaintext");
    }
}

// ---------------------------------------------------------------------------
// DES and triple DES (FIPS 46-3), for `XcKeyTable` / `XcBlockCrypt*`
// ---------------------------------------------------------------------------

const IP: [u8; 64] = [58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6, 64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7];
const FP: [u8; 64] = [40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30, 37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27, 34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25];
const E: [u8; 48] = [32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17, 18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1];
const P: [u8; 32] = [16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19, 13, 30, 6, 22, 11, 4, 25];
const PC1: [u8; 56] = [57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60, 52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 28, 20, 12, 4];
const PC2: [u8; 48] = [14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41, 52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32];
const SHIFTS: [u8; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const S: [[u8; 64]; 8] = [
    [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
];

/// Applies a permutation table (bit positions counted from the left, starting at 1) to the top
/// `in_bits` of `v`, producing `table.len()` bits.
fn permute(v: u64, in_bits: u32, table: &[u8]) -> u64 {
    table.iter().fold(0u64, |acc, &t| (acc << 1) | ((v >> (in_bits - u32::from(t))) & 1))
}

fn subkeys(key: [u8; 8]) -> [u64; 16] {
    let k = permute(u64::from_be_bytes(key), 64, &PC1);
    let (mut c, mut d) = ((k >> 28) & 0x0FFF_FFFF, k & 0x0FFF_FFFF);
    let mut out = [0u64; 16];
    for (i, shift) in SHIFTS.iter().enumerate() {
        let s = u32::from(*shift);
        c = ((c << s) | (c >> (28 - s))) & 0x0FFF_FFFF;
        d = ((d << s) | (d >> (28 - s))) & 0x0FFF_FFFF;
        out[i] = permute((c << 28) | d, 56, &PC2);
    }
    out
}

fn des_block(block: u64, keys: &[u64; 16], decrypt: bool) -> u64 {
    let ip = permute(block, 64, &IP);
    let (mut l, mut r) = ((ip >> 32) as u32, ip as u32);
    for round in 0..16 {
        let k = keys[if decrypt { 15 - round } else { round }];
        let x = permute(u64::from(r), 32, &E) ^ k;
        let mut out = 0u32;
        for (i, sbox) in S.iter().enumerate() {
            let six = ((x >> (42 - 6 * i)) & 0x3F) as usize;
            let row = ((six & 0x20) >> 4) | (six & 1);
            out = (out << 4) | u32::from(sbox[row * 16 + ((six >> 1) & 0xF)]);
        }
        let f = permute(u64::from(out), 32, &P) as u32;
        (l, r) = (r, l ^ f);
    }
    permute((u64::from(r) << 32) | u64::from(l), 64, &FP)
}

/// DES (key of 8 bytes) or triple DES in EDE mode (24 bytes) on one 8-byte block.
pub fn block_crypt(key: &[u8], block: [u8; 8], decrypt: bool) -> [u8; 8] {
    let v = u64::from_be_bytes(block);
    let ks: Vec<[u64; 16]> = key.chunks_exact(8).map(|k| subkeys(k.try_into().unwrap())).collect();
    let out = if ks.len() >= 3 {
        if decrypt {
            des_block(des_block(des_block(v, &ks[2], true), &ks[1], false), &ks[0], true)
        } else {
            des_block(des_block(des_block(v, &ks[0], false), &ks[1], true), &ks[2], false)
        }
    } else {
        des_block(v, &ks[0], decrypt)
    };
    out.to_be_bytes()
}

/// Sets each key byte's low bit so the byte has odd parity (what `XcDESKeyParity` does).
pub fn des_key_parity(key: &mut [u8]) {
    for b in key {
        *b = (*b & 0xFE) | u8::from((*b >> 1).count_ones() % 2 == 0);
    }
}

// ---------------------------------------------------------------------------
// Modular exponentiation on little-endian 32-bit word numbers (`XcModExp`)
// ---------------------------------------------------------------------------

fn trim(v: &mut Vec<u32>) {
    while v.len() > 1 && *v.last().unwrap() == 0 {
        v.pop();
    }
}

fn cmp_big(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
    let (la, lb) = (a.len(), b.len());
    la.cmp(&lb).then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn mul_big(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = u64::from(out[i + j]) + u64::from(x) * u64::from(y) + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        out[i + b.len()] = carry as u32;
    }
    trim(&mut out);
    out
}

/// `a mod m` by shift-and-subtract (slow but simple; keys here are 2048 bits at most).
fn mod_big(a: &[u32], m: &[u32]) -> Vec<u32> {
    let mut r = vec![0u32];
    for &word in a.iter().rev() {
        for bit in (0..32).rev() {
            // r = r * 2 + bit
            let mut carry = (word >> bit) & 1;
            for x in r.iter_mut() {
                let next = *x >> 31;
                *x = (*x << 1) | carry;
                carry = next;
            }
            if carry != 0 {
                r.push(carry);
            }
            if cmp_big(&r, m) != std::cmp::Ordering::Less {
                let mut borrow = 0i64;
                for (i, x) in r.iter_mut().enumerate() {
                    let t = i64::from(*x) - i64::from(m.get(i).copied().unwrap_or(0)) - borrow;
                    *x = t as u32;
                    borrow = i64::from(t < 0);
                }
                trim(&mut r);
            }
        }
    }
    r
}

/// `base ^ exponent mod modulus`, all little-endian word arrays.
pub fn mod_exp(base: &[u32], exponent: &[u32], modulus: &[u32]) -> Vec<u32> {
    let mut m = modulus.to_vec();
    trim(&mut m);
    let mut result = vec![1u32];
    let mut b = mod_big(base, &m);
    for &word in exponent {
        for bit in 0..32 {
            if (word >> bit) & 1 != 0 {
                result = mod_big(&mul_big(&result, &b), &m);
            }
            b = mod_big(&mul_big(&b, &b), &m);
        }
    }
    result
}

#[cfg(test)]
mod des_tests {
    use super::*;

    #[test]
    fn des_matches_the_classic_example_and_round_trips() {
        let key = [0x13, 0x34, 0x57, 0x79, 0x9B, 0xBC, 0xDF, 0xF1];
        let plain = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF];
        let c = block_crypt(&key, plain, false);
        assert_eq!(c, [0x85, 0xE8, 0x13, 0x54, 0x0F, 0x0A, 0xB4, 0x05]);
        assert_eq!(block_crypt(&key, c, true), plain);
    }

    #[test]
    fn triple_des_with_a_repeated_key_is_single_des_and_round_trips() {
        let k = [0x13, 0x34, 0x57, 0x79, 0x9B, 0xBC, 0xDF, 0xF1];
        let triple: Vec<u8> = k.iter().chain(&k).chain(&k).copied().collect();
        let plain = *b"8 bytes!";
        assert_eq!(block_crypt(&triple, plain, false), block_crypt(&k, plain, false));
        let other: Vec<u8> = (1u8..=24).collect();
        assert_eq!(block_crypt(&other, block_crypt(&other, plain, false), true), plain);
    }

    #[test]
    fn key_parity_makes_every_byte_odd() {
        let mut k = [0u8, 1, 2, 0xFF];
        des_key_parity(&mut k);
        assert!(k.iter().all(|b| b.count_ones() % 2 == 1));
    }

    #[test]
    fn modular_exponentiation_matches_small_cases() {
        // 4^13 mod 497 = 445 (the standard worked example)
        assert_eq!(mod_exp(&[4], &[13], &[497]), vec![445]);
        // a multi-word modulus: 2^64 mod (2^61 - 1) = 8
        assert_eq!(mod_exp(&[2], &[64], &[0xFFFF_FFFF, 0x1FFF_FFFF]), vec![8]);
    }
}
