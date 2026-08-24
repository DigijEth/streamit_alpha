//! `/api/v1/subtitles` — search/download/upload/delete per item.

use std::fmt::Display;

use api_types::{
    EmptyResponse, Subtitle, SubtitleCandidate, SubtitleDownloadRequest, SubtitleSearchRequest,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    pub async fn list_subtitles(&self, item_id: impl Display) -> ApiResult<Vec<Subtitle>> {
        self.get_json(&format!("/subtitles/{item_id}")).await
    }

    pub async fn search_subtitles(
        &self,
        item_id: impl Display,
        req: &SubtitleSearchRequest,
    ) -> ApiResult<Vec<SubtitleCandidate>> {
        self.post_json(&format!("/subtitles/{item_id}/search"), req).await
    }

    pub async fn download_subtitle(
        &self,
        item_id: impl Display,
        req: &SubtitleDownloadRequest,
    ) -> ApiResult<Subtitle> {
        self.post_json(&format!("/subtitles/{item_id}/download"), req).await
    }

    // NOTE: `POST /subtitles/{itemId}/upload` is intentionally not wrapped
    // here. Per `server::routes::subtitles::upload_subtitle`'s doc comment,
    // it has no `api-types` request DTO — it takes the subtitle file as a
    // raw byte body. Building that body means a `web_sys`/`js_sys`
    // `Uint8Array` conversion, which is outside this crate's declared
    // dependency footprint (api-types + gloo-net + serde/serde_json only).
    // A page component that needs it can issue the raw `gloo_net` request
    // itself against `client.url(&format!("/subtitles/{item_id}/upload"))`.

    pub async fn delete_subtitle(
        &self,
        item_id: impl Display,
        subtitle_id: impl Display,
    ) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/subtitles/{item_id}/{subtitle_id}")).await
    }
}
