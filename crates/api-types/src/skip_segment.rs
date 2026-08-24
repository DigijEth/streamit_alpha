//! `skip_segments` — powers Skip Intro / Skip Recap / Next-Episode-at-credits.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::enums::{SkipSegmentSource, SkipSegmentType};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkipSegment {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub segment_type: SkipSegmentType,
    pub start_ms: i64,
    pub end_ms: i64,
    pub source: SkipSegmentSource,
    /// Present for `AutoDetected` segments; `None` for user-set ones.
    pub confidence: Option<f64>,
}

/// `PATCH /items/{id}/skip-segments` — manual correction; always writes with
/// `source = User`, which auto-detection will never overwrite on re-analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetSkipSegmentRequest {
    pub segment_type: SkipSegmentType,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkipSegmentsResponse {
    pub segments: Vec<SkipSegment>,
}
