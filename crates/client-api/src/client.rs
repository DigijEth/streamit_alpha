//! `ApiClient` — holds the backend base URL and the current session's
//! bearer token, and the low-level `send`/`decode` plumbing every
//! domain module (`items`, `me`, `auth`, ...) builds its endpoint methods
//! on top of.
//!
//! Token handling: `ApiClient` is a small, cheaply-`Clone`-able value
//! (a `String` base URL + an `Option<String>` token). `apps/frontend`'s
//! `AuthContext` is expected to hold one signal-wrapped `ApiClient` and
//! call `.with_token(...)` / `.clear_token()` to produce the next value
//! whenever login/refresh/logout changes the session — same pattern as
//! any other piece of `AuthContext` state.
//!
//! Base URL handling: same idea as the token — `.set_base_url(...)`
//! mutates in place for a caller holding the client in a `Signal`. This is
//! what the frontend's first-launch "connect to server" screen calls once
//! a server is picked/entered, before ever hitting `/setup` or `/login`.
//!
//! Transport is target-split, not just the request bodies: `gloo-net`
//! wraps the browser `fetch` API and is only pulled in (see `Cargo.toml`)
//! for `wasm32` (the web build). The desktop build is a real native
//! process with no browser to lean on, so on every other target this uses
//! `reqwest` instead. Both transports implement the exact same private
//! surface (`get`/`post`/`patch`/`delete`, `get_json`/`post_json`/...), so
//! everything above this file — every domain module, `apps/frontend`'s
//! pages — is written once and just works on both targets.

const API_PREFIX: &str = "/api/v1";

/// Thin HTTP client for the StreamIt `/api/v1` surface. Every request/
/// response body is a type from `api-types` — this crate holds no DTOs of
/// its own (besides the odd endpoint, noted inline, that the server itself
/// doesn't return a typed DTO for).
#[derive(Debug, Clone)]
pub struct ApiClient {
    base_url: String,
    token: Option<String>,
    /// This install's device identity, attached to every request as the
    /// `X-StreamIt-Device-*` headers — see [`ApiClient::with_device`].
    /// `None` (the default) for any caller that isn't a device: the
    /// browser-hosted admin UI, and this crate's own tests.
    device: Option<api_types::RegisterDeviceRequest>,
}

impl ApiClient {
    /// `base_url` is the scheme+host(+port) the server is reachable at,
    /// e.g. `"http://localhost:8080"` — no trailing slash required, and no
    /// `/api/v1` suffix (every method adds that itself).
    pub fn new(base_url: impl Into<String>) -> Self {
        Self { base_url: base_url.into(), token: None, device: None }
    }

    /// Builder-style: returns a client that identifies itself as this
    /// device on every subsequent request.
    ///
    /// The server uses those headers for two things (see
    /// `crates/server/src/device_context.rs`): populating the admin
    /// "Devices" list, and refusing a device an administrator has revoked.
    /// The second is why the identity rides along on *every* request rather
    /// than being announced once at pairing — a device that only identified
    /// itself when it felt like it could not be cut off.
    ///
    /// Desktop only in practice. The web admin UI is a browser tab, not an
    /// install: it has no stable identity to report, and listing every
    /// browser that ever opened the settings page as a "connected device"
    /// would bury the actual clients.
    pub fn with_device(mut self, device: api_types::RegisterDeviceRequest) -> Self {
        self.device = Some(device);
        self
    }

    /// Sets (or clears, with `None`) the device identity in place — the
    /// mutating counterpart to [`Self::with_device`] for a caller holding
    /// the client in a `Signal`.
    pub fn set_device(&mut self, device: Option<api_types::RegisterDeviceRequest>) {
        self.device = device;
    }

    /// This client's device identity, if it has one.
    pub fn device(&self) -> Option<&api_types::RegisterDeviceRequest> {
        self.device.as_ref()
    }

    /// Builder-style: returns a client that attaches `Authorization: Bearer
    /// <token>` to every subsequent request.
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Current bearer token, if any.
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// Sets (or clears, with `None`) the bearer token in place — the
    /// mutating counterpart to `with_token` for callers holding the client
    /// in a `Signal`/`RefCell` rather than rebuilding it.
    pub fn set_token(&mut self, token: Option<String>) {
        self.token = token;
    }

