//! Native desktop video playback: `streamit-media-player` (real Rust
//! demux/decode/AV-sync code, FFI only down at `ffmpeg-next`'s codec math —
//! no mpv, no VLC, no browser, no JS/TS, no WebXR) rendered into a
//! dedicated **owned top-level window** layered directly over the player
//! viewport.
//!
//! Unlike the mpv-based first pass this replaces, the decode engine has no
//! concept of a window at all — it just hands back decoded [`VideoFrame`]s
//! (BGRA8, top-down) via [`Player::latest_frame`]. Presentation is entirely
//! this file's job: a dedicated present thread (see [`run_present_loop`])
//! polls the latest frame and blits it into the overlay window with GDI's
//! `StretchDIBits`, independent of (and much faster than) `mod.rs`'s 250ms
//! position/heartbeat/bounds-sync tick, which stays exactly as coarse as it
//! always was for the things it's actually for.
//!
//! **Why an owned top-level window, not a child window (first-pass bug,
//! fixed):** the natural approach — a plain `WS_CHILD` window parented to
//! the Dioxus/tao main window, kept on top via `SetWindowPos(HWND_TOP)` —
//! renders successfully (confirmed via GDI calls that all succeed) but is
//! never actually *visible*: WebView2, which hosts the rest of this app's
//! UI, composites its content through its own DirectComposition visual
//! tree rather than the classic child-window painting model, and that
//! compositor sits above ordinary sibling child windows regardless of
//! their Z-order. A `WS_POPUP` window *owned* by (not parented to) the
//! main window is a separate top-level surface that the desktop compositor
//! (DWM) Z-orders normally against the main window, which is what actually
//! makes the video visible. The tradeoff: being top-level, this window no
//! longer moves automatically when the main window does (a real child
//! window would) — [`NativePlayer::set_bounds`] takes absolute *screen*
//! coordinates now (not parent-client-relative), and `mod.rs`'s poll loop
//! recomputes them from the main window's current `inner_position()` +
//! the video placeholder `<div>`'s client rect every tick, so it still
//! reliably tracks resizes and (with up to one poll tick of lag) window
//! moves. `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` keep it from stealing
//! focus or cluttering the taskbar/alt-tab list — it should read as part
//! of the main window, never as a window of its own.
//!
//! There is no `document::eval`-driven `hls.js`/`<video>` element involved
//! anywhere in this file, unlike the wasm32 `hls_interop`/`xr_mode` modules
//! elsewhere in this directory (that's the separate, server-served web
//! admin UI's player and is untouched by this work).
//!
//! **"No video, audio's fine" root-caused (empirically, not by more
//! guessing) — two separate real bugs, only one of them fixable here:**
//! 1. This module's own overlay window and Z-order logic (the three fixes
//!    above) are all confirmed correct on a real running build: the window
//!    reliably creates, is never DWM-cloaked, and does sit above the
//!    WebView2 content. What *was* still broken here: `styles.css`'s
//!    `.watch-player-native`/`.watch-video-native-slot` sizing sits inside
//!    three levels of nested `display:flex; flex-direction:column`
//!    ancestors (`.app-shell-content { flex:1 }`, `.page`'s default flex
//!    item behavior, `.watch-player-native` itself) — every one of them
//!    shrinkable by CSS's default `flex-shrink:1`. When the combined
//!    natural height of nav+video+controls exceeded the available viewport
//!    height (measured directly: the overlay window's real on-screen
//!    height via `GetWindowRect` came back as exactly `1` — the
//!    `set_bounds` `.max(1)` floor — not a healthy fraction of the window),
//!    the video's `aspect-ratio`-driven box was getting crushed toward
//!    zero rather than the *controls* shrinking or the page scrolling.
//!    Fixed in `styles.css` with `flex-shrink: 0` on `.watch-player-native`
//!    itself and (scoped through it, not touching the shared base rule) on
//!    its `.watch-video-stereo-wrap` child, plus `overflow-y: auto` on
//!    `.watch-player-native.fullscreen` so if the video still doesn't fit
//!    a short/wide fullscreen window, the controls bar (and its Exit
//!    Fullscreen button) stays reachable by scrolling instead of being
//!    silently pushed past the fixed-position viewport's bottom edge with
//!    no way back.
//! 2. A second, separate, *not* fixable from this file: `streamit-media-
//!    player`'s D3D11VA hwaccel readback never actually triggers on this
//!    machine's ffmpeg/GPU combination (a pixel-format enum mismatch, not
//!    a windowing bug at all) — see [`blit_frame`]'s doc comment for the
//!    full diagnosis. Until that's fixed, [`Player::latest_frame`] never
//!    returns a real frame, so a perfectly correctly-sized, perfectly
//!    on-top, perfectly un-cloaked overlay window still shows nothing,
//!    because nothing is ever handed to `blit_frame` to draw. Bug (1) was
//!    real and worth fixing regardless (a collapsed-to-1px overlay would
//!    have stayed broken even after bug (2) is fixed elsewhere), but it is
//!    not sufficient on its own for video to actually appear.

