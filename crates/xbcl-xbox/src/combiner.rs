//! The NV2A's register combiners: the fixed pixel-colour stage that mixes the interpolated vertex
//! colours, the texture samples and a few constants into the final pixel colour.
//!
//! Up to eight "general" stages run in order, then one "final" stage. Each general stage reads four
//! inputs (A, B, C, D) per channel set (RGB and alpha), computes `A*B` and `C*D` (as products or dot
//! products) and optionally their sum, scales the results and writes them to registers that later
//! stages can read. The final stage computes `A*B + (1-A)*C + D` for colour and takes alpha from G.
//!
//! Layout of the control words (one 32-bit word per stage and kind) is from the public
//! documentation of the NV20-family combiner hardware. Where my reading of a field is a guess it
//! is marked "(assumed)".

pub type Rgba = [f32; 4];

pub const MAX_STAGES: usize = 8;

/// Everything the game programmed.
#[derive(Debug, Clone, Copy, Default)]
pub struct Combiner {
    pub color_icw: [u32; MAX_STAGES],
    pub alpha_icw: [u32; MAX_STAGES],
    pub color_ocw: [u32; MAX_STAGES],
    pub alpha_ocw: [u32; MAX_STAGES],
    pub factor0: [u32; MAX_STAGES],
    pub factor1: [u32; MAX_STAGES],
    pub final_cw0: u32,
    pub final_cw1: u32,
    /// Number of general stages in use (low nibble of the control register).
    pub stages: usize,
}

/// What the pixel starts with.
pub struct Inputs {
    pub diffuse: Rgba,
    pub specular: Rgba,
    pub fog: Rgba,
    pub tex: [Rgba; 4],
}

