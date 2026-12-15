//! Video FEC (spec §6.2): a systematic Cauchy Reed-Solomon erasure code
//! over GF(2⁸), applied per frame.
//!
//! - A frame is `k` source units followed by `m` parity units, all of one
//!   *coded length*, a multiple of 4 (the console rejects anything else).
//! - The field is GF(2⁸) with the primitive polynomial `0x11D`
//!   (x⁸+x⁴+x³+x²+1), confirmed against the console two ways (spec §6.2).
//! - The coding matrix has `m` rows of `k` columns,
//!   `C[i][j] = 1 / (i XOR (m + j))`; parity unit `i` is
//!   `Σⱼ C[i][j] · source[j]`, byte by byte. Every coefficient is an inverse
//!   of a value below 256, so a codable frame has `k + m ≤ 256`.
//! - A frame is recoverable iff at least `k` of its `k + m` units arrived.
//!
//! Recovery solves the received rows of the generator matrix `[I; C]` for
//! the erased source units by Gaussian elimination, as the console's
//! decoder does. With `e` source units missing, the `k − e` that arrived
//! are identity rows and drop straight out, leaving `e` parity rows over
//! the `e` missing columns: a square Cauchy submatrix, which is always
//! invertible.

use crate::Error;

/// The field's primitive polynomial (spec §6.2, confirmed).
pub const PRIMITIVE_POLYNOMIAL: u16 = 0x11d;
/// The most units (source + parity) a frame can have: the coefficient
/// `1 / (i XOR (m + j))` exists only while both are below 256.
pub const MAX_UNITS: usize = 256;
/// Coded unit lengths are multiples of this (spec §6.2).
pub const LENGTH_ALIGNMENT: usize = 4;

struct Tables {
    /// `exp[i] = αⁱ`, doubled so a sum of two logs needs no reduction.
    exp: [u8; 510],
    log: [u8; 256],
}

const fn build_tables() -> Tables {
    let mut t = Tables { exp: [0; 510], log: [0; 256] };
    let mut x: u16 = 1;
    let mut i = 0;
    while i < 255 {
        t.exp[i] = x as u8;
        t.exp[i + 255] = x as u8;
        t.log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= PRIMITIVE_POLYNOMIAL;
        }
        i += 1;
    }
    t
}

static GF: Tables = build_tables();

/// Multiplication in GF(2⁸).
pub fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        GF.exp[usize::from(GF.log[usize::from(a)]) + usize::from(GF.log[usize::from(b)])]
    }
}

/// The multiplicative inverse; `None` for zero.
pub fn inv(a: u8) -> Option<u8> {
    (a != 0).then(|| GF.exp[255 - usize::from(GF.log[usize::from(a)])])
}

/// Division; `None` when dividing by zero.
pub fn div(a: u8, b: u8) -> Option<u8> {
    inv(b).map(|ib| mul(a, ib))
}

/// `C[i][j] = 1 / (i XOR (m + j))` for parity row `i` and source column `j`.
/// `i < m ≤ m + j`, so the argument is never zero.
pub fn coefficient(m: usize, i: usize, j: usize) -> u8 {
    debug_assert!(i < m && m + j < MAX_UNITS);
    inv((i ^ (m + j)) as u8).expect("i < m <= m + j, so never zero")
}

/// `dest ^= coeff · src`, byte by byte, through a 256-entry product row.
fn mul_add(dest: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    let mut row = [0u8; 256];
    for (b, p) in row.iter_mut().enumerate() {
        *p = mul(coeff, b as u8);
    }
    for (d, s) in dest.iter_mut().zip(src) {
        *d ^= row[usize::from(*s)];
    }
}

fn check_geometry(k: usize, m: usize, len: usize) -> Result<(), Error> {
    if k == 0 {
        return Err(Error::Fec("a frame needs at least one source unit"));
    }
    if k + m > MAX_UNITS {
        return Err(Error::Fec("more than 256 units in a frame"));
    }
    if len % LENGTH_ALIGNMENT != 0 {
        return Err(Error::Fec("coded length is not a multiple of 4"));
    }
    Ok(())
}