use std::ffi::c_void;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use streamit_media_player::{Chapter, Player, TrackInfo, VideoFrame};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, RegisterClassW, SetWindowPos, CS_HREDRAW,
    CS_VREDRAW, HWND_TOP, SWP_NOACTIVATE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};

const CHILD_CLASS_NAME: PCWSTR = w!("StreamItNativeVideo");

/// Append-only diagnostic trail for this module, written to
/// `%APPDATA%\StreamIt\native-player.log` (same `dirs::config_dir()`
/// convention `server_config.rs`'s desktop backend uses for its own
/// `server.json`, just a sibling file). Exists because "audio plays, no
/// video" bug reports are otherwise unfalsifiable without a human's eyes
/// on the actual screen: this gives hard, timestamped answers to "did the
/// overlay window even get created," "what bounds did every bounds-sync
/// tick actually compute," and "was the present thread ever handed a real
/// non-zero decoded frame" — the three things a future report of "still no
/// video" needs evidence for instead of another round of blind guessing.
/// Deliberately left in place permanently, not stripped after this pass.
///
/// Every call site treats logging as best-effort (`let _ =` / early
/// returns on any I/O failure) — a full disk, a missing/unwritable config
/// directory, or any other logging hiccup must never be allowed to disturb
/// playback itself.
fn log_line(msg: &str) {
    let Some(mut dir) = dirs::config_dir() else { return };
    dir.push("StreamIt");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("native-player.log")) {
        let _ = writeln!(file, "[{:.3}] {msg}", elapsed.as_secs_f64());
    }
}

/// How often the present thread blits the latest decoded frame into the
/// child window. Deliberately independent of (and far tighter than)
/// `mod.rs`'s 250ms poll tick: that interval is fine for position/heartbeat/
/// bounds-sync but would show barely 4 frames a second as *video*. 16ms
/// (~60Hz) matches a typical display refresh; [`Player::latest_frame`] is
/// cheap to poll (an `Arc` clone under a short-held mutex), so a plain sleep
/// loop suffices — no `WM_PAINT`/`WM_TIMER` round trip through the window's
/// own message queue is needed.
const PRESENT_INTERVAL: Duration = Duration::from_millis(16);

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn ensure_child_class_registered() {
    use std::sync::Once;
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: CHILD_CLASS_NAME,
            ..Default::default()
        };
        // Racing another mount that already registered it is harmless
        // (`Once` already prevents that within one process); an `Err` here
        // just means the class exists from a prior instance of this same
        // window, which is fine to reuse.
        let _ = RegisterClassW(&class);
    });
}

/// The tao/Dioxus main window's `HWND`, from its `raw-window-handle`.
/// Returns `None` off-Windows or if the handle isn't a Win32 one (desktop
/// StreamIt only ships for Windows today).
pub fn main_window_hwnd(window: &dyn HasWindowHandle) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// `HWND` wraps a raw pointer, so it isn't `Send` by auto-trait — but it's
/// just an opaque numeric handle, and issuing scoped `GetDC`/`ReleaseDC`
/// GDI drawing calls against a window from a thread other than the one that
/// created it is a long-standing, documented-safe Win32 pattern (unlike
/// window*-message-loop* operations, which do need the owning thread). This
/// wrapper exists solely to hand the child window's handle to
/// [`run_present_loop`]'s dedicated thread.
struct SendableHwnd(HWND);
unsafe impl Send for SendableHwnd {}