    /// Drops the bearer token in place. Equivalent to `set_token(None)`.
    pub fn clear_token(&mut self) {
        self.token = None;
    }

    /// The base URL this client currently targets. Used by the first-launch
    /// "connect to server" screen to show/persist the server the caller
    /// picked (`apps/frontend::server_config`).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Repoints this client at a different server in place — the mutating
    /// counterpart to `new` for a caller holding the client in a `Signal`.
    /// This is what the first-launch connect screen calls once a server is
    /// picked (auto-discovered or typed in manually), before the app ever
    /// proceeds to `/setup`/`/login`. Any existing bearer token is dropped:
    /// a session token from one server is meaningless against another.
    ///
    /// The device identity is deliberately *kept*: it describes this
    /// install, not the connection, and the same device connecting to a
    /// second server should be recognisable as the same device there. Its
    /// `cert_fingerprint` field is the exception — that one is per-server,
    /// so a caller that tracks pins is expected to refresh it via
    /// [`Self::set_device`] for the new server.
    pub fn set_base_url(&mut self, base_url: impl Into<String>) {
        self.base_url = base_url.into();
        self.token = None;
    }

    /// Joins the configured base URL + `/api/v1` + `path`. `path` must
    /// start with `/`.
    pub fn url(&self, path: &str) -> String {
        format!("{}{API_PREFIX}{path}", self.base_url.trim_end_matches('/'))
    }
}

// --- web transport (wasm32 only) — browser `fetch` via `gloo-net` --------

#[cfg(target_arch = "wasm32")]
mod web_transport {
    use gloo_net::http::{Request, RequestBuilder, Response};
    use serde::de::DeserializeOwned;
    use serde::Serialize;

    use super::ApiClient;
    use crate::error::{ApiError, ApiResult};

    impl ApiClient {
        fn authorize(&self, builder: RequestBuilder) -> RequestBuilder {
            let builder = match self.token() {
                Some(token) => builder.header("Authorization", &format!("Bearer {token}")),
                None => builder,
            };
            self.identify_device(builder)
        }

        /// Attaches the `X-StreamIt-Device-*` headers when this client has a
        /// device identity. A no-op for the browser build, which never sets
        /// one — see [`ApiClient::with_device`].
        fn identify_device(&self, builder: RequestBuilder) -> RequestBuilder {
            let Some(device) = self.device() else {
                return builder;
            };
            let builder = builder
                .header(api_types::DEVICE_ID_HEADER, &device.device_id)
                .header(api_types::DEVICE_NAME_HEADER, &device.display_name)
                .header(api_types::DEVICE_TYPE_HEADER, &device.device_type)
                .header(api_types::DEVICE_PLATFORM_HEADER, &device.platform);
            match device.cert_fingerprint.as_deref() {
                Some(fingerprint) => {
                    builder.header(api_types::DEVICE_FINGERPRINT_HEADER, fingerprint)
                }
                None => builder,
            }
        }

        pub(crate) fn get(&self, path: &str) -> RequestBuilder {
            self.authorize(Request::get(&self.url(path)))
        }

        pub(crate) fn post(&self, path: &str) -> RequestBuilder {
            self.authorize(Request::post(&self.url(path)))
        }

        pub(crate) fn patch(&self, path: &str) -> RequestBuilder {
            self.authorize(Request::patch(&self.url(path)))
        }

        pub(crate) fn delete(&self, path: &str) -> RequestBuilder {
            self.authorize(Request::delete(&self.url(path)))
        }

        pub(crate) fn put(&self, path: &str) -> RequestBuilder {
            self.authorize(Request::put(&self.url(path)))
        }

        /// `GET path` returning the raw response body, optionally asking for
        /// one byte range (`range_header` is a complete `Range` header value,
        /// e.g. `"bytes=0-1048575"`).
        ///
        /// Separate from `get_json` because the bodies this fetches — ROM
        /// images, battery saves, save states — are opaque binary that no
        /// party on either side of the wire parses.
        pub(crate) async fn get_bytes(
            &self,
            path: &str,
            range_header: Option<&str>,
        ) -> ApiResult<Vec<u8>> {
            let builder = match range_header {
                Some(value) => self.get(path).header("Range", value),
                None => self.get(path),
            };
            let response = builder.send().await?;
            Self::decode_bytes(response).await
        }

