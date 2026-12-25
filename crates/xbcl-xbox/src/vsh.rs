//! The NV2A's vertex programs: the little shader each vertex goes through to
//! be turned from game coordinates into screen position, colour and texture
//! coordinates.
//!
//! On the Xbox *every* vertex runs a program, even in the old fixed-function
//! style: Direct3D's own library uploads a standard program that does the
//! matrix multiply, lighting and so on. So drawing anything means running the
//! program the game uploaded, and that is what this module does.
//!
//! A program is a list of 128-bit instructions (four 32-bit words). Each does
//! up to two things at once: a "MAC" operation (vector maths: multiply, add,
//! dot products, min/max, ...) and an "ILU" operation (one scalar function:
//! reciprocal, reciprocal square root, exp, log, lit). Both read up to three
//! operands (A, B, C) from the input attributes (v0..v15), the temporaries
//! (r0..r11) or the constants (c0..c191), each with a swizzle and an optional
//! negate. Results go to temporaries or to the output registers
//! (o0 = position, o3 = diffuse colour, o9.. = texture coordinates, ...).
//!
//! The bit layout of the instruction word and the opcode numbers follow the
//! community's published documentation of the NV20 vertex program format.

/// One vertex's worth of four-component registers.
pub type Vec4 = [f32; 4];

pub const PROGRAM_SLOTS: usize = 136;
pub const CONSTANT_SLOTS: usize = 192;

/// A loaded program, plus the constants it reads.
#[derive(Debug, Clone)]
pub struct VertexProcessor {
    pub program: Vec<[u32; 4]>,
    pub constants: Vec<Vec4>,
    /// Which instruction to start at.
    pub start: usize,
}

impl Default for VertexProcessor {
    fn default() -> Self {
        Self { program: vec![[0; 4]; PROGRAM_SLOTS], constants: vec![[0.0; 4]; CONSTANT_SLOTS], start: 0 }
    }
}

/// The vertex a program produced.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Output {
    /// o0..o15; o0 is the clip-space position.
    pub o: [Vec4; 16],
}

fn field(word: u32, shift: u32, bits: u32) -> u32 {
    (word >> shift) & ((1 << bits) - 1)
}

/// How an operand names its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    None,
    Temp(usize),
    Input(usize),
    Constant(usize),
}

struct Operand {
    source: Source,
    negate: bool,
    swizzle: [usize; 4],
}

impl VertexProcessor {
    fn operand(&self, w: &[u32; 4], which: usize, inputs: &[Vec4; 16], temps: &[Vec4; 16], a0: i32) -> Vec4 {
        // Where each operand's fields live (word, shift) for A, B, C.
        let (mux, reg, neg, swz): (u32, u32, bool, [u32; 4]) = match which {
            0 => (
                field(w[2], 26, 2),
                field(w[2], 28, 4),
                field(w[1], 8, 1) != 0,
                [field(w[1], 6, 2), field(w[1], 4, 2), field(w[1], 2, 2), field(w[1], 0, 2)],
            ),
            1 => (
                field(w[2], 11, 2),
                field(w[2], 13, 4),
                field(w[2], 25, 1) != 0,
                [field(w[2], 23, 2), field(w[2], 21, 2), field(w[2], 19, 2), field(w[2], 17, 2)],
            ),
            _ => (
                field(w[3], 28, 2),
                (field(w[2], 0, 2) << 2) | field(w[3], 30, 2),
                field(w[2], 10, 1) != 0,
                [field(w[2], 8, 2), field(w[2], 6, 2), field(w[2], 4, 2), field(w[2], 2, 2)],
            ),
        };
        let source = match mux {
            1 => Source::Temp(reg as usize),
            2 => Source::Input(field(w[1], 9, 4) as usize),
            3 => {
                let mut c = field(w[1], 13, 8) as i32;
                if field(w[3], 1, 1) != 0 {
                    c += a0; // relative addressing through the address register
                }
                Source::Constant(c.clamp(0, CONSTANT_SLOTS as i32 - 1) as usize)
            }
            _ => Source::None,
        };
        let raw = match source {
            Source::None => [0.0; 4],
            Source::Temp(r) => temps[r & 15],
            Source::Input(v) => inputs[v & 15],
            Source::Constant(c) => self.constants[c],
        };
        let op = Operand { source, negate: neg, swizzle: [swz[0] as usize, swz[1] as usize, swz[2] as usize, swz[3] as usize] };
        let _ = op.source;
        let mut out = [raw[op.swizzle[0]], raw[op.swizzle[1]], raw[op.swizzle[2]], raw[op.swizzle[3]]];
        if op.negate {
            out.iter_mut().for_each(|x| *x = -*x);
        }
        out
    }