/// Owns the embedded `streamit-media-player::Player` and its backing child
/// window + present thread. Dropping this stops the present thread, stops
/// playback (`Player`'s own `Drop` joins its decode thread and tears down
/// audio output), and destroys the child window.
pub struct NativePlayer {
    player: Arc<Player>,
    child_hwnd: HWND,
    present_stop: Arc<AtomicBool>,
    present_thread: Option<JoinHandle<()>>,
}

impl NativePlayer {
    /// Creates the child window (initially zero-sized/hidden at the
    /// origin — call [`set_bounds`](Self::set_bounds) once the video
    /// placeholder's real on-screen rect is known), opens `stream_url`
    /// through [`Player::open`], and starts the present thread. Blocks the
    /// calling thread for as long as `Player::open` does (a real network
    /// stream open, not a cheap call) — callers on an async executor that
    /// also drives UI work (Dioxus desktop's included) should open the
    /// `Player` on a blocking-pool thread themselves and call
    /// [`attach`](Self::attach) with the result instead of calling this
    /// directly; `mod.rs`'s attach effect does exactly that via
    /// `tokio::task::spawn_blocking`, which is *why* [`attach`](Self::attach)
    /// exists as a separate, non-blocking entry point rather than everyone
    /// having to duplicate that split.
    ///
    /// `auth_header`, when set, is passed straight to `Player::open`'s
    /// `http_headers` parameter (e.g. `"Authorization: Bearer <token>"`) —
    /// libavformat attaches it to the requests it makes itself, so unlike
    /// the wasm32 player there's no blob-URL workaround needed to carry the
    /// auth token.
    pub fn new(parent: HWND, stream_url: &str, auth_header: Option<&str>) -> Result<Self, String> {
        let player = Player::open(stream_url, auth_header.map(str::to_string)).map_err(|err| err.to_string())?;
        Self::attach(parent, player)
    }

