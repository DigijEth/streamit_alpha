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
use crate::vsh::{Vec4, VertexProcessor};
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
/// Indexed drawing: each word holds two 16-bit vertex numbers (0x1800) or one 32-bit number (0x1808).
pub const ARRAY_ELEMENT16: u32 = 0x1800;
pub const ARRAY_ELEMENT32: u32 = 0x1808;
pub const SET_TRANSFORM_PROGRAM_LOAD: u32 = 0x1E9C;
pub const SET_TRANSFORM_PROGRAM_START: u32 = 0x1EA0;
pub const SET_TRANSFORM_CONSTANT_LOAD: u32 = 0x1EA4;
/// 32 words of program (0xB00..0xB7C) and 32 words of constants (0xB80..0xBFC).
pub const SET_TRANSFORM_PROGRAM: u32 = 0xB00;
pub const SET_TRANSFORM_CONSTANT: u32 = 0xB80;
/// The viewport offset and scale live in two reserved constant slots (59 and 58).
pub const SET_VIEWPORT_OFFSET: u32 = 0xA20;
pub const SET_VIEWPORT_SCALE: u32 = 0xAF0;
pub const SET_VERTEX_DATA_ARRAY_OFFSET: u32 = 0x1720;
pub const SET_VERTEX_DATA_ARRAY_FORMAT: u32 = 0x1760;
pub const SET_CONTEXT_DMA_VERTEX_A: u32 = 0x19C;
/// Hardware fixed-function transform: the 4x4 matrix (row-major, 16 floats) that takes a model-space
/// position straight to window coordinates before the divide by w.
pub const SET_COMPOSITE_MATRIX: u32 = 0x680;
pub const SET_TRANSFORM_EXECUTION_MODE: u32 = 0x1E94;
/// Alpha test (reject pixels by their alpha) and blending (mix with what is already there).
pub const SET_ALPHA_TEST_ENABLE: u32 = 0x300;
pub const SET_BLEND_ENABLE: u32 = 0x304;
pub const SET_ALPHA_FUNC: u32 = 0x33C;
pub const SET_ALPHA_REF: u32 = 0x340;
pub const SET_BLEND_FUNC_SFACTOR: u32 = 0x344;
pub const SET_BLEND_FUNC_DFACTOR: u32 = 0x348;
/// Face culling: which faces to drop (0x404 front, 0x405 back, 0x408 both), which winding is the
/// front (0x900 clockwise, 0x901 counter-clockwise), and the on/off switch.
pub const SET_CULL_FACE: u32 = 0x39C;
pub const SET_FRONT_FACE: u32 = 0x3A0;
pub const SET_CULL_FACE_ENABLE: u32 = 0x3A4;
pub const SET_DEPTH_TEST_ENABLE: u32 = 0x30C;
pub const SET_DEPTH_FUNC: u32 = 0x354;
pub const SET_DEPTH_MASK: u32 = 0x35C;
pub const SET_TEXTURE_OFFSET: u32 = 0x1B00;
pub const SET_TEXTURE_FORMAT: u32 = 0x1B04;
pub const SET_TEXTURE_CONTROL1: u32 = 0x1B10; // (0x1B0C is control 0)
pub const SET_TEXTURE_IMAGE_RECT: u32 = 0x1B1C;
pub const SET_CONTEXT_DMA_VERTEX_B: u32 = 0x1A0;
/// Where the next semaphore write goes, and the method that performs it: the chip stores
/// the given value there once all earlier work is finished. Games use this as a
/// fence: they poll the memory until the number they sent shows up.
pub const SET_SEMAPHORE_OFFSET: u32 = 0x1D6C;
pub const BACK_END_WRITE_SEMAPHORE_RELEASE: u32 = 0x1D70;
/// Binds the "context DMA" (a handle naming a window of memory) that semaphores are written into.
pub const SET_CONTEXT_DMA_SEMAPHORE: u32 = 0x1A4;

