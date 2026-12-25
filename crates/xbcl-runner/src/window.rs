//! The video test player's window: shows the game's picture, turns the keyboard into gamepad
//! presses, and is the video debugger (a Settings menu button opens the settings dialog, which
//! also opens by itself when the player starts).
//!
//! It talks to Win32 directly (user32, gdi32 and comctl32, which every Windows has). The picture is
//! drawn ~60 times a second; the settings are in [`crate::settings`].
//!
//! Keys: arrow keys = D-pad, Enter = Start, Backspace = Back, Z = A, X = B, A = X, S = Y,
//! Q / W = left / right trigger, F2 = settings, Escape = close.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use xbcl_common::Frame;
use xbcl_xbox::usb::Pad;

use crate::control::{self, Command};
use crate::settings::{classify_machine, DebugView, Filter, Handheld, PowerMode, VideoSettings};

#[repr(C)]
struct WndClassExA {
    size: u32,
    style: u32,
    wndproc: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
    class_extra: i32,
    window_extra: i32,
    instance: isize,
    icon: isize,
    cursor: isize,
    background: isize,
    menu_name: *const u8,
    class_name: *const u8,
    icon_small: isize,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels: i32,
    y_pels: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct TcItemA {
    mask: u32,
    state: u32,
    state_mask: u32,
    text: *const u8,
    text_max: i32,
    image: i32,
    param: isize,
}

#[repr(C)]
struct InitCommonControls {
    size: u32,
    classes: u32,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExA(c: *const WndClassExA) -> u16;
    fn CreateWindowExA(ex: u32, class: *const u8, title: *const u8, style: u32, x: i32, y: i32, w: i32, h: i32, parent: isize, menu: isize, instance: isize, param: *const u8) -> isize;
    fn ShowWindow(h: isize, cmd: i32) -> i32;
    fn PeekMessageA(m: *mut Msg, h: isize, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageA(m: *const Msg) -> isize;
    fn DefWindowProcA(h: isize, msg: u32, w: usize, l: isize) -> isize;
    fn PostQuitMessage(code: i32);
    fn DestroyWindow(h: isize) -> i32;
    fn IsWindow(h: isize) -> i32;
    fn GetDC(h: isize) -> isize;
    fn ReleaseDC(h: isize, dc: isize) -> i32;
    fn GetClientRect(h: isize, r: *mut Rect) -> i32;
    fn AdjustWindowRect(r: *mut Rect, style: u32, menu: i32) -> i32;
    fn LoadCursorA(instance: isize, name: usize) -> isize;
    fn SetWindowTextA(h: isize, text: *const u8) -> i32;
    fn CreateMenu() -> isize;
    fn AppendMenuA(menu: isize, flags: u32, id: usize, text: *const u8) -> i32;
    fn SetMenu(h: isize, menu: isize) -> i32;
    fn SendMessageA(h: isize, msg: u32, w: usize, l: isize) -> isize;
    fn EnableWindow(h: isize, enable: i32) -> i32;
    fn SetForegroundWindow(h: isize) -> i32;
    fn FillRect(dc: isize, r: *const Rect, brush: isize) -> i32;
    fn GetWindowRect(h: isize, r: *mut Rect) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn StretchDIBits(dc: isize, xd: i32, yd: i32, wd: i32, hd: i32, xs: i32, ys: i32, ws: i32, hs: i32, bits: *const u8, info: *const BitmapInfoHeader, usage: u32, rop: u32) -> i32;
    fn SetStretchBltMode(dc: isize, mode: i32) -> i32;
    fn GetStockObject(object: i32) -> isize;
}

#[link(name = "comctl32")]
extern "system" {
    fn InitCommonControlsEx(c: *const InitCommonControls) -> i32;
}

const WM_CREATE: u32 = 0x1;
const WM_DESTROY: u32 = 0x2;
const WM_CLOSE: u32 = 0x10;
const WM_SETFONT: u32 = 0x30;
const WM_COMMAND: u32 = 0x111;
const WM_NOTIFY: u32 = 0x4E;
const WM_KEYDOWN: u32 = 0x100;
const WM_KEYUP: u32 = 0x101;
const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_POPUP: u32 = 0x8000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const WS_DISABLED: u32 = 0x0800_0000;
const BS_AUTOCHECKBOX: u32 = 3;
const CBS_DROPDOWNLIST: u32 = 3;
const SRCCOPY: u32 = 0x00CC_0020;
const ID_MENU_SETTINGS: usize = 1001;
const ID_SAVE_RESTART: usize = 2001;
const ID_SAVE_CLOSE: usize = 2002;
const ID_CANCEL: usize = 2003;
const TAB_COUNT: usize = 4;
const ID_COPY: usize = 2101;
const ID_SAVE_LOG: usize = 2102;
const ID_CLEAR: usize = 2103;
const ID_CONSOLE: i32 = 3300;
const ID_DETECTED: i32 = 3120;

/// Which keys are down, as a bit set (see [`key_bit`]).
static KEYS: AtomicU32 = AtomicU32::new(0);
static CLOSED: AtomicBool = AtomicBool::new(false);
/// The settings dialog, if open.
static DIALOG: AtomicIsize = AtomicIsize::new(0);
static MAIN: AtomicIsize = AtomicIsize::new(0);
/// What the dialog's buttons asked for: 0 nothing yet, 1 restart, 2 just close.
static RESULT: AtomicU32 = AtomicU32::new(0);
static SETTINGS: Mutex<Option<VideoSettings>> = Mutex::new(None);
/// The child controls of each tab, to show and hide as the tab changes.
static GROUPS: Mutex<[Vec<isize>; TAB_COUNT]> = Mutex::new([Vec::new(), Vec::new(), Vec::new(), Vec::new()]);
/// The tab showing in the settings box (0 General, 1 AMD, 2 NVIDIA, 3 Console).
static ACTIVE_TAB: AtomicU32 = AtomicU32::new(0);
static SAVE_RESTART_BTN: AtomicIsize = AtomicIsize::new(0);
static SAVE_CLOSE_BTN: AtomicIsize = AtomicIsize::new(0);

fn current_settings() -> VideoSettings {
    SETTINGS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

fn key_bit(vk: usize) -> Option<u32> {
    Some(1 << match vk {
        0x26 => 0,  // up
        0x28 => 1,  // down
        0x25 => 2,  // left
        0x27 => 3,  // right
        0x0D => 4,  // enter
        0x08 => 5,  // backspace
        0x5A => 6,  // Z
        0x58 => 7,  // X
        0x41 => 8,  // A
        0x53 => 9,  // S
        0x51 => 10, // Q
        0x57 => 11, // W
        _ => return None,
    })
}

/// The pad the held keys add up to.
pub fn pad_from_keys(keys: u32) -> Pad {
    let down = |bit: u32| keys & (1 << bit) != 0;
    let mut pad = Pad::default();
    for (bit, mask) in [(0, 0x01u8), (1, 0x02), (2, 0x04), (3, 0x08), (4, 0x10), (5, 0x20)] {
        if down(bit) {
            pad.buttons |= mask;
        }
    }
    for (bit, slot) in [(6u32, 0usize), (7, 1), (8, 2), (9, 3)] {
        if down(bit) {
            pad.analog[slot] = 255;
        }
    }
    if down(10) {
        pad.left_trigger = 255;
    }
    if down(11) {
        pad.right_trigger = 255;
    }
    pad
}

// ---------------------------------------------------------------------------
// The main window
// ---------------------------------------------------------------------------

unsafe extern "system" fn wndproc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_KEYDOWN => {
            if wparam == 0x1B {
                CLOSED.store(true, Ordering::SeqCst);
            }
            if wparam == 0x71 {
                open_settings(hwnd);
            }
            if let Some(b) = key_bit(wparam) {
                KEYS.fetch_or(b, Ordering::SeqCst);
            }
            0
        }
        WM_KEYUP => {
            if let Some(b) = key_bit(wparam) {
                KEYS.fetch_and(!b, Ordering::SeqCst);
            }
            0
        }
        WM_COMMAND if wparam & 0xFFFF == ID_MENU_SETTINGS => {
            open_settings(hwnd);
            0
        }
        WM_CLOSE => {
            CLOSED.store(true, Ordering::SeqCst);
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcA(hwnd, msg, wparam, lparam),
    }
}

/// Whether the person has closed the window.
/// Does what the debug hook (or the dialog) asked.
fn run_command(c: Command, frame: Option<&Frame>) {
    match c {
        Command::Set(k, v) => {
            let mut g = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
            let mut s = g.clone().unwrap_or_default();
            match s.set(&k, &v) {
                Ok(()) => {
                    *g = Some(s);
                    control::log(&format!("set {k}={v}"));
                }
                Err(e) => control::log(&format!("set failed: {e}")),
            }
        }
        Command::Save => {
            let s = current_settings();
            match s.save(&VideoSettings::default_path()) {
                Ok(()) => control::log("settings saved"),
                Err(e) => control::log(&format!("couldn't save settings: {e}")),
            }
        }
        Command::Get => {
            for line in current_settings().to_text().lines() {
                control::log(&format!("  {line}"));
            }
        }
        Command::Screenshot(path) => match frame {
            Some(f) => match std::fs::write(&path, crate::png::encode_rgba(f.width, f.height, &f.rgba)) {
                Ok(()) => control::log(&format!("screenshot {}x{} written to {path}", f.width, f.height)),
                Err(e) => control::log(&format!("screenshot failed: {e}")),
            },
            None => control::log("screenshot: no picture yet"),
        },
        Command::Restart => {
            let _ = current_settings().save(&VideoSettings::default_path());
            control::log("restarting");
            RESULT.store(1, Ordering::SeqCst);
        }
        Command::Log(t) => control::log(&t),
        Command::Threads => control::request_sample(),
    }
}

pub fn closed() -> bool {
    CLOSED.load(Ordering::SeqCst)
}

fn cstr(s: &str) -> Vec<u8> {
    s.bytes().chain(std::iter::once(0)).collect()
}

/// Opens the window and runs its loop until it is closed. `frame(raw)` supplies the picture to
/// show (`raw` asks for the whole render target at full size), `pad` receives the keyboard's
/// gamepad state whenever it changes, and `done` is polled so the loop ends when the run does.
pub fn run(title: &str, mut frame: impl FnMut(bool) -> Option<Frame>, mut pad: impl FnMut(Pad), done: impl Fn() -> bool, mut stats: impl FnMut() -> Vec<String>) {
    control::log("video debugger started");
    match detect_machine() {
        Some(name) => control::log(&format!("machine: {name} ({})", describe_handheld(classify_machine(&name)))),
        None => control::log("machine: unknown"),
    }
    let path = VideoSettings::default_path();
    *SETTINGS.lock().unwrap_or_else(|e| e.into_inner()) = Some(VideoSettings::load(&path));
    // SAFETY: plain Win32 calls with valid pointers for their duration.
    unsafe {
        InitCommonControlsEx(&InitCommonControls { size: 8, classes: 0x8 });
        let class = b"XbclWindow\0";
        let wc = WndClassExA {
            size: std::mem::size_of::<WndClassExA>() as u32,
            style: 0,
            wndproc,
            class_extra: 0,
            window_extra: 0,
            instance: 0,
            icon: 0,
            cursor: LoadCursorA(0, 32512),
            background: GetStockObject(4), // black, so nothing odd shows before the first picture
            menu_name: std::ptr::null(),
            class_name: class.as_ptr(),
            icon_small: 0,
        };
        RegisterClassExA(&wc);
        let first = current_settings();
        let (cw, ch) = ((640.0 * first.window_scale) as i32, (480.0 * first.window_scale) as i32);
        let mut r = Rect { left: 0, top: 0, right: cw, bottom: ch };
        AdjustWindowRect(&mut r, WS_OVERLAPPEDWINDOW, 1);
        let title_c = cstr(title);
        let hwnd = CreateWindowExA(0, class.as_ptr(), title_c.as_ptr(), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, r.right - r.left, r.bottom - r.top, 0, 0, 0, std::ptr::null());
        if hwnd == 0 {
            CLOSED.store(true, Ordering::SeqCst);
            return;
        }
        MAIN.store(hwnd, Ordering::SeqCst);
        // The "toolbar": one Settings button across the top.
        let menu = CreateMenu();
        AppendMenuA(menu, 0, ID_MENU_SETTINGS, b"Settings\0".as_ptr());
        SetMenu(hwnd, menu);
        ShowWindow(hwnd, 5);
        // The settings box opens with the player (but not straight after a restart it asked for).
        if std::env::var_os("XBCL_NO_SETTINGS_ON_START").is_none() {
            open_settings(hwnd);
        }

        let mut last_frame: Option<Frame> = None;
        let mut last_console = (0u64, std::time::Instant::now());
        let mut last_command_poll = std::time::Instant::now();
        let mut last_keys = 0;
        let mut shown = 0u64;
        let mut fps_at = std::time::Instant::now();
        let mut bgra: Vec<u8> = Vec::new();
        while !closed() && !done() && RESULT.load(Ordering::SeqCst) == 0 {
            let mut m = Msg::default();
            while PeekMessageA(&mut m, 0, 0, 0, 1) != 0 {
                if DIALOG.load(Ordering::SeqCst) == 0 || m.hwnd == 0 || IsDialogMessageA(DIALOG.load(Ordering::SeqCst), &m) == 0 {
                    TranslateMessage(&m);
                    DispatchMessageA(&m);
                }
            }
            if last_command_poll.elapsed() >= Duration::from_millis(250) {
                last_command_poll = std::time::Instant::now();
                for c in control::take_commands() {
                    run_command(c, last_frame.as_ref());
                }
            }
            if DIALOG.load(Ordering::SeqCst) != 0 && ACTIVE_TAB.load(Ordering::SeqCst) == 3 && last_console.1.elapsed() >= Duration::from_millis(400) && control::log_count() != last_console.0 {
                last_console = (control::log_count(), std::time::Instant::now());
                refresh_console();
            }
            let s = current_settings();
            xbcl_xbox::kelvin::DEBUG_VIEW.store(
                match s.debug_view {
                    DebugView::Textures => xbcl_xbox::kelvin::DEBUG_TEXTURES,
                    DebugView::VertexColors => xbcl_xbox::kelvin::DEBUG_VERTEX_COLORS,
                    _ => 0,
                },
                Ordering::Relaxed,
            );
            xbcl_xbox::kelvin::DEBUG_FLAGS.store(u8::from(s.flip_winding) | (u8::from(s.no_cull) << 1) | (u8::from(s.no_depth) << 2) | (u8::from(s.no_viewport_origin) << 3), Ordering::Relaxed);
            let keys = KEYS.load(Ordering::SeqCst);
            if keys != last_keys {
                last_keys = keys;
                pad(pad_from_keys(keys));
            }
            let got = frame(s.debug_view == DebugView::RawSurface);
            if got.is_some() {
                last_frame = got.clone();
            }
            if let Some(f) = got {
                bgra.clear();
                bgra.extend(f.rgba.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 0]));
                let info = BitmapInfoHeader { size: 40, width: f.width as i32, height: -(f.height as i32), planes: 1, bit_count: 32, compression: 0, size_image: 0, x_pels: 0, y_pels: 0, clr_used: 0, clr_important: 0 };
                let mut client = Rect::default();
                GetClientRect(hwnd, &mut client);
                let (dx, dy, dw, dh) = destination(client.right, client.bottom, f.width as i32, f.height as i32, s.keep_aspect);
                let dc = GetDC(hwnd);
                if dx > 0 || dy > 0 {
                    FillRect(dc, &client, GetStockObject(4)); // black bars
                }
                SetStretchBltMode(dc, if s.filter == Filter::Smooth { 4 } else { 3 });
                StretchDIBits(dc, dx, dy, dw, dh, 0, 0, f.width as i32, f.height as i32, bgra.as_ptr(), &info, 0, SRCCOPY);
                ReleaseDC(hwnd, dc);
                shown += 1;
            }
            if fps_at.elapsed() >= Duration::from_secs(1) {
                let t = if last_frame.is_none() { cstr(&format!("{title} - starting up, the first picture takes a minute")) } else if s.show_fps { cstr(&format!("{title} - {shown} fps")) } else { cstr(title) };
                SetWindowTextA(hwnd, t.as_ptr());
                for line in stats() {
                    control::log(&format!("{line}, {shown} fps"));
                }
                shown = 0;
                fps_at = std::time::Instant::now();
            }
            let pause = if s.fps_limit == 0 { 1 } else { 1000 / u64::from(s.fps_limit) };
            std::thread::sleep(Duration::from_millis(pause));
        }
        control::log(&format!("player stopping: window closed={}, run finished={}, restart asked={}", closed(), done(), RESULT.load(Ordering::SeqCst) == 1));
        if DIALOG.load(Ordering::SeqCst) != 0 {
            DestroyWindow(DIALOG.load(Ordering::SeqCst));
        }
        if IsWindow(hwnd) != 0 {
            DestroyWindow(hwnd);
        }
    }
    // "Save & Restart": start the same program again with the same arguments, then let this one finish.
    if RESULT.load(Ordering::SeqCst) == 1 {
        if let Some(exe) = std::env::var_os("XBCL_EXE").map(std::path::PathBuf::from).or_else(|| std::env::current_exe().ok()) {
            let _ = std::process::Command::new(exe).args(std::env::args().skip(1)).env("XBCL_NO_SETTINGS_ON_START", "1").spawn();
        }
    }
}

