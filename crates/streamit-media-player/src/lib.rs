//! StreamIt's own native media playback engine — real demux/decode/AV-sync
//! logic written here in Rust, FFI only down at the actual codec math
//! (`ffmpeg-next`, binding libavcodec/libavformat/libswscale/libswresample)
//! and platform audio I/O (`cpal`). No mpv, no VLC, no browser, no JS —
//! this crate *is* the player, the same role libavcodec+libavformat play
//! inside mpv/VLC themselves, just driven by our own Rust control flow
//! instead of theirs.
//!
//! **Maturity note, stated plainly rather than left to be discovered
//! later:** playback, pause, seek, SBS/HSBS left-eye cropping, track
//! enumeration, chapters, volume, and audio/subtitle track switching with
//! text-cue subtitle decoding (SRT/ASS/WebVTT-style, via ffmpeg's
//! subtitle decoder) all work end to end. AV sync is wall-clock-based
//! (video frames are held until their PTS catches up to elapsed real time
//! since playback start; audio plays continuously and independently;
//! subtitle cues are shown as soon as decoded and cleared once playback
//! position passes their end timestamp) — correct for typical playback but
//! not yet drift-corrected against long sessions or clock skew the way a
//! mature player's sync engine is. Video decode tries D3D11VA
//! hardware acceleration first (the one hwaccel path that matters — this
//! app only ships for Windows today) and transparently falls back to
//! software decode per-stream if the codec/GPU doesn't support it.
//! Matching/exceeding VLC's feature set is the explicit direction, not a
//! one-pass claim.
//!
//! Presentation (blitting a decoded frame into an actual window) is
//! deliberately NOT this crate's concern — that's platform/windowing
//! specific and lives in `apps/frontend`'s
//! `pages/watch/native_player.rs`, which polls [`Player::latest_frame`]
//! each tick and blits it into its own embedded child window.

mod audio;
mod decode;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crossbeam_channel::{unbounded, Sender};

pub use decode::PlayerError;

/// A seekable byte stream the player can read media from instead of a URL.
pub trait MediaStream: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> MediaStream for T {}

/// Where a [`Player`] reads its media from.
pub enum Source {
    /// A URL FFmpeg fetches itself (direct play over HTTPS, or an HLS
    /// playlist), with optional extra HTTP headers.
    Url { url: String, http_headers: Option<String> },
    /// A stream StreamIt reads for FFmpeg, e.g. media fetched over HTTP/3
    /// (FFmpeg's own HTTP is HTTP/1.1 only). `name` is a hint for format
    /// probing, such as the file name.
    Stream { stream: Box<dyn MediaStream>, name: String },
}

/// Everything the decode thread learns about the input before steady-state
/// playback starts, handed back through the same ready-channel `Player::open`
/// already blocks on — avoids a second round trip (or a lock the UI thread
/// would have to poll) just to learn a session's tracks/chapters once.
pub(crate) struct SessionInfo {
    pub tracks: Vec<TrackInfo>,
    pub chapters: Vec<Chapter>,
}

/// One elementary stream in the opened input, built once at open time —
/// mirrors what a player's track-selection menu needs (VLC/mpv both show
/// exactly this: index, kind, language, codec) without re-walking
/// libavformat's stream list on every UI query.
#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub index: usize,
    pub kind: TrackKind,
    pub language: Option<String>,
    pub codec_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

/// One chapter mark, built once at open time from the input's chapter
/// list (most commonly present in MKV).
#[derive(Clone, Debug)]
pub struct Chapter {
    pub title: String,
    pub start_secs: f64,
}

/// One decoded, scaled video frame, ready to blit — BGRA8, top-down row
/// order (matches `StretchDIBits`'s expectation with a negative `biHeight`,
/// which `native_player.rs` uses).
#[derive(Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, BGRA8 per pixel.
    pub bgra: Arc<[u8]>,
}

