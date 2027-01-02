//! The Xbox's graphics chip (NV2A), as the game sees it: a block of
//! registers at 0xFD000000.
//!
//! Games don't call a graphics driver on the Xbox. Direct3D is a library
//! linked into the game itself, and it drives the GPU by reading and
//! writing these registers and by filling a command buffer (the "push
//! buffer") for the GPU's command processor (PFIFO) to chew through. So to
//! run a game, the register file has to answer like the chip would.
//!
//! This first version is deliberately small: it is a register file that
//! remembers what was written, answers a few registers the way the chip
//! does (its id, a running timer, the memory configuration), and records
//! every access so that the first thing a new game touches is easy to see.
//! The command processor and the 3D engine come later, driven by what the
//! trace shows games actually need.
//!
//! Register names and addresses come from the public nouveau/envytools
//! documentation of the NV2x family; the values that are specific to the
//! Xbox's NV2A are marked as assumed where they are not confirmed.

use std::collections::HashMap;
use std::time::Instant;

/// Where the register window starts in the game's address space.
pub const MMIO_BASE: u32 = 0xFD00_0000;
/// And how big it is (16 MB).
pub const MMIO_SIZE: u32 = 0x0100_0000;

/// Whether `addr` is inside the GPU's register window.
pub fn is_gpu_address(addr: u32) -> bool {
    addr.wrapping_sub(MMIO_BASE) < MMIO_SIZE
}

const PMC_BOOT_0: u32 = 0x0000_0000;
const PMC_INTR_0: u32 = 0x0000_0100;
const PBUS_PCI_NV_0: u32 = 0x0000_1800; // a mirror of the PCI configuration header
const PFB_CFG0: u32 = 0x0010_0200;
const PFB_CSTATUS: u32 = 0x0010_020C;
/// Write-back cache flush: the game sets bit 16 and waits for the chip to clear it.
const PFIFO_RUNOUT_STATUS: u32 = 0x0000_2400;
const PFIFO_CACHE1_STATUS: u32 = 0x0000_3214;
const PFIFO_CACHE1_DMA_PUSH: u32 = 0x0000_3220;
const PFB_WBC: u32 = 0x0010_0410;
const PFB_WBC_FLUSH: u32 = 0x0001_0000;
/// Interrupt-status registers of the chip's engines (bus, command processor, video,
/// timer, 3D engine, display), which are cleared by writing ones to them.
fn is_write_one_to_clear(offset: u32) -> bool {
    matches!(offset, 0x0000_1100 | 0x0000_2100 | 0x0000_8100 | 0x0000_9100 | 0x0040_0100 | 0x0060_0100 | 0x0068_0100)
}

/// The per-channel control blocks (PFIFO "USER" area), and the offset of PUT inside each.
/// The window onto instance memory (the chip's object table) inside the register space.
const PRAMIN_BASE: u32 = 0x0070_0000;
const USER_BASE: u32 = 0x0080_0000;
const USER_END: u32 = 0x00A0_0000;
const USER_DMA_PUT: u32 = 0x40;
const USER_REF: u32 = 0x48;
/// Where the command processor has read up to (the game polls this to see the chip catching up).
const USER_DMA_GET: u32 = 0x44;

// The display flip protocol. PGRAPH_SURFACE holds three small counters: the index the 3D engine
// writes the next finished picture to, the index the display has consumed up to, and how many
// pictures take turns. The game's vblank handler advances the read index (by writing
// PGRAPH_INCREMENT) once it has put a picture on screen.
const PGRAPH_INTR: u32 = 0x0040_0100;
const PGRAPH_INTR_ERROR: u32 = 1 << 20;
const PGRAPH_NSOURCE: u32 = 0x0040_0108;
const PGRAPH_TRAPPED_ADDR: u32 = 0x0040_0704;
const PGRAPH_TRAPPED_DATA: u32 = 0x0040_0708;
const PGRAPH_SURFACE: u32 = 0x0040_0710;
const PGRAPH_INCREMENT: u32 = 0x0040_071C;
const SURFACE_WRITE: (u32, u32) = (0x0070_0000, 20);
const SURFACE_READ: (u32, u32) = (0x0700_0000, 24);
const SURFACE_MODULO: (u32, u32) = (0x7000_0000, 28);
/// The channel method that stores a number in the reference register.
const METHOD_SET_REFERENCE: u32 = 0x50;
const PTIMER_NUMERATOR: u32 = 0x0000_9200;
const PTIMER_DENOMINATOR: u32 = 0x0000_9210;
const PTIMER_TIME_0: u32 = 0x0000_9400;
const PTIMER_TIME_1: u32 = 0x0000_9410;

/// A range of a channel's command buffer the game has just made available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kick {
    channel: u32,
    from: u32,
    to: u32,
}

/// One recorded register access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub offset: u32,
    pub size: u8,
    pub value: u32,
    pub write: bool,
}

