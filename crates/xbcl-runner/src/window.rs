//! A plain window that shows the game's picture and turns the keyboard into gamepad presses.
//!
//! Only used with `--window`. It talks to Win32 directly (user32 and gdi32, which every Windows
//! has): create a window, then about 60 times a second ask the runner for the current frame, draw
//! it stretched to the window, and read the keys.
//!
//! Keys: arrow keys = D-pad, Enter = Start, Backspace = Back, Z = A, X = B, A = X, S = Y,
//! Q / W = left / right trigger, Escape = close.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use xbcl_common::Frame;
use xbcl_xbox::usb::Pad;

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
    fn GetDC(h: isize) -> isize;
    fn ReleaseDC(h: isize, dc: isize) -> i32;
    fn GetClientRect(h: isize, r: *mut Rect) -> i32;
    fn AdjustWindowRect(r: *mut Rect, style: u32, menu: i32) -> i32;
    fn LoadCursorA(instance: isize, name: usize) -> isize;
    fn SetWindowTextA(h: isize, text: *const u8) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn StretchDIBits(dc: isize, xd: i32, yd: i32, wd: i32, hd: i32, xs: i32, ys: i32, ws: i32, hs: i32, bits: *const u8, info: *const BitmapInfoHeader, usage: u32, rop: u32) -> i32;
}

const WM_CLOSE: u32 = 0x10;
const WM_DESTROY: u32 = 0x2;
const WM_KEYDOWN: u32 = 0x100;
const WM_KEYUP: u32 = 0x101;
const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const SRCCOPY: u32 = 0x00CC_0020;

/// Which keys are down, as a bit set (see [`key_bit`]).
static KEYS: AtomicU32 = AtomicU32::new(0);
static CLOSED: AtomicBool = AtomicBool::new(false);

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

unsafe extern "system" fn wndproc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_KEYDOWN => {
            if wparam == 0x1B {
                CLOSED.store(true, Ordering::SeqCst);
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
pub fn closed() -> bool {
    CLOSED.load(Ordering::SeqCst)
}

/// Opens the window and runs its loop until it is closed. `frame` supplies the picture to show and
/// `pad` receives the keyboard's gamepad state whenever it changes; `done` is polled so the loop
/// ends when the run does.
pub fn run(title: &str, mut frame: impl FnMut() -> Option<Frame>, mut pad: impl FnMut(Pad), done: impl Fn() -> bool) {
    // SAFETY: plain Win32 calls with valid pointers for their duration.
    unsafe {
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
            background: 0,
            menu_name: std::ptr::null(),
            class_name: class.as_ptr(),
            icon_small: 0,
        };
        RegisterClassExA(&wc);
        let mut r = Rect { left: 0, top: 0, right: 640, bottom: 480 };
        AdjustWindowRect(&mut r, WS_OVERLAPPEDWINDOW, 0);
        let title_c: Vec<u8> = title.bytes().chain(std::iter::once(0)).collect();
        let hwnd = CreateWindowExA(0, class.as_ptr(), title_c.as_ptr(), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, r.right - r.left, r.bottom - r.top, 0, 0, 0, std::ptr::null());
        if hwnd == 0 {
            CLOSED.store(true, Ordering::SeqCst);
            return;
        }
        ShowWindow(hwnd, 5);
        let mut last_keys = 0;
        let mut shown = 0u64;
        let mut fps_at = std::time::Instant::now();
        let mut bgra: Vec<u8> = Vec::new();
        while !closed() && !done() {
            let mut m = Msg::default();
            while PeekMessageA(&mut m, 0, 0, 0, 1) != 0 {
                TranslateMessage(&m);
                DispatchMessageA(&m);
            }
            let keys = KEYS.load(Ordering::SeqCst);
            if keys != last_keys {
                last_keys = keys;
                pad(pad_from_keys(keys));
            }
            if let Some(f) = frame() {
                bgra.clear();
                bgra.extend(f.rgba.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 0]));
                let info = BitmapInfoHeader { size: 40, width: f.width as i32, height: -(f.height as i32), planes: 1, bit_count: 32, compression: 0, size_image: 0, x_pels: 0, y_pels: 0, clr_used: 0, clr_important: 0 };
                let mut client = Rect::default();
                GetClientRect(hwnd, &mut client);
                let dc = GetDC(hwnd);
                StretchDIBits(dc, 0, 0, client.right, client.bottom, 0, 0, f.width as i32, f.height as i32, bgra.as_ptr(), &info, 0, SRCCOPY);
                ReleaseDC(hwnd, dc);
                shown += 1;
            }
            if fps_at.elapsed() >= Duration::from_secs(1) {
                let t = format!("{title} - {shown} fps\0");
                SetWindowTextA(hwnd, t.as_ptr());
                shown = 0;
                fps_at = std::time::Instant::now();
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        if IsWindowAlive(hwnd) {
            DestroyWindow(hwnd);
        }
    }
}

unsafe fn IsWindowAlive(h: isize) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(h: isize) -> i32;
    }
    IsWindow(h) != 0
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
}
