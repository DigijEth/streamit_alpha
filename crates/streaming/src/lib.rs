//! HLS playlist/segment lifecycle, range-request direct play, and playback
//! session tracking — the `streaming` crate from PHASE1_DESIGN.md's Cargo
//! workspace layout. Depends on `transcode` for `TranscodeJob`/
//! `DirectPlayDecision`/`MediaProbe` and `storage` for playback-session
//! persistence.
//!
//! Four pieces:
//!
//! - [`hls`] — HLS media playlist + segment generation, driven by
//!   `transcode::TranscodeJob`, writing into a configurable cache directory
//!   (see [`hls::HlsCache`]).
//! - [`range`] — HTTP `Range` header parsing and `206 Partial Content`
//!   response building for axum, for direct-play (byte-for-byte) serving.
//! - [`session`] — playback session create/heartbeat/stop, backed by
//!   `storage::PlaybackSessionRepository`.
//! - [`cache`] — TTL-based eviction sweep for the HLS cache directory
//!   (default 4h, per PHASE1_DESIGN.md's "Transcode/HLS cache" decision).

pub mod cache;
pub mod error;
pub mod hls;
pub mod range;
pub mod session;

pub use cache::{evict_expired, spawn_eviction_loop, EvictionReport, DEFAULT_CACHE_TTL};
pub use error::{Result, StreamingError};
pub use hls::{
    read_playlist, read_segment, wait_for_playlist, HlsCache, HlsPackagingJob,
    HLS_PLAYLIST_CONTENT_TYPE, HLS_SEGMENT_CONTENT_TYPE,
};
pub use range::{parse_range_header, serve_file, ByteRange};
pub use session::{
    create_session, heartbeat, list_stale_sessions, stop_session, DECISION_DIRECT_PLAY,
    DECISION_TRANSCODE,
};
