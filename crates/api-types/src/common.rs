//! Small shared helpers used across many DTO modules.

use serde::{Deserialize, Serialize};

/// Generic paginated list wrapper for list endpoints (`/items`, `/review-queue`, ...).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
}

/// Query params shared by most list endpoints.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PageParams {
    #[serde(default)]
    pub page: Option<u32>,
    #[serde(default)]
    pub page_size: Option<u32>,
}