        /// `PUT path` with a raw binary body, decoded as `T`.
        pub(crate) async fn put_bytes<T: DeserializeOwned>(
            &self,
            path: &str,
            body: &[u8],
        ) -> ApiResult<T> {
            let payload = js_sys::Uint8Array::from(body);
            let request = self
                .put(path)
                .header("Content-Type", "application/octet-stream")
                .body(payload)?;
            Self::decode(request.send().await?).await
        }

        /// Binary counterpart to `decode`: 2xx yields the raw bytes, anything
        /// else is turned into the same `ApiError::Status` a JSON call would
        /// have produced (error bodies stay JSON even when success bodies are
        /// binary).
        async fn decode_bytes(response: Response) -> ApiResult<Vec<u8>> {
            let status = response.status();
            if response.ok() {
                response.binary().await.map_err(ApiError::from)
            } else {
                let body = response.text().await.unwrap_or_default();
                let message = serde_json::from_str::<api_types::ApiError>(&body)
                    .map(|e| e.message)
                    .unwrap_or(body);
                Err(ApiError::Status { status, message })
            }
        }

        /// `GET path`, no query params, decoded as `T`.
        pub(crate) async fn get_json<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
            let response = self.get(path).send().await?;
            Self::decode(response).await
        }

        /// `GET path?k=v&...`, decoded as `T`. `params` skips pairs whose value
        /// is `None` so optional query params can be passed straight through.
        pub(crate) async fn get_json_query<T: DeserializeOwned>(
            &self,
            path: &str,
            params: &[(&str, Option<String>)],
        ) -> ApiResult<T> {
            let pairs: Vec<(&str, &str)> = params
                .iter()
                .filter_map(|(k, v)| v.as_deref().map(|v| (*k, v)))
                .collect();
            let response = self.get(path).query(pairs).send().await?;
            Self::decode(response).await
        }

        /// `POST path` with a JSON body, decoded as `T`.
        pub(crate) async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
            &self,
            path: &str,
            body: &B,
        ) -> ApiResult<T> {
            let request = self.post(path).json(body)?;
            Self::decode(request.send().await?).await
        }

        /// `POST path` with no body, decoded as `T` — the lock/unlock/logout/
        /// select-match family of endpoints.
        pub(crate) async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
            let response = self.post(path).send().await?;
            Self::decode(response).await
        }

        /// `PATCH path` with a JSON body, decoded as `T`.
        pub(crate) async fn patch_json<B: Serialize + ?Sized, T: DeserializeOwned>(
            &self,
            path: &str,
            body: &B,
        ) -> ApiResult<T> {
            let request = self.patch(path).json(body)?;
            Self::decode(request.send().await?).await
        }

        /// `DELETE path`, decoded as `T` (almost always `api_types::EmptyResponse`).
        pub(crate) async fn delete_json<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
            let response = self.delete(path).send().await?;
            Self::decode(response).await
        }

        /// Shared response handling: 2xx decodes the body as `T`; anything else
        /// reads the body once as text and tries to parse it as the server's
        /// `api_types::ApiError` shape for a human-readable message, falling
        /// back to the raw text.
        async fn decode<T: DeserializeOwned>(response: Response) -> ApiResult<T> {
            let status = response.status();
            if response.ok() {
                response.json::<T>().await.map_err(ApiError::from)
            } else {
                let body = response.text().await.unwrap_or_default();
                let message = serde_json::from_str::<api_types::ApiError>(&body)
                    .map(|e| e.message)
                    .unwrap_or(body);
                Err(ApiError::Status { status, message })
            }
        }
    }
}

// --- desktop transport (everything else) — native HTTP via `reqwest` -----

#[cfg(not(target_arch = "wasm32"))]
mod native_transport {
    use reqwest::{Client, RequestBuilder, Response};
    use serde::de::DeserializeOwned;
    use serde::Serialize;

    use super::ApiClient;
    use crate::error::{ApiError, ApiResult};