    /// Runs the program for one vertex.
    pub fn run(&self, inputs: &[Vec4; 16]) -> Output {
        let mut temps = [[0.0f32; 4]; 16];
        let mut out = Output::default();
        let mut a0 = 0i32;
        let mut pc = self.start;
        // The final instruction ends the program; a cap stops a missing final bit from looping.
        for _ in 0..PROGRAM_SLOTS {
            let Some(w) = self.program.get(pc) else { break };
            // Register 12 is special: it is the output position. Reading it gives what has been
            // written to oPos so far (programs finish the transform by reading it back).
            temps[12] = out.o[0];
            let a = self.operand(w, 0, inputs, &temps, a0);
            let b = self.operand(w, 1, inputs, &temps, a0);
            let c = self.operand(w, 2, inputs, &temps, a0);

            let mac_op = field(w[1], 21, 4);
            let ilu_op = field(w[1], 25, 3);
            let (mac, new_a0) = mac(mac_op, a, b, c);
            if let Some(v) = new_a0 {
                a0 = v;
            }
            let ilu = ilu_result(ilu_op, c);

            let write_mask = |dst: &mut Vec4, value: Vec4, mask: u32| {
                for i in 0..4 {
                    if mask & (8 >> i) != 0 {
                        dst[i] = value[i];
                    }
                }
            };
            // The MAC result goes to the instruction's temporary. The ILU result goes to r1 when the MAC
            // is also working, but when the MAC is idle (nop) it takes the instruction's temporary too:
            // the dashboard's lighting code reads a second rsq back from r6 while an earlier one sits in r1.
            let mac_mask = field(w[3], 24, 4);
            let ilu_mask = field(w[3], 16, 4);
            let out_r = field(w[3], 20, 4) as usize;
            if mac_op != 0 && mac_mask != 0 && out_r != 0xF {
                if out_r == 12 {
                    write_mask(&mut out.o[0], mac, mac_mask);
                } else {
                    write_mask(&mut temps[out_r], mac, mac_mask);
                }
            }
            if ilu_op != 0 && ilu_mask != 0 {
                let target = if mac_op == 0 && out_r != 0xF && out_r != 12 { out_r } else { 1 };
                write_mask(&mut temps[target], ilu, ilu_mask);
            }
            // And either of them can also go to an output register (or a constant).
            let o_mask = field(w[3], 12, 4);
            if o_mask != 0 {
                let value = if field(w[3], 2, 1) == 0 { mac } else { ilu };
                let address = field(w[3], 3, 8) as usize;
                if field(w[3], 11, 1) != 0 {
                    // output register (the ORB bit: 1 = an output register, 0 = a constant)
                    write_mask(&mut out.o[address & 15], value, o_mask);
                } else {
                    // constant register (a program writing its own constants)
                    if let Some(slot) = self.constants.get(address) {
                        let _ = slot; // constants are read-only to this model
                    }
                }
            }
            if field(w[3], 0, 1) != 0 {
                break;
            }
            pc += 1;
        }
        if std::env::var_os("XBCL_VSH_DEBUG").is_some() && out.o[3].iter().any(|v| v.is_nan()) {
            eprintln!("vsh NaN: temps {:?}", &temps[..12]);
        }
        out
    }
}

/// Multiplication the way the vertex unit does it: anything times zero is zero, even infinity or NaN.
fn times(a: f32, b: f32) -> f32 {
    if a == 0.0 || b == 0.0 { 0.0 } else { a * b }
}

fn dot(a: Vec4, b: Vec4, n: usize) -> f32 {
    (0..n).map(|i| times(a[i], b[i])).sum()
}

/// The vector operations. Returns the result and, for `ARL`, the new address register.
fn mac(op: u32, a: Vec4, b: Vec4, c: Vec4) -> (Vec4, Option<i32>) {
    let each = |f: &dyn Fn(usize) -> f32| [f(0), f(1), f(2), f(3)];
    match op {
        1 => (a, None),                                          // MOV
        2 => (each(&|i| times(a[i], b[i])), None),                     // MUL
        3 => (each(&|i| a[i] + c[i]), None),                     // ADD
        4 => (each(&|i| times(a[i], b[i]) + c[i]), None),              // MAD
        5 => ([dot(a, b, 3); 4], None),                          // DP3
        6 => ([dot(a, b, 3) + b[3]; 4], None),                   // DPH
        7 => ([dot(a, b, 4); 4], None),                          // DP4
        8 => ([1.0, a[1] * b[1], a[2], b[3]], None),             // DST
        9 => (each(&|i| a[i].min(b[i])), None),                  // MIN
        10 => (each(&|i| a[i].max(b[i])), None),                 // MAX
        11 => (each(&|i| if a[i] < b[i] { 1.0 } else { 0.0 }), None), // SLT
        12 => (each(&|i| if a[i] >= b[i] { 1.0 } else { 0.0 }), None), // SGE
        13 => (a, Some(a[0].floor() as i32)),                    // ARL
        _ => ([0.0; 4], None),
    }
}

