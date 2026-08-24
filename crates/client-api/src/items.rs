//! `/api/v1/items` — browse/detail, plus every `/items/{id}/...` sub-route:
//! matches, fields, history, lock/unlock, skip-segments, next,
//! random-episode, trickplay, watch-state/bulk.

use std::fmt::Display;

use api_types::{
    BulkWatchStateRequest, BulkWatchStateResponse, EmptyResponse, ManualMatchSearchRequest,
    ManualMatchSearchResponse, MediaFile, MediaItem, MediaItemDetail, MediaItemSummary,
    MetadataFieldHistoryEntry, MetadataFieldValue, NextItemResponse, Page, PatchFieldRequest,
    PatchStereoFormatRequest, ProviderMatch, RandomEpisodeResponse, SetSkipSegmentRequest,
    SkipSegment, SkipSegmentsResponse, TrickplayResponse,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

/// `GET /items` query params. Exactly one of `library_id`/`parent_id` is
/// required server-side — there's no dedicated `api-types` DTO for this
/// query (it's server-internal, `routes::items::ListItemsQuery`), so it's
/// reconstructed here from the same fields.
#[derive(Debug, Clone, Default)]
pub struct ListItemsParams {
    pub library_id: Option<String>,
    pub parent_id: Option<String>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
}

impl ListItemsParams {
    pub fn by_library(library_id: impl Display) -> Self {
        Self { library_id: Some(library_id.to_string()), ..Default::default() }
    }

    pub fn by_parent(parent_id: impl Display) -> Self {
        Self { parent_id: Some(parent_id.to_string()), ..Default::default() }
    }

    pub fn page(mut self, page: u32) -> Self {
        self.page = Some(page);
        self
    }

    pub fn page_size(mut self, page_size: u32) -> Self {
        self.page_size = Some(page_size);
        self
    }
}

impl ApiClient {
    pub async fn list_items(&self, params: &ListItemsParams) -> ApiResult<Page<MediaItemSummary>> {
        let query = [
            ("library_id", params.library_id.clone()),
            ("parent_id", params.parent_id.clone()),
            ("page", params.page.map(|p| p.to_string())),
            ("page_size", params.page_size.map(|p| p.to_string())),
        ];
        self.get_json_query("/items", &query).await
    }

    pub async fn get_item(&self, id: impl Display) -> ApiResult<MediaItemDetail> {
        self.get_json(&format!("/items/{id}")).await
    }

    pub async fn list_matches(&self, id: impl Display) -> ApiResult<Vec<ProviderMatch>> {
        self.get_json(&format!("/items/{id}/matches")).await
    }

    pub async fn manual_search(
        &self,
        id: impl Display,
        req: &ManualMatchSearchRequest,
    ) -> ApiResult<ManualMatchSearchResponse> {
        self.post_json(&format!("/items/{id}/matches/search"), req).await
    }

    pub async fn select_match(
        &self,
        id: impl Display,
        match_id: impl Display,
    ) -> ApiResult<MediaItem> {
        self.post_empty(&format!("/items/{id}/matches/{match_id}/select")).await
    }

    pub async fn patch_field(
        &self,
        id: impl Display,
        field: impl Display,
        req: &PatchFieldRequest,
    ) -> ApiResult<MetadataFieldValue> {
        self.patch_json(&format!("/items/{id}/fields/{field}"), req).await
    }

    pub async fn patch_stereo_format(
        &self,
        id: impl Display,
        file_id: impl Display,
        req: &PatchStereoFormatRequest,
    ) -> ApiResult<MediaFile> {
        self.patch_json(&format!("/items/{id}/files/{file_id}/stereo-format"), req)
            .await
    }

    pub async fn list_history(&self, id: impl Display) -> ApiResult<Vec<MetadataFieldHistoryEntry>> {
        self.get_json(&format!("/items/{id}/history")).await
    }

    pub async fn lock_item(&self, id: impl Display) -> ApiResult<EmptyResponse> {
        self.post_empty(&format!("/items/{id}/lock")).await
    }

    pub async fn unlock_item(&self, id: impl Display) -> ApiResult<EmptyResponse> {
        self.post_empty(&format!("/items/{id}/unlock")).await
    }

    pub async fn get_skip_segments(&self, id: impl Display) -> ApiResult<SkipSegmentsResponse> {
        self.get_json(&format!("/items/{id}/skip-segments")).await
    }

    pub async fn set_skip_segment(
        &self,
        id: impl Display,
        req: &SetSkipSegmentRequest,
    ) -> ApiResult<SkipSegment> {
        self.patch_json(&format!("/items/{id}/skip-segments"), req).await
    }

    pub async fn next_item(&self, id: impl Display) -> ApiResult<NextItemResponse> {
        self.get_json(&format!("/items/{id}/next")).await
    }

    pub async fn random_episode(&self, id: impl Display) -> ApiResult<RandomEpisodeResponse> {
        self.get_json(&format!("/items/{id}/random-episode")).await
    }

    pub async fn trickplay(&self, id: impl Display) -> ApiResult<TrickplayResponse> {
        self.get_json(&format!("/items/{id}/trickplay")).await
    }

    pub async fn bulk_watch_state(
        &self,
        id: impl Display,
        req: &BulkWatchStateRequest,
    ) -> ApiResult<BulkWatchStateResponse> {
        self.post_json(&format!("/items/{id}/watch-state/bulk"), req).await
    }
}
