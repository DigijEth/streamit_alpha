//! Centralized match confidence scoring — PHASE1_DESIGN.md decision #5:
//! "computed from title string similarity (Jaro-Winkler) + year-match bonus
//! + item-type match", not per-provider. Every named threshold/weight below
//! is a constant, not a scattered literal, per the same decision's
//! "hardcoded defaults for Phase 1" (configurable per library later).

use crate::types::{NormalizedMediaMetadata, SearchQuery};

/// `>= 0.85` auto-applies a match (writes fields, respecting locks).
pub const CONFIDENCE_AUTO_APPLY_THRESHOLD: f64 = 0.85;
/// `>= 0.5` (and below the auto-apply threshold) queues the match for
/// review without touching fields. Below this, the item stays unmatched.
pub const CONFIDENCE_REVIEW_THRESHOLD: f64 = 0.5;

/// Added when the query and candidate years match exactly.
const YEAR_EXACT_MATCH_BONUS: f64 = 0.15;
/// Added when the years are off by exactly one (release-date/region
/// ambiguity is common enough to reward a near-miss over no signal at all).
const YEAR_NEAR_MATCH_BONUS: f64 = 0.05;
/// Added when the candidate's item type matches the query's.
const ITEM_TYPE_MATCH_BONUS: f64 = 0.10;
/// Subtracted when it doesn't (e.g. a movie candidate for a show query) —
/// a title can coincidentally match across types, so this pulls a
/// same-name-wrong-type result back down rather than just withholding the
/// bonus.
const ITEM_TYPE_MISMATCH_PENALTY: f64 = 0.35;

/// What a computed confidence score means for the correction workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchDecision {
    /// `>= CONFIDENCE_AUTO_APPLY_THRESHOLD` — apply immediately.
    AutoApply,
    /// `>= CONFIDENCE_REVIEW_THRESHOLD` — queue for review.
    NeedsReview,
    /// Below `CONFIDENCE_REVIEW_THRESHOLD` — leave unmatched.
    Unmatched,
}

pub fn classify_confidence(score: f64) -> MatchDecision {
    if score >= CONFIDENCE_AUTO_APPLY_THRESHOLD {
        MatchDecision::AutoApply
    } else if score >= CONFIDENCE_REVIEW_THRESHOLD {
        MatchDecision::NeedsReview
    } else {
        MatchDecision::Unmatched
    }
}

/// Scores one candidate against the query that produced it. Clamped to
/// `[0.0, 1.0]` since the bonuses/penalty can otherwise push the raw
/// Jaro-Winkler similarity outside that range.
pub fn score_candidate(query: &SearchQuery, candidate: &NormalizedMediaMetadata) -> f64 {
    let title_similarity = strsim::jaro_winkler(
        &normalize_title(&query.title),
        &normalize_title(&candidate.title),
    );

    let mut score = title_similarity;

    match (query.year, candidate.year) {
        (Some(query_year), Some(candidate_year)) if query_year == candidate_year => {
            score += YEAR_EXACT_MATCH_BONUS;
        }
        (Some(query_year), Some(candidate_year))
            if (query_year - candidate_year).abs() == 1 =>
        {
            score += YEAR_NEAR_MATCH_BONUS;
        }
        _ => {}
    }

    if query.item_type == candidate.item_type {
        score += ITEM_TYPE_MATCH_BONUS;
    } else {
        score -= ITEM_TYPE_MISMATCH_PENALTY;
    }

    score.clamp(0.0, 1.0)
}

/// Reduces a title to the words in it, so a filename and a catalogue entry
/// can be compared on what they actually name.
///
/// Lowercasing alone is not enough. One side of this comparison is usually a
/// filename, which carries things a provider's title never does — a year, a
/// resolution, a source, a codec, a release group, and punctuation the
/// provider spells differently (`Doctor Who: The Day of the Doctor` against
/// `Doctor.Who.The.Day.of.the.Doctor.2013.1080p.BluRay.x264-GROUP`). Compared
/// verbatim those score far apart and the right match is rejected.
///
/// So: bracketed and parenthesised groups go, then release tokens, then
/// punctuation, leaving words separated by single spaces. Both sides are put
/// through it, which costs a clean title nothing.
fn normalize_title(title: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;

    for ch in title.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            c if c.is_ascii_alphanumeric() => current.push(c.to_ascii_lowercase()),
            _ => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
        }
    }
    if !current.is_empty() {
        words.push(current);
    }

    // Trailing release metadata. Cut at the first such token rather than
    // filtering throughout: everything after it is metadata too, and a title
    // that genuinely contains one of these words ("The Guest", "Extended
    // Family") keeps it as long as it is not where the tags begin.
    if let Some(cut) = words.iter().position(|word| is_release_token(word)) {
        if cut > 0 {
            words.truncate(cut);
        }
    }

    words.join(" ")
}