#[link(name = "user32")]
extern "system" {
    fn IsDialogMessageA(dialog: isize, m: *const Msg) -> i32;
}

/// Where the picture goes inside a client area: the whole area, or the largest 4:3 (really: the
/// picture's own aspect) rectangle centred in it.
pub fn destination(cw: i32, ch: i32, pw: i32, ph: i32, keep_aspect: bool) -> (i32, i32, i32, i32) {
    if !keep_aspect || pw <= 0 || ph <= 0 || cw <= 0 || ch <= 0 {
        return (0, 0, cw, ch);
    }
    // Compare cw/ch with pw/ph without dividing.
    if i64::from(cw) * i64::from(ph) > i64::from(ch) * i64::from(pw) {
        let w = (i64::from(ch) * i64::from(pw) / i64::from(ph)) as i32;
        ((cw - w) / 2, 0, w, ch)
    } else {
        let h = (i64::from(cw) * i64::from(ph) / i64::from(pw)) as i32;
        (0, (ch - h) / 2, cw, h)
    }
}

// ---------------------------------------------------------------------------
// The settings dialog
// ---------------------------------------------------------------------------

unsafe fn child(parent: isize, class: &[u8], text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: usize) -> isize {
    let t = cstr(text);
    let hwnd = CreateWindowExA(0, class.as_ptr(), t.as_ptr(), WS_CHILD | WS_VISIBLE | style, x, y, w, h, parent, id as isize, 0, std::ptr::null());
    SendMessageA(hwnd, WM_SETFONT, GetStockObject(17) as usize, 1);
    hwnd
}

