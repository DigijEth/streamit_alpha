//! Pure helpers over `GET /items/{id}/skip-segments` — no DOM/JS interop,
//! just "given the segments and the current playhead, what (if anything)
//! should the player show." Kept separate from `mod.rs` so the matching
//! logic is unit-testable without a browser.

use api_types::{SkipSegment, SkipSegmentType};

/// The segment (if any) whose `[start_ms, end_ms)` range contains
/// `position_ms`, restricted to `kinds` — `mod.rs` calls this once for
/// `[Intro, Recap]` (drives the Skip button) and separately checks for a
/// `Credits` segment (drives the Up Next prompt instead of a Skip button;
/// see `docs/PHASE1_DESIGN.md`'s "Autoplay / Up Next" section — credits is
/// the trigger point, not something a "Skip" button jumps over here).
pub fn active_segment(
    segments: &[SkipSegment],
    position_ms: i64,
    kinds: &[SkipSegmentType],
) -> Option<SkipSegment> {
    segments
        .iter()
        .find(|s| kinds.contains(&s.segment_type) && position_ms >= s.start_ms && position_ms < s.end_ms)
        .cloned()
}

/// Human label for the Skip button itself.
pub fn skip_label(segment_type: SkipSegmentType) -> &'static str {
    match segment_type {
        SkipSegmentType::Intro => "Skip Intro",
        SkipSegmentType::Recap => "Skip Recap",
        SkipSegmentType::Credits => "Skip Credits",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn segment(kind: SkipSegmentType, start_ms: i64, end_ms: i64) -> SkipSegment {
        SkipSegment {
            id: Uuid::new_v4(),
            media_item_id: Uuid::new_v4(),
            segment_type: kind,
            start_ms,
            end_ms,
            source: api_types::SkipSegmentSource::AutoDetected,
            confidence: Some(0.9),
        }
    }

    #[test]
    fn finds_segment_containing_position() {
        let segments = vec![segment(SkipSegmentType::Intro, 0, 30_000)];
        let found = active_segment(&segments, 5_000, &[SkipSegmentType::Intro, SkipSegmentType::Recap]);
        assert!(found.is_some());
    }

    #[test]
    fn ignores_segment_outside_position() {
        let segments = vec![segment(SkipSegmentType::Intro, 0, 30_000)];
        let found = active_segment(&segments, 30_001, &[SkipSegmentType::Intro, SkipSegmentType::Recap]);
        assert!(found.is_none());
    }

    #[test]
    fn ignores_segment_outside_requested_kinds() {
        let segments = vec![segment(SkipSegmentType::Credits, 0, 30_000)];
        let found = active_segment(&segments, 5_000, &[SkipSegmentType::Intro, SkipSegmentType::Recap]);
        assert!(found.is_none());
    }
}