enum Command {
    SetPaused(bool),
    SeekAbsolute(f64),
    SetLeftEyeCrop(bool),
    /// Tears down and rebuilds the active audio decoder+resampler for this
    /// stream index without touching video — a no-op if it's already the
    /// active audio stream, ignored if the index isn't an audio stream.
    SelectAudioTrack(usize),
    /// `None` turns subtitles off (the default); `Some(index)` switches the
    /// single active subtitle decoder to that stream.
    SelectSubtitleTrack(Option<usize>),
    Stop,
}

/// A decoded, not-yet-expired subtitle cue — `end_secs` is absolute
/// playback position (same clock as [`SharedState::position`]), not a
/// duration, so expiry is a single comparison every time position updates.
struct SubtitleCue {
    text: String,
    end_secs: f64,
}

/// Shared, lock-light state read from the UI thread every poll tick —
/// separate from the heavier [`VideoFrame`] data so position/duration
/// reads never contend with a frame being written.
struct SharedState {
    position_secs_bits: AtomicU64,
    duration_secs_bits: AtomicU64,
    volume_bits: AtomicU32,
    ended: AtomicBool,
    latest_frame: Mutex<Option<VideoFrame>>,
    subtitle_cue: Mutex<Option<SubtitleCue>>,
}

impl SharedState {
    fn new() -> Self {
        Self {
            position_secs_bits: AtomicU64::new(0f64.to_bits()),
            duration_secs_bits: AtomicU64::new(0f64.to_bits()),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            ended: AtomicBool::new(false),
            latest_frame: Mutex::new(None),
            subtitle_cue: Mutex::new(None),
        }
    }

    /// Also expires the current subtitle cue in the same step — every
    /// place position advances (currently just the video path) is
    /// therefore automatically a place cues get cleared, with no separate
    /// call site to remember.
    fn set_position(&self, secs: f64) {
        self.position_secs_bits.store(secs.to_bits(), Ordering::Relaxed);
        if let Ok(mut cue) = self.subtitle_cue.lock() {
            if cue.as_ref().is_some_and(|active| secs > active.end_secs) {
                *cue = None;
            }
        }
    }

    fn position(&self) -> f64 {
        f64::from_bits(self.position_secs_bits.load(Ordering::Relaxed))
    }

    fn set_duration(&self, secs: f64) {
        self.duration_secs_bits.store(secs.to_bits(), Ordering::Relaxed);
    }

    fn duration(&self) -> f64 {
        f64::from_bits(self.duration_secs_bits.load(Ordering::Relaxed))
    }

    fn set_volume(&self, volume: f32) {
        self.volume_bits.store(volume.to_bits(), Ordering::Relaxed);
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    fn set_subtitle_cue(&self, text: String, end_secs: f64) {
        if let Ok(mut cue) = self.subtitle_cue.lock() {
            *cue = Some(SubtitleCue { text, end_secs });
        }
    }

    fn clear_subtitle_cue(&self) {
        if let Ok(mut cue) = self.subtitle_cue.lock() {
            *cue = None;
        }
    }
}

/// A single open playback session: one URL, one decode thread, one audio
/// output stream. Dropping this stops the decode thread and tears down
/// audio output.
pub struct Player {
    commands: Sender<Command>,
    state: Arc<SharedState>,
    decode_thread: Option<JoinHandle<()>>,
    /// Built once at open time from the input's streams/chapters — never
    /// mutated afterward, so plain owned `Vec`s beat a `SharedState` lock
    /// every UI frame that asks for them.
    tracks: Vec<TrackInfo>,
    chapters: Vec<Chapter>,
}

impl Player {
    /// Opens `url` (a direct-play byte-range URL or an HLS playlist URL —
    /// both are just URLs to libavformat, which already speaks HTTP and
    /// HLS natively) and starts decoding immediately in a background
    /// thread. `http_headers`, when set, is passed straight through to
    /// libavformat's HTTP protocol handler (e.g.
    /// `"Authorization: Bearer <token>\r\n"`) — this is how the auth token
    /// reaches the server, no blob-URL workaround needed.
    pub fn open(url: &str, http_headers: Option<String>) -> Result<Self, PlayerError> {
        Self::open_source(Source::Url { url: url.to_string(), http_headers })
    }