    /// The pooled `reqwest::Client` for the server this `ApiClient` points
    /// at.
    ///
    /// One client *per server* rather than one per process: each carries
    /// the trust-on-first-use `rustls::ClientConfig` for that server's
    /// pinned certificate, and a `TofuVerifier` is bound to exactly one
    /// server identity (see `crate::pinned_tls`). They are cached and
    /// reused for the life of the process, so connection/DNS/TLS state is
    /// still shared across requests the way `reqwest`'s own guidance asks
    /// for. `ApiClient` itself stays a plain, cheap `Clone`-able value
    /// (matching the web transport, and `AuthContext`'s expectation that it
    /// can live in a `Signal`) rather than growing a `reqwest::Client`
    /// field — it just looks its transport up by base URL.
    fn http_client(api: &ApiClient) -> Client {
        crate::pinned_tls::client_for(api.base_url())
    }

    impl ApiClient {
        fn authorize(&self, builder: RequestBuilder) -> RequestBuilder {
            let builder = match self.token() {
                Some(token) => builder.header("Authorization", format!("Bearer {token}")),
                None => builder,
            };
            self.identify_device(builder)
        }

        /// Attaches the `X-StreamIt-Device-*` headers when this client has a
        /// device identity — see [`ApiClient::with_device`]. This is the
        /// transport the desktop client actually uses, so this is the path
        /// that populates the server's `devices` table and that a
        /// revocation is enforced against.
        fn identify_device(&self, builder: RequestBuilder) -> RequestBuilder {
            let Some(device) = self.device() else {
                return builder;
            };
            let builder = builder
                .header(api_types::DEVICE_ID_HEADER, &device.device_id)
                .header(api_types::DEVICE_NAME_HEADER, &device.display_name)
                .header(api_types::DEVICE_TYPE_HEADER, &device.device_type)
                .header(api_types::DEVICE_PLATFORM_HEADER, &device.platform);
            match device.cert_fingerprint.as_deref() {
                Some(fingerprint) => {
                    builder.header(api_types::DEVICE_FINGERPRINT_HEADER, fingerprint)
                }
                None => builder,
            }
        }

        /// Turns a `reqwest` transport failure into an `ApiError`,
        /// upgrading the message when the real cause was a certificate
        /// pin mismatch.
        ///
        /// The verifier's own record is consulted *first* and is
        /// authoritative: by the time a custom-verifier rejection has been
        /// through `rustls` and `reqwest` it is an opaque handshake
        /// failure, and `rustls::Error::source()` returns `None` for every
        /// variant, so the error chain cannot be walked for it (see
        /// `crate::pinned_tls::last_mismatch`).
        ///
        /// Why this lives in the transport rather than in the one screen
        /// that knows about pinning: an identity change makes *every*
        /// request to that server fail, on whatever page the user happens
        /// to be on. Reporting those as a generic "connection failed"
        /// would describe the single event this client exists to detect as
        /// a flaky network. The typed pair is still available via
        /// `crate::last_mismatch` for a screen that wants to render both
        /// fingerprints and offer a deliberate re-trust.
        fn transport_error(&self, err: reqwest::Error) -> ApiError {
            match crate::pinned_tls::last_mismatch(self.base_url()) {
                Some(mismatch) => ApiError::Transport(format!(
                    "This server's identity has changed, so the connection was refused.                      Expected certificate {}, but it presented {}. Either the server was                      reinstalled or had its key rotated, or something is impersonating it.",
                    mismatch.pinned, mismatch.presented
                )),
                None => ApiError::Transport(err.to_string()),
            }
        }

        pub(crate) fn get(&self, path: &str) -> RequestBuilder {
            self.authorize(http_client(self).get(self.url(path)))
        }

        pub(crate) fn post(&self, path: &str) -> RequestBuilder {
            self.authorize(http_client(self).post(self.url(path)))
        }

        pub(crate) fn patch(&self, path: &str) -> RequestBuilder {
            self.authorize(http_client(self).patch(self.url(path)))
        }

        pub(crate) fn delete(&self, path: &str) -> RequestBuilder {
            self.authorize(http_client(self).delete(self.url(path)))
        }

        pub(crate) fn put(&self, path: &str) -> RequestBuilder {
            self.authorize(http_client(self).put(self.url(path)))
        }

        /// `GET path` returning the raw response body, optionally asking for
        /// one byte range (`range_header` is a complete `Range` header value,
        /// e.g. `"bytes=0-1048575"`).
        ///
        /// Separate from `get_json` because the bodies this fetches — ROM
        /// images, battery saves, save states — are opaque binary that no
        /// party on either side of the wire parses.
        pub(crate) async fn get_bytes(
            &self,
            path: &str,
            range_header: Option<&str>,
        ) -> ApiResult<Vec<u8>> {
            let builder = match range_header {
                Some(value) => self.get(path).header("Range", value),
                None => self.get(path),
            };
            let response = builder.send().await.map_err(|err| self.transport_error(err))?;
            Self::decode_bytes(response).await
        }