/// Computes the `m` parity units of a frame from its `k` source units, each
/// exactly the coded length. The console's side; used by tests and the
/// simulated console.
pub fn encode(sources: &[&[u8]], m: usize) -> Result<Vec<Vec<u8>>, Error> {
    let k = sources.len();
    let len = sources.first().map_or(0, |s| s.len());
    check_geometry(k, m, len)?;
    if sources.iter().any(|s| s.len() != len) {
        return Err(Error::Fec("units differ in length"));
    }
    Ok((0..m)
        .map(|i| {
            let mut parity = vec![0u8; len];
            for (j, src) in sources.iter().enumerate() {
                mul_add(&mut parity, src, coefficient(m, i, j));
            }
            parity
        })
        .collect())
}

/// Inverts a square matrix over GF(2⁸) by Gauss-Jordan elimination.
fn invert(mut a: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, Error> {
    let n = a.len();
    let mut inv_m: Vec<Vec<u8>> = (0..n).map(|r| (0..n).map(|c| u8::from(r == c)).collect()).collect();
    for col in 0..n {
        let pivot = (col..n).find(|&r| a[r][col] != 0).ok_or(Error::Fec("singular matrix"))?;
        a.swap(col, pivot);
        inv_m.swap(col, pivot);
        let scale = inv(a[col][col]).expect("pivot is nonzero");
        for c in 0..n {
            a[col][c] = mul(a[col][c], scale);
            inv_m[col][c] = mul(inv_m[col][c], scale);
        }
        for r in 0..n {
            let factor = a[r][col];
            if r == col || factor == 0 {
                continue;
            }
            for c in 0..n {
                a[r][c] ^= mul(factor, a[col][c]);
                inv_m[r][c] ^= mul(factor, inv_m[col][c]);
            }
        }
    }
    Ok(inv_m)
}

/// Recovers a frame's missing source units in place.
///
/// `units` holds the frame's `k + m` units in order (`k` source, then
/// parity), `None` where one did not arrive; every present unit must be the
/// same coded length. Returns the indices it rebuilt (empty when no source
/// unit was missing). Fails when fewer than `k` units arrived, or on
/// geometry the console could not have coded.
pub fn recover(units: &mut [Option<Vec<u8>>], k: usize) -> Result<Vec<usize>, Error> {
    if k > units.len() {
        return Err(Error::Fec("more source units than units"));
    }
    let m = units.len() - k;
    let missing: Vec<usize> = (0..k).filter(|&j| units[j].is_none()).collect();
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let len = units.iter().flatten().map(Vec::len).next().ok_or(Error::Fec("no units arrived"))?;
    check_geometry(k, m, len)?;
    if units.iter().flatten().any(|u| u.len() != len) {
        return Err(Error::Fec("units differ in length"));
    }
    let parity_rows: Vec<usize> = (0..m).filter(|&i| units[k + i].is_some()).take(missing.len()).collect();
    if parity_rows.len() < missing.len() {
        return Err(Error::Fec("fewer units arrived than the frame has source units"));
    }

    // Each chosen parity row, less the share of the source units that did
    // arrive, is a combination of the missing ones only.
    let mut rhs: Vec<Vec<u8>> = parity_rows
        .iter()
        .map(|&i| {
            let mut acc = units[k + i].clone().expect("chosen because present");
            for j in (0..k).filter(|j| !missing.contains(j)) {
                mul_add(&mut acc, units[j].as_ref().expect("present"), coefficient(m, i, j));
            }
            acc
        })
        .collect();

    // The square system C[parity_rows][missing] · x = rhs.
    let system: Vec<Vec<u8>> =
        parity_rows.iter().map(|&i| missing.iter().map(|&j| coefficient(m, i, j)).collect()).collect();
    let solve = invert(system)?;
    for (row, &j) in missing.iter().enumerate() {
        let mut out = vec![0u8; len];
        for (r, data) in rhs.iter().enumerate() {
            mul_add(&mut out, data, solve[row][r]);
        }
        units[j] = Some(out);
    }
    rhs.clear();
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_field_is_generated_by_0x11d() {
        // α⁸ = x⁴+x³+x²+1 = 0x1d under 0x11D.
        assert_eq!(GF.exp[8], 0x1d);
        assert_eq!(mul(0x80, 0x02), 0x1d);
        assert_eq!(GF.exp[255], 1, "the multiplicative group has order 255");
        // Every nonzero element appears exactly once in the exp table.
        let mut seen = [false; 256];
        for &e in &GF.exp[..255] {
            assert!(!seen[usize::from(e)]);
            seen[usize::from(e)] = true;
        }
        assert!(!seen[0]);
    }

    #[test]
    fn multiplication_matches_carryless_multiply_mod_0x11d() {
        fn slow(mut a: u8, mut b: u8) -> u8 {
            let mut p = 0u8;
            while b != 0 {
                if b & 1 != 0 {
                    p ^= a;
                }
                let carry = a & 0x80 != 0;
                a <<= 1;
                if carry {
                    a ^= 0x1d;
                }
                b >>= 1;
            }
            p
        }
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                assert_eq!(mul(a, b), slow(a, b), "{a} * {b}");
            }
            if a != 0 {
                assert_eq!(mul(a, inv(a).unwrap()), 1);
                assert_eq!(div(a, a), Some(1));
            }
        }
        assert_eq!(inv(0), None);
        assert_eq!(div(1, 0), None);
    }

    #[test]
    fn the_matrix_is_the_cauchy_form() {
        let m = 3;
        for i in 0..m {
            for j in 0..5 {
                assert_eq!(mul(coefficient(m, i, j), (i ^ (m + j)) as u8), 1);
            }
        }
        // A single parity unit over one source: C[0][0] = 1 / (0 ^ 1) = 1, a copy.
        let p = encode(&[&[1, 2, 3, 4]], 1).unwrap();
        assert_eq!(p, vec![vec![1, 2, 3, 4]]);
    }

    fn frame(k: usize, len: usize) -> Vec<Vec<u8>> {
        (0..k).map(|j| (0..len).map(|b| (j * 31 + b * 7 + 3) as u8).collect()).collect()
    }

    #[test]
    fn any_k_of_k_plus_m_units_rebuild_every_source_unit() {
        let (k, m, len) = (6, 3, 12);
        let sources = frame(k, len);
        let refs: Vec<&[u8]> = sources.iter().map(Vec::as_slice).collect();
        let parity = encode(&refs, m).unwrap();
        let full: Vec<Vec<u8>> = sources.iter().cloned().chain(parity).collect();
        // Every erasure pattern of up to m units.
        for mask in 0u32..(1 << (k + m)) {
            if mask.count_ones() as usize > m {
                continue;
            }
            let mut units: Vec<Option<Vec<u8>>> =
                full.iter().enumerate().map(|(u, d)| (mask & (1 << u) == 0).then(|| d.clone())).collect();
            let rebuilt = recover(&mut units, k).unwrap();
            assert_eq!(rebuilt.len(), (0..k).filter(|u| mask & (1 << u) != 0).count());
            for j in 0..k {
                assert_eq!(units[j].as_ref().unwrap(), &sources[j], "mask {mask:b} unit {j}");
            }
        }
    }

    #[test]
    fn a_large_frame_recovers_with_scattered_losses() {
        let (k, m, len) = (85, 45, 64);
        let sources = frame(k, len);
        let refs: Vec<&[u8]> = sources.iter().map(Vec::as_slice).collect();
        let parity = encode(&refs, m).unwrap();
        let mut units: Vec<Option<Vec<u8>>> = sources.iter().cloned().chain(parity).map(Some).collect();
        // Lose every third source unit (29 of 85) and 15 parity units: 86 of
        // 130 survive, one more than the 85 needed.
        let lost: Vec<usize> = (0..k).step_by(3).chain((k..k + m).step_by(3)).collect();
        assert_eq!(lost.len(), 29 + 15);
        for &u in &lost {
            units[u] = None;
        }
        assert_eq!(recover(&mut units, k).unwrap().len(), 29);
        for j in 0..k {
            assert_eq!(units[j].as_ref().unwrap(), &sources[j]);
        }
    }

    #[test]
    fn too_few_units_or_bad_geometry_is_refused() {
        let sources = frame(3, 8);
        let refs: Vec<&[u8]> = sources.iter().map(Vec::as_slice).collect();
        let parity = encode(&refs, 1).unwrap();
        let mut units = vec![None, None, Some(sources[2].clone()), Some(parity[0].clone())];
        assert!(recover(&mut units, 3).is_err(), "2 of 4 arrived, 3 needed");
        assert!(encode(&[&[1, 2, 3]], 1).is_err(), "length not a multiple of 4");
        let many: Vec<&[u8]> = vec![&[0u8; 4][..]; 250];
        assert!(encode(&many, 7).is_err(), "257 units");
        let mut nothing_missing = vec![Some(vec![0; 4])];
        assert_eq!(recover(&mut nothing_missing, 1).unwrap(), Vec::<usize>::new());
    }
}