    /// Like [`Player::open`], from any [`Source`].
    pub fn open_source(source: Source) -> Result<Self, PlayerError> {
        let (tx, rx) = unbounded();
        let state = Arc::new(SharedState::new());

        let thread_state = state.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let decode_thread = std::thread::Builder::new()
            .name("streamit-media-player-decode".into())
            .spawn(move || {
                decode::run(source, rx, thread_state, ready_tx);
            })
            .map_err(|err| PlayerError::Other(format!("couldn't start decode thread: {err}")))?;

        // Block until the decode thread has actually opened the stream (or
        // failed to) — mirrors `NativePlayer::new`'s synchronous contract
        // with `native_player.rs`'s caller, which treats construction
        // succeeding as "playback is really starting."
        let session = ready_rx
            .recv()
            .map_err(|_| PlayerError::Other("decode thread exited before opening the stream".into()))??;

        Ok(Self {
            commands: tx,
            state,
            decode_thread: Some(decode_thread),
            tracks: session.tracks,
            chapters: session.chapters,
        })
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.commands.send(Command::SetPaused(paused));
    }

    pub fn seek_absolute(&self, secs: f64) {
        let _ = self.commands.send(Command::SeekAbsolute(secs));
    }

    /// Desktop counterpart of the wasm32 player's CSS "2D (left eye)"
    /// stereo mode: crops the packed SBS/HSBS frame to its left half
    /// during the scale step instead of via a DOM transform.
    pub fn set_left_eye_crop(&self, cropped: bool) {
        let _ = self.commands.send(Command::SetLeftEyeCrop(cropped));
    }

    pub fn position_secs(&self) -> f64 {
        self.state.position()
    }

    pub fn duration_secs(&self) -> f64 {
        self.state.duration()
    }

    pub fn has_ended(&self) -> bool {
        self.state.ended.load(Ordering::Relaxed)
    }

    /// The latest decoded frame ready to present, if any yet. Cloning is
    /// cheap — `VideoFrame::bgra` is an `Arc<[u8]>`.
    pub fn latest_frame(&self) -> Option<VideoFrame> {
        self.state.latest_frame.lock().ok().and_then(|guard| guard.clone())
    }

    /// All video/audio/subtitle streams in the input, fixed at open time.
    pub fn tracks(&self) -> Vec<TrackInfo> {
        self.tracks.clone()
    }

    /// All chapter marks in the input, fixed at open time.
    pub fn chapters(&self) -> Vec<Chapter> {
        self.chapters.clone()
    }

    /// Gain multiplier applied to every audio sample immediately before it
    /// reaches the output device; 1.0 is unity, clamped to `0.0..=2.0` so a
    /// runaway UI value can't blow out the output.
    pub fn set_volume(&self, volume: f32) {
        self.state.set_volume(volume.clamp(0.0, 2.0));
    }

    /// Switches the actively decoded audio stream. Only one audio stream is
    /// ever decoded at a time (matches mpv/VLC); packets from the rest are
    /// skipped in the demux loop rather than decoded and discarded.
    pub fn select_audio_track(&self, stream_index: usize) {
        let _ = self.commands.send(Command::SelectAudioTrack(stream_index));
    }

    /// Switches the actively decoded subtitle stream, or turns subtitles
    /// off with `None` (the default at open).
    pub fn select_subtitle_track(&self, stream_index: Option<usize>) {
        let _ = self.commands.send(Command::SelectSubtitleTrack(stream_index));
    }

    /// The currently displayed subtitle cue's plain text, if the active
    /// subtitle stream has one showing at the current position. Clears on
    /// its own once [`Player::position_secs`] passes the cue's end time.
    pub fn current_subtitle_cue(&self) -> Option<String> {
        self.state.subtitle_cue.lock().ok().and_then(|guard| guard.as_ref().map(|cue| cue.text.clone()))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(handle) = self.decode_thread.take() {
            let _ = handle.join();
        }
    }
}