/// Tokens that mark the start of release metadata rather than part of a name.
fn is_release_token(word: &str) -> bool {
    // `1080p`, `720i`, `2160p`.
    if word.len() >= 3 {
        let (digits, suffix) = word.split_at(word.len() - 1);
        if (suffix == "p" || suffix == "i") && digits.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    matches!(
        word,
        "web" | "webrip" | "webdl" | "bluray" | "brrip" | "bdrip" | "hdtv" | "dvdrip" | "dvd"
            | "remux" | "x264" | "x265" | "h264" | "h265" | "hevc" | "xvid" | "divx" | "aac"
            | "ac3" | "dts" | "flac" | "hdr" | "sdr" | "proper" | "repack" | "internal"
            | "limited" | "uncut" | "multi" | "dual" | "subbed" | "dubbed" | "3d" | "sbs"
            | "hsbs" | "ou" | "hou"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use api_types::MediaItemType;

    fn candidate(title: &str, year: Option<i32>, item_type: MediaItemType) -> NormalizedMediaMetadata {
        NormalizedMediaMetadata {
            source_key: "tmdb".into(),
            external_id: "1".into(),
            item_type,
            title: title.into(),
            original_title: None,
            overview: None,
            year,
            runtime_minutes: None,
            genres: vec![],
            people: vec![],
            artwork: vec![],
            external_ids: vec![],
            ratings: Vec::new(),
        }
    }

    #[test]
    fn exact_title_and_year_auto_applies() {
        let query = SearchQuery::new("The Matrix", MediaItemType::Movie).with_year(Some(1999));
        let candidate = candidate("The Matrix", Some(1999), MediaItemType::Movie);
        let score = score_candidate(&query, &candidate);
        assert_eq!(classify_confidence(score), MatchDecision::AutoApply);
    }

    #[test]
    fn wrong_item_type_penalized() {
        let query = SearchQuery::new("The Matrix", MediaItemType::Movie).with_year(Some(1999));
        let candidate = candidate("The Matrix", Some(1999), MediaItemType::Show);
        let score = score_candidate(&query, &candidate);
        assert!(score < CONFIDENCE_AUTO_APPLY_THRESHOLD);
    }

    #[test]
    fn unrelated_title_stays_unmatched() {
        let query = SearchQuery::new("The Matrix", MediaItemType::Movie).with_year(Some(1999));
        let candidate = candidate("Xyzzy Plugh Qux Narwhal", None, MediaItemType::Movie);
        let score = score_candidate(&query, &candidate);
        assert_eq!(classify_confidence(score), MatchDecision::Unmatched);
    }
    /// A scene filename and the provider's own title name the same film. Before
    /// normalisation stripped release metadata these scored far apart and the
    /// correct match was rejected.
    #[test]
    fn a_scene_filename_still_matches_the_catalogue_title() {
        assert_eq!(
            normalize_title("Doctor Who The Day of the Doctor 2013 1080p 3D BluRay Half-OU DTS x264-HDMaNiAcS [PublicHD]"),
            "doctor who the day of the doctor 2013"
        );
        let similarity = strsim::jaro_winkler(
            &normalize_title("Doctor.Who.The.Day.of.the.Doctor.2013.1080p.BluRay.x264-GROUP"),
            &normalize_title("Doctor Who: The Day of the Doctor"),
        );
        assert!(similarity > 0.9, "similarity was {similarity}");
    }

    /// Punctuation differs between catalogues and filenames and must not count.
    #[test]
    fn punctuation_differences_do_not_count_against_a_match() {
        assert_eq!(
            normalize_title("Babylon 5: The Gathering"),
            normalize_title("Babylon 5 - The Gathering")
        );
    }

    /// Cutting at the first release token must not eat a title that happens to
    /// contain one of those words.
    #[test]
    fn a_title_containing_a_tag_word_keeps_it() {
        assert_eq!(normalize_title("The Guest"), "the guest");
        assert_eq!(normalize_title("Dual Survival"), "dual survival");
    }

    /// Bracketed groups are metadata wherever they appear.
    #[test]
    fn bracketed_groups_are_dropped_entirely() {
        assert_eq!(
            normalize_title("Some Film (2019) [1080p] {YIFY}"),
            "some film"
        );
    }

}