fn combo_items(id: usize) -> &'static [&'static str] {
    match id {
        3001 => &["1x  (640 x 480)", "1.5x  (960 x 720)", "2x  (1280 x 960)"],
        3002 => &["Smooth", "Sharp (hard pixels)"],
        3003 => &["Keep 4:3 (black bars)", "Stretch to window"],
        3004 => &["60", "30", "Unlimited"],
        3005 => &["Normal picture", "Textures only", "Vertex colours only", "Whole render surface (raw)"],
        3111 => &["Auto-detect", "ROG Ally", "ROG Ally X", "Steam Deck (next)"],
        3112 => &["Silent", "Performance", "Turbo", "Manual (use the watt limit)"],
        3113 => &["9 W", "12 W", "15 W", "18 W", "20 W", "25 W", "30 W"],
        _ => &[],
    }
}

const WATTS: [u32; 7] = [9, 12, 15, 18, 20, 25, 30];

fn combo_index(s: &VideoSettings, id: usize) -> usize {
    match id {
        3001 => if s.window_scale >= 1.9 { 2 } else if s.window_scale >= 1.4 { 1 } else { 0 },
        3002 => usize::from(s.filter == Filter::Sharp),
        3003 => usize::from(!s.keep_aspect),
        3004 => match s.fps_limit { 60 => 0, 30 => 1, 0 => 2, _ => 0 },
        3111 => match s.handheld.device {
            Handheld::Auto => 0,
            Handheld::RogAlly => 1,
            Handheld::RogAllyX => 2,
            Handheld::SteamDeck => 3,
        },
        3112 => match s.handheld.power {
            PowerMode::Silent => 0,
            PowerMode::Performance => 1,
            PowerMode::Turbo => 2,
            PowerMode::Manual => 3,
        },
        3113 => WATTS.iter().enumerate().min_by_key(|(_, w)| w.abs_diff(s.handheld.tdp_watts)).map_or(2, |(i, _)| i),
        _ => match s.debug_view {
            DebugView::Normal => 0,
            DebugView::Textures => 1,
            DebugView::VertexColors => 2,
            DebugView::RawSurface => 3,
        },
    }
}