/// The video debugger's view switch: what the pixel stage outputs instead of the normal picture.
pub static DEBUG_VIEW: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Experiment switches for the video debugger: bit 0 flips the front-face winding, bit 1 turns culling off.
pub static DEBUG_FLAGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub const DEBUG_TEXTURES: u8 = 1;
pub const DEBUG_VERTEX_COLORS: u8 = 2;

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
    /// The vertex program and its constants, and where the next upload lands.
    pub vp: VertexProcessor,
    program_word: usize,
    constant_word: usize,
    /// Vertex data arrays: where each lives (offset, with bit 31 choosing window B) and its layout.
    array_offset: [u32; 16],
    array_format: [u32; 16],
    alpha_test: bool,
    blend: bool,
    alpha_func: u32,
    alpha_ref: u32,
    blend_src: u32,
    blend_dst: u32,
    cull_enable: bool,
    cull_face: u32,
    front_face: u32,
    depth_test: bool,
    depth_func: u32,
    depth_write: bool,
    zeta_pitch: u32,
    composite: [f32; 16],
    exec_mode: u32,
    /// Per texture stage: offset, format, pitch/control1, image rect.
    tex: [[u32; 4]; 4],
    pub comb: crate::combiner::Combiner,
    texture_dma_base: u32,
    dma_a_handle: u32,
    dma_b_handle: u32,
    pub dma_a_base: u32,
    pub dma_b_base: u32,
    /// The primitive being drawn (0 = none): 5 triangles, 6 strip, 7 fan, 8 quads, ...
    primitive: u32,
    /// Vertices gathered since the last Begin; drawn when the game says End.
    pending: Vec<crate::vsh::Output>,
    /// Triangles actually rasterised, and how many were skipped (off-screen or degenerate).
    pub triangles_drawn: u64,
    /// The render target (offset, pitch, width, height) most recently drawn into.
    pub last_target: (u32, u32, u32, u32),
    /// The last finished picture: a copy of the render target taken when the game ends a frame
    /// (its semaphore fence), so a viewer never sees a frame half drawn.
    pub presented: Option<Frame>,
    drawn_at_snapshot: u64,
    /// Bounding boxes (min x, min y, max x, max y, vertex count) of the last few primitive runs, in window units.
    /// Distinct combiner programs seen (formatted words) with the pixels drawn under each.
    pub combiner_use: std::collections::BTreeMap<String, u64>,
    pub recent_runs: std::collections::VecDeque<(f32, f32, f32, f32, usize, u32, bool, [f32; 4])>,
    /// Texture colour formats sampled, with how many samples each (and how many were unsupported).
    pub formats_sampled: std::cell::RefCell<std::collections::BTreeMap<(u32, bool), u64>>,
    /// Pixels written per colour-surface address, to see where a game really draws.
    pub pixels_by_surface: std::collections::BTreeMap<u32, u64>,
    pub triangles_skipped: u64,
    /// Why triangles were skipped: behind the camera (w <= 0), degenerate, off-screen.
    pub skipped_behind: u64,
    pub skipped_culled: u64,
    pub skipped_degenerate: u64,
    pub skipped_offscreen: u64,
    /// A description of the first draw call, for reports.
    pub first_draw: Option<String>,
    pub first_behind: Option<String>,
    /// The methods that arrived just before the first draw (a rolling window, frozen at it).
    recent_methods: std::collections::VecDeque<(u32, u32)>,
    pub methods_before_first_draw: Vec<(u32, u32)>,
    /// How many times the game asked to draw, and how many vertices that came to.
    pub draw_calls: u64,
    pub vertices_seen: u64,
    pub clears: u64,
    /// How many clears touched depth, and how many touched colour.
    pub z_clears: u64,
    /// The last 40 methods, and a copy taken the first time the game set a semaphore offset past the
    /// end of its 32-byte semaphore area.
    trail: std::collections::VecDeque<(u32, u32)>,
    pub odd_offset_trail: Option<Vec<(u32, u32)>>,
    /// The command header being executed, and the one in force when the odd offset appeared.
    pub cur_header: u32,
    pub odd_header: u32,
    /// Primitive types begun, with counts (5 triangles, 6 strip, 7 fan, 8 quads, 9 quad strip, 10 polygon...).
    pub primitives_seen: std::collections::BTreeMap<u32, u64>,
    pub color_clears: u64,
    /// Every semaphore release performed, as (offset, value), oldest first.
    pub semaphore_log: Vec<(u32, u32)>,
    /// Methods we saw but don't act on yet, with how often (to prioritise).
    pub ignored: HashMap<u32, u64>,
}

impl Kelvin {
    pub fn dma_a_handle(&self) -> u32 {
        self.dma_a_handle
    }

    pub fn dma_b_handle(&self) -> u32 {
        self.dma_b_handle
    }

