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

fn normalize_title(title: &str) -> String {
    title.trim().to_lowercase()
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
}