fn describe_handheld(h: Option<Handheld>) -> &'static str {
    match h {
        Some(Handheld::RogAlly) => "ROG Ally",
        Some(Handheld::RogAllyX) => "ROG Ally X",
        Some(Handheld::SteamDeck) => "Steam Deck",
        _ => "not a known handheld",
    }
}

/// The machine's product name from the BIOS (what Windows shows as the system model).
fn detect_machine() -> Option<String> {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueA(key: isize, sub: *const u8, value: *const u8, flags: u32, kind: *mut u32, data: *mut u8, size: *mut u32) -> i32;
    }
    let mut buf = [0u8; 256];
    let mut size = buf.len() as u32;
    // SAFETY: a read-only registry query into a buffer of the stated size.
    let code = unsafe { RegGetValueA(0x8000_0002u32 as i32 as isize, b"HARDWARE\\DESCRIPTION\\System\\BIOS\0".as_ptr(), b"SystemProductName\0".as_ptr(), 2, std::ptr::null_mut(), buf.as_mut_ptr(), &mut size) };
    (code == 0).then(|| String::from_utf8_lossy(&buf[..(size as usize).saturating_sub(1)]).trim().to_string())
}

/// Opens the settings box (or brings the open one forward).
unsafe fn open_settings(owner: isize) {
    let existing = DIALOG.load(Ordering::SeqCst);
    if existing != 0 && IsWindow(existing) != 0 {
        SetForegroundWindow(existing);
        return;
    }
    let class = b"XbclSettings\0";
    let wc = WndClassExA {
        size: std::mem::size_of::<WndClassExA>() as u32,
        style: 0,
        wndproc: dialog_proc,
        class_extra: 0,
        window_extra: 0,
        instance: 0,
        icon: 0,
        cursor: LoadCursorA(0, 32512),
        background: 16, // COLOR_BTNFACE + 1
        menu_name: std::ptr::null(),
        class_name: class.as_ptr(),
        icon_small: 0,
    };
    RegisterClassExA(&wc);
    let mut r = Rect { left: 0, top: 0, right: 520, bottom: 450 };
    AdjustWindowRect(&mut r, WS_CAPTION | WS_SYSMENU, 0);
    let mut o = Rect::default();
    GetWindowRect(owner, &mut o);
    let title = cstr("Video settings");
    let hwnd = CreateWindowExA(0, class.as_ptr(), title.as_ptr(), WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE, o.right + 8, o.top, r.right - r.left, r.bottom - r.top, owner, 0, 0, std::ptr::null());
    DIALOG.store(hwnd, Ordering::SeqCst);
    control::log("settings box opened");
}