#[derive(Debug)]
pub struct Nv2a {
    regs: HashMap<u32, u32>,
    started: Instant,
    /// The first accesses, in order.
    pub trace: Vec<Access>,
    /// How many there have been in all.
    pub accesses: u64,
    /// How many times each register was read or written, to spot a polling loop.
    pub counts: HashMap<u32, u64>,
    /// The most recent accesses (a ring).
    pub recent: std::collections::VecDeque<Access>,
    /// Command-buffer ranges the game has handed over that [`Nv2a::execute`] hasn't read yet.
    kicks: Vec<Kick>,
    /// The command stream hit a flip-stall and is waiting for the display to catch up.
    flip_stalled: bool,
    /// A flip-stall was just asked for by the method being run (checked right after it).
    flip_stall_asked: bool,
    /// A software method call (a non-zero NO_OPERATION) is waiting for the game's interrupt handler to
    /// acknowledge it; the command stream doesn't go on until it has.
    nop_stalled: bool,
    nop_asked: bool,
    /// How many times the game has moved a channel's PUT pointer.
    pub kick_count: u64,
    /// The channel whose command is being executed (handles are looked up per channel).
    current_channel: u32,
    /// How the last command-buffer run ended.
    pub last_exec: String,
    /// Every command-buffer kick (channel, from, to), for the report.
    pub kick_log: Vec<(u32, u32, u32)>,
    header_ring: std::collections::VecDeque<(u32, u32)>,
    /// The last dozen command headers (and their offsets) when a suspiciously long one appeared.
    pub suspicious_headers: Option<Vec<(u32, u32)>>,
    /// The first time a semaphore pointed outside RAM: (channel, handle, object words, object offset).
    pub bad_semaphore: Option<(u32, u32, Option<[u32; 3]>, Option<u32>)>,
    /// The first command header that carried more than 16 words, and where it sat.
    pub long_runs: Vec<u32>,
    /// Copies performed by the copy engine.
    pub copies: u64,
    /// Image blits performed.
    pub blits: u64,
    /// Distinct values written to the display start-address register, in order of first appearance.
    pub display_starts: Vec<u32>,
    /// How often each (engine class, method) was called, for every class: shows which engines a game uses.
    pub class_methods: HashMap<(u32, u32), u64>,
    /// The last PUT value written to each channel (index = channel).
    pub last_put: [u32; 32],
    /// The first commands executed, as (channel, method, data), for the report.
    pub commands: Vec<(u32, u32, u32)>,
    /// How many times each method was called, whatever its data.
    pub method_counts: HashMap<u32, u64>,
    /// Where the graphics library put the chip's instance memory (its object table), as a
    /// game-memory address; set by the runner once the kernel has handed it out.
    pub instance_memory: u32,
    /// Where a channel's command buffer starts (physical), used for the first kick when the game
    /// never programmed the chip's GET pointer; set by the runner from its best guess.
    pub initial_get: u32,
    channel_started: [bool; 32],
    /// State of the memory-to-memory copy engine (class 0x39, normally on subchannel 1).
    m2mf: [u32; 8],
    /// The 2D surface object (class 0x62: where blits read and write) and the image-blit object
    /// (class 0x9F: control points and size).
    surf2d: Surface2d,
    blit: [u32; 4],
    /// The class of the object bound to each subchannel of each channel is looked up when it is bound.
    subchannel_class: [[u32; 8]; 32],
    /// The 3D engine.
    pub kelvin: crate::kelvin::Kelvin,
}

/// How many accesses we keep for the report.
const TRACE_LIMIT: usize = 400;

impl Default for Nv2a {
    fn default() -> Self {
        Self::new()
    }
}

impl Nv2a {
    pub fn new() -> Self {
        Self { regs: HashMap::new(), started: Instant::now(), trace: Vec::new(), accesses: 0, counts: HashMap::new(), recent: std::collections::VecDeque::new(), kicks: Vec::new(), flip_stalled: false, flip_stall_asked: false, nop_stalled: false, nop_asked: false, kick_count: 0, current_channel: 0, last_exec: String::new(), kick_log: Vec::new(), header_ring: std::collections::VecDeque::new(), suspicious_headers: None, bad_semaphore: None, long_runs: Vec::new(), copies: 0, blits: 0, display_starts: Vec::new(), class_methods: HashMap::new(), last_put: [0; 32], commands: Vec::new(), method_counts: HashMap::new(), kelvin: crate::kelvin::Kelvin::default(), m2mf: [0; 8], surf2d: Surface2d::default(), blit: [0; 4], subchannel_class: [[0; 8]; 32], instance_memory: 0, initial_get: 0, channel_started: [false; 32] }
    }

    /// Nanoseconds since the chip "powered on", for the timer registers.
    fn nanoseconds(&self) -> u64 {
        self.started.elapsed().as_nanos() as u64
    }

    /// The value of the 32-bit register at `offset` (aligned down), before
    /// any size or shift is applied.
    fn register(&self, offset: u32) -> u32 {
        match offset {
            // Chip id: NV2A, revision A1. (The exact revision is assumed.)
            PMC_BOOT_0 => 0x02A0_00A1,
            // Nothing is ever pending: there are no interrupts yet.
            // The master interrupt register shows which engines have an enabled,
            // pending interrupt: bit 24 display, 12 3D engine, 8 command processor,
            // 20 timer, 28 bus.
            PMC_INTR_0 => {
                let pending = |status: u32, enable: u32| u32::from(self.regs.get(&status).copied().unwrap_or(0) & self.regs.get(&enable).copied().unwrap_or(0) != 0);
                pending(0x0060_0100, 0x0060_0140) << 24 | pending(0x0040_0100, 0x0040_0140) << 12 | pending(0x0000_2100, 0x0000_2140) << 8 | pending(0x0000_9100, 0x0000_9140) << 20 | pending(0x0000_1100, 0x0000_1140) << 28
            }
            // PCI header mirror: vendor 0x10DE (NVIDIA), device 0x02A0.
            PBUS_PCI_NV_0 => 0x02A0_10DE,
            // Framebuffer memory: 64 MB of unified memory (assumed encoding).
            PFB_CFG0 => 0x0000_0003,
            PFB_CSTATUS => 64 * 1024 * 1024,
            // A flush finishes the instant it is asked for, so the busy bit never reads back set.
            // The command processor reports itself idle: its cache and its run-out
            // queue are empty (bit 4 set in both status registers) and its DMA pusher
            // is not busy (bit 4 of the push register clear). Games wait for exactly
            // this before reconfiguring it.
            PFIFO_RUNOUT_STATUS | PFIFO_CACHE1_STATUS => self.regs.get(&offset).copied().unwrap_or(0) | 0x10,
            PFIFO_CACHE1_DMA_PUSH => self.regs.get(&offset).copied().unwrap_or(0) & !0x10,
            PFB_WBC => self.regs.get(&offset).copied().unwrap_or(0) & !PFB_WBC_FLUSH,
            // The timer counts in units of numerator/denominator nanoseconds;
            // a plain 1:1 count keeps the arithmetic obvious.
            PTIMER_NUMERATOR | PTIMER_DENOMINATOR => self.regs.get(&offset).copied().unwrap_or(1),
            PTIMER_TIME_0 => (self.nanoseconds() as u32) & !0x1F, // low five bits always read 0
            PTIMER_TIME_1 => (self.nanoseconds() >> 32) as u32,
            _ => self.regs.get(&offset).copied().unwrap_or(0),
        }
    }

