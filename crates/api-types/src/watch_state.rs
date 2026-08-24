//! `watch_state` — one row per (user, media_item). Powers Continue
//! Watching, per-user watched/unwatched status, the Watched list, and the
//! Abandoned category. No row is ever written for an incognito session.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::enums::WatchStatus;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchState {
    pub user_id: Uuid,
    pub media_item_id: Uuid,
    pub playback_position_ms: i64,
    pub watched: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub watched_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_played_at: Option<OffsetDateTime>,
    /// Incremented each time playback crosses the completion threshold from
    /// a fresh/rewatch state — powers the rewatch counter.
    pub completed_count: i32,
    pub status: WatchStatus,
}

/// `PATCH`-style body for updating watch state on an item
/// (`/me/watch-state/{itemId}` family).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateWatchStateRequest {
    pub playback_position_ms: Option<i64>,
    pub watched: Option<bool>,
    pub status: Option<WatchStatus>,
}

/// `POST /items/{id}/watch-state/bulk` — bulk mark-season/show watched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkWatchStateRequest {
    pub watched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkWatchStateResponse {
    pub updated_item_ids: Vec<Uuid>,
}

/// What a client can play natively, announced on `POST /playback/sessions`
/// so the server can decide direct-play vs. transcode against *that
/// client's* real abilities instead of a lowest-common-denominator guess.
///
/// Deliberately plain strings rather than the `transcode` crate's
/// `VideoCodec`/`AudioCodec` enums: `api-types` is the shared wire crate
/// (compiled into the client too) and must not depend on a server-side
/// crate. The server maps these onto its own enums, ignoring any token it
/// doesn't recognize — so a newer client announcing a codec an older
/// server has never heard of degrades to "transcode it" rather than
/// erroring.
///
/// Codec names are `ffprobe`'s spellings (`"h264"`, `"hevc"`, `"aac"`,
/// `"ac3"`, ...). Containers are `ffprobe` format tokens (`"mp4"`,
/// `"matroska"`, `"avi"`, ...) — note `ffprobe` reports comma-joined
/// groups like `"mov,mp4,m4a,3gp,3g2,mj2"`, and a match against any one
/// token in that group counts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientPlaybackCapabilities {
    pub supported_video_codecs: Vec<String>,
    pub supported_audio_codecs: Vec<String>,
    pub supported_containers: Vec<String>,
    /// `None` means "no cap" — the native desktop player has no inherent
    /// resolution/bitrate ceiling the way a browser profile does.
    pub max_width: Option<i32>,
    pub max_height: Option<i32>,
    pub max_bitrate_kbps: Option<i64>,
}

impl ClientPlaybackCapabilities {
    /// What StreamIt's own native desktop player can handle: everything
    /// FFmpeg decodes, which is effectively every codec/container in this
    /// app's `VideoCodec`/`AudioCodec` vocabulary, with no resolution or
    /// bitrate ceiling (it decodes locally rather than relying on a
    /// browser's media stack).
    ///
    /// The container list intentionally spells out the individual tokens
    /// `ffprobe` emits inside its comma-joined groups (e.g. both
    /// `"matroska"` and `"webm"`, since MKV probes as `"matroska,webm"`),
    /// because matching is per-token.
    pub fn native_desktop() -> Self {
        Self {
            supported_video_codecs: ["h264", "hevc", "vp9", "av1"].iter().map(|s| s.to_string()).collect(),
            supported_audio_codecs: ["aac", "ac3", "eac3", "opus", "mp3", "flac"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            supported_containers: [
                "mp4", "mov", "m4a", "m4v", "matroska", "mkv", "webm", "avi", "mpeg", "mpegts", "ts", "flv",
                "asf", "wmv", "3gp", "3g2", "ogg",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            max_width: None,
            max_height: None,
            max_bitrate_kbps: None,
        }
    }
}

/// `POST /playback/sessions` request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartPlaybackSessionRequest {
    pub media_item_id: Uuid,
    pub media_file_id: Uuid,
    /// While true, the playback-heartbeat path skips writing `watch_state`
    /// entirely for this session — no row, no signal.
    #[serde(default)]
    pub incognito: bool,
    /// Omitted by clients that don't announce (the browser-hosted web UI,
    /// older clients) — the server falls back to its broadly-compatible
    /// browser profile in that case, exactly as it behaved before this
    /// field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ClientPlaybackCapabilities>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackSession {
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub media_file_id: Uuid,
    pub incognito: bool,
    pub direct_play: bool,
    /// Populated when the session requires transcoding, the HLS root URL.
    pub playlist_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackHeartbeatRequest {
    pub position_ms: i64,
}

/// `GET /me/stats?period=year` response — computed on demand, no new tables.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsResponse {
    pub period: String,
    pub total_watch_time_ms: i64,
    pub titles_completed: i64,
    pub most_rewatched: Vec<MostRewatchedEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MostRewatchedEntry {
    pub media_item_id: Uuid,
    pub title: String,
    pub completed_count: i32,
}
