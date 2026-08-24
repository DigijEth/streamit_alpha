//! Intro/credits/recap detection: extracts audio, fingerprints it, and
//! cross-correlates fingerprints across a season's episodes to find
//! segments that repeat near the start (intro) or end (credits) of most
//! episodes, and against the previous episode specifically (recap).
//! Results are written to `skip_segments` via [`SkipSegmentRepository`].
//!
//! Per PHASE1_DESIGN.md, this whole pipeline is best-effort: any failure
//! (missing `ffmpeg`/`fpcalc`, a corrupt file, too little agreement across
//! episodes) degrades to "no segment written" for the affected
//! episode/segment type, never a hard error that blocks analysis of the
//! rest of the season.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use storage::{MediaFileRepository, MediaItemRepository, SkipSegmentRepository, StreamitStorage};

use crate::audio::{extract_audio_window, scratch_wav_path, AudioWindow};
use crate::correlate::{find_repeated_segment, PairwiseMatch};
use crate::error::Result;
use crate::fingerprint::{fingerprint_file, Fingerprint};

// --- Tunables ---------------------------------------------------------

/// How much of the start of each episode to fingerprint. Covers a
/// typical cold-open + title sequence, and doubles as the recap-detection
/// window (a "previously on..." segment almost always lives here too).
const INTRO_WINDOW_SECS: f64 = 180.0;
/// How much of the end of each episode to fingerprint for credits.
const CREDITS_WINDOW_SECS: f64 = 180.0;

/// Per-item bit-similarity floor for a fingerprint frame to count as part
/// of a matched run.
const MIN_ITEM_SIMILARITY: f64 = 0.70;
const MIN_INTRO_RUN_MS: i64 = 8_000;
const MIN_CREDITS_RUN_MS: i64 = 5_000;
const MIN_RECAP_RUN_MS: i64 = 5_000;

/// How far (in seconds) the intro/credits alignment search is allowed to
/// slide — accounts for a longer/shorter cold open between episodes.
const INTRO_MAX_OFFSET_SECS: f64 = 45.0;
const CREDITS_MAX_OFFSET_SECS: f64 = 45.0;
/// Recap footage can appear anywhere in the previous episode's fingerprinted
/// window, so its search slack is the whole window.
const RECAP_MAX_OFFSET_SECS: f64 = INTRO_WINDOW_SECS;

/// Minimum fraction of a season's other episodes that must produce a
/// confident match against the reference episode before intro/credits is
/// considered real rather than a coincidental audio match.
const SEASON_AGREEMENT_FLOOR: f64 = 0.4;

/// Confidence gates below which a detection is discarded rather than
/// written — "low-confidence... detections leave the item with no segments
/// rather than a wrong guess" (PHASE1_DESIGN.md). Credits' floor is lower
/// per the design doc's "end-of-episode repetition is a weaker signal...
/// lower-confidence" call-out.
const INTRO_MIN_CONFIDENCE: f64 = 0.5;
const CREDITS_MIN_CONFIDENCE: f64 = 0.35;
const RECAP_MIN_CONFIDENCE: f64 = 0.45;

// --- Public types -------------------------------------------------------

/// One episode to analyze: its `media_items` id (what `skip_segments` rows
/// key off) and the path to its primary media file.
#[derive(Debug, Clone)]
pub struct EpisodeInput {
    pub media_item_id: Uuid,
    pub file_path: PathBuf,
}

/// Summary of what a season analysis pass did — surfaced for logging/job
/// history, not required for correctness (results are what's in
/// `skip_segments`, this is just visibility into a best-effort job).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SkipAnalysisOutcome {
    pub episodes_considered: usize,
    pub episodes_fingerprint_failed: usize,
    pub intro_segments_written: usize,
    pub credits_segments_written: usize,
    pub recap_segments_written: usize,
}

// --- Entry points ---------------------------------------------------------