unsafe fn build_dialog(dlg: isize) {
    let s = current_settings();
    ACTIVE_TAB.store(0, Ordering::SeqCst);
    let tabs = child(dlg, b"SysTabControl32\0", "", WS_TABSTOP, 10, 10, 500, 380, 2000);
    for (i, name) in ["General", "AMD", "NVIDIA", "Console"].iter().enumerate() {
        let t = cstr(name);
        let item = TcItemA { mask: 1, state: 0, state_mask: 0, text: t.as_ptr(), text_max: 0, image: -1, param: 0 };
        SendMessageA(tabs, 0x1307, i, &item as *const TcItemA as isize);
    }
    let mut groups: [Vec<isize>; TAB_COUNT] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let dropdown = |dlg: isize, groups: &mut Vec<isize>, id: usize, label: &str, y: i32| {
        groups.push(child(dlg, b"STATIC\0", label, 0, 30, y + 4, 150, 20, 0));
        let combo = child(dlg, b"COMBOBOX\0", "", CBS_DROPDOWNLIST | WS_TABSTOP | WS_VSCROLL, 200, y, 290, 200, id);
        for item in combo_items(id) {
            let t = cstr(item);
            SendMessageA(combo, 0x143, 0, t.as_ptr() as isize);
        }
        SendMessageA(combo, 0x14E, combo_index(&s, id), 0);
        groups.push(combo);
    };
    // General.
    for (n, (id, label)) in [(3001usize, "Window size"), (3002, "Scaling"), (3003, "Aspect ratio"), (3004, "Frame limit (fps)"), (3005, "Video debug view")].iter().enumerate() {
        dropdown(dlg, &mut groups[0], *id, label, 50 + 40 * n as i32);
    }
    let fps = child(dlg, b"BUTTON\0", "Show frames per second in the title bar", BS_AUTOCHECKBOX | WS_TABSTOP, 30, 255, 440, 22, 3006);
    SendMessageA(fps, 0xF1, usize::from(s.show_fps), 0);
    groups[0].push(fps);
    // AMD: the handheld section (real settings, applied by a later handheld-control step), then the
    // Vulkan section (greyed until the hardware renderer exists).
    let machine = detect_machine();
    let detected = match &machine {
        Some(name) => format!("This machine: {name}  ({})", describe_handheld(classify_machine(name))),
        None => "This machine: unknown".to_string(),
    };
    groups[1].push(child(dlg, b"STATIC\0", &detected, 0, 30, 50, 460, 20, ID_DETECTED as usize));
    dropdown(dlg, &mut groups[1], 3111, "Handheld profile", 80);
    dropdown(dlg, &mut groups[1], 3112, "Power mode", 120);
    dropdown(dlg, &mut groups[1], 3113, "Watt limit (Manual)", 160);
    groups[1].push(child(dlg, b"STATIC\0", "Handheld power settings are saved now; they take effect once handheld control is added.", 0, 30, 200, 460, 34, 0));
    groups[1].push(child(dlg, b"STATIC\0", "Vulkan (arrives with the hardware renderer):", 0, 30, 245, 460, 20, 0));
    for (n, (label, on)) in [("Use the Vulkan renderer", s.amd.use_vulkan), ("Prefer this graphics card", s.amd.prefer_this_gpu), ("FidelityFX Super Resolution (FSR) upscaling", s.amd.upscaler)].iter().enumerate() {
        let c = child(dlg, b"BUTTON\0", label, BS_AUTOCHECKBOX | WS_DISABLED, 30, 272 + 28 * n as i32, 460, 22, 3101 + n);
        SendMessageA(c, 0xF1, usize::from(*on), 0);
        groups[1].push(c);
    }
    // NVIDIA: the Vulkan section.
    groups[2].push(child(dlg, b"STATIC\0", "Vulkan (arrives with the hardware renderer):", 0, 30, 50, 460, 20, 0));
    for (n, (label, on)) in [("Use the Vulkan renderer", s.nvidia.use_vulkan), ("Prefer this graphics card", s.nvidia.prefer_this_gpu), ("DLSS upscaling", s.nvidia.upscaler)].iter().enumerate() {
        let c = child(dlg, b"BUTTON\0", label, BS_AUTOCHECKBOX | WS_DISABLED, 30, 80 + 30 * n as i32, 460, 22, 3201 + n);
        SendMessageA(c, 0xF1, usize::from(*on), 0);
        groups[2].push(c);
    }
    // Console: the log, with Copy, Save and Clear.
    let edit = child(dlg, b"EDIT\0", "", 0x4 | 0x800 | 0x40 | WS_VSCROLL | 0x0010_0000 /* multiline, read-only, auto-scroll, vertical, horizontal */, 20, 45, 480, 300, ID_CONSOLE as usize);
    groups[3].push(edit);
    groups[3].push(child(dlg, b"BUTTON\0", "Copy", WS_TABSTOP, 20, 352, 100, 26, ID_COPY));
    groups[3].push(child(dlg, b"BUTTON\0", "Save as...", WS_TABSTOP, 130, 352, 100, 26, ID_SAVE_LOG));
    groups[3].push(child(dlg, b"BUTTON\0", "Clear", WS_TABSTOP, 240, 352, 100, 26, ID_CLEAR));
    for g in groups.iter().skip(1).flatten() {
        ShowWindow(*g, 0);
    }
    *GROUPS.lock().unwrap_or_else(|e| e.into_inner()) = groups;
    SAVE_RESTART_BTN.store(child(dlg, b"BUTTON\0", "Save and restart", WS_TABSTOP, 240, 402, 150, 30, ID_SAVE_RESTART), Ordering::SeqCst);
    let close_btn = child(dlg, b"BUTTON\0", "Save and close", WS_TABSTOP, 240, 402, 150, 30, ID_SAVE_CLOSE);
    ShowWindow(close_btn, 0);
    SAVE_CLOSE_BTN.store(close_btn, Ordering::SeqCst);
    child(dlg, b"BUTTON\0", "Close", WS_TABSTOP, 400, 402, 100, 30, ID_CANCEL);
    refresh_console();
}