/// The scalar operations, replicated into all four components.
fn ilu_result(op: u32, c: Vec4) -> Vec4 {
    let x = c[0];
    match op {
        1 => c,                                                   // MOV
        2 => [if x == 0.0 { f32::INFINITY } else { 1.0 / x }; 4], // RCP
        3 => [{ let r = if x == 0.0 { f32::INFINITY } else { 1.0 / x }; r.clamp(-1.0e19, 1.0e19) }; 4], // RCC
        4 => [if x == 0.0 { f32::INFINITY } else { 1.0 / x.abs().sqrt() }; 4], // RSQ
        5 => {
            // EXP: 2^floor, fraction, 2^x, 1
            let f = x.floor();
            [2f32.powf(f), x - f, 2f32.powf(x), 1.0]
        }
        6 => {
            // LOG: exponent, mantissa, log2, 1
            let a = x.abs();
            if a == 0.0 {
                [f32::NEG_INFINITY, 1.0, f32::NEG_INFINITY, 1.0]
            } else {
                let e = a.log2().floor();
                [e, a / 2f32.powf(e), a.log2(), 1.0]
            }
        }
        7 => {
            // LIT: lighting coefficients from (n.l, n.h, _, shininess)
            let (n_dot_l, n_dot_h, power) = (c[0].max(0.0), c[1], c[3].clamp(-127.9961, 127.9961));
            [1.0, n_dot_l, if n_dot_l > 0.0 { n_dot_h.max(0.0).powf(power) } else { 0.0 }, 1.0]
        }
        _ => [0.0; 4],
    }
}

/// Builds an instruction from its pieces, for tests and for the built-in programs.
#[cfg(test)]
pub(crate) fn assemble(mac: u32, ilu: u32, a: (u32, u32, [u32; 4], bool), b: (u32, u32, [u32; 4], bool), c: (u32, u32, [u32; 4], bool), v: u32, konst: u32, out: (u32, u32, u32, u32, bool)) -> [u32; 4] {
    let (a_mux, a_reg, a_swz, a_neg) = a;
    let (b_mux, b_reg, b_swz, b_neg) = b;
    let (c_mux, c_reg, c_swz, c_neg) = c;
    let (mac_mask, out_r, o_mask, address, last) = out;
    let w1 = (ilu << 25) | (mac << 21) | (konst << 13) | (v << 9) | (u32::from(a_neg) << 8) | (a_swz[0] << 6) | (a_swz[1] << 4) | (a_swz[2] << 2) | a_swz[3];
    let w2 = (a_reg << 28) | (a_mux << 26) | (u32::from(b_neg) << 25) | (b_swz[0] << 23) | (b_swz[1] << 21) | (b_swz[2] << 19) | (b_swz[3] << 17) | (b_reg << 13) | (b_mux << 11)
        | (u32::from(c_neg) << 10) | (c_swz[0] << 8) | (c_swz[1] << 6) | (c_swz[2] << 4) | (c_swz[3] << 2) | (c_reg >> 2);
    let w3 = (1 << 11) | ((c_reg & 3) << 30) | (c_mux << 28) | (mac_mask << 24) | (out_r << 20) | (o_mask << 12) | (address << 3) | u32::from(last);
    [0, w1, w2, w3]
}

#[cfg(test)]
mod tests {
    use super::*;

    const XYZW: [u32; 4] = [0, 1, 2, 3];

    #[test]
    fn a_matrix_multiply_program_transforms_a_vertex() {
        // oPos.x = dp4(v0, c0): the first row of a matrix that doubles x.
        let mut vp = VertexProcessor::default();
        vp.constants[0] = [2.0, 0.0, 0.0, 0.0];
        vp.constants[1] = [0.0, 1.0, 0.0, 0.0];
        vp.constants[2] = [0.0, 0.0, 1.0, 0.0];
        vp.constants[3] = [0.0, 0.0, 0.0, 1.0];
        for row in 0..4u32 {
            // DP4 o0.<component row>, v0, c<row>
            vp.program[row as usize] = assemble(7, 0, (2, 0, XYZW, false), (3, 0, XYZW, false), (0, 0, XYZW, false), 0, row, (0, 0xF, 8 >> row, 0, row == 3));
            // (b operand is constant row: place its index in the constant field)
        }
        // The constant field is shared by whichever operand reads a constant, so
        // this test uses B as the constant and A as the input.
        let mut inputs = [[0.0; 4]; 16];
        inputs[0] = [3.0, 4.0, 5.0, 1.0];
        let out = vp.run(&inputs);
        assert_eq!(out.o[0], [6.0, 4.0, 5.0, 1.0]);
    }