fn unpack(c: u32) -> Rgba {
    [(c >> 16 & 0xFF) as f32 / 255.0, (c >> 8 & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0, (c >> 24 & 0xFF) as f32 / 255.0]
}

/// Applies an input mapping to a value in 0..1 or -1..1 range.
fn map(mode: u32, x: f32) -> f32 {
    let c = x.clamp(0.0, 1.0);
    match mode {
        0 => c,                       // unsigned identity
        1 => 1.0 - c,                 // unsigned invert
        2 => 2.0 * c - 1.0,           // expand normal
        3 => -2.0 * c + 1.0,          // expand negate
        4 => c - 0.5,                 // half-bias normal
        5 => -c + 0.5,                // half-bias negate
        6 => x.clamp(-1.0, 1.0),      // signed identity
        _ => -x.clamp(-1.0, 1.0),     // signed negate
    }
}

impl Combiner {
    pub fn is_programmed(&self) -> bool {
        self.stages > 0 || self.final_cw0 != 0
    }

    /// Reads the register named by the low four bits of an input selector.
    fn read(&self, regs: &[Rgba; 16], sel: u32) -> Rgba {
        regs[(sel & 0xF) as usize]
    }

    pub fn run(&self, inp: &Inputs) -> Rgba {
        // Register file: 0 zero, 1/2 constants, 3 fog, 4 diffuse, 5 specular, 8..11 textures,
        // 12/13 the two spare registers the stages write, 14 specular+spare0 sum, 15 E*F product.
        let mut r = [[0.0f32; 4]; 16];
        r[3] = inp.fog;
        r[4] = inp.diffuse;
        r[5] = inp.specular;
        r[8..12].copy_from_slice(&inp.tex);
        // Before the first stage spare0's alpha is texture 0's alpha (the register combiner spec says so).
        r[12][3] = inp.tex[0][3];
        for stage in 0..self.stages.min(MAX_STAGES) {
            r[1] = unpack(self.factor0[stage]);
            r[2] = unpack(self.factor1[stage]);
            for (is_alpha, icw, ocw) in [(false, self.color_icw[stage], self.color_ocw[stage]), (true, self.alpha_icw[stage], self.alpha_ocw[stage])] {
                // Inputs A (top byte) .. D (low byte): register in bits 0-3, channel in bit 4
                // (1 = alpha), mapping in bits 5-7.
                let input = |shift: u32| -> [f32; 3] {
                    let b = icw >> shift & 0xFF;
                    let v = self.read(&r, b);
                    let m = b >> 5;
                    if is_alpha {
                        // In the alpha portion the channel flag picks alpha (1) or, when clear, blue (0).
                        let a = map(m, if b & 0x10 != 0 { v[3] } else { v[2] });
                        [a, a, a]
                    } else if b & 0x10 != 0 {
                        let a = map(m, v[3]);
                        [a, a, a]
                    } else {
                        [map(m, v[0]), map(m, v[1]), map(m, v[2])]
                    }
                };
                let (a, b, c, d) = (input(24), input(16), input(8), input(0));
                let width = if is_alpha { 1 } else { 3 };
                let dot = |x: [f32; 3], y: [f32; 3]| (0..width).map(|i| x[i] * y[i]).sum::<f32>();
                let mul = |x: [f32; 3], y: [f32; 3]| -> [f32; 3] { [x[0] * y[0], x[1] * y[1], x[2] * y[2]] };
                let (ab_dot, cd_dot) = (ocw & (1 << 13) != 0 && !is_alpha, ocw & (1 << 12) != 0 && !is_alpha);
                let ab = if ab_dot { [dot(a, b); 3] } else { mul(a, b) };
                let cd = if cd_dot { [dot(c, d); 3] } else { mul(c, d) };
                let mux = ocw & (1 << 14) != 0;
                let sum = if mux {
                    // Select by the alpha of spare0 (assumed: bit 7 of its alpha picks CD).
                    if r[12][3] >= 0.5 { cd } else { ab }
                } else {
                    [ab[0] + cd[0], ab[1] + cd[1], ab[2] + cd[2]]
                };
                // Output scale / bias (bits 15-17, assumed): 0 none, 1 x2, 2 x4, 3 /2, 4 bias -0.5,
                // 5 bias then x2 (matching the usual NV combiner output modes).
                let (scale, bias) = match ocw >> 15 & 7 {
                    1 => (2.0, 0.0),
                    2 => (4.0, 0.0),
                    3 => (0.5, 0.0),
                    4 => (1.0, -0.5),
                    5 => (2.0, -0.5),
                    _ => (1.0, 0.0),
                };
                let fin = |x: [f32; 3]| x.map(|v| ((v + bias) * scale).clamp(-1.0, 1.0));
                let (ab, cd, sum) = (fin(ab), fin(cd), fin(sum));
                let write = |regs: &mut [Rgba; 16], dst: u32, v: [f32; 3]| {
                    if dst == 0 {
                        return;
                    }
                    let slot = &mut regs[dst as usize & 0xF];
                    if is_alpha {
                        slot[3] = v[0];
                    } else {
                        slot[..3].copy_from_slice(&v);
                    }
                };
                write(&mut r, ocw & 0xF, cd);
                write(&mut r, ocw >> 4 & 0xF, ab);
                write(&mut r, ocw >> 8 & 0xF, sum);
            }
        }
        if self.stages == 0 && self.final_cw0 == 0 {
            return inp.diffuse;
        }
        // Final combiner. Register 14 is specular + spare0 (clamped); 15 is E*F.
        let (cw0, cw1) = (self.final_cw0, self.final_cw1);
        let sel = |b: u32| -> Rgba {
            let reg = b & 0xF;
            let v = match reg {
                14 => {
                    let mut s = [0.0; 4];
                    for i in 0..3 {
                        s[i] = (r[5][i] + r[12][i]).clamp(0.0, 1.0);
                    }
                    s
                }
                15 => {
                    let (e, f) = (self.read(&r, cw1 >> 24 & 0xFF), self.read(&r, cw1 >> 16 & 0xFF));
                    let (em, fm) = (cw1 >> 29, cw1 >> 21 & 7);
                    [0, 1, 2].map(|i| map(em, e[i]) * map(fm, f[i])).into_iter().chain([0.0]).collect::<Vec<_>>().try_into().unwrap()
                }
                _ => r[reg as usize],
            };
            let m = b >> 5;
            if b & 0x10 != 0 {
                let a = map(m, v[3]);
                [a, a, a, a]
            } else {
                [map(m, v[0]), map(m, v[1]), map(m, v[2]), v[3]]
            }
        };
        let (a, b, c, d) = (sel(cw0 >> 24 & 0xFF), sel(cw0 >> 16 & 0xFF), sel(cw0 >> 8 & 0xFF), sel(cw0 & 0xFF));
        let g = self.read(&r, cw1 >> 8 & 0xFF);
        let mut out = [0.0f32; 4];
        for i in 0..3 {
            out[i] = (a[i] * b[i] + (1.0 - a[i]) * c[i] + d[i]).clamp(0.0, 1.0);
        }
        out[3] = if cw1 >> 8 & 0x10 != 0 || true { g[3].clamp(0.0, 1.0) } else { 1.0 };
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white() -> Inputs {
        Inputs { diffuse: [1.0; 4], specular: [0.0; 4], fog: [0.0; 4], tex: [[0.0; 4]; 4] }
    }

    /// A one-stage program that multiplies texture 0 by the diffuse colour: spare0 = tex0 * diffuse.
    fn modulate() -> Combiner {
        let mut c = Combiner { stages: 1, ..Combiner::default() };
        // A = tex0 (reg 8), B = diffuse (reg 5), C = D = zero
        c.color_icw[0] = 8 << 24 | 4 << 16;
        c.alpha_icw[0] = (8 | 0x10) << 24 | (4 | 0x10) << 16;
        c.color_ocw[0] = 0xC << 4; // AB product goes to spare0
        c.alpha_ocw[0] = 0xC << 4;
        // final: out = spare0 (A = spare0, B = one(zero inverted), C = zero, D = zero)
        c.final_cw0 = 12 << 24 | (1 << 5) << 16;
        c.final_cw1 = (12 | 0x10) << 8;
        c
    }

    #[test]
    fn modulating_a_texture_by_the_diffuse_colour_multiplies_them() {
        let mut inp = white();
        inp.tex[0] = [0.5, 0.25, 1.0, 1.0];
        inp.diffuse = [1.0, 0.5, 0.5, 1.0];
        let out = modulate().run(&inp);
        assert!((out[0] - 0.5).abs() < 0.01 && (out[1] - 0.125).abs() < 0.01 && (out[2] - 0.5).abs() < 0.01, "{out:?}");
    }

    #[test]
    fn an_unprogrammed_combiner_passes_the_diffuse_colour_through() {
        let mut inp = white();
        inp.diffuse = [0.1, 0.2, 0.3, 0.4];
        assert_eq!(Combiner::default().run(&inp), [0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn input_mappings_behave() {
        assert_eq!(map(1, 0.25), 0.75);
        assert_eq!(map(2, 1.0), 1.0);
        assert_eq!(map(2, 0.0), -1.0);
        assert_eq!(map(4, 1.0), 0.5);
    }
}