    fn zeta_is_16_bit(&self) -> bool {
        (self.surface_format >> 4) & 0xF == 1
    }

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
        if self.trail.len() == 40 {
            self.trail.pop_front();
        }
        self.trail.push_back((method, data));
        if method == SET_SEMAPHORE_OFFSET && data >= 0x1000 && self.odd_offset_trail.is_none() {
            self.odd_offset_trail = Some(self.trail.iter().copied().collect());
            self.odd_header = self.cur_header;
        }
        if self.first_draw.is_none() {
            if self.recent_methods.len() == 400 {
                self.recent_methods.pop_front();
            }
            self.recent_methods.push_back((method, data));
        }
        match method {
            SET_SURFACE_CLIP_HORIZONTAL => self.clip_horizontal = data,
            SET_SURFACE_CLIP_VERTICAL => self.clip_vertical = data,
            SET_SURFACE_FORMAT => self.surface_format = data,
            SET_SURFACE_PITCH => {
                self.pitch = data & 0xFFFF;
                self.zeta_pitch = data >> 16;
            }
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
                if self.triangles_drawn != self.drawn_at_snapshot {
                    self.drawn_at_snapshot = self.triangles_drawn;
                    let (off, tp, w, h) = self.last_target;
                    self.presented = self.read_frame_as(mem, ColorFormat::A8R8G8B8, off, tp, w, h);
                }
                self.semaphore_log.push((self.semaphore_base.wrapping_add(self.semaphore_offset), data));
            }
            DRAW_ARRAYS => {
                // data: start index (low 24 bits), count-1 (high 8 bits)
                self.draw_calls += 1;
                self.vertices_seen += u64::from(data >> 24) + 1;
                self.draw(mem, data & 0x00FF_FFFF, (data >> 24) + 1);
            }
            ARRAY_ELEMENT16 => {
                self.vertices_seen += 2;
                self.element(mem, data & 0xFFFF);
                self.element(mem, data >> 16);
            }
            ARRAY_ELEMENT32 => {
                self.vertices_seen += 1;
                self.element(mem, data);
            }
            SET_BEGIN_END => {
                if data != 0 {
                    *self.primitives_seen.entry(data).or_insert(0) += 1;
                }
                // A "begin" (non-zero) starts collecting vertices; the matching "end" (zero)
                // draws them all at once. Games split one big mesh into many draw calls of at
                // most 256 vertices, and a triangle can straddle two of them, so the assembly
                // has to see the whole run.
                if data == 0 {
                    self.flush(mem);
                }
                self.primitive = data;
            }
            SET_TRANSFORM_EXECUTION_MODE => self.exec_mode = data,
            SET_DEPTH_TEST_ENABLE => self.depth_test = data != 0,
            SET_CULL_FACE_ENABLE => self.cull_enable = data != 0,
            SET_CULL_FACE => self.cull_face = data,
            SET_FRONT_FACE => self.front_face = data,
            SET_ALPHA_TEST_ENABLE => self.alpha_test = data != 0,
            SET_BLEND_ENABLE => self.blend = data != 0,
            SET_ALPHA_FUNC => self.alpha_func = data,
            SET_ALPHA_REF => self.alpha_ref = data,
            SET_BLEND_FUNC_SFACTOR => self.blend_src = data,
            SET_BLEND_FUNC_DFACTOR => self.blend_dst = data,
            SET_DEPTH_FUNC => self.depth_func = data,
            SET_DEPTH_MASK => self.depth_write = data != 0,
            m if (0x1B00..0x1C00).contains(&m) => {
                // Four texture stages, 0x40 apart: offset +0, format +4, control1 +0x10, rect +0x1C.
                let (stage, reg) = (((m - 0x1B00) / 0x40) as usize, (m - 0x1B00) % 0x40);
                match reg {
                    0x00 => self.tex[stage][0] = data,
                    0x04 => self.tex[stage][1] = data,
                    0x10 => self.tex[stage][2] = data,
                    0x1C => self.tex[stage][3] = data,
                    _ => *self.ignored.entry(method).or_insert(0) += 1,
                }
            }
            // The combiner programs: per-stage words, eight stages each (see `combiner`).
            m if (0x260..0x280).contains(&m) => self.comb.alpha_icw[((m - 0x260) / 4) as usize] = data,
            m if (0xA60..0xA80).contains(&m) => self.comb.factor0[((m - 0xA60) / 4) as usize] = data,
            m if (0xA80..0xAA0).contains(&m) => self.comb.factor1[((m - 0xA80) / 4) as usize] = data,
            m if (0xAA0..0xAC0).contains(&m) => self.comb.alpha_ocw[((m - 0xAA0) / 4) as usize] = data,
            m if (0xAC0..0xAE0).contains(&m) => self.comb.color_icw[((m - 0xAC0) / 4) as usize] = data,
            m if (0x1E40..0x1E60).contains(&m) => self.comb.color_ocw[((m - 0x1E40) / 4) as usize] = data,
            0x288 => self.comb.final_cw0 = data,
            0x28C => self.comb.final_cw1 = data,
            0x1E60 => self.comb.stages = (data & 0xF) as usize,
            m if (SET_COMPOSITE_MATRIX..SET_COMPOSITE_MATRIX + 64).contains(&m) => self.composite[((m - SET_COMPOSITE_MATRIX) / 4) as usize] = f32::from_bits(data),
            SET_CONTEXT_DMA_VERTEX_A => self.dma_a_handle = data,
            SET_CONTEXT_DMA_VERTEX_B => self.dma_b_handle = data,
            SET_TRANSFORM_PROGRAM_LOAD => self.program_word = data as usize * 4,
            SET_TRANSFORM_PROGRAM_START => self.vp.start = data as usize,
            SET_TRANSFORM_CONSTANT_LOAD => self.constant_word = data as usize * 4,
            m if (SET_TRANSFORM_PROGRAM..SET_TRANSFORM_PROGRAM + 0x80).contains(&m) => {
                // Every write appends the next word of the program, whichever of the 32
                // addresses it came in on.
                if let Some(slot) = self.vp.program.get_mut(self.program_word / 4) {
                    slot[self.program_word % 4] = data;
                }
                self.program_word += 1;
            }
            m if (SET_TRANSFORM_CONSTANT..SET_TRANSFORM_CONSTANT + 0x80).contains(&m) => {
                if let Some(slot) = self.vp.constants.get_mut(self.constant_word / 4) {
                    slot[self.constant_word % 4] = f32::from_bits(data);
                }
                self.constant_word += 1;
            }
            m if (SET_VIEWPORT_OFFSET..SET_VIEWPORT_OFFSET + 16).contains(&m) => self.vp.constants[59][((m - SET_VIEWPORT_OFFSET) / 4) as usize] = f32::from_bits(data),
            m if (SET_VIEWPORT_SCALE..SET_VIEWPORT_SCALE + 16).contains(&m) => self.vp.constants[58][((m - SET_VIEWPORT_SCALE) / 4) as usize] = f32::from_bits(data),
            m if (SET_VERTEX_DATA_ARRAY_OFFSET..SET_VERTEX_DATA_ARRAY_OFFSET + 64).contains(&m) => self.array_offset[((m - SET_VERTEX_DATA_ARRAY_OFFSET) / 4) as usize] = data,
            m if (SET_VERTEX_DATA_ARRAY_FORMAT..SET_VERTEX_DATA_ARRAY_FORMAT + 64).contains(&m) => self.array_format[((m - SET_VERTEX_DATA_ARRAY_FORMAT) / 4) as usize] = data,
            _ => *self.ignored.entry(method).or_insert(0) += 1,
        }
        let _ = (self.zeta_offset, self.zstencil_clear);
    }

    /// Reads attribute `a` of vertex `index` from the vertex arrays.
    fn fetch(&self, mem: &dyn GuestMemory, a: usize, index: u32) -> Vec4 {
        let (offset, format) = (self.array_offset[a], self.array_format[a]);
        let (kind, size, stride) = (format & 0xF, ((format >> 4) & 0xF) as usize, format >> 8);
        let default = [0.0, 0.0, 0.0, 1.0];
        if size == 0 {
            return default;
        }
        let base = if offset & 0x8000_0000 != 0 { self.dma_b_base } else { self.dma_a_base };
        let at = RAM_WINDOW.wrapping_add(base).wrapping_add(offset & 0x0FFF_FFFF).wrapping_add(index.wrapping_mul(stride));
        let mut out = default;
        match kind {
            2 => {
                for c in 0..size.min(4) {
                    out[c] = mem.read_u32(at + 4 * c as u32).map_or(0.0, f32::from_bits);
                }
            }
            0 | 3 => {
                // Four bytes, normalised. Kind 0 is Direct3D colour order (B, G, R, A in memory).
                let mut b = [0u8; 4];
                mem.read(at, &mut b);
                let [x, y, z, w] = b.map(|v| f32::from(v) / 255.0);
                out = if kind == 0 { [z, y, x, w] } else { [x, y, z, w] };
            }
            1 | 4 => {
                for c in 0..size.min(4) {
                    let v = mem.read_u16(at + 2 * c as u32).map_or(0, |v| v as i16);
                    out[c] = if kind == 1 { f32::from(v) / 32767.0 } else { f32::from(v) };
                }
            }
            _ => {}
        }
        out
    }

    /// Moves a vertex program's output so the middle of the picture lands in the middle of the
    /// viewport. The programs end with `ndc * scale + offset`, and the offset the dashboard sends
    /// is only the half-pixel nudge (0.53), so on its own everything lands around the top-left
    /// corner; the chip adds the viewport centre, which for a full-surface viewport is the scale
    /// itself (found by experiment: with this the dashboard fills the screen correctly).
    /// Debug flag bit 3 turns it off.
    fn apply_viewport_origin(&self, out: &mut crate::vsh::Output) {
        if DEBUG_FLAGS.load(std::sync::atomic::Ordering::Relaxed) & 8 == 0 {
            out.o[0][0] += self.vp.constants[58][0].abs();
            out.o[0][1] += self.vp.constants[58][1].abs();
        }
    }

    /// Whether vertices go through the chip's built-in fixed-function transform (the
    /// low two bits of the execution mode are 0) rather than a program the game uploaded.
    fn fixed_function(&self) -> bool {
        self.exec_mode & 3 != 1 && self.exec_mode & 3 != 2 && self.vp.program.iter().all(|w| w.iter().all(|&x| x == 0))
    }

    /// The fixed-function path for one vertex: transform the position by the composite
    /// matrix, pass the colour (white if the game gave none) and texture coordinates
    /// through. Lighting is not modelled yet, so lit surfaces come out at full brightness.
    fn fixed_function_vertex(&self, inputs: &[Vec4; 16]) -> crate::vsh::Output {
        let p = inputs[0];
        let m = &self.composite;
        let row = |r: usize| m[r * 4] * p[0] + m[r * 4 + 1] * p[1] + m[r * 4 + 2] * p[2] + m[r * 4 + 3] * p[3];
        let mut out = crate::vsh::Output::default();
        // Window coordinates: divide by w here (a vertex program does its own viewport maths),
        // keeping the sign of w so a vertex behind the camera is still recognisable.
        let (x, y, z, w) = (row(0), row(1), row(2), row(3));
        out.o[0] = if w > 0.0 { [x / w, y / w, z / w, w] } else { [x, y, z, w] };
        out.o[3] = if self.array_format[3] & 0xF0 != 0 { inputs[3] } else { [1.0, 1.0, 1.0, 1.0] };
        out.o[9] = inputs[9];
        out
    }

    /// Reads texel (u, v) of the bound texture as RGBA floats, or `None` when no texture
    /// is set up or its format isn't supported yet.
    fn sample(&self, mem: &dyn GuestMemory, stage: usize, u: f32, v: f32) -> Option<[f32; 4]> {
        let [texture_offset, format, texture_control1, texture_rect] = self.tex[stage];
        if !matches!((format >> 8) & 0xFF, 0x00 | 0x02..=0x07 | 0x0B | 0x19 | 0x10 | 0x11 | 0x12 | 0x1E | 0x0C | 0x0E | 0x0F) { let mut m = self.formats_sampled.borrow_mut(); let n = m.len() as u32; if n < 12 { m.entry((0x1000_0000 | stage as u32, true)).or_insert(u64::from(format)); } }
        let supported_probe = matches!((format >> 8) & 0xFF, 0x00 | 0x02..=0x07 | 0x0B | 0x19 | 0x10 | 0x11 | 0x12 | 0x1E | 0x0C | 0x0E | 0x0F);
        *self.formats_sampled.borrow_mut().entry(((format >> 8) & 0xFF, supported_probe)).or_insert(0) += 1;
        let colour = (format >> 8) & 0xFF;
        let (log_u, log_v) = ((format >> 20) & 0xF, (format >> 24) & 0xF);
        let (width, height, swizzled) = match colour {
            0x00 | 0x02..=0x07 | 0x0B | 0x19 => (1u32 << log_u, 1u32 << log_v, true),
            0x10 | 0x11 | 0x12 | 0x1E => (texture_rect >> 16, texture_rect & 0xFFFF, false),
            // Block-compressed: 4x4 texel blocks, laid out row by row (not swizzled).
            0x0C | 0x0E | 0x0F => {
                let (w, h) = (1u32 << log_u, 1u32 << log_v);
                let (x, y) = (((u * w as f32).floor() as i64).rem_euclid(i64::from(w)) as u32, ((v * h as f32).floor() as i64).rem_euclid(i64::from(h)) as u32);
                let block_bytes = if colour == 0x0C { 8 } else { 16 };
                let at = RAM_WINDOW.wrapping_add(self.texture_dma_base).wrapping_add(texture_offset).wrapping_add(((y / 4) * (w / 4).max(1) + x / 4) * block_bytes);
                let mut block = [0u8; 16];
                mem.read(at, &mut block[..block_bytes as usize]);
                return Some(decode_block_texel(colour, &block, x % 4, y % 4));
            }
            _ => return None,
        };
        if width == 0 || height == 0 || texture_offset == 0 {
            return None;
        }
        let x = ((u * width as f32).floor() as i64).rem_euclid(i64::from(width)) as u32;
        let y = ((v * height as f32).floor() as i64).rem_euclid(i64::from(height)) as u32;
        let bpp = match colour {
            0x00 | 0x19 => 1,
            0x06 | 0x07 | 0x12 | 0x1E => 4,
            _ => 2,
        };
        let index = if swizzled { morton(x, y, width, height) } else { y * (texture_control1 >> 16).max(width * bpp) / bpp + x };
        let at = RAM_WINDOW.wrapping_add(self.texture_dma_base).wrapping_add(texture_offset).wrapping_add(index * bpp);
        let mut raw = [0u8; 4];
        mem.read(at, &mut raw[..bpp as usize]);
        let rgba = match colour {
            0x06 | 0x12 => [raw[2], raw[1], raw[0], raw[3]],
            0x07 | 0x1E => [raw[2], raw[1], raw[0], 255],
            0x05 | 0x11 => decode_pixel(ColorFormat::R5G6B5, &raw),
            0x03 => decode_pixel(ColorFormat::X1R5G5B5, &raw),
            0x00 | 0x19 => [raw[0], raw[0], raw[0], 255],
            _ => return None,
        };
        Some(rgba.map(|c| f32::from(c) / 255.0))
    }

    /// One indexed vertex: fetch it, run it through the transform, add it to the pending run.
    fn element(&mut self, mem: &mut dyn GuestMemory, index: u32) {
        if self.primitive == 0 {
            return;
        }
        let mut inputs = [[0.0f32; 4]; 16];
        for (a, slot) in inputs.iter_mut().enumerate() {
            *slot = self.fetch(mem, a, index);
        }
        let out = if self.fixed_function() {
            self.fixed_function_vertex(&inputs)
        } else {
            let mut o = self.vp.run(&inputs);
            self.apply_viewport_origin(&mut o);
            o
        };
        self.pending.push(out);
    }

    /// Draws `count` vertices starting at `start` as the current primitive type.
    fn draw(&mut self, mem: &mut dyn GuestMemory, start: u32, count: u32) {
        if self.primitive == 0 {
            return;
        }
        let outputs: Vec<crate::vsh::Output> = (0..count)
            .map(|i| {
                let mut inputs = [[0.0f32; 4]; 16];
                for (a, slot) in inputs.iter_mut().enumerate() {
                    *slot = self.fetch(mem, a, start + i);
                }
                if self.fixed_function() {
                    self.fixed_function_vertex(&inputs)
                } else {
                    let mut o = self.vp.run(&inputs);
                    self.apply_viewport_origin(&mut o);
                    o
                }
            })
            .collect();
        if self.first_draw.is_none() {
            self.methods_before_first_draw = self.recent_methods.iter().copied().collect();
        }
        if self.first_draw.is_none() {
            let arrays: Vec<String> = (0..16).filter(|&a| self.array_format[a] & 0xF0 != 0).map(|a| format!("v{a}: offset {:#x} format {:#x}", self.array_offset[a], self.array_format[a])).collect();
            let program: Vec<String> = self.vp.program.iter().take(self.vp.program.iter().position(|w| w[3] & 1 != 0).map_or(8, |p| p + 1)).map(|w| crate::vsh::describe(w)).collect();
            let v0 = self.fetch(mem, 0, start);
            let extra0 = format!(" dma A handle {:#x} base {:#x}, B handle {:#x} base {:#x}, v0[0]={:?}", self.dma_a_handle, self.dma_a_base, self.dma_b_handle, self.dma_b_base, v0);
            let v3 = (0..4).map(|i| self.fetch(mem, 3, start + i)).collect::<Vec<_>>();
            let extra0 = format!("{extra0}, v3[0..4]={v3:?}");
            let extra = format!(" c100..114={:?}; blend {} src {:#x} dst {:#x} alpha_test {} clear {:#x}; combiners {:x?}; c96..99={:?} viewport c58={:?} c59={:?} surface format {:#x} color_offset {:#x} pitch {} size {:?}", &self.vp.constants[100..114], self.blend, self.blend_src, self.blend_dst, self.alpha_test, self.clear_color, self.comb, &self.vp.constants[96..100], self.vp.constants[58], self.vp.constants[59], self.surface_format, self.color_offset, self.pitch, self.size());
            self.first_draw = Some(format!("primitive {}, {} vertices from {}; arrays: [{}]; program start {}: [{}]; first vertex out: pos {:?} colour {:?}", self.primitive, count, start, arrays.join("; "), self.vp.start, program.join(" | "), outputs.first().map(|o| o.o[0]), outputs.first().map(|o| o.o[3])) + &extra + &extra0);
        }
        self.pending.extend(outputs);
    }

    /// Assembles and draws the collected vertices as the current primitive type.
    fn flush(&mut self, mem: &mut dyn GuestMemory) {
        let outputs = std::mem::take(&mut self.pending);
        if !outputs.is_empty() {
            let xs = outputs.iter().map(|o| o.o[0][0]);
            let ys = outputs.iter().map(|o| o.o[0][1]);
            let b = (xs.clone().fold(f32::MAX, f32::min), ys.clone().fold(f32::MAX, f32::min), xs.fold(f32::MIN, f32::max), ys.fold(f32::MIN, f32::max), outputs.len(), self.primitive, self.blend, outputs[0].o[3]);
            if self.recent_runs.len() == 40 {
                self.recent_runs.pop_front();
            }
            self.recent_runs.push_back(b);
        }
        let triangles: Vec<[usize; 3]> = match self.primitive {
            5 => (0..outputs.len() / 3).map(|t| [3 * t, 3 * t + 1, 3 * t + 2]).collect(),
            6 => (0..outputs.len().saturating_sub(2)).map(|t| if t % 2 == 0 { [t, t + 1, t + 2] } else { [t + 1, t, t + 2] }).collect(),
            7 => (1..outputs.len().saturating_sub(1)).map(|t| [0, t, t + 1]).collect(),
            8 => (0..outputs.len() / 4).flat_map(|q| [[4 * q, 4 * q + 1, 4 * q + 2], [4 * q, 4 * q + 2, 4 * q + 3]]).collect(),
            9 => (0..outputs.len().saturating_sub(3) / 2 + usize::from(outputs.len() >= 4)).flat_map(|q| [[2 * q, 2 * q + 1, 2 * q + 3], [2 * q, 2 * q + 3, 2 * q + 2]]).filter(|t| t.iter().all(|&i| i < outputs.len())).collect(),
            _ => Vec::new(), // points and lines come later
        };
        for t in triangles {
            self.triangle(mem, [outputs[t[0]], outputs[t[1]], outputs[t[2]]]);
        }
    }

    /// Fills one triangle with its interpolated diffuse colour.
    ///
    /// The vertex program already applied the viewport (Direct3D's programs do it with
    /// the reserved constants), so after dividing by w the position is in pixels.
    fn triangle(&mut self, mem: &mut dyn GuestMemory, v: [crate::vsh::Output; 3]) {
        if self.pitch == 0 || v.iter().any(|o| o.o[0][3] <= 0.0) {
            self.triangles_skipped += 1;
            self.skipped_behind += 1;
            if self.first_behind.is_none() {
                self.first_behind = Some(format!("pitch {} verts {:?} exec_mode {:#x} program[0..3]=[{}]", self.pitch, v.map(|o| o.o[0]), self.exec_mode, self.vp.program.iter().take(3).map(crate::vsh::describe).collect::<Vec<_>>().join(" | ")));
            }
            return;
        }
        let zs: [f32; 3] = std::array::from_fn(|i| v[i].o[0][2]);
        let p: [(f32, f32); 3] = std::array::from_fn(|i| (v[i].o[0][0], v[i].o[0][1]));
        let area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[2].0 - p[0].0) * (p[1].1 - p[0].1);
        let (width, height) = self.size();
        // Face culling. On screen (y points down) a positive area is a clockwise triangle.
        let flags = DEBUG_FLAGS.load(std::sync::atomic::Ordering::Relaxed);
        if self.cull_enable && flags & 2 == 0 && area != 0.0 {
            let clockwise = area > 0.0;
            let front = if (self.front_face == 0x901) != (flags & 1 != 0) { !clockwise } else { clockwise };
            let culled = match self.cull_face {
                0x404 => front,
                0x408 => true,
                _ => !front,
            };
            if culled {
                self.triangles_skipped += 1;
                self.skipped_culled += 1;
                return;
            }
        }
        if area == 0.0 || !area.is_finite() || width == 0 || height == 0 {
            self.triangles_skipped += 1;
            self.skipped_degenerate += 1;
            return;
        }
        let min_x = p.iter().map(|q| q.0).fold(f32::MAX, f32::min).floor().max(0.0) as i64;
        let max_x = p.iter().map(|q| q.0).fold(f32::MIN, f32::max).ceil().min(width as f32 - 1.0) as i64;
        let min_y = p.iter().map(|q| q.1).fold(f32::MAX, f32::min).floor().max(0.0) as i64;
        let max_y = p.iter().map(|q| q.1).fold(f32::MIN, f32::max).ceil().min(height as f32 - 1.0) as i64;
        if min_x > max_x || min_y > max_y {
            self.triangles_skipped += 1;
            self.skipped_offscreen += 1;
            return;
        }
        self.triangles_drawn += 1;
        // Remember the biggest surface drawn into: the main back buffer, not the small offscreen
        // surfaces a game renders textures into.
        if u64::from(width) * u64::from(height) >= u64::from(self.last_target.2) * u64::from(self.last_target.3) {
            self.last_target = (self.color_offset, self.pitch, width, height);
        }
        let drawn_before = self.triangles_drawn;
        let _ = drawn_before;
        *self.pixels_by_surface.entry(self.color_offset).or_insert(0) += ((max_x - min_x + 1) * (max_y - min_y + 1)) as u64;
        let format = self.color_format();
        let bpp = format.bytes_per_pixel();
        let base = RAM_WINDOW.wrapping_add(self.color_offset);
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((p[1].0 - px) * (p[2].1 - py) - (p[2].0 - px) * (p[1].1 - py)) / area;
                let w1 = ((p[2].0 - px) * (p[0].1 - py) - (p[0].0 - px) * (p[2].1 - py)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                // Depth: the vertex programs put z/w in window units (0 near .. 2^24-1 far for a
                // 24-bit buffer; 2^16-1 for 16-bit).
                let z = (w0 * zs[0] + w1 * zs[1] + w2 * zs[2]).clamp(0.0, 16_777_215.0);
                if self.depth_test && self.zeta_pitch != 0 && DEBUG_FLAGS.load(std::sync::atomic::Ordering::Relaxed) & 4 == 0 {
                    let (bytes, zmax) = if self.zeta_is_16_bit() { (2u32, 65_535.0f32) } else { (4, 16_777_215.0) };
                    let zv = if bytes == 2 { (z / 256.0).min(zmax) } else { z } as u32;
                    let at = RAM_WINDOW.wrapping_add(self.zeta_offset).wrapping_add(y as u32 * self.zeta_pitch + x as u32 * bytes);
                    let stored = if bytes == 2 { mem.read_u16(at).map(u32::from) } else { mem.read_u32(at).map(|v| v >> 8) };
                    let Some(old) = stored else { continue };
                    let pass = match self.depth_func {
                        0x200 => false,
                        0x201 => zv < old,
                        0x202 => zv == old,
                        0x203 => zv <= old,
                        0x204 => zv > old,
                        0x205 => zv != old,
                        0x206 => zv >= old,
                        _ => true,
                    };
                    if !pass {
                        continue;
                    }
                    if self.depth_write {
                        if bytes == 2 {
                            mem.write(at, &(zv as u16).to_le_bytes());
                        } else {
                            let low = mem.read_u32(at).map_or(0, |v| v & 0xFF);
                            mem.write_u32(at, (zv << 8) | low);
                        }
                    }
                }
                let lerp = |reg: usize| -> [f32; 4] { std::array::from_fn(|c| w0 * v[0].o[reg][c] + w1 * v[1].o[reg][c] + w2 * v[2].o[reg][c]) };
                let mut rgba = lerp(3);
                if self.comb.is_programmed() {
                {
                    *self.combiner_use.entry(format!("{:x?}", (self.comb.stages, &self.comb.color_icw[..self.comb.stages.max(1)], &self.comb.color_ocw[..self.comb.stages.max(1)], &self.comb.alpha_icw[..self.comb.stages.max(1)], &self.comb.alpha_ocw[..self.comb.stages.max(1)], self.comb.final_cw0, self.comb.final_cw1))).or_insert(0) += 1;
                }
                    // The register combiners mix the vertex colours and every bound texture.
                    let tex: [[f32; 4]; 4] = std::array::from_fn(|i| {
                        let uv = lerp(9 + i);
                        self.sample(&*mem, i, uv[0], uv[1]).unwrap_or([1.0, 1.0, 1.0, 1.0])
                    });
                    rgba = self.comb.run(&crate::combiner::Inputs { diffuse: lerp(3), specular: lerp(4), fog: [0.0; 4], tex });
                    match DEBUG_VIEW.load(std::sync::atomic::Ordering::Relaxed) {
                        DEBUG_TEXTURES => rgba = [tex[0][0], tex[0][1], tex[0][2], 1.0],
                        DEBUG_VERTEX_COLORS => rgba = lerp(3),
                        _ => {}
                    }
                } else if let Some(t) = self.sample(&*mem, 0, lerp(9)[0], lerp(9)[1]) {
                    for c in 0..4 {
                        rgba[c] *= t[c];
                    }
                }
                if self.alpha_test {
                    let a = to8_alpha(rgba[3]);
                    let r = self.alpha_ref & 0xFF;
                    let pass = match self.alpha_func {
                        0x200 => false,
                        0x201 => a < r,
                        0x202 => a == r,
                        0x203 => a <= r,
                        0x204 => a > r,
                        0x205 => a != r,
                        0x206 => a >= r,
                        _ => true,
                    };
                    if !pass {
                        continue;
                    }
                }
                let to8 = |f: f32| (f.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                let argb = (to8(rgba[3]) << 24) | (to8(rgba[0]) << 16) | (to8(rgba[1]) << 8) | to8(rgba[2]);
                let at = base.wrapping_add(y as u32 * self.pitch + x as u32 * bpp);
                let argb = if self.blend {
                    let mut old = [0u8; 4];
                    mem.read(at, &mut old[..bpp as usize]);
                    let dst = decode_pixel(format, &old).map(|c| f32::from(c) / 255.0);
                    let factor = |f: u32, src: [f32; 4], dst: [f32; 4]| -> [f32; 4] {
                        match f {
                            0 => [0.0; 4],
                            0x300 => [src[0], src[1], src[2], src[3]],
                            0x301 => src.map(|c| 1.0 - c),
                            0x302 => [src[3]; 4],
                            0x303 => [1.0 - src[3]; 4],
                            0x304 => [dst[3]; 4],
                            0x305 => [1.0 - dst[3]; 4],
                            0x306 => dst,
                            0x307 => dst.map(|c| 1.0 - c),
                            _ => [1.0; 4],
                        }
                    };
                    let (s, d) = (factor(self.blend_src, rgba, dst), factor(self.blend_dst, rgba, dst));
                    let mix: Vec<f32> = (0..4).map(|c| rgba[c] * s[c] + dst[c] * d[c]).collect();
                    (to8(mix[3]) << 24) | (to8(mix[0]) << 16) | (to8(mix[1]) << 8) | to8(mix[2])
                } else {
                    argb
                };
                let pixel = encode_pixel(format, argb);
                mem.write(at, &pixel[..bpp as usize]);
            }
        }
    }

    /// `CLEAR_SURFACE`: fills the clear rectangle of the colour surface when
    /// any colour channel is selected (bits 4-7: R, G, B, A). Depth and
    /// stencil clears (bits 0-1) have nothing to clear until depth testing exists.
    fn clear(&mut self, mem: &mut dyn GuestMemory, what: u32) {
        self.clears += 1;
        if what & 3 != 0 {
            self.z_clears += 1;
        }
        if what & 0xF0 != 0 {
            self.color_clears += 1;
        }
        // Depth (bit 0) and stencil (bit 1): fill the zeta surface with the clear value.
        if what & 3 != 0 && self.zeta_pitch != 0 {
            let (width, height) = self.size();
            let (x0, x1) = (self.clear_rect_h & 0xFFFF, (self.clear_rect_h >> 16).min(width.max(1) - 1));
            let (y0, y1) = (self.clear_rect_v & 0xFFFF, (self.clear_rect_v >> 16).min(height.max(1) - 1));
            let (bytes, value) = if self.zeta_is_16_bit() { (2, self.zstencil_clear >> 16) } else { (4, self.zstencil_clear) };
            let pixel = value.to_le_bytes();
            let mut row = Vec::new();
            for _ in x0..=x1 {
                row.extend_from_slice(&pixel[..bytes]);
            }
            for y in y0..=y1 {
                mem.write(RAM_WINDOW.wrapping_add(self.zeta_offset).wrapping_add(y * self.zeta_pitch + x0 * bytes as u32), &row);
            }
        }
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
        self.read_frame_as(mem, self.color_format(), offset, pitch, width, height)
    }

    /// [`Kelvin::read_frame`] with an explicit pixel format.
    pub fn read_frame_as(&self, mem: &dyn GuestMemory, format: ColorFormat, offset: u32, pitch: u32, width: u32, height: u32) -> Option<Frame> {
        if width == 0 || height == 0 || pitch == 0 || width > 4096 || height > 4096 {
            return None;
        }
        let bpp = format.bytes_per_pixel();
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        let mut row = vec![0u8; (width * bpp) as usize];
        for y in 0..height {
            if !mem.read(RAM_WINDOW.wrapping_add(offset).wrapping_add(y * pitch), &mut row) {
                return None;
            }
            for px in row.chunks_exact(bpp as usize) {
                rgba.extend_from_slice(&decode_pixel(format, px));
            }
        }
        Some(Frame { width, height, rgba })
    }
}