    #[test]
    fn mov_copies_an_attribute_to_an_output() {
        let mut vp = VertexProcessor::default();
        // MOV o3, v3
        vp.program[0] = assemble(1, 0, (2, 0, XYZW, false), (0, 0, XYZW, false), (0, 0, XYZW, false), 3, 0, (0, 0xF, 0xF, 3, true));
        let mut inputs = [[0.0; 4]; 16];
        inputs[3] = [0.1, 0.2, 0.3, 0.4];
        assert_eq!(vp.run(&inputs).o[3], [0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn swizzle_and_negate_apply_to_operands() {
        let mut vp = VertexProcessor::default();
        // MOV o0, -v0.wzyx
        vp.program[0] = assemble(1, 0, (2, 0, [3, 2, 1, 0], true), (0, 0, XYZW, false), (0, 0, XYZW, false), 0, 0, (0, 0xF, 0xF, 0, true));
        let mut inputs = [[0.0; 4]; 16];
        inputs[0] = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(vp.run(&inputs).o[0], [-4.0, -3.0, -2.0, -1.0]);
    }

    #[test]
    fn the_scalar_unit_computes_a_reciprocal() {
        let mut vp = VertexProcessor::default();
        // RCP o0 (via the ILU output path), from v0.x
        vp.program[0] = assemble(0, 2, (0, 0, XYZW, false), (0, 0, XYZW, false), (2, 0, XYZW, false), 0, 0, (0, 0xF, 0xF, 0, true));
        // o_mask output from ILU needs the mux bit set; set it directly:
        vp.program[0][3] |= 1 << 2;
        let mut inputs = [[0.0; 4]; 16];
        inputs[0] = [4.0, 0.0, 0.0, 0.0];
        assert_eq!(vp.run(&inputs).o[0], [0.25; 4]);
    }
}

/// A readable one-line form of an instruction, for reports.
pub fn describe(w: &[u32; 4]) -> String {
    const MAC: [&str; 14] = ["nop", "mov", "mul", "add", "mad", "dp3", "dph", "dp4", "dst", "min", "max", "slt", "sge", "arl"];
    const ILU: [&str; 8] = ["nop", "mov", "rcp", "rcc", "rsq", "exp", "log", "lit"];
    let operand = |mux: u32, reg: u32, neg: bool, swz: [u32; 4]| {
        let src = match mux {
            1 => format!("r{reg}"),
            2 => format!("v{}", field(w[1], 9, 4)),
            3 => format!("c{}{}", field(w[1], 13, 8), if field(w[3], 1, 1) != 0 { "[a0]" } else { "" }),
            _ => "-".to_string(),
        };
        let s: String = swz.iter().map(|&i| ['x', 'y', 'z', 'w'][i as usize]).collect();
        format!("{}{src}.{s}", if neg { "-" } else { "" })
    };
    let a = operand(field(w[2], 26, 2), field(w[2], 28, 4), field(w[1], 8, 1) != 0, [field(w[1], 6, 2), field(w[1], 4, 2), field(w[1], 2, 2), field(w[1], 0, 2)]);
    let b = operand(field(w[2], 11, 2), field(w[2], 13, 4), field(w[2], 25, 1) != 0, [field(w[2], 23, 2), field(w[2], 21, 2), field(w[2], 19, 2), field(w[2], 17, 2)]);
    let c = operand(field(w[3], 28, 2), (field(w[2], 0, 2) << 2) | field(w[3], 30, 2), field(w[2], 10, 1) != 0, [field(w[2], 8, 2), field(w[2], 6, 2), field(w[2], 4, 2), field(w[2], 2, 2)]);
    let mask = |m: u32| -> String { ['x', 'y', 'z', 'w'].iter().enumerate().filter(|(i, _)| m & (8 >> i) != 0).map(|(_, c)| *c).collect() };
    let mac = MAC.get(field(w[1], 21, 4) as usize).copied().unwrap_or("?");
    let ilu = ILU[field(w[1], 25, 3) as usize];
    let out = if field(w[3], 12, 4) != 0 { format!(" => {}{}.{} (from {})", if field(w[3], 11, 1) != 0 { "o" } else { "c" }, field(w[3], 3, 8), mask(field(w[3], 12, 4)), if field(w[3], 2, 1) == 0 { "mac" } else { "ilu" }) } else { String::new() };
    format!("{mac} r{}.{} <- {a},{b},{c} ; {ilu} r{}.{}{out}{}", field(w[3], 20, 4), mask(field(w[3], 24, 4)), if field(w[1], 21, 4) == 0 { field(w[3], 20, 4) } else { 1 }, mask(field(w[3], 16, 4)), if field(w[3], 0, 1) != 0 { " ; END" } else { "" })
}
