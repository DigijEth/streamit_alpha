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