/// Convenience wrapper: resolves a season's episodes (and each one's
/// primary media file) from storage, then runs [`analyze_season`]. Episodes
/// come back in `index_number` order (`MediaItemRepository::list_children`),
/// which matters for recap detection ("against the previous episode").
pub async fn analyze_season_by_id(
    storage: &StreamitStorage,
    season_id: Uuid,
    work_dir: &Path,
) -> Result<SkipAnalysisOutcome> {
    let children = storage.list_children(season_id).await?;

    let mut episodes = Vec::new();
    for item in children.into_iter().filter(|i| i.item_type == "episode") {
        let files = storage.list_media_files_by_item(item.id).await?;
        let Some(primary) = files.iter().find(|f| f.is_primary).or_else(|| files.first()) else {
            tracing::debug!(media_item_id = %item.id, "no media file for episode, skipping in skip-segment analysis");
            continue;
        };
        episodes.push(EpisodeInput {
            media_item_id: item.id,
            file_path: PathBuf::from(&primary.path),
        });
    }

    analyze_season(storage, &episodes, work_dir).await
}

/// Runs intro/credits/recap detection across `episodes` (expected to be the
/// episodes of one season, in playback order) and writes confident results
/// to `skip_segments`. `work_dir` holds scratch WAV files during analysis —
/// caller's responsibility to clean it up (or point it at somewhere already
/// TTL-evicted, e.g. under the transcode cache dir).
pub async fn analyze_season(
    storage: &StreamitStorage,
    episodes: &[EpisodeInput],
    work_dir: &Path,
) -> Result<SkipAnalysisOutcome> {
    let mut outcome = SkipAnalysisOutcome::default();

    // Need at least two episodes to cross-correlate anything.
    if episodes.len() < 2 {
        return Ok(outcome);
    }

    tokio::fs::create_dir_all(work_dir).await?;

    let mut analyzed = Vec::with_capacity(episodes.len());
    for episode in episodes {
        outcome.episodes_considered += 1;
        match fingerprint_episode(episode, work_dir).await {
            Some(fp) => analyzed.push(fp),
            None => outcome.episodes_fingerprint_failed += 1,
        }
    }

    // --- Intro: reference = first successfully-fingerprinted episode,
    // matched against every other episode's start window.
    if let Some((reference, rest)) = split_first(&analyzed, |e| e.start_fp.is_some()) {
        let (pairs, eligible) =
            pairwise_matches(reference, &rest, |e| e.start_fp.as_ref(), INTRO_MAX_OFFSET_SECS, MIN_INTRO_RUN_MS);
        outcome.intro_segments_written +=
            write_season_segment(storage, "intro", reference, &pairs, eligible, INTRO_MIN_CONFIDENCE).await;
    }

    // --- Credits: same shape, using each episode's end window.
    if let Some((reference, rest)) = split_first(&analyzed, |e| e.end_fp.is_some()) {
        let (pairs, eligible) =
            pairwise_matches(reference, &rest, |e| e.end_fp.as_ref(), CREDITS_MAX_OFFSET_SECS, MIN_CREDITS_RUN_MS);
        outcome.credits_segments_written +=
            write_season_segment(storage, "credits", reference, &pairs, eligible, CREDITS_MIN_CONFIDENCE).await;
    }

    // --- Recap: each episode's start window against the *previous*
    // episode's start window specifically (not the whole season).
    for window in analyzed.windows(2) {
        let [previous, current] = window else { continue };
        let (Some(cur_fp), Some(prev_fp)) = (&current.start_fp, &previous.start_fp) else {
            continue;
        };
        let max_offset = max_offset_items(prev_fp, RECAP_MAX_OFFSET_SECS);
        let Some(m) = find_repeated_segment(cur_fp, prev_fp, max_offset, MIN_ITEM_SIMILARITY, MIN_RECAP_RUN_MS) else {
            continue;
        };
        if m.similarity < RECAP_MIN_CONFIDENCE {
            continue;
        }
        let written = storage
            .upsert_auto_detected(current.media_item_id, "recap", m.a_start_ms, m.a_end_ms, m.similarity)
            .await?;
        if written.source == "auto_detected" {
            outcome.recap_segments_written += 1;
        }
    }

    Ok(outcome)
}

