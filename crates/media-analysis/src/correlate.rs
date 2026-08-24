//! Cross-correlates two Chromaprint fingerprints to find the best-aligned
//! repeated segment between them — the core signal behind intro/credits/
//! recap detection ([`crate::skip_segments`]).
//!
//! Chromaprint fingerprint items are 32-bit hashes of a short chroma frame;
//! two frames of the same underlying audio (even re-encoded, even with
//! minor timing drift) tend to differ in only a handful of bits. So "does
//! this segment repeat" reduces to: try every plausible time offset between
//! the two fingerprints, score each by average bit-similarity over the
//! overlap, keep the best-scoring offset, then within that alignment find
//! the longest contiguous run of items whose per-item similarity clears a
//! floor.

use crate::fingerprint::Fingerprint;

/// Chromaprint fingerprint items are 32-bit.
const BIT_WIDTH: u32 = 32;

/// A repeated segment found between fingerprints `a` and `b`, reported in
/// both sides' own time coordinates — `a`'s and `b`'s clips don't
/// necessarily start at the same point in their respective source episodes
/// (see [`AudioWindow`](crate::audio::AudioWindow)), and the segment need
/// not fall at the same offset within each clip either (a longer cold open
/// in one episode shifts everything after it).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PairwiseMatch {
    pub a_start_ms: i64,
    pub a_end_ms: i64,
    pub b_start_ms: i64,
    pub b_end_ms: i64,
    /// Average bit-similarity (`1.0 - hamming_distance / 32`) over the
    /// matched run — `1.0` is a bit-identical match, `0.0` is maximally
    /// different.
    pub similarity: f64,
}

/// Finds the best-aligned repeated run between `a` and `b`.
///
/// - `max_offset_items`: how far `b` is allowed to slide relative to `a`
///   when searching for the best alignment (bounds the search and rules out
///   spurious far-apart matches — e.g. a different episode's action beat
///   that happens to chroma-match a few frames of this one).
/// - `min_item_similarity`: per-item similarity floor for a frame to count
///   as part of the matched run (not just the coarse alignment score).
/// - `min_run_ms`: shortest run that's worth reporting at all — below this
///   it's noise, not a real repeated segment (an intro or credits sequence
///   is seconds long, not a couple of chroma frames).
///
/// Returns `None` — not an error — when nothing clears the bar. This is a
/// best-effort signal; callers (`skip_segments`) are expected to treat
/// `None` as "no detection", never as a failure.
pub fn find_repeated_segment(
    a: &Fingerprint,
    b: &Fingerprint,
    max_offset_items: usize,
    min_item_similarity: f64,
    min_run_ms: i64,
) -> Option<PairwiseMatch> {
    if a.items.is_empty() || b.items.is_empty() {
        return None;
    }

    let best_offset = best_alignment_offset(a, b, max_offset_items as i64)?;
    let (run_start, run_len, similarity_sum) =
        longest_similar_run(a, b, best_offset, min_item_similarity)?;

    let ms_per_item_a = a.ms_per_item();
    let ms_per_item_b = b.ms_per_item();
    if ms_per_item_a <= 0.0 || ms_per_item_b <= 0.0 {
        return None;
    }

    let a_start_ms = (run_start as f64 * ms_per_item_a).round() as i64;
    let a_end_ms = ((run_start + run_len) as f64 * ms_per_item_a).round() as i64;
    if a_end_ms - a_start_ms < min_run_ms {
        return None;
    }

    let b_run_start = run_start as i64 + best_offset;
    let b_start_ms = (b_run_start as f64 * ms_per_item_b).round() as i64;
    let b_end_ms = ((b_run_start + run_len as i64) as f64 * ms_per_item_b).round() as i64;

    Some(PairwiseMatch {
        a_start_ms,
        a_end_ms,
        b_start_ms,
        b_end_ms,
        similarity: similarity_sum / run_len as f64,
    })
}

/// Scores every offset in `-max_offset..=max_offset` by average
/// bit-similarity over the overlap and returns the best-scoring one, or
/// `None` if every offset had too little overlap to be meaningful.
fn best_alignment_offset(a: &Fingerprint, b: &Fingerprint, max_offset: i64) -> Option<i64> {
    const MIN_OVERLAP_ITEMS: usize = 8;

    let mut best_offset = None;
    let mut best_score = f64::MIN;

    for offset in -max_offset..=max_offset {
        let (overlap_len, sum_similarity) = overlap_similarity(a, b, offset);
        if overlap_len < MIN_OVERLAP_ITEMS {
            continue;
        }
        let avg = sum_similarity / overlap_len as f64;
        if avg > best_score {
            best_score = avg;
            best_offset = Some(offset);
        }
    }

    best_offset
}

/// Sum of per-item bit-similarity and overlap length for one candidate offset.
fn overlap_similarity(a: &Fingerprint, b: &Fingerprint, offset: i64) -> (usize, f64) {
    let mut len = 0usize;
    let mut sum = 0.0;
    for (i, &item_a) in a.items.iter().enumerate() {
        let j = i as i64 + offset;
        if j < 0 {
            continue;
        }
        let Some(&item_b) = b.items.get(j as usize) else {
            continue;
        };
        sum += bit_similarity(item_a, item_b);
        len += 1;
    }
    (len, sum)
}

