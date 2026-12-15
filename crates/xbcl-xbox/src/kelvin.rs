//! The NV2A's 3D engine ("Kelvin"), as far as it is built.
//!
//! A game drives it by sending *methods*: numbered registers, written through
//! the command buffer, that set state (where the render target is, what colour
//! to clear to, which texture is bound, ...) and trigger work (clear the
//! surface, draw these vertices). The method numbers and the meaning of
//! their bits are from the public nouveau/envytools documentation of the
//! NV20-family 3D class (the Xbox's is class 0x97).
//!
//! What exists so far:
//!
//! - the render target ("surface") state: where it is, its pitch, its format,
//!   its clip rectangle;
//! - clearing it (colour only for now) to the clear colour;
//! - reading a finished picture back out of memory for display;
//! - counting what else the game asks for, so the next piece to build is the
//!   one games use most.
//!
//! Drawing triangles comes next; until then `draw_calls`/`vertices_seen` just
//! tally the requests.

use crate::memory::GuestMemory;
use std::collections::HashMap;
use xbcl_common::Frame;

// Method numbers (byte offsets into the object's method space).
pub const SET_SURFACE_CLIP_HORIZONTAL: u32 = 0x200;
pub const SET_SURFACE_CLIP_VERTICAL: u32 = 0x204;
pub const SET_SURFACE_FORMAT: u32 = 0x208;
pub const SET_SURFACE_PITCH: u32 = 0x20C;
pub const SET_SURFACE_COLOR_OFFSET: u32 = 0x210;
pub const SET_SURFACE_ZETA_OFFSET: u32 = 0x214;
pub const SET_ZSTENCIL_CLEAR_VALUE: u32 = 0x1D8C;
pub const SET_COLOR_CLEAR_VALUE: u32 = 0x1D90;
pub const CLEAR_SURFACE: u32 = 0x1D94;
pub const SET_CLEAR_RECT_HORIZONTAL: u32 = 0x1D98;
pub const SET_CLEAR_RECT_VERTICAL: u32 = 0x1D9C;
pub const SET_BEGIN_END: u32 = 0x17FC;
pub const DRAW_ARRAYS: u32 = 0x1810;
/// Where the next semaphore write goes, and the method that performs it: the chip stores
/// the given value there once all earlier work is finished. Games use this as a
/// fence: they poll the memory until the number they sent shows up.
pub const SET_SEMAPHORE_OFFSET: u32 = 0x1D6C;
pub const BACK_END_WRITE_SEMAPHORE_RELEASE: u32 = 0x1D70;
/// Binds the "context DMA" (a handle naming a window of memory) that semaphores are written into.
pub const SET_CONTEXT_DMA_SEMAPHORE: u32 = 0x1A4;

/// The Xbox's RAM, as the game addresses it, starts here; surface offsets from
/// the chip are physical addresses, so a window address is `RAM_WINDOW + offset`.
pub const RAM_WINDOW: u32 = 0x8000_0000;

/// Pixel layouts of a colour surface (the low four bits of the surface format).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorFormat {
    X1R5G5B5,
    R5G6B5,
    X8R8G8B8,
    A8R8G8B8,
    Unknown(u32),
}

impl ColorFormat {
    fn from_bits(bits: u32) -> Self {
        match bits {
            1 | 2 => ColorFormat::X1R5G5B5,
            3 => ColorFormat::R5G6B5,
            4 | 5 | 6 | 7 => ColorFormat::X8R8G8B8,
            8 => ColorFormat::A8R8G8B8,
            other => ColorFormat::Unknown(other),
        }
    }

    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            ColorFormat::X1R5G5B5 | ColorFormat::R5G6B5 => 2,
            _ => 4,
        }
    }
}

#[derive(Debug, Default)]
pub struct Kelvin {
    clip_horizontal: u32,
    clip_vertical: u32,
    surface_format: u32,
    pub pitch: u32,
    pub color_offset: u32,
    zeta_offset: u32,
    clear_color: u32,
    zstencil_clear: u32,
    clear_rect_h: u32,
    clear_rect_v: u32,
    semaphore_offset: u32,
    /// The handle of the memory window semaphores go to, and where that window starts
    /// (physical address; filled in by the caller just before a release).
    pub semaphore_handle: u32,
    pub semaphore_base: u32,
    /// How many times the game asked to draw, and how many vertices that came to.
    pub draw_calls: u64,
    pub vertices_seen: u64,
    pub clears: u64,
    /// Every semaphore release performed, as (offset, value), oldest first.
    pub semaphore_log: Vec<(u32, u32)>,
    /// Methods we saw but don't act on yet, with how often (to prioritise).
    pub ignored: HashMap<u32, u64>,
}

impl Kelvin {
    pub fn color_format(&self) -> ColorFormat {
        ColorFormat::from_bits(self.surface_format & 0xF)
    }

    /// Width and height of the render target, from its clip rectangle
    /// (x, width packed low/high in each register).
    pub fn size(&self) -> (u32, u32) {
        (self.clip_horizontal >> 16, self.clip_vertical >> 16)
    }