/// One texel of a DXT1 (0x0C), DXT3 (0x0E) or DXT5 (0x0F) block, as RGBA floats.
fn decode_block_texel(kind: u32, block: &[u8; 16], x: u32, y: u32) -> [f32; 4] {
    let (colour_at, alpha) = if kind == 0x0C { (0, None) } else { (8, Some(&block[..8])) };
    let c0 = u16::from_le_bytes([block[colour_at], block[colour_at + 1]]);
    let c1 = u16::from_le_bytes([block[colour_at + 2], block[colour_at + 3]]);
    let expand = |c: u16| {
        let (r, g, b) = (u32::from((c >> 11) & 31), u32::from((c >> 5) & 63), u32::from(c & 31));
        [((r << 3) | (r >> 2)) as f32, ((g << 2) | (g >> 4)) as f32, ((b << 3) | (b >> 2)) as f32]
    };
    let (p0, p1) = (expand(c0), expand(c1));
    let bits = u32::from_le_bytes([block[colour_at + 4], block[colour_at + 5], block[colour_at + 6], block[colour_at + 7]]);
    let code = (bits >> (2 * (y * 4 + x))) & 3;
    let mix = |a: f32, b: f32, wa: f32, wb: f32| (a * wa + b * wb) / (wa + wb);
    let mut a_out = 255.0;
    let rgb: [f32; 3] = match (code, c0 > c1 || kind != 0x0C) {
        (0, _) => p0,
        (1, _) => p1,
        (2, true) => std::array::from_fn(|i| mix(p0[i], p1[i], 2.0, 1.0)),
        (3, true) => std::array::from_fn(|i| mix(p0[i], p1[i], 1.0, 2.0)),
        (2, false) => std::array::from_fn(|i| mix(p0[i], p1[i], 1.0, 1.0)),
        _ => {
            a_out = 0.0; // DXT1 with 1-bit alpha: this code is transparent black
            [0.0; 3]
        }
    };
    if let Some(a) = alpha {
        if kind == 0x0E {
            let nibble = (u64::from_le_bytes(a.try_into().unwrap()) >> (4 * (y * 4 + x))) & 0xF;
            a_out = (nibble * 17) as f32;
        } else {
            let (a0, a1) = (f32::from(a[0]), f32::from(a[1]));
            let idx = (u64::from_le_bytes([a[2], a[3], a[4], a[5], a[6], a[7], 0, 0]) >> (3 * (y * 4 + x))) & 7;
            a_out = match idx {
                0 => a0,
                1 => a1,
                i if a0 > a1 => ((8 - i) as f32 * a0 + (i - 1) as f32 * a1) / 7.0,
                6 => 0.0,
                7 => 255.0,
                i => ((6 - i) as f32 * a0 + (i - 1) as f32 * a1) / 5.0,
            };
        }
    }
    [rgb[0] / 255.0, rgb[1] / 255.0, rgb[2] / 255.0, a_out / 255.0]
}

