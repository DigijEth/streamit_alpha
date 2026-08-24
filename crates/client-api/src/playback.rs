//! `/api/v1/playback` — session start (direct-play-vs-transcode decision,
//! incognito flag), heartbeat/stop, and URL helpers for the stream
//! endpoints themselves (those are consumed directly by a `<video>` tag /
//! hls.js, not fetched as JSON, so this crate only builds their URLs).

use std::fmt::Display;

use api_types::{EmptyResponse, PlaybackHeartbeatRequest, PlaybackSession, StartPlaybackSessionRequest};

use crate::client::ApiClient;
use crate::error::ApiResult;

impl ApiClient {
    pub async fn start_playback_session(
        &self,
        req: &StartPlaybackSessionRequest,
    ) -> ApiResult<PlaybackSession> {
        self.post_json("/playback/sessions", req).await
    }

    /// Server responds `{}` (its internal `EmptyOk`, not an `api-types`
    /// DTO) — decoded here as `api_types::EmptyResponse`, the wire-identical
    /// stand-in used everywhere else in this crate for ack-only bodies.
    pub async fn playback_heartbeat(
        &self,
        session_id: impl Display,
        req: &PlaybackHeartbeatRequest,
    ) -> ApiResult<EmptyResponse> {
        self.post_json(&format!("/playback/sessions/{session_id}/heartbeat"), req).await
    }

    pub async fn stop_playback_session(&self, session_id: impl Display) -> ApiResult<EmptyResponse> {
        self.post_empty(&format!("/playback/sessions/{session_id}/stop")).await
    }

    /// Direct-play byte-range stream URL — set as a `<video>` element's
    /// `src` directly (subject to attaching the bearer token some other
    /// way, since a plain `<video src>` fetch carries no `Authorization`
    /// header; the player component is expected to handle that).
    pub fn direct_stream_url(&self, session_id: impl Display) -> String {
        self.url(&format!("/playback/sessions/{session_id}/direct"))
    }

    /// HLS playlist URL — handed to hls.js (or Safari's native HLS) as the
    /// source for a transcoded session (`PlaybackSession::playlist_url`
    /// already carries this same path from the server; this helper exists
    /// for building it client-side when only the session id is on hand).
    pub fn hls_playlist_url(&self, session_id: impl Display) -> String {
        self.url(&format!("/playback/sessions/{session_id}/hls/stream.m3u8"))
    }
}