    /// One method call from the command stream.
    pub fn method(&mut self, mem: &mut dyn GuestMemory, method: u32, data: u32) {
        match method {
            SET_SURFACE_CLIP_HORIZONTAL => self.clip_horizontal = data,
            SET_SURFACE_CLIP_VERTICAL => self.clip_vertical = data,
            SET_SURFACE_FORMAT => self.surface_format = data,
            SET_SURFACE_PITCH => self.pitch = data & 0xFFFF,
            SET_SURFACE_COLOR_OFFSET => self.color_offset = data,
            SET_SURFACE_ZETA_OFFSET => self.zeta_offset = data,
            SET_ZSTENCIL_CLEAR_VALUE => self.zstencil_clear = data,
            SET_COLOR_CLEAR_VALUE => self.clear_color = data,
            SET_CLEAR_RECT_HORIZONTAL => self.clear_rect_h = data,
            SET_CLEAR_RECT_VERTICAL => self.clear_rect_v = data,
            CLEAR_SURFACE => self.clear(mem, data),
            SET_CONTEXT_DMA_SEMAPHORE => self.semaphore_handle = data,
            SET_SEMAPHORE_OFFSET => self.semaphore_offset = data,
            BACK_END_WRITE_SEMAPHORE_RELEASE => {
                // Everything queued before this has already run (we execute in order and
                // at once), so the value can be stored straight away.
                mem.write_u32(RAM_WINDOW.wrapping_add(self.semaphore_base).wrapping_add(self.semaphore_offset), data);
                self.semaphore_log.push((self.semaphore_base.wrapping_add(self.semaphore_offset), data));
            }
            DRAW_ARRAYS => {
                // data: start index (low 24 bits), count-1 (high 8 bits)
                self.draw_calls += 1;
                self.vertices_seen += u64::from(data >> 24) + 1;
            }
            _ => *self.ignored.entry(method).or_insert(0) += 1,
        }
        let _ = (self.zeta_offset, self.zstencil_clear, SET_BEGIN_END);
    }

    /// `CLEAR_SURFACE`: fills the clear rectangle of the colour surface when
    /// any colour channel is selected (bits 4-7: R, G, B, A). Depth and
    /// stencil clears (bits 0-1) have nothing to clear until depth testing exists.
    fn clear(&mut self, mem: &mut dyn GuestMemory, what: u32) {
        self.clears += 1;
        if what & 0xF0 == 0 || self.pitch == 0 {
            return;
        }
        let (width, height) = self.size();
        // The clear rectangle is (min | max << 16) per axis, max inclusive.
        let (x0, x1) = (self.clear_rect_h & 0xFFFF, (self.clear_rect_h >> 16).min(width.max(1) - 1));
        let (y0, y1) = (self.clear_rect_v & 0xFFFF, (self.clear_rect_v >> 16).min(height.max(1) - 1));
        let bpp = self.color_format().bytes_per_pixel();
        let pixel = encode_pixel(self.color_format(), self.clear_color);
        let base = RAM_WINDOW.wrapping_add(self.color_offset);
        let mut row = Vec::with_capacity(((x1 + 1).saturating_sub(x0) * bpp) as usize);
        for _ in x0..=x1 {
            row.extend_from_slice(&pixel[..bpp as usize]);
        }
        for y in y0..=y1 {
            let at = base.wrapping_add(y * self.pitch + x0 * bpp);
            mem.write(at, &row);
        }
    }

    /// Reads the picture at physical address `offset` back out of memory as RGBA.
    /// `pitch` is the bytes between rows.
    pub fn read_frame(&self, mem: &dyn GuestMemory, offset: u32, pitch: u32, width: u32, height: u32) -> Option<Frame> {
        if width == 0 || height == 0 || pitch == 0 || width > 4096 || height > 4096 {
            return None;
        }
        let bpp = self.color_format().bytes_per_pixel();
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        let mut row = vec![0u8; (width * bpp) as usize];
        for y in 0..height {
            if !mem.read(RAM_WINDOW.wrapping_add(offset).wrapping_add(y * pitch), &mut row) {
                return None;
            }
            for px in row.chunks_exact(bpp as usize) {
                rgba.extend_from_slice(&decode_pixel(self.color_format(), px));
            }
        }
        Some(Frame { width, height, rgba })
    }
}

/// Packs an ARGB colour (as the clear-colour register holds it) into a surface pixel.
fn encode_pixel(format: ColorFormat, argb: u32) -> [u8; 4] {
    let (a, r, g, b) = ((argb >> 24) & 0xFF, (argb >> 16) & 0xFF, (argb >> 8) & 0xFF, argb & 0xFF);
    match format {
        ColorFormat::R5G6B5 => {
            let v = ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3);
            [v as u8, (v >> 8) as u8, 0, 0]
        }
        ColorFormat::X1R5G5B5 => {
            let v = 0x8000 | ((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3);
            [v as u8, (v >> 8) as u8, 0, 0]
        }
        _ => [b as u8, g as u8, r as u8, a as u8],
    }
}