    /// A read of `size` bytes (1, 2 or 4) at the absolute address `addr`.
    pub fn read(&mut self, addr: u32, size: u8) -> u32 {
        let offset = addr.wrapping_sub(MMIO_BASE);
        let aligned = offset & !3;
        let shift = (offset & 3) * 8;
        let whole = self.register(aligned) >> shift;
        let value = match size {
            1 => whole & 0xFF,
            2 => whole & 0xFFFF,
            _ => whole,
        };
        self.record(Access { offset, size, value, write: false });
        value
    }

    /// A write of `size` bytes at the absolute address `addr`.
    pub fn write(&mut self, addr: u32, size: u8, value: u32) {
        let offset = addr.wrapping_sub(MMIO_BASE);
        let aligned = offset & !3;
        let shift = (offset & 3) * 8;
        let mask = match size {
            1 => 0xFFu32,
            2 => 0xFFFF,
            _ => 0xFFFF_FFFF,
        } << shift;
        if aligned == 0x0060_0800 && !self.display_starts.contains(&value) && self.display_starts.len() < 16 {
            self.display_starts.push(value);
        }
        // `XBCL_GPU_LOG=<file>` records the writes to the FIFO and command-processor registers in order.
        static GPU_LOG: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        static GPU_LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if (0x2000..0x4000).contains(&aligned) || (USER_BASE..USER_END).contains(&aligned) {
            if let Some(path) = GPU_LOG.get_or_init(|| std::env::var_os("XBCL_GPU_LOG").map(Into::into)) {
                if GPU_LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 30_000 {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                        let _ = writeln!(f, "w {aligned:#x} {value:#x}");
                    }
                }
            }
        }
        let old = self.regs.get(&aligned).copied().unwrap_or(0);
        if aligned == PGRAPH_INCREMENT {
            // The game says the display has taken a picture: advance the read index (bit 1 is the 3D one).
            *self.regs.entry(0xFFFF_0000).or_insert(0) += 1;
            if value & 2 != 0 {
                let next = self.next_flip_index(self.surface_field(SURFACE_READ));
                self.set_surface_field(SURFACE_READ, next);
            }
            self.record(Access { offset, size, value, write: true });
            return;
        }
        if is_write_one_to_clear(aligned) {
            // Interrupt-status registers: writing a 1 acknowledges (clears) that bit;
            // the written value is never stored. A game that acknowledges and then
            // reads back must see the bit gone.
            self.regs.insert(aligned, old & !((value << shift) & mask));
        } else {
            self.regs.insert(aligned, (old & !mask) | ((value << shift) & mask));
        }
        // The command processor. Each of the 32 channels has a control block at
        // 0x800000 + channel * 0x10000; the game fills a command buffer in memory,
        // then moves PUT (+0x40) to the end of what it wrote and waits for GET
        // (+0x44) to catch up. For now the chip "executes" a buffer by taking it
        // in instantly: GET jumps to PUT. Real command execution comes next, and
        // will read the buffer between the old GET and the new PUT.
        // The FIFO's own copy of the pusher position (PFIFO CACHE1 DMA_PUT / DMA_GET). Halo's Direct3D
        // resets them to 0 when it re-creates the device, then plants a jump to the new buffer at address
        // 0 and kicks: so the channel's GET has to go back to 0 and whatever was pending is dropped.
        if aligned == 0x3244 || aligned == 0x3240 {
            let channel = self.regs.get(&0x3204).copied().unwrap_or(0) & 0x1F;
            if aligned == 0x3244 {
                self.regs.insert(USER_BASE + (channel << 16) + USER_DMA_GET, value);
                self.kicks.retain(|k| k.channel != channel);
                self.flip_stalled = false;
                self.nop_stalled = false;
                self.channel_started[channel as usize] = true;
            }
        }
        // A game that writes GET itself is pointing the command processor at a new buffer (Halo does this
        // to move from its start-up buffer to the real one): whatever was waiting to run is dropped.
        if (USER_BASE..USER_END).contains(&aligned) && aligned & 0xFFFF == USER_DMA_GET {
            let channel = (aligned - USER_BASE) >> 16;
            self.kicks.retain(|k| k.channel != channel);
            if self.flip_stalled || self.nop_stalled {
                self.flip_stalled = false;
                self.nop_stalled = false;
            }
        }
        if (USER_BASE..USER_END).contains(&aligned) && aligned & 0xFFFF == USER_DMA_PUT {
            let channel = (aligned - USER_BASE) >> 16;
            let put = self.regs[&aligned];
            // A new kick carries on from where the last pending one ends (one held at a stall hasn't
            // reached its end yet), else from where the chip has got to.
            let old_get = self.kicks.iter().rev().find(|k| k.channel == channel).map(|k| k.to).unwrap_or_else(|| self.regs.get(&(aligned + 4)).copied().unwrap_or(0));
            self.kicks.push(Kick { channel, from: old_get, to: put });
            if self.kick_log.len() < 40 {
                self.kick_log.push((channel, old_get, put));
            }
            self.kick_count += 1;
            if let Some(slot) = self.last_put.get_mut(channel as usize) {
                *slot = put;
            }
            // GET is moved by the chip as it works through the buffer (see `execute`), not here.
        }
        self.record(Access { offset, size, value, write: true });
    }

    /// Reads and carries out the command-buffer ranges the game has kicked
    /// since the last call. `buffer` is where the channel's command buffer starts
    /// in the game's memory (a real chip finds it through a DMA object in
    /// instance memory; until that is modelled the runner supplies it).
    ///
    /// A command is a header word followed by data words. The header says which
    /// method (register of the 3D engine or of the channel itself) the data goes
    /// to, and how many words there are. Besides plain methods there are jumps,
    /// calls and returns that redirect the reader.
    ///
    /// Only the methods that change what the game can *observe* are acted on so
    /// far; the rest are counted and the first few hundred recorded. The one that
    /// matters most is "set reference" (0x50): games write a number into the
    /// command stream and poll the channel's reference register until the chip
    /// has reached it, which is how they wait for the GPU to finish.
    pub fn execute(&mut self, mem: &mut dyn crate::memory::GuestMemory, buffer: u32) {
        // A stalled command stream stays put until the display has caught up (see `flip_stall_over`).
        if self.flip_stalled {
            if !self.flip_stall_over() {
                return;
            }
            self.flip_stalled = false;
        }
        if self.nop_stalled {
            if self.reg(PGRAPH_INTR) & PGRAPH_INTR_ERROR != 0 {
                return;
            }
            self.nop_stalled = false;
        }
        let mut queue: std::collections::VecDeque<Kick> = std::mem::take(&mut self.kicks).into();
        'kicks: while let Some(mut kick) = queue.pop_front() {
            let ch = (kick.channel as usize) & 31;
            if !self.channel_started[ch] {
                self.channel_started[ch] = true;
                if kick.from == 0 && self.initial_get != 0 {
                    kick.from = self.initial_get;
                }
            }
            if std::env::var_os("XBCL_DEBUG").is_some() {
                eprintln!("executing kick {kick:?} from buffer {buffer:#x}, first word {:?}", mem.read_u32(buffer.wrapping_add(kick.from)));
            }
            let mut at = kick.from;
            let mut return_to = None;
            let mut budget = 1_000_000; // a runaway jump loop must not hang the emulator
            while at != kick.to && budget > 0 {
                budget -= 1;
                let Some(header) = mem.read_u32(buffer.wrapping_add(at)) else {
                    self.last_exec = format!("stopped: couldn't read the command at {at:#x} (kick {:#x}..{:#x})", kick.from, kick.to);
                    break;
                };
                at = at.wrapping_add(4);
                if header & 0xE000_0003 == 0x2000_0000 {
                    at = header & 0x1FFF_FFFC; // jump
                } else if header & 3 == 1 {
                    at = header & !3; // new-style jump (the ring buffer wrapping back to its start)
                } else if header & 3 == 2 {
                    return_to = Some(at);
                    at = header & 0xFFFF_FFFC; // call
                } else if header == 0x0002_0000 {
                    if let Some(back) = return_to.take() {
                        at = back;
                    }
                } else {
                    let count = (header >> 18) & 0x7FF;
                    self.kelvin.cur_header = header;
                    if self.header_ring.len() == 12 {
                        self.header_ring.pop_front();
                    }
                    self.header_ring.push_back((header, at.wrapping_sub(4)));
                    if count > 1500 && self.suspicious_headers.is_none() {
                        self.suspicious_headers = Some(self.header_ring.iter().copied().collect());
                    }
                    let subchannel = (header >> 13) & 7;
                    let mut method = header & 0x1FFC;
                    // The vertex-data ports (element16, element32, inline array) take a burst of words at one
                    // address whatever the header says: their method numbers must not creep up into the
                    // registers beside them (index data once landed on the semaphore registers).
                    let increasing = header & 0x4000_0000 == 0 && !(0x1800..0x1900).contains(&method);
                    if count > 16 && self.long_runs.len() < 14 && !self.long_runs.iter().any(|h| *h & 0xFFFF_FFFF == header) {
                        self.long_runs.push(header);
                    }
                    for _ in 0..count {
                        let Some(data) = mem.read_u32(buffer.wrapping_add(at)) else {
                            self.last_exec = format!("stopped: couldn't read data at {at:#x}");
                            break;
                        };
                        at = at.wrapping_add(4);
                        self.method(mem, kick.channel, subchannel, method, data);
                        let flip_wait = std::mem::take(&mut self.flip_stall_asked) && !self.flip_stall_over();
                        let nop_wait = std::mem::take(&mut self.nop_asked);
                        if flip_wait || nop_wait {
                            // Wait here: what is left of this kick (and every later one) runs once the
                            // display advances. GET stays where the chip got to, as the game can see.
                            self.flip_stalled = flip_wait;
                            self.nop_stalled = nop_wait;
                            self.last_exec = format!("flip-stall at {at:#x}: read {} write {} modulo {} (display increments so far: {})", self.surface_field(SURFACE_READ), self.surface_field(SURFACE_WRITE), self.surface_field(SURFACE_MODULO), self.reg(0xFFFF_0000));
                            self.regs.insert(USER_BASE + (kick.channel << 16) + USER_DMA_GET, at);
                            let mut rest: Vec<Kick> = vec![Kick { channel: kick.channel, from: at, to: kick.to }];
                            rest.extend(queue.drain(..));
                            self.kicks = rest;
                            break 'kicks;
                        }
                        if increasing {
                            // The vertex-data ports (0x1800 and up) swallow the rest of a burst: an
                            // increasing run that reaches 0x1800 (index data after a Begin) stays there.
                            if !(0x1800..0x1900).contains(&method) {
                                method += 4;
                            }
                        }
                    }
                }
            }
            // Where the chip has got to is what the game sees in GET: the end of the kick when it ran through.
            if at == kick.to || budget == 0 {
                self.regs.insert(USER_BASE + (kick.channel << 16) + USER_DMA_GET, at);
            }
            if budget == 0 {
                self.last_exec = format!("stopped: ran out of budget at {at:#x} (kick {:#x}..{:#x})", kick.from, kick.to);
            } else if at == kick.to {
                self.last_exec = format!("ok: kick {:#x}..{:#x} done", kick.from, kick.to);
            }
        }
    }

    /// Finds the instance-memory offset of the object a handle names on the current channel (handles
    /// are per channel: the kernel and the game both use small numbers like 8). Falls back to any
    /// channel's object when the current one has none.
    fn find_object(&self, handle: u32) -> Option<u32> {
        let pramin = |offset: u32| self.regs.get(&(PRAMIN_BASE + offset)).copied().unwrap_or(0);
        let ramht = self.ramht_register();
        let table = ((ramht >> 12) & 0x1F) << 12;
        let size = 1u32 << (((ramht >> 16) & 3) + 12);
        let mut any = None;
        let mut at = 0;
        while at < size {
            let (h, ctx) = (pramin(table + at), pramin(table + at + 4));
            if h == handle && ctx != 0 {
                let object = (ctx & 0xFFFF) << 4;
                if (ctx >> 24) & 0x1F == self.current_channel {
                    return Some(object);
                }
                any.get_or_insert(object);
            }
            at += 8;
        }
        any
    }

    /// The class (kind of engine object) behind a handle, from the object table; 0 if unknown.
    fn class_of(&self, handle: u32) -> u32 {
        self.find_object(handle).map_or(0, |o| self.reg(PRAMIN_BASE + o) & 0xFF)
    }

    /// Finds where the memory window ("context DMA" object) named by `handle` starts.
    ///
    /// The game builds a table of its chip objects in instance memory: a hash table
    /// (RAMHT) of (handle, where the object lives) pairs, whose position is in a
    /// register, and the objects themselves. A memory-window object is three words:
    /// flags and class, a limit, and the start address (with flag bits below 0x1000).
    /// Rather than reproduce the hash function, this scans the table for the handle.
    /// 0 when it can't be found (the start of RAM, which is also the common answer).
    /// `count` words of instance memory starting at byte `offset`, as hex text (for reports).
    pub fn pramin_words(&self, offset: u32, count: u32) -> Vec<String> {
        (0..count).map(|i| format!("{:x}", self.regs.get(&(PRAMIN_BASE + offset + i * 4)).copied().unwrap_or(0))).collect()
    }

    /// Every register that holds a value between `lo` and `hi`, in address order (for reports).
    pub fn registers_between(&self, lo: u32, hi: u32) -> Vec<(u32, u32)> {
        let mut v: Vec<(u32, u32)> = self.regs.iter().filter(|(&o, _)| o >= lo && o < hi).map(|(&o, &x)| (o, x)).collect();
        v.sort();
        v
    }

    /// A register's stored value (for reports).
    pub fn reg(&self, offset: u32) -> u32 {
        self.regs.get(&offset).copied().unwrap_or(0)
    }

    /// The RAMHT register (hash table position), for reports.
    pub fn ramht_register(&self) -> u32 {
        self.regs.get(&0x0000_2210).copied().unwrap_or(0)
    }

    /// The three words of the memory-window object behind `handle` (flags and adjust, limit, address
    /// and flags), for reports.
    pub fn dma_object_words(&self, handle: u32) -> Option<[u32; 3]> {
        let o = self.find_object(handle)?;
        Some([self.reg(PRAMIN_BASE + o), self.reg(PRAMIN_BASE + o + 4), self.reg(PRAMIN_BASE + o + 8)])
    }

    pub fn dma_base(&self, _mem: &dyn crate::memory::GuestMemory, handle: u32) -> u32 {
        if handle == 0 {
            return 0;
        }
        self.find_object(handle).map_or(0, |o| self.reg(PRAMIN_BASE + o + 8) & !0xFFF)
    }

    /// The image-blit engine (class 0x9F): copies a rectangle between the surfaces named in the 2D
    /// surface object. Methods: operation 0x2FC (3 = plain copy), source control point 0x300 and
    /// destination control point 0x304 (x | y << 16), size 0x308 (width | height << 16); writing the
    /// size starts the copy. This is how games put a finished picture on the screen.
    fn image_blit(&mut self, mem: &mut dyn crate::memory::GuestMemory, method: u32, data: u32) {
        match method {
            0x2FC => self.blit[0] = data,
            0x300 => self.blit[1] = data,
            0x304 => self.blit[2] = data,
            0x308 => {
                self.blit[3] = data;
                let s = &self.surf2d;
                let bpp = s.bytes_per_pixel();
                let (sx, sy, dx, dy) = (self.blit[1] & 0xFFFF, self.blit[1] >> 16, self.blit[2] & 0xFFFF, self.blit[2] >> 16);
                let (w, h) = (data & 0xFFFF, data >> 16);
                let mut row = vec![0u8; (w * bpp) as usize];
                for y in 0..h.min(4096) {
                    let from = 0x8000_0000u32.wrapping_add(s.src_offset).wrapping_add((sy + y) * s.src_pitch()).wrapping_add(sx * bpp);
                    let to = 0x8000_0000u32.wrapping_add(s.dst_offset).wrapping_add((dy + y) * s.dst_pitch()).wrapping_add(dx * bpp);
                    if mem.read(from, &mut row) {
                        mem.write(to, &row);
                    }
                }
                self.blits += 1;
            }
            _ => {}
        }
    }

    /// The memory-to-memory copy engine: games use it to move pictures (the back buffer to the front
    /// buffer, textures into place). Registers: source offset 0x30C, destination offset 0x310, source
    /// and destination pitch 0x314/0x318, bytes per line 0x31C, number of lines 0x320, format 0x324;
    /// writing 0x328 starts the copy. Offsets are physical addresses.
    fn copy_engine(&mut self, mem: &mut dyn crate::memory::GuestMemory, method: u32, data: u32) {
        let slot = match method {
            0x30C => 0,
            0x310 => 1,
            0x314 => 2,
            0x318 => 3,
            0x31C => 4,
            0x320 => 5,
            0x324 => 6,
            _ => 7,
        };
        if method != 0x328 {
            if slot < 7 {
                self.m2mf[slot] = data;
            }
            return;
        }
        let [src, dst, pitch_in, pitch_out, length, lines, _, _] = self.m2mf;
        let mut row = vec![0u8; length.min(1 << 16) as usize];
        for y in 0..lines.min(4096) {
            let from = 0x8000_0000u32.wrapping_add(src).wrapping_add(y.wrapping_mul(pitch_in));
            let to = 0x8000_0000u32.wrapping_add(dst).wrapping_add(y.wrapping_mul(pitch_out));
            if mem.read(from, &mut row) {
                mem.write(to, &row);
            }
        }
        self.copies += 1;
    }

    fn surface_field(&self, (mask, shift): (u32, u32)) -> u32 {
        (self.regs.get(&PGRAPH_SURFACE).copied().unwrap_or(0) & mask) >> shift
    }

    fn set_surface_field(&mut self, (mask, shift): (u32, u32), value: u32) {
        let old = self.regs.get(&PGRAPH_SURFACE).copied().unwrap_or(0);
        self.regs.insert(PGRAPH_SURFACE, (old & !mask) | ((value << shift) & mask));
    }

    /// `(index + 1) % modulo`, leaving an index alone if the modulo was never set.
    fn next_flip_index(&self, index: u32) -> u32 {
        match self.surface_field(SURFACE_MODULO) {
            0 => 0,
            modulo => (index + 1) % modulo,
        }
    }

    /// The flip-stall is over once the display side is not level with the 3D side
    /// (read index differs from write index).
    fn flip_stall_over(&self) -> bool {
        self.surface_field(SURFACE_READ) != self.surface_field(SURFACE_WRITE)
    }

    fn method(&mut self, mem: &mut dyn crate::memory::GuestMemory, channel: u32, subchannel: u32, method: u32, data: u32) {
        self.current_channel = channel;
        *self.method_counts.entry(method).or_insert(0) += 1;
        if self.commands.len() < 300 {
            self.commands.push((channel, method | (subchannel << 16), data));
        }
        if method == METHOD_SET_REFERENCE {
            // The reference value shows up where the game polls for it.
            self.regs.insert(USER_BASE + (channel << 16) + USER_REF, data);
        }
        // Subchannel 0 carries the 3D class in every command stream seen so far (the
        // others get the memory-copy and 2D-blit classes).
        // The memory windows vertex data is read through are looked up once per primitive run (a
        // lookup scans the object table, too slow to repeat for every indexed vertex).
        let class = self.subchannel_class[(channel as usize) & 31][(subchannel as usize) & 7];
        // A subchannel whose class could not be resolved is assumed to be the 3D engine if it is number 0.
        let is_3d = class == 0x97 || (class == 0 && subchannel == 0);
        if is_3d && ((method == crate::kelvin::SET_BEGIN_END && data != 0) || method == crate::kelvin::DRAW_ARRAYS) {
            self.kelvin.dma_a_base = self.dma_base(mem, self.kelvin.dma_a_handle());
            self.kelvin.dma_b_base = self.dma_base(mem, self.kelvin.dma_b_handle());
        }
        if is_3d && method == crate::kelvin::BACK_END_WRITE_SEMAPHORE_RELEASE {
            self.kelvin.semaphore_base = self.dma_base(mem, self.kelvin.semaphore_handle);
            if self.kelvin.semaphore_base >= 0x0400_0000 && self.bad_semaphore.is_none() {
                self.bad_semaphore = Some((channel, self.kelvin.semaphore_handle, self.dma_object_words(self.kelvin.semaphore_handle), self.find_object(self.kelvin.semaphore_handle)));
            }
        }
        // Method 0 on any subchannel binds an object to it; remember what kind it is.
        if method == 0 {
            let class = self.class_of(data);
            self.subchannel_class[(channel as usize) & 31][(subchannel as usize) & 7] = class;
        }
        *self.class_methods.entry((class, method)).or_insert(0) += 1;
        // Subchannel 0 is always the 3D engine in the streams seen; other subchannels are routed by
        // the class of the object bound to them.
        if (subchannel == 0 || class == 0x97) && method >= 0x100 {
            match method {
                0x120 => self.set_surface_field(SURFACE_READ, data),
                0x124 => self.set_surface_field(SURFACE_WRITE, data),
                0x128 => self.set_surface_field(SURFACE_MODULO, data),
                0x12C => {
                    let next = self.next_flip_index(self.surface_field(SURFACE_WRITE));
                    self.set_surface_field(SURFACE_WRITE, next);
                }
                0x130 => self.flip_stall_asked = true,
                0x100 if data != 0 => {
                    // The XDK's Direct3D uses a NO_OPERATION with a value as a call into the game's own
                    // interrupt handler (a "software method"): the chip records which method, channel and
                    // value, raises the PGRAPH error interrupt and holds the command stream until the handler
                    // has acknowledged it. Halo's handler does the display flips and fence bookkeeping.
                    self.regs.insert(PGRAPH_TRAPPED_ADDR, (channel << 20) | ((subchannel & 7) << 16) | (method & 0x1FFF));
                    self.regs.insert(PGRAPH_TRAPPED_DATA, data);
                    self.regs.insert(PGRAPH_NSOURCE, 1);
                    *self.regs.entry(PGRAPH_INTR).or_insert(0) |= PGRAPH_INTR_ERROR;
                    self.nop_asked = true;
                }
                _ => {}
            }
            self.kelvin.method(mem, method, data);
        } else if class == 0x39 {
            self.copy_engine(mem, method, data);
        } else if class == 0x62 {
            self.surf2d.set(method, data);
        } else if class == 0x9F {
            self.image_blit(mem, method, data);
        }
    }

    /// The picture the display is currently showing, read out of memory: the address
    /// the display scans out of (PCRTC start), or failing that the last render target.
    pub fn frame(&self, mem: &dyn crate::memory::GuestMemory, display: Option<(u32, u32)>) -> Option<xbcl_common::Frame> {
        let shown = self.regs.get(&0x0060_0800).copied().unwrap_or(0);
        // Prefer what the display hardware is told to scan out; the game also tells the kernel
        // (AvSetDisplayMode) where its frame buffer is, which is the fallback. Only when neither is
        // known is the last render target shown.
        // Anti-aliased rendering draws into a surface twice the display size. Games then show it by a
        // path not modelled yet, so when the display buffer is still empty, show that surface
        // averaged down 2x2 (the same picture a resolve would give).
        if let Some((fb, pitch)) = display {
            let blank = self.kelvin.read_frame_as(mem, crate::kelvin::ColorFormat::R5G6B5, fb & 0x03FF_FFFF, pitch, 640, 480).is_none_or(|f| f.rgba.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]));
            let (_, _, w, h) = self.kelvin.last_target;
            if blank && w >= 1280 && h >= 960 {
                if let Some(big) = self.kelvin.presented.clone() {
                    let mut rgba = Vec::with_capacity(640 * 480 * 4);
                    for y in 0..480usize {
                        for x in 0..640usize {
                            for c in 0..4 {
                                let at = |dx: usize, dy: usize| u32::from(big.rgba[(((2 * y + dy) * w as usize) + 2 * x + dx) * 4 + c]);
                                rgba.push(((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1)) / 4) as u8);
                            }
                        }
                    }
                    return Some(xbcl_common::Frame { width: 640, height: 480, rgba });
                }
            }
        }
        if shown == 0 {
            if let Some((fb, pitch)) = display {
                // The pixel size follows from the pitch for a 640-wide picture: 2 bytes means 16-bit colour.
                let format = if pitch <= 640 * 2 { crate::kelvin::ColorFormat::R5G6B5 } else { crate::kelvin::ColorFormat::X8R8G8B8 };
                return self.kelvin.read_frame_as(mem, format, fb & 0x03FF_FFFF, pitch, 640, 480);
            }
        }
        let offset = if shown != 0 { shown & 0x03FF_FFFF } else { self.kelvin.color_offset };
        let (w, h) = match self.kelvin.size() {
            (0, _) | (_, 0) => (640, 480),
            size => size,
        };
        let pitch = if self.kelvin.pitch != 0 { self.kelvin.pitch } else { w * self.kelvin.color_format().bytes_per_pixel() };
        self.kelvin.read_frame(mem, offset, pitch, w, h)
    }

    /// The display has reached the start of the vertical blank: raises that interrupt.
    /// Returns whether the chip's interrupt line is now asserted (some engine has an
    /// enabled, pending interrupt) so the caller knows to run the game's handler.
    pub fn vblank(&mut self) -> bool {
        *self.regs.entry(0x0060_0100).or_insert(0) |= 1;
        // The master enable (PMC_INTR_EN_0, 0x140) gates every interrupt: until the game turns
        // it on, the line stays low even though the display's own flag is set.
        self.regs.get(&0x0000_0140).copied().unwrap_or(0) != 0 && self.register(PMC_INTR_0) != 0
    }

    /// The interrupt registers as a list of (name, value): master enable and pending, then the display's
    /// status and enable. For the report, when a game is waiting on an interrupt that doesn't come.
    pub fn interrupt_state(&self) -> Vec<(&'static str, u32)> {
        let raw = |o: u32| self.regs.get(&o).copied().unwrap_or(0);
        vec![("PMC_INTR_EN", raw(0x140)), ("PMC_INTR", self.register(PMC_INTR_0)), ("PCRTC_INTR", raw(0x0060_0100)), ("PCRTC_EN", raw(0x0060_0140)), ("PGRAPH_INTR", raw(0x0040_0100)), ("PGRAPH_EN", raw(0x0040_0140))]
    }

    /// The `n` registers touched most often, busiest first: a game stuck
    /// waiting on the chip shows up here as one register with a huge count.
    pub fn busiest(&self, n: usize) -> Vec<(u32, u64)> {
        let mut all: Vec<_> = self.counts.iter().map(|(&o, &c)| (o, c)).collect();
        all.sort_by_key(|&(o, c)| (std::cmp::Reverse(c), o));
        all.truncate(n);
        all
    }

    fn record(&mut self, access: Access) {
        self.accesses += 1;
        *self.counts.entry(access.offset & !3).or_insert(0) += 1;
        if self.recent.len() == 24 {
            self.recent.pop_front();
        }
        self.recent.push_back(access);
        if self.trace.len() < TRACE_LIMIT {
            self.trace.push(access);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_sixteen_megabytes_at_fd000000() {
        assert!(is_gpu_address(0xFD00_0000));
        assert!(is_gpu_address(0xFDFF_FFFF));
        assert!(!is_gpu_address(0xFCFF_FFFF));
        assert!(!is_gpu_address(0xFE00_0000));
    }

    #[test]
    fn the_chip_identifies_itself() {
        let mut gpu = Nv2a::new();
        assert_eq!(gpu.read(MMIO_BASE, 4), 0x02A0_00A1);
        assert_eq!(gpu.read(MMIO_BASE + 0x1800, 2), 0x10DE, "vendor id, half-word read");
        assert_eq!(gpu.read(MMIO_BASE + 0x1802, 2), 0x02A0, "device id, upper half");
    }

    #[test]
    fn written_registers_read_back_and_partial_writes_merge() {
        let mut gpu = Nv2a::new();
        gpu.write(MMIO_BASE + 0x2500, 4, 0x1122_3344);
        gpu.write(MMIO_BASE + 0x2501, 1, 0xAA);
        assert_eq!(gpu.read(MMIO_BASE + 0x2500, 4), 0x1122_AA44);
        assert_eq!(gpu.read(MMIO_BASE + 0x2503, 1), 0x11);
    }

    #[test]
    fn a_cache_flush_request_completes_immediately() {
        let mut gpu = Nv2a::new();
        gpu.write(MMIO_BASE + PFB_WBC, 4, PFB_WBC_FLUSH);
        assert_eq!(gpu.read(MMIO_BASE + PFB_WBC, 4) & PFB_WBC_FLUSH, 0);
    }

    #[test]
    fn kicked_commands_are_read_and_set_reference_reaches_the_register() {
        use crate::memory::{FlatMemory, GuestMemory};
        let mut mem = FlatMemory::new(0x1000, 0x100);
        // header: 1 word, subchannel 0, method 0x50; data 0xCAFE
        mem.write_u32(0x1000, (1 << 18) | 0x50);
        mem.write_u32(0x1004, 0xCAFE);
        // header: 2 increasing words, subchannel 1, method 0x100; data 7, 8
        mem.write_u32(0x1008, (2 << 18) | (1 << 13) | 0x100);
        mem.write_u32(0x100C, 7);
        mem.write_u32(0x1010, 8);
        let mut gpu = Nv2a::new();
        gpu.write(MMIO_BASE + 0x80_0040, 4, 0x14);
        gpu.execute(&mut mem, 0x1000);
        assert_eq!(gpu.read(MMIO_BASE + 0x80_0048, 4), 0xCAFE);
        assert_eq!(gpu.commands, vec![(0, 0x50, 0xCAFE), (0, 0x1_0100, 7), (0, 0x1_0104, 8)]);
        assert_eq!(gpu.method_counts[&0x104], 1);
    }

    #[test]
    fn jumps_and_returns_redirect_the_reader() {
        use crate::memory::{FlatMemory, GuestMemory};
        let mut mem = FlatMemory::new(0x1000, 0x100);
        mem.write_u32(0x1000, 0x2000_0000 | 0x20); // jump to offset 0x20
        mem.write_u32(0x1020, (1 << 18) | 0x50);
        mem.write_u32(0x1024, 0x77);
        let mut gpu = Nv2a::new();
        gpu.write(MMIO_BASE + 0x80_0040, 4, 0x28);
        gpu.execute(&mut mem, 0x1000);
        assert_eq!(gpu.read(MMIO_BASE + 0x80_0048, 4), 0x77);
    }

    #[test]
    fn the_command_processor_catches_up_instantly() {
        use crate::memory::FlatMemory;
        let mut gpu = Nv2a::new();
        let mut mem = FlatMemory::new(0x1000, 0x200);
        gpu.write(MMIO_BASE + 0x80_0040, 4, 0x40);
        gpu.write(MMIO_BASE + 0x81_0040, 4, 0x20);
        gpu.execute(&mut mem, 0x1000);
        assert_eq!(gpu.read(MMIO_BASE + 0x80_0044, 4), 0x40, "GET reaches PUT on channel 0 once the buffer has been run");
        assert_eq!(gpu.read(MMIO_BASE + 0x81_0044, 4), 0x20, "and on channel 1");
    }

    #[test]
    fn interrupt_status_registers_clear_when_acknowledged() {
        let mut gpu = Nv2a::new();
        // A set bit can only appear from inside the chip; model that with a direct poke.
        gpu.regs.insert(0x40_0100, 0x1010);
        assert_eq!(gpu.read(MMIO_BASE + 0x40_0100, 4), 0x1010);
        gpu.write(MMIO_BASE + 0x40_0100, 4, 0x1000);
        assert_eq!(gpu.read(MMIO_BASE + 0x40_0100, 4), 0x0010, "only the acknowledged bit cleared");
    }

    #[test]
    fn the_command_processor_reports_idle() {
        let mut gpu = Nv2a::new();
        assert_eq!(gpu.read(MMIO_BASE + PFIFO_CACHE1_STATUS, 4) & 0x10, 0x10);
        assert_eq!(gpu.read(MMIO_BASE + PFIFO_RUNOUT_STATUS, 4) & 0x10, 0x10);
        gpu.write(MMIO_BASE + PFIFO_CACHE1_DMA_PUSH, 4, 0x10);
        assert_eq!(gpu.read(MMIO_BASE + PFIFO_CACHE1_DMA_PUSH, 4) & 0x10, 0, "never busy");
    }

    #[test]
    fn a_vertical_blank_raises_the_master_interrupt_only_when_enabled() {
        let mut gpu = Nv2a::new();
        assert!(!gpu.vblank(), "not enabled: no interrupt");
        gpu.write(MMIO_BASE + 0x60_0140, 4, 1); // enable the display's vblank interrupt
        assert!(!gpu.vblank(), "the master enable is still off");
        gpu.write(MMIO_BASE + 0x140, 4, 1);
        assert!(gpu.vblank());
        assert_eq!(gpu.read(MMIO_BASE + PMC_INTR_0, 4) >> 24, 1);
        gpu.write(MMIO_BASE + 0x60_0100, 4, 1); // acknowledged
        assert_eq!(gpu.read(MMIO_BASE + PMC_INTR_0, 4), 0);
    }

    #[test]
    fn the_timer_runs() {
        let mut gpu = Nv2a::new();
        let a = gpu.read(MMIO_BASE + PTIMER_TIME_0, 4);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = gpu.read(MMIO_BASE + PTIMER_TIME_0, 4);
        assert!(b > a);
        assert_eq!(b & 0x1F, 0);
    }

    #[test]
    fn accesses_are_recorded_for_the_report() {
        let mut gpu = Nv2a::new();
        gpu.write(MMIO_BASE + 4, 4, 7);
        gpu.read(MMIO_BASE + 4, 4);
        assert_eq!(gpu.accesses, 2);
        assert_eq!(gpu.trace[0], Access { offset: 4, size: 4, value: 7, write: true });
    }
}

/// The 2D surface object (class 0x62): the source and destination of blits.
#[derive(Debug, Default, Clone, Copy)]
struct Surface2d {
    color_format: u32,
    pitch: u32,
    src_offset: u32,
    dst_offset: u32,
}

impl Surface2d {
    fn set(&mut self, method: u32, data: u32) {
        match method {
            0x300 => self.color_format = data,
            0x304 => self.pitch = data, // source pitch in the low half, destination pitch in the high half
            0x308 => self.src_offset = data,
            0x30C => self.dst_offset = data,
            _ => {}
        }
    }
    fn src_pitch(&self) -> u32 {
        self.pitch & 0xFFFF
    }
    fn dst_pitch(&self) -> u32 {
        self.pitch >> 16
    }
    fn bytes_per_pixel(&self) -> u32 {
        match self.color_format {
            1 => 1,
            4 | 5 => 2, // R5G6B5 (and X1R5G5B5)
            _ => 4,
        }
    }
}