    /// Creates the child window and present thread for an *already-opened*
    /// [`Player`] (see [`new`](Self::new)'s doc comment for why opening and
    /// attaching are split) — everything here is cheap, synchronous FFI, no
    /// network/decode-thread-readiness wait involved, so it's fine to call
    /// straight from an async task without a blocking-pool hop.
    pub fn attach(parent: HWND, player: Player) -> Result<Self, String> {
        ensure_child_class_registered();

        let child_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                CHILD_CLASS_NAME,
                w!(""),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                None,
                None,
            )
        }
        .map_err(|err| {
            let msg = format!("couldn't create the native video overlay window: {err}");
            log_line(&format!("attach: CreateWindowExW FAILED: {msg}"));
            msg
        })?;
        log_line(&format!("attach: overlay window created, hwnd={:?}", child_hwnd.0));

        let player = Arc::new(player);
        let present_stop = Arc::new(AtomicBool::new(false));
        let present_thread = {
            let hwnd = SendableHwnd(child_hwnd);
            let player = player.clone();
            let stop = present_stop.clone();
            std::thread::Builder::new()
                .name("streamit-native-player-present".into())
                .spawn(move || run_present_loop(hwnd, player, stop))
                .ok()
        };

        Ok(Self {
            player,
            child_hwnd,
            present_stop,
            present_thread,
        })
    }

    /// Repositions/resizes the video overlay to `(x, y, width, height)` in
    /// **absolute screen coordinates** (physical pixels — the overlay is a
    /// top-level window now, not a child, so there's no parent client area
    /// to be relative to; see this module's doc comment). Also re-asserts
    /// top-of-Z-order on every call, since resize/focus changes elsewhere
    /// in the app can otherwise let another window slip above it — cheap
    /// enough to just always do rather than trying to detect when it's
    /// actually needed. Called on mount and every poll tick from `mod.rs`.
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        // Logged unconditionally (every ~250ms tick, not throttled) since
        // this is the exact number that a collapsed-to-near-zero CSS layout
        // (the bug this file's own doc comment and `styles.css`'s
        // `.watch-player-native`/`.watch-video-stereo-wrap` flex-shrink fix
        // address) shows up as directly: a `height` that's suspiciously
        // always `1` (the `.max(1)` floor below) rather than a real
        // fraction of the window's size is the single clearest signal this
        // log can offer for that class of bug.
        log_line(&format!("set_bounds: x={x} y={y} width={width} height={height}"));
        unsafe {
            let _ = SetWindowPos(
                self.child_hwnd,
                Some(HWND_TOP),
                x,
                y,
                width.max(1),
                height.max(1),
                SWP_NOACTIVATE,
            );
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.player.set_paused(paused);
    }

    /// Desktop counterpart of the wasm32 player's CSS "2D (left eye)"
    /// stereo mode: crops the packed SBS/HSBS frame to its left half during
    /// the decode thread's scale step instead of via a DOM transform.
    pub fn set_left_eye_crop(&self, cropped: bool) {
        self.player.set_left_eye_crop(cropped);
    }

    /// Absolute seek to `secs` into the file.
    pub fn seek_absolute(&self, secs: f64) {
        self.player.seek_absolute(secs);
    }

    pub fn position_secs(&self) -> f64 {
        self.player.position_secs()
    }

    pub fn duration_secs(&self) -> f64 {
        self.player.duration_secs()
    }

    pub fn has_ended(&self) -> bool {
        self.player.has_ended()
    }

    /// The latest decoded frame ready to present, if any yet — used by
    /// `mod.rs`'s "View in XR" present tick to feed the same frames into a
    /// [`crate::pages::watch::xr_native::NativeXrSession`] alongside (not
    /// instead of) this file's own 2D window presentation.
    pub fn latest_frame(&self) -> Option<VideoFrame> {
        self.player.latest_frame()
    }

    /// All video/audio/subtitle streams in the input, fixed at open time.
    pub fn tracks(&self) -> Vec<TrackInfo> {
        self.player.tracks()
    }

    /// All chapter marks in the input, fixed at open time.
    pub fn chapters(&self) -> Vec<Chapter> {
        self.player.chapters()
    }

    /// Gain multiplier applied to every audio sample, clamped internally to
    /// `0.0..=2.0` by `Player::set_volume`.
    pub fn set_volume(&self, volume: f32) {
        self.player.set_volume(volume);
    }

    /// Switches the actively decoded audio stream.
    pub fn select_audio_track(&self, stream_index: usize) {
        self.player.select_audio_track(stream_index);
    }

    /// Switches the actively decoded subtitle stream, or turns subtitles
    /// off with `None`.
    pub fn select_subtitle_track(&self, stream_index: Option<usize>) {
        self.player.select_subtitle_track(stream_index);
    }

    /// The currently displayed subtitle cue's plain text, if any — polled
    /// each `mod.rs` tick to drive the on-screen subtitle overlay.
    pub fn current_subtitle_cue(&self) -> Option<String> {
        self.player.current_subtitle_cue()
    }
}

impl Drop for NativePlayer {
    fn drop(&mut self) {
        // Stop and join the present thread *before* destroying the window
        // (and before `self.player`'s own `Drop` tears down decoding) — it
        // holds an `Arc<Player>` clone and draws into `child_hwnd` on every
        // tick, so either happening first could hand it a dangling window
        // or a frame from a `Player` that's already mid-teardown.
        self.present_stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.present_thread.take() {
            let _ = handle.join();
        }
        unsafe {
            let _ = DestroyWindow(self.child_hwnd);
        }
    }
}

/// How often [`run_present_loop`] writes its "is this actually producing
/// real frames" summary line — once a second, not every ~16ms tick, per
/// this module's own logging-volume note ([`log_line`]'s doc comment).
const PRESENT_LOG_INTERVAL: Duration = Duration::from_secs(1);

fn run_present_loop(hwnd: SendableHwnd, player: Arc<Player>, stop: Arc<AtomicBool>) {
    let hwnd = hwnd.0;
    let mut last_log = Instant::now() - PRESENT_LOG_INTERVAL;
    // Distinguishes "no frame ready yet" from "blitted a real frame" from
    // "got a frame but it was zero-sized" in the once-a-second summary —
    // exactly the three states that separate a healthy present loop from
    // the two failure modes this module's own doc comment and the
    // decode-side hwaccel pixel-format issue (see that crate) can produce.
    let mut frames_since_log = 0u32;
    let mut empty_since_log = 0u32;
    while !stop.load(Ordering::Relaxed) {
        match player.latest_frame() {
            Some(frame) => {
                if frame.width > 0 && frame.height > 0 {
                    frames_since_log += 1;
                } else {
                    empty_since_log += 1;
                }
                blit_frame(hwnd, &frame);
            }
            None => empty_since_log += 1,
        }
        if last_log.elapsed() >= PRESENT_LOG_INTERVAL {
            log_line(&format!(
                "present: {frames_since_log} real frame(s) blitted, {empty_since_log} tick(s) with no/empty frame, over the last ~{:.1}s",
                last_log.elapsed().as_secs_f64()
            ));
            frames_since_log = 0;
            empty_since_log = 0;
            last_log = Instant::now();
        }
        std::thread::sleep(PRESENT_INTERVAL);
    }
}