/// Unpacks one surface pixel to RGBA bytes (alpha forced opaque for formats without it).
fn decode_pixel(format: ColorFormat, px: &[u8]) -> [u8; 4] {
    match format {
        ColorFormat::R5G6B5 => {
            let v = u32::from(px[0]) | (u32::from(px[1]) << 8);
            let (r, g, b) = ((v >> 11) & 0x1F, (v >> 5) & 0x3F, v & 0x1F);
            [((r << 3) | (r >> 2)) as u8, ((g << 2) | (g >> 4)) as u8, ((b << 3) | (b >> 2)) as u8, 255]
        }
        ColorFormat::X1R5G5B5 => {
            let v = u32::from(px[0]) | (u32::from(px[1]) << 8);
            let (r, g, b) = ((v >> 10) & 0x1F, (v >> 5) & 0x1F, v & 0x1F);
            [((r << 3) | (r >> 2)) as u8, ((g << 3) | (g >> 2)) as u8, ((b << 3) | (b >> 2)) as u8, 255]
        }
        ColorFormat::A8R8G8B8 => [px[2], px[1], px[0], px[3]],
        _ => [px[2], px[1], px[0], 255],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FlatMemory;

    fn setup(format_bits: u32) -> (Kelvin, FlatMemory) {
        let mut k = Kelvin::default();
        let mut mem = FlatMemory::new(RAM_WINDOW, 0x10000);
        k.method(&mut mem, SET_SURFACE_CLIP_HORIZONTAL, 4 << 16);
        k.method(&mut mem, SET_SURFACE_CLIP_VERTICAL, 2 << 16);
        k.method(&mut mem, SET_SURFACE_FORMAT, format_bits);
        k.method(&mut mem, SET_SURFACE_PITCH, 32);
        k.method(&mut mem, SET_SURFACE_COLOR_OFFSET, 0x1000);
        (k, mem)
    }

    #[test]
    fn clearing_fills_the_surface_with_the_clear_colour() {
        let (mut k, mut mem) = setup(8); // A8R8G8B8
        k.method(&mut mem, SET_CLEAR_RECT_HORIZONTAL, 3 << 16);
        k.method(&mut mem, SET_CLEAR_RECT_VERTICAL, 1 << 16);
        k.method(&mut mem, SET_COLOR_CLEAR_VALUE, 0xFF11_2233);
        k.method(&mut mem, CLEAR_SURFACE, 0xF0);
        let frame = k.read_frame(&mem, 0x1000, 32, 4, 2).unwrap();
        assert_eq!(&frame.rgba[..4], &[0x11, 0x22, 0x33, 0xFF]);
        assert_eq!(&frame.rgba[frame.rgba.len() - 4..], &[0x11, 0x22, 0x33, 0xFF]);
        assert_eq!(k.clears, 1);
    }

    #[test]
    fn a_depth_only_clear_leaves_the_picture_alone() {
        let (mut k, mut mem) = setup(8);
        k.method(&mut mem, SET_COLOR_CLEAR_VALUE, 0xFFFF_FFFF);
        k.method(&mut mem, CLEAR_SURFACE, 0x03);
        let frame = k.read_frame(&mem, 0x1000, 32, 4, 2).unwrap();
        assert!(frame.rgba.iter().all(|&b| b == 0));
    }

    #[test]
    fn sixteen_bit_formats_round_trip_to_rgba() {
        let (mut k, mut mem) = setup(3); // R5G6B5
        k.method(&mut mem, SET_CLEAR_RECT_HORIZONTAL, 3 << 16);
        k.method(&mut mem, SET_CLEAR_RECT_VERTICAL, 1 << 16);
        k.method(&mut mem, SET_COLOR_CLEAR_VALUE, 0xFFFF_0000); // red
        k.method(&mut mem, CLEAR_SURFACE, 0xF0);
        let frame = k.read_frame(&mem, 0x1000, 32, 4, 2).unwrap();
        assert_eq!(&frame.rgba[..4], &[0xFF, 0, 0, 0xFF]);
    }

    #[test]
    fn a_semaphore_release_writes_its_value_into_memory() {
        let (mut k, mut mem) = setup(8);
        k.method(&mut mem, SET_SEMAPHORE_OFFSET, 0x2000);
        k.method(&mut mem, BACK_END_WRITE_SEMAPHORE_RELEASE, 0xABCD);
        assert_eq!(mem.read_u32(RAM_WINDOW + 0x2000), Some(0xABCD));
    }

    #[test]
    fn draw_requests_are_tallied_and_unknown_methods_counted() {
        let (mut k, mut mem) = setup(8);
        k.method(&mut mem, DRAW_ARRAYS, (5 << 24) | 0); // 6 vertices
        k.method(&mut mem, 0x9999, 1);
        assert_eq!((k.draw_calls, k.vertices_seen), (1, 6));
        assert_eq!(k.ignored[&0x9999], 1);
    }
}