/// Puts the end of the log into the console box and scrolls to the bottom.
fn refresh_console() {
    let dlg = DIALOG.load(Ordering::SeqCst);
    if dlg == 0 {
        return;
    }
    // SAFETY: the dialog window exists (checked), the text is NUL-terminated, EM_* take no pointers.
    unsafe {
        let edit = GetDlgItem(dlg, ID_CONSOLE);
        if edit == 0 {
            return;
        }
        let text = cstr(&control::log_tail(300).join("\r\n"));
        SendMessageA(edit, 0xC, 0, text.as_ptr() as isize); // WM_SETTEXT
        SendMessageA(edit, 0xB1, usize::MAX, -1); // EM_SETSEL(-1, -1): caret to the end
        SendMessageA(edit, 0xB7, 0, 0); // EM_SCROLLCARET
    }
}

fn copy_to_clipboard(owner: isize, text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(h: isize) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: isize) -> isize;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
        fn GlobalLock(mem: isize) -> *mut u8;
        fn GlobalUnlock(mem: isize) -> i32;
    }
    let bytes = cstr(&text.replace('\n', "\r\n"));
    // SAFETY: standard clipboard sequence; the global block is sized for the text and ownership passes to Windows.
    unsafe {
        if OpenClipboard(owner) == 0 {
            control::log("couldn't open the clipboard");
            return;
        }
        EmptyClipboard();
        let mem = GlobalAlloc(2, bytes.len());
        let p = GlobalLock(mem);
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            GlobalUnlock(mem);
            SetClipboardData(1, mem);
        }
        CloseClipboard();
    }
}