fn bit_similarity(x: u32, y: u32) -> f64 {
    let hamming = (x ^ y).count_ones();
    1.0 - (hamming as f64 / BIT_WIDTH as f64)
}

/// Within the fixed `offset` alignment, finds the longest contiguous run of
/// `a` items whose per-item similarity to the corresponding `b` item clears
/// `min_item_similarity`. Returns `(start_index_in_a, run_len,
/// sum_of_similarities_in_run)`.
fn longest_similar_run(
    a: &Fingerprint,
    b: &Fingerprint,
    offset: i64,
    min_item_similarity: f64,
) -> Option<(usize, usize, f64)> {
    let mut best: Option<(usize, usize, f64)> = None;
    let mut current_start: Option<usize> = None;
    let mut current_len = 0usize;
    let mut current_sum = 0.0;

    let flush = |best: &mut Option<(usize, usize, f64)>,
                      current_start: &mut Option<usize>,
                      current_len: usize,
                      current_sum: f64| {
        if let Some(start) = current_start.take() {
            let is_longer = best.as_ref().map(|(_, len, _)| current_len > *len).unwrap_or(true);
            if is_longer {
                *best = Some((start, current_len, current_sum));
            }
        }
    };

    for (i, &item_a) in a.items.iter().enumerate() {
        let j = i as i64 + offset;
        let similarity = if j >= 0 {
            b.items.get(j as usize).map(|&item_b| bit_similarity(item_a, item_b))
        } else {
            None
        };

        match similarity {
            Some(sim) if sim >= min_item_similarity => {
                if current_start.is_none() {
                    current_start = Some(i);
                    current_len = 0;
                    current_sum = 0.0;
                }
                current_len += 1;
                current_sum += sim;
            }
            _ => flush(&mut best, &mut current_start, current_len, current_sum),
        }
    }
    flush(&mut best, &mut current_start, current_len, current_sum);

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(items: Vec<u32>, duration_ms: i64) -> Fingerprint {
        Fingerprint { duration_ms, items }
    }

    #[test]
    fn finds_identical_segment_at_zero_offset() {
        // 20 identical items surrounded by noise on both sides.
        let shared: Vec<u32> = (0..20).map(|i| i * 37).collect();
        let mut a = vec![0xAAAA_AAAA_u32; 5];
        a.extend(shared.clone());
        a.extend(vec![0x5555_5555_u32; 5]);

        let mut b = vec![0x1234_5678_u32; 5];
        b.extend(shared);
        b.extend(vec![0x8765_4321_u32; 5]);

        let a_fp = fp(a, 3000); // 30 items -> 100ms/item
        let b_fp = fp(b, 3000);

        let m = find_repeated_segment(&a_fp, &b_fp, 5, 0.99, 1500).unwrap();
        assert_eq!(m.a_start_ms, 500); // starts after the 5 noise items
        assert_eq!(m.a_end_ms, 2500);
        assert_eq!(m.b_start_ms, 500);
        assert_eq!(m.b_end_ms, 2500);
        assert!(m.similarity > 0.99);
    }

    #[test]
    fn finds_shifted_segment_via_offset() {
        let shared: Vec<u32> = (0..16).map(|i| i * 91).collect();
        let mut a = vec![0x1111_1111_u32; 2];
        a.extend(shared.clone());

        let mut b = vec![0x2222_2222_u32; 8]; // b's copy starts later
        b.extend(shared);

        let a_fp = fp(a, 1800); // 18 items -> 100ms/item
        let b_fp = fp(b, 2400); // 24 items -> 100ms/item

        let m = find_repeated_segment(&a_fp, &b_fp, 10, 0.99, 1000).unwrap();
        assert_eq!(m.a_start_ms, 200);
        assert_eq!(m.b_start_ms, 800);
    }

    #[test]
    fn returns_none_when_nothing_repeats() {
        // Every item maximally different (all bits flipped) at every
        // possible offset, so no alignment can clear an 0.8 similarity bar.
        let a_fp = fp(vec![0x0000_0000_u32; 40], 4000);
        let b_fp = fp(vec![0xFFFF_FFFF_u32; 40], 4000);

        assert!(find_repeated_segment(&a_fp, &b_fp, 10, 0.8, 500).is_none());
    }

    #[test]
    fn returns_none_below_min_run_length() {
        let shared: Vec<u32> = (0..3).map(|i| i * 17).collect(); // too short
        let mut a = vec![0xAAAA_AAAA_u32; 5];
        a.extend(shared.clone());
        let mut b = vec![0x5555_5555_u32; 5];
        b.extend(shared);

        let a_fp = fp(a, 800);
        let b_fp = fp(b, 800);

        assert!(find_repeated_segment(&a_fp, &b_fp, 5, 0.99, 5000).is_none());
    }

    #[test]
    fn returns_none_for_empty_fingerprint() {
        let a_fp = fp(vec![], 0);
        let b_fp = fp(vec![1, 2, 3], 300);
        assert!(find_repeated_segment(&a_fp, &b_fp, 5, 0.8, 100).is_none());
    }
}
