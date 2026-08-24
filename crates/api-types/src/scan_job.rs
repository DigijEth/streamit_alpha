//! `scan_jobs` / `scan_job_items` — job history and per-item scan outcomes.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::{ScanJobItemOutcome, ScanJobStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanJob {
    pub id: Uuid,
    pub library_id: Uuid,
    pub status: ScanJobStatus,
    pub items_found: i32,
    pub items_created: i32,
    pub items_updated: i32,
    pub items_failed: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanJobItem {
    pub id: Uuid,
    pub scan_job_id: Uuid,
    pub media_item_id: Option<Uuid>,
    pub file_path: String,
    pub outcome: ScanJobItemOutcome,
    /// Populated when `outcome == SkippedLocked`, naming the locked field.
    pub detail: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}