        /// `PUT path` with a raw binary body, decoded as `T`.
        pub(crate) async fn put_bytes<T: DeserializeOwned>(
            &self,
            path: &str,
            body: &[u8],
        ) -> ApiResult<T> {
            let response = self
                .put(path)
                .header("Content-Type", "application/octet-stream")
                .body(body.to_vec())
                .send()
                .await
                .map_err(|err| self.transport_error(err))?;
            Self::decode(response).await
        }

        /// Binary counterpart to `decode`: 2xx yields the raw bytes, anything
        /// else is turned into the same `ApiError::Status` a JSON call would
        /// have produced (error bodies stay JSON even when success bodies are
        /// binary).
        async fn decode_bytes(response: Response) -> ApiResult<Vec<u8>> {
            let status = response.status().as_u16();
            if response.status().is_success() {
                response
                    .bytes()
                    .await
                    .map(|bytes| bytes.to_vec())
                    .map_err(ApiError::from)
            } else {
                let body = response.text().await.unwrap_or_default();
                let message = serde_json::from_str::<api_types::ApiError>(&body)
                    .map(|e| e.message)
                    .unwrap_or(body);
                Err(ApiError::Status { status, message })
            }
        }

        /// `GET path`, no query params, decoded as `T`.
        pub(crate) async fn get_json<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
            let response = self.get(path).send().await.map_err(|err| self.transport_error(err))?;
            Self::decode(response).await
        }

        /// `GET path?k=v&...`, decoded as `T`. `params` skips pairs whose value
        /// is `None` so optional query params can be passed straight through.
        pub(crate) async fn get_json_query<T: DeserializeOwned>(
            &self,
            path: &str,
            params: &[(&str, Option<String>)],
        ) -> ApiResult<T> {
            let pairs: Vec<(&str, &str)> = params
                .iter()
                .filter_map(|(k, v)| v.as_deref().map(|v| (*k, v)))
                .collect();
            let response = self.get(path).query(&pairs).send().await.map_err(|err| self.transport_error(err))?;
            Self::decode(response).await
        }

        /// `POST path` with a JSON body, decoded as `T`.
        pub(crate) async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
            &self,
            path: &str,
            body: &B,
        ) -> ApiResult<T> {
            let response = self.post(path).json(body).send().await.map_err(|err| self.transport_error(err))?;
            Self::decode(response).await
        }

        /// `POST path` with no body, decoded as `T` — the lock/unlock/logout/
        /// select-match family of endpoints.
        pub(crate) async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
            let response = self.post(path).send().await.map_err(|err| self.transport_error(err))?;
            Self::decode(response).await
        }

        /// `PATCH path` with a JSON body, decoded as `T`.
        pub(crate) async fn patch_json<B: Serialize + ?Sized, T: DeserializeOwned>(
            &self,
            path: &str,
            body: &B,
        ) -> ApiResult<T> {
            let response = self.patch(path).json(body).send().await.map_err(|err| self.transport_error(err))?;
            Self::decode(response).await
        }

        /// `DELETE path`, decoded as `T` (almost always `api_types::EmptyResponse`).
        pub(crate) async fn delete_json<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
            let response = self.delete(path).send().await.map_err(|err| self.transport_error(err))?;
            Self::decode(response).await
        }

        /// Shared response handling: 2xx decodes the body as `T`; anything else
        /// reads the body once as text and tries to parse it as the server's
        /// `api_types::ApiError` shape for a human-readable message, falling
        /// back to the raw text.
        async fn decode<T: DeserializeOwned>(response: Response) -> ApiResult<T> {
            let status = response.status().as_u16();
            if response.status().is_success() {
                response.json::<T>().await.map_err(ApiError::from)
            } else {
                let body = response.text().await.unwrap_or_default();
                let message = serde_json::from_str::<api_types::ApiError>(&body)
                    .map(|e| e.message)
                    .unwrap_or(body);
                Err(ApiError::Status { status, message })
            }
        }
    }
}
