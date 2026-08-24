//! `/api/v1/users` — admin: create/list/delete viewing accounts.

use std::fmt::Display;

use api_types::{CreateUserRequest, EmptyResponse, User};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    pub async fn create_user(&self, req: &CreateUserRequest) -> ApiResult<User> {
        self.post_json("/users", req).await
    }

    pub async fn list_users(&self) -> ApiResult<Vec<User>> {
        self.get_json("/users").await
    }

    pub async fn delete_user(&self, id: impl Display) -> ApiResult<EmptyResponse> {
        self.delete_json(&format!("/users/{id}")).await
    }
}