// --- Internals ------------------------------------------------------------

struct EpisodeFingerprints {
    media_item_id: Uuid,
    start_fp: Option<Fingerprint>,
    end_fp: Option<Fingerprint>,
}

/// Extracts and fingerprints one episode's start and end audio windows.
/// Best-effort per side: a probe/extract/fingerprint failure on one window
/// doesn't take down the other, and a total failure just yields `None`
/// fields rather than propagating an error out of the whole season job.
async fn fingerprint_episode(episode: &EpisodeInput, work_dir: &Path) -> Option<EpisodeFingerprints> {
    let probe = match transcode::probe(&episode.file_path).await {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(media_item_id = %episode.media_item_id, error = %err, "probe failed, skipping episode in skip-segment analysis");
            return None;
        }
    };
    let Some(duration_ms) = probe.duration_ms else {
        tracing::warn!(media_item_id = %episode.media_item_id, "no duration from probe, skipping episode in skip-segment analysis");
        return None;
    };
    let duration_secs = duration_ms as f64 / 1000.0;

    let start_fp = fingerprint_window(
        episode,
        work_dir,
        "start",
        AudioWindow::FromStart {
            duration_secs: INTRO_WINDOW_SECS.min(duration_secs),
        },
    )
    .await;

    let end_fp = if duration_secs > CREDITS_WINDOW_SECS {
        fingerprint_window(
            episode,
            work_dir,
            "end",
            AudioWindow::FromEnd {
                duration_secs: CREDITS_WINDOW_SECS,
                total_duration_secs: duration_secs,
            },
        )
        .await
    } else {
        None
    };

    if start_fp.is_none() && end_fp.is_none() {
        return None;
    }

    Some(EpisodeFingerprints {
        media_item_id: episode.media_item_id,
        start_fp,
        end_fp,
    })
}

async fn fingerprint_window(
    episode: &EpisodeInput,
    work_dir: &Path,
    label: &str,
    window: AudioWindow,
) -> Option<Fingerprint> {
    let wav_path = scratch_wav_path(work_dir, episode.media_item_id, label);

    if let Err(err) = extract_audio_window(&episode.file_path, &wav_path, window).await {
        tracing::warn!(media_item_id = %episode.media_item_id, window = label, error = %err, "audio extraction failed, best-effort skip");
        return None;
    }

    let result = fingerprint_file(&wav_path).await;
    let _ = tokio::fs::remove_file(&wav_path).await; // best-effort scratch cleanup

    match result {
        Ok(fp) => Some(fp),
        Err(err) => {
            tracing::warn!(media_item_id = %episode.media_item_id, window = label, error = %err, "fingerprinting failed, best-effort skip");
            None
        }
    }
}

/// Splits `episodes` into `(first episode matching `has`, the rest)`,
/// preserving order and dropping episodes that fail `has` entirely from
/// "the rest" as well (they have nothing to compare).
fn split_first<'a>(
    episodes: &'a [EpisodeFingerprints],
    has: impl Fn(&EpisodeFingerprints) -> bool,
) -> Option<(&'a EpisodeFingerprints, Vec<&'a EpisodeFingerprints>)> {
    let mut iter = episodes.iter().filter(|e| has(e));
    let reference = iter.next()?;
    let rest: Vec<_> = iter.collect();
    Some((reference, rest))
}