/// Asks where to save the log, and writes it.
fn save_log_as(owner: isize) {
    #[repr(C)]
    struct OpenFileName {
        size: u32,
        owner: isize,
        instance: isize,
        filter: *const u8,
        custom_filter: *mut u8,
        max_custom: u32,
        filter_index: u32,
        file: *mut u8,
        max_file: u32,
        file_title: *mut u8,
        max_file_title: u32,
        initial_dir: *const u8,
        title: *const u8,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        default_ext: *const u8,
        cust_data: isize,
        hook: isize,
        template: *const u8,
    }
    #[link(name = "comdlg32")]
    extern "system" {
        fn GetSaveFileNameA(o: *mut OpenFileName) -> i32;
    }
    let mut file = [0u8; 520];
    file[..16].copy_from_slice(b"xbcl-console.log");
    let filter = b"Log files (*.log)\0*.log\0Text files (*.txt)\0*.txt\0All files\0*.*\0\0";
    let mut o = OpenFileName {
        size: std::mem::size_of::<OpenFileName>() as u32,
        owner,
        instance: 0,
        filter: filter.as_ptr(),
        custom_filter: std::ptr::null_mut(),
        max_custom: 0,
        filter_index: 1,
        file: file.as_mut_ptr(),
        max_file: file.len() as u32,
        file_title: std::ptr::null_mut(),
        max_file_title: 0,
        initial_dir: std::ptr::null(),
        title: std::ptr::null(),
        flags: 0x2 | 0x800, // overwrite prompt, path must exist
        file_offset: 0,
        file_extension: 0,
        default_ext: b"log\0".as_ptr(),
        cust_data: 0,
        hook: 0,
        template: std::ptr::null(),
    };
    // SAFETY: `o` and the buffers it points to live for the call.
    if unsafe { GetSaveFileNameA(&mut o) } != 0 {
        let end = file.iter().position(|&b| b == 0).unwrap_or(0);
        let path = String::from_utf8_lossy(&file[..end]).into_owned();
        match std::fs::write(&path, control::log_text()) {
            Ok(()) => control::log(&format!("console saved to {path}")),
            Err(e) => control::log(&format!("couldn't save the console: {e}")),
        }
    }
}