/// Blits `frame`'s BGRA8 top-down bytes into `hwnd`'s full client area,
/// stretched to fit — `StretchDIBits` rather than `SetDIBitsToDevice`
/// specifically because the child window's on-screen size essentially never
/// matches the decoded frame's exact pixel dimensions (window resizes,
/// non-1:1 DPI), and `StretchDIBits` does that scale in the same call
/// instead of needing a separate blit step.
///
/// Runs on the dedicated present thread, not the thread that created
/// `hwnd` — see [`SendableHwnd`]'s doc comment for why that's fine for
/// scoped `GetDC`/`ReleaseDC` drawing specifically.
///
/// **Verified compiling and running** (this crate's Cargo.toml notes'
/// earlier "unverified in this environment" flag no longer applies — see
/// the repo's `.cargo/config.toml`/`dev-tools/README.md`): the overlay
/// window itself reliably creates, is never DWM-cloaked, and does sit
/// above the WebView2 content in Z-order — confirmed via `GetWindowRect`/
/// `IsWindowVisible`/`DwmGetWindowAttribute(DWMWA_CLOAKED)` against a real
/// running instance. What's currently confirmed BROKEN, empirically, is
/// upstream of this function entirely: `streamit-media-player`'s D3D11VA
/// hwaccel decode path (`crates/streamit-media-player/src/decode.rs`) only
/// ever recognizes frames reporting the legacy `AV_PIX_FMT_D3D11VA_VLD`
/// pixel format as needing a GPU→system-memory readback before scaling;
/// this machine's ffmpeg 9.0 + GPU/driver combination negotiates the
/// *newer* `AV_PIX_FMT_D3D11` hwaccel format instead (confirmed via the
/// live stderr spam `"streamit: couldn't build video scaler for D3D11:
/// Invalid data found when processing input"` — `Pixel::D3D11`'s `Debug`
/// output, not `Pixel::D3D11VA_VLD`'s — repeating once per decoded frame),
/// so the readback never runs, every frame is handed to `sws_scale` as an
/// opaque GPU texture handle it flatly can't touch, and [`Player::
/// latest_frame`] never yields a real frame at all. `run_present_loop`'s
/// once-a-second log line will show this directly as a persistent
/// "0 real frame(s) blitted" — that crate's own hwaccel format check needs
/// widening to also accept `Pixel::D3D11` (or, more robustly, to key off
/// whether `hw_device_ctx`/`hw_frames_ctx` is set at all rather than one
/// hardcoded exact enum value) before any decoded video will actually
/// reach this function; nothing in *this* file can compensate for frames
/// that never arrive.
fn blit_frame(hwnd: HWND, frame: &VideoFrame) {
    if frame.width == 0 || frame.height == 0 {
        return;
    }

    let mut client_rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut client_rect) }.is_err() {
        return;
    }
    let dest_width = (client_rect.right - client_rect.left).max(1);
    let dest_height = (client_rect.bottom - client_rect.top).max(1);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: frame.width as i32,
            // Negative height selects top-down row order — matches
            // `VideoFrame::bgra`'s documented layout exactly (see that
            // field's doc comment in `streamit-media-player`), so no manual
            // row-flip is needed here.
            biHeight: -(frame.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let hdc = unsafe { GetDC(Some(hwnd)) };
    if hdc.is_invalid() {
        return;
    }
    unsafe {
        StretchDIBits(
            hdc,
            0,
            0,
            dest_width,
            dest_height,
            0,
            0,
            frame.width as i32,
            frame.height as i32,
            Some(frame.bgra.as_ptr() as *const c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        let _ = ReleaseDC(Some(hwnd), hdc);
    }
}