/// Runs [`find_repeated_segment`] between `reference` and every episode in
/// `rest`, using `select` to pick which fingerprint (start or end window)
/// each episode contributes. Returns the successful matches plus the count
/// of episodes that were *eligible* to match at all (had the relevant
/// fingerprint) — the denominator [`write_season_segment`] needs for
/// season-wide agreement.
fn pairwise_matches<'a>(
    reference: &EpisodeFingerprints,
    rest: &[&'a EpisodeFingerprints],
    select: impl Fn(&EpisodeFingerprints) -> Option<&Fingerprint>,
    max_offset_secs: f64,
    min_run_ms: i64,
) -> (Vec<(Uuid, PairwiseMatch)>, usize) {
    let Some(reference_fp) = select(reference) else {
        return (Vec::new(), 0);
    };
    let max_offset = max_offset_items(reference_fp, max_offset_secs);
    let eligible: Vec<&EpisodeFingerprints> = rest.iter().copied().filter(|e| select(e).is_some()).collect();

    let pairs = eligible
        .iter()
        .filter_map(|episode| {
            let other_fp = select(episode)?;
            let m = find_repeated_segment(reference_fp, other_fp, max_offset, MIN_ITEM_SIMILARITY, min_run_ms)?;
            Some((episode.media_item_id, m))
        })
        .collect();

    (pairs, eligible.len())
}

/// Aggregates pairwise matches into a season-level confidence — average
/// per-match similarity scaled by how many of the eligible episodes agreed
/// at all (`SEASON_AGREEMENT_FLOOR` gates out a match found in only a
/// couple of episodes, which is more likely a coincidental audio match than
/// a real intro/credits sequence) — and, if it clears `min_confidence`,
/// writes an `auto_detected` `skip_segments` row for the reference episode
/// and every episode that matched it. Returns how many rows were actually
/// written as `auto_detected` (a row already user-corrected is left alone
/// and not counted).
async fn write_season_segment(
    storage: &StreamitStorage,
    segment_type: &str,
    reference: &EpisodeFingerprints,
    pairs: &[(Uuid, PairwiseMatch)],
    eligible: usize,
    min_confidence: f64,
) -> usize {
    if pairs.is_empty() || eligible == 0 {
        return 0;
    }

    let agreement = pairs.len() as f64 / eligible as f64;
    if agreement < SEASON_AGREEMENT_FLOOR {
        return 0;
    }

    let avg_similarity: f64 = pairs.iter().map(|(_, m)| m.similarity).sum::<f64>() / pairs.len() as f64;

    let mut a_starts: Vec<i64> = pairs.iter().map(|(_, m)| m.a_start_ms).collect();
    let mut a_ends: Vec<i64> = pairs.iter().map(|(_, m)| m.a_end_ms).collect();
    a_starts.sort_unstable();
    a_ends.sort_unstable();
    let ref_start_ms = median(&a_starts);
    let ref_end_ms = median(&a_ends);

    let confidence = (avg_similarity * agreement).clamp(0.0, 1.0);
    if confidence < min_confidence {
        return 0;
    }

    let mut written = 0;

    if let Ok(row) = storage
        .upsert_auto_detected(reference.media_item_id, segment_type, ref_start_ms, ref_end_ms, confidence)
        .await
    {
        if row.source == "auto_detected" {
            written += 1;
        }
    }

    for (media_item_id, m) in pairs {
        if let Ok(row) = storage
            .upsert_auto_detected(*media_item_id, segment_type, m.b_start_ms, m.b_end_ms, confidence)
            .await
        {
            if row.source == "auto_detected" {
                written += 1;
            }
        }
    }

    written
}

fn median(sorted: &[i64]) -> i64 {
    let n = sorted.len();
    if n == 0 {
        return 0;
    }
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2
    }
}

/// Converts a search-slack duration in seconds into a fingerprint-item
/// count, using this specific fingerprint's own items-per-second rate
/// (derived from its reported duration, same as [`Fingerprint::ms_per_item`]).
fn max_offset_items(fp: &Fingerprint, max_offset_secs: f64) -> usize {
    let ms_per_item = fp.ms_per_item();
    if ms_per_item <= 0.0 {
        return 0;
    }
    ((max_offset_secs * 1000.0) / ms_per_item).round().max(0.0) as usize
}