/// Reads the dialog's controls back into settings and writes the file.
unsafe fn save_from_dialog(dlg: isize) {
    let get_combo = |id: usize| -> usize { SendMessageA(GetDlgItem(dlg, id as i32), 0x147, 0, 0).max(0) as usize };
    let get_check = |id: usize| -> bool { SendMessageA(GetDlgItem(dlg, id as i32), 0xF0, 0, 0) == 1 };
    let mut s = current_settings();
    s.window_scale = [1.0, 1.5, 2.0][get_combo(3001).min(2)];
    s.filter = if get_combo(3002) == 1 { Filter::Sharp } else { Filter::Smooth };
    s.keep_aspect = get_combo(3003) == 0;
    s.fps_limit = [60, 30, 0][get_combo(3004).min(2)];
    s.debug_view = [DebugView::Normal, DebugView::Textures, DebugView::VertexColors, DebugView::RawSurface][get_combo(3005).min(3)];
    s.show_fps = get_check(3006);
    s.handheld.device = [Handheld::Auto, Handheld::RogAlly, Handheld::RogAllyX, Handheld::SteamDeck][get_combo(3111).min(3)];
    s.handheld.power = [PowerMode::Silent, PowerMode::Performance, PowerMode::Turbo, PowerMode::Manual][get_combo(3112).min(3)];
    s.handheld.tdp_watts = WATTS[get_combo(3113).min(WATTS.len() - 1)];
    s.amd.use_vulkan = get_check(3101);
    s.amd.prefer_this_gpu = get_check(3102);
    s.amd.upscaler = get_check(3103);
    s.nvidia.use_vulkan = get_check(3201);
    s.nvidia.prefer_this_gpu = get_check(3202);
    s.nvidia.upscaler = get_check(3203);
    match s.save(&VideoSettings::default_path()) {
        Ok(()) => control::log("settings saved from the settings box"),
        Err(e) => control::log(&format!("couldn't save settings: {e}")),
    }
    *SETTINGS.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

#[link(name = "user32")]
extern "system" {
    fn GetDlgItem(dlg: isize, id: i32) -> isize;
}

unsafe extern "system" fn dialog_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_CREATE => {
            build_dialog(hwnd);
            0
        }
        WM_NOTIFY => {
            // Tab control: -551 is "selection changed".
            let code = *((lparam as *const i32).add(2));
            if code == -551 {
                let tab = SendMessageA(GetDlgItem(hwnd, 2000), 0x130B, 0, 0).max(0) as usize;
                ACTIVE_TAB.store(tab as u32, Ordering::SeqCst);
                let groups = GROUPS.lock().unwrap_or_else(|e| e.into_inner());
                for (i, g) in groups.iter().enumerate() {
                    for c in g {
                        ShowWindow(*c, if i == tab { 5 } else { 0 });
                    }
                }
                // Only the General tab changes things that need a restart; the Console has its own buttons.
                ShowWindow(SAVE_RESTART_BTN.load(Ordering::SeqCst), if tab == 0 { 5 } else { 0 });
                ShowWindow(SAVE_CLOSE_BTN.load(Ordering::SeqCst), if tab == 1 || tab == 2 { 5 } else { 0 });
                if tab == 3 {
                    refresh_console();
                }
            }
            0
        }
        WM_COMMAND => {
            match wparam & 0xFFFF {
                ID_SAVE_RESTART => {
                    save_from_dialog(hwnd);
                    control::log("restarting");
                    RESULT.store(1, Ordering::SeqCst);
                }
                ID_SAVE_CLOSE => {
                    save_from_dialog(hwnd);
                    DestroyWindow(hwnd);
                }
                ID_CANCEL => {
                    DestroyWindow(hwnd);
                }
                ID_COPY => copy_to_clipboard(hwnd, &control::log_text()),
                ID_SAVE_LOG => save_log_as(hwnd),
                ID_CLEAR => {
                    control::log_clear();
                    refresh_console();
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            DIALOG.store(0, Ordering::SeqCst);
            0
        }
        _ => DefWindowProcA(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_turn_into_pad_state() {
        let keys = key_bit(0x26).unwrap() | key_bit(0x0D).unwrap() | key_bit(0x5A).unwrap();
        let pad = pad_from_keys(keys);
        assert_eq!(pad.buttons, 0x01 | 0x10);
        assert_eq!(pad.analog[0], 255);
        assert_eq!(pad_from_keys(0), Pad::default());
    }

    #[test]
    fn the_picture_is_letterboxed_or_stretched() {
        assert_eq!(destination(1280, 960, 640, 480, true), (0, 0, 1280, 960));
        // a wide window: bars at the sides
        assert_eq!(destination(1920, 960, 640, 480, true), (320, 0, 1280, 960));
        // a tall window: bars top and bottom
        assert_eq!(destination(640, 960, 640, 480, true), (0, 240, 640, 480));
        assert_eq!(destination(1920, 960, 640, 480, false), (0, 0, 1920, 960));
    }

    #[test]
    fn every_dropdown_index_matches_its_setting() {
        let mut s = VideoSettings::default();
        s.window_scale = 2.0;
        s.fps_limit = 0;
        s.debug_view = DebugView::RawSurface;
        assert_eq!(combo_index(&s, 3001), 2);
        assert_eq!(combo_index(&s, 3004), 2);
        assert_eq!(combo_index(&s, 3005), 3);
        for id in [3001, 3002, 3003, 3004, 3005, 3111, 3112, 3113] {
            assert!(combo_index(&s, id) < combo_items(id).len());
        }
    }
}
