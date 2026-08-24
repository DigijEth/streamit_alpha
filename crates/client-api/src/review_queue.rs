//! `/api/v1/review-queue` — computed view of unmatched/needs_review items.

use api_types::ReviewQueueEntry;

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    pub async fn list_review_queue(&self) -> ApiResult<Vec<ReviewQueueEntry>> {
        self.get_json("/review-queue").await
    }
}
