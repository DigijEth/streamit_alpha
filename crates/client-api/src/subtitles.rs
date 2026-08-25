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
    // raw byte body, and no caller in this workspace uploads one.
    //
    // The mechanism is no longer the obstacle it once was: `ApiClient` grew
    // `put_bytes` for the ROM save endpoints, so the `Uint8Array` conversion
    // the browser fetch API needs for a byte body already lives in
    // `client.rs`. Wrapping this endpoint is a `post_bytes` alongside it
    // whenever something actually needs to call it.

    pub async fn delete_subtitle(
        &self,
        item_id: impl Display,
        subtitle_id: impl Display,
    ) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/subtitles/{item_id}/{subtitle_id}")).await
    }
}
