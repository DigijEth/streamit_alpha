//! `/api/v1/libraries` — CRUD, `POST /{id}/scan`.

use std::fmt::Display;

use api_types::{
    CreateLibraryRequest, EmptyResponse, Library, ScanTriggerResponse, UpdateLibraryRequest,
};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    pub async fn create_library(&self, req: &CreateLibraryRequest) -> ApiResult<Library> {
        self.post_json("/libraries", req).await
    }

    pub async fn list_libraries(&self) -> ApiResult<Vec<Library>> {
        self.get_json("/libraries").await
    }

    pub async fn get_library(&self, id: impl Display) -> ApiResult<Library> {
        self.get_json(&format!("/libraries/{id}")).await
    }

    pub async fn update_library(
        &self,
        id: impl Display,
        req: &UpdateLibraryRequest,
    ) -> ApiResult<Library> {
        self.patch_json(&format!("/libraries/{id}"), req).await
    }

    pub async fn delete_library(&self, id: impl Display) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/libraries/{id}")).await
    }

    pub async fn scan_library(&self, id: impl Display) -> ApiResult<ScanTriggerResponse> {
        self.post_empty(&format!("/libraries/{id}/scan")).await
    }

    /// `DELETE /api/v1/libraries/{id}/paths/{path_id}` — removes a single
    /// `LibraryPath` (identified by its own `id`, not the raw path string).
    pub async fn remove_library_path(
        &self,
        id: impl Display,
        path_id: impl Display,
    ) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/libraries/{id}/paths/{path_id}")).await
    }
}