/// Position of texel (x, y) in a swizzled texture: the bits of x and y are interleaved
/// (x in the even bits, y in the odd bits) for as many bits as the *smaller* side has,
/// and the remaining bits of the longer side are appended on top.
fn morton(x: u32, y: u32, width: u32, height: u32) -> u32 {
    let bits = width.trailing_zeros().min(height.trailing_zeros());
    let mut index = 0;
    for b in 0..bits {
        index |= ((x >> b) & 1) << (2 * b);
        index |= ((y >> b) & 1) << (2 * b + 1);
    }
    index | if width > height { (x >> bits) << (2 * bits) } else { (y >> bits) << (2 * bits) }
}

fn to8_alpha(a: f32) -> u32 {
    (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u32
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
    fn swizzled_texels_interleave_x_and_y_bits() {
        assert_eq!(morton(0, 0, 4, 4), 0);
        assert_eq!(morton(1, 0, 4, 4), 1);
        assert_eq!(morton(0, 1, 4, 4), 2);
        assert_eq!(morton(3, 3, 4, 4), 15);
        assert_eq!(morton(2, 0, 4, 4), 4);
        // a wide texture: the extra high bits of x go on top
        assert_eq!(morton(4, 0, 8, 2), 8);
    }

    #[test]
    fn dxt1_blocks_decode_their_corner_colours_and_blends() {
        // c0 = pure red (565: 0xF800), c1 = pure blue (0x001F); indices 0,1,2,3 across the first row.
        let mut block = [0u8; 16];
        block[0..2].copy_from_slice(&0xF800u16.to_le_bytes());
        block[2..4].copy_from_slice(&0x001Fu16.to_le_bytes());
        block[4] = 0b11_10_01_00;
        let t = |x| decode_block_texel(0x0C, &block, x, 0);
        assert_eq!(t(0), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(t(1), [0.0, 0.0, 1.0, 1.0]);
        assert!((t(2)[0] - 2.0 / 3.0).abs() < 0.01 && (t(2)[2] - 1.0 / 3.0).abs() < 0.01);
        assert!((t(3)[0] - 1.0 / 3.0).abs() < 0.01);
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
