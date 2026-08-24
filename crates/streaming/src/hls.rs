//! HLS (`.m3u8` media playlist + `.ts` segments) generation for on-demand
//! transcodes, driven by [`transcode::TranscodeJob`]. Segments and
//! playlists are written under a configurable cache directory
//! (`<data_dir>/transcode-cache` per PHASE1_DESIGN.md's "Transcode/HLS
//! cache" decision), one subdirectory per playback session so concurrent
//! sessions never collide and [`crate::cache`]'s eviction sweep can just
//! walk the tree.
//!
//! `ffmpeg` itself writes the playlist and segment files straight to disk
//! when given `-f hls` (see `transcode::job::build_args`) — this module's
//! job is picking where those files land, starting/tracking the
//! `TranscodeJob` that produces them, and reading them back out to serve to
//! a client.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::sleep;
use uuid::Uuid;

use transcode::{OutputContainer, TranscodeJob, TranscodeProfile, TranscodeProgress};

use crate::error::{Result, StreamingError};

/// `Content-Type` for an HLS media playlist response.
pub const HLS_PLAYLIST_CONTENT_TYPE: &str = "application/vnd.apple.mpegurl";
/// `Content-Type` for an individual `.ts` HLS segment response.
pub const HLS_SEGMENT_CONTENT_TYPE: &str = "video/mp2t";

/// The filename `ffmpeg` is told to write the media playlist to, inside a
/// session's cache directory.
const PLAYLIST_FILENAME: &str = "stream.m3u8";

/// How the HLS cache directory is laid out and addressed. Every playback
/// session that needs a transcode gets its own subdirectory
/// (`<cache_dir>/<session_id>/`), so `ffmpeg`'s default `.ts` segment naming
/// never collides across concurrent sessions.
#[derive(Debug, Clone)]
pub struct HlsCache {
    root: PathBuf,
}

impl HlsCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The configured cache root — also what [`crate::cache::evict_expired`]
    /// walks.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory a given session's playlist/segments live in.
    pub fn session_dir(&self, session_id: Uuid) -> PathBuf {
        self.root.join(session_id.to_string())
    }

    pub fn playlist_path(&self, session_id: Uuid) -> PathBuf {
        self.session_dir(session_id).join(PLAYLIST_FILENAME)
    }

    /// Resolves a segment filename (as requested off a URL path segment —
    /// untrusted input) against a session's directory, rejecting anything
    /// that could escape it.
    pub fn segment_path(&self, session_id: Uuid, segment_name: &str) -> Result<PathBuf> {
        if segment_name.is_empty()
            || segment_name.contains('/')
            || segment_name.contains('\\')
            || segment_name.contains("..")
        {
            return Err(StreamingError::InvalidCachePath(PathBuf::from(segment_name)));
        }
        Ok(self.session_dir(session_id).join(segment_name))
    }
}

/// A running (or finished) HLS packaging job: `ffmpeg` writing a media
/// playlist + segments into a session's cache directory. Wraps
/// [`TranscodeJob`] — dropping this without `wait`/`kill` kills the
/// underlying `ffmpeg` process (`kill_on_drop`, see [`TranscodeJob`]), so
/// hold onto it for the lifetime of the playback session.
pub struct HlsPackagingJob {
    job: TranscodeJob,
    playlist_path: PathBuf,
}

impl HlsPackagingJob {
    /// Starts transcoding `input` into HLS output for `session_id` under
    /// `cache`, using `profile` (its `container` is forced to
    /// [`OutputContainer::Hls`] regardless of what was passed in, since
    /// producing HLS output is this function's whole job — callers building
    /// a profile off `transcode::DirectPlayDecision::Transcode` don't need
    /// to remember to set it themselves).
    pub async fn start(
        cache: &HlsCache,
        session_id: Uuid,
        input: &Path,
        mut profile: TranscodeProfile,
    ) -> Result<Self> {
        profile.container = OutputContainer::Hls;

        let session_dir = cache.session_dir(session_id);
        tokio::fs::create_dir_all(&session_dir).await?;

        let playlist_path = cache.playlist_path(session_id);
        let job = TranscodeJob::spawn(input, &playlist_path, &profile)?;

        Ok(Self { job, playlist_path })
    }

    /// A `watch` receiver of `ffmpeg -progress` updates — see
    /// [`TranscodeJob::progress`]. Clone-able; multiple consumers (an SSE
    /// progress broadcaster, a log line) can each hold one.
    pub fn progress(&self) -> watch::Receiver<TranscodeProgress> {
        self.job.progress()
    }

    pub fn playlist_path(&self) -> &Path {
        &self.playlist_path
    }

    /// Waits for the transcode to finish, erroring on a non-zero `ffmpeg`
    /// exit (see [`TranscodeJob::wait_ok`]).
    pub async fn wait(&mut self) -> Result<()> {
        Ok(self.job.wait_ok().await?)
    }

    /// Terminates the transcode early (e.g. the client stopped playback —
    /// see [`crate::session::stop_session`]).
    pub async fn kill(&mut self) -> Result<()> {
        Ok(self.job.kill().await?)
    }
}

/// Polls for the playlist file to appear on disk — `ffmpeg` only writes it
/// once it has enough data buffered for the first segment(s) — so a caller
/// can start responding to the client's first playlist request as soon as
/// playback can actually begin, rather than serving 404s until the whole
/// transcode finishes. Polls every `poll_interval` up to `timeout` total.
pub async fn wait_for_playlist(
    playlist_path: &Path,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if tokio::fs::try_exists(playlist_path).await.unwrap_or(false) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(StreamingError::PlaylistTimeout(playlist_path.to_path_buf()));
        }
        sleep(poll_interval).await;
    }
}

/// Reads the media playlist for a session, for serving to a client with
/// [`HLS_PLAYLIST_CONTENT_TYPE`].
pub async fn read_playlist(cache: &HlsCache, session_id: Uuid) -> Result<Vec<u8>> {
    Ok(tokio::fs::read(cache.playlist_path(session_id)).await?)
}

/// Reads one segment file for a session, for serving to a client with
/// [`HLS_SEGMENT_CONTENT_TYPE`].
pub async fn read_segment(cache: &HlsCache, session_id: Uuid, segment_name: &str) -> Result<Vec<u8>> {
    let path = cache.segment_path(session_id, segment_name)?;
    Ok(tokio::fs::read(&path).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_dir_and_playlist_path_are_scoped_per_session() {
        let cache = HlsCache::new("/data/transcode-cache");
        let session_id = Uuid::nil();
        assert_eq!(
            cache.session_dir(session_id),
            PathBuf::from(format!("/data/transcode-cache/{session_id}"))
        );
        assert_eq!(
            cache.playlist_path(session_id),
            PathBuf::from(format!("/data/transcode-cache/{session_id}/stream.m3u8"))
        );
    }

    #[test]
    fn segment_path_rejects_traversal() {
        let cache = HlsCache::new("/data/transcode-cache");
        let session_id = Uuid::nil();
        assert!(cache.segment_path(session_id, "segment_00001.ts").is_ok());
        assert!(cache.segment_path(session_id, "../evil.ts").is_err());
        assert!(cache.segment_path(session_id, "sub/evil.ts").is_err());
        assert!(cache.segment_path(session_id, "").is_err());
    }
}
