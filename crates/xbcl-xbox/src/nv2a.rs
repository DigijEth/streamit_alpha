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
const PFB_WBC: u32 = 0x0010_0410;
const PFB_WBC_FLUSH: u32 = 0x0001_0000;
/// The per-channel control blocks (PFIFO "USER" area), and the offset of PUT inside each.
const USER_BASE: u32 = 0x0080_0000;
const USER_END: u32 = 0x00A0_0000;
const USER_DMA_PUT: u32 = 0x40;
const PTIMER_NUMERATOR: u32 = 0x0000_9200;
const PTIMER_DENOMINATOR: u32 = 0x0000_9210;
const PTIMER_TIME_0: u32 = 0x0000_9400;
const PTIMER_TIME_1: u32 = 0x0000_9410;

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
        Self { regs: HashMap::new(), started: Instant::now(), trace: Vec::new(), accesses: 0, counts: HashMap::new() }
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
            PMC_INTR_0 => 0,
            // PCI header mirror: vendor 0x10DE (NVIDIA), device 0x02A0.
            PBUS_PCI_NV_0 => 0x02A0_10DE,
            // Framebuffer memory: 64 MB of unified memory (assumed encoding).
            PFB_CFG0 => 0x0000_0003,
            PFB_CSTATUS => 64 * 1024 * 1024,
            // A flush finishes the instant it is asked for, so the busy bit never reads back set.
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
        let old = self.regs.get(&aligned).copied().unwrap_or(0);
        self.regs.insert(aligned, (old & !mask) | ((value << shift) & mask));
        // The command processor. Each of the 32 channels has a control block at
        // 0x800000 + channel * 0x10000; the game fills a command buffer in memory,
        // then moves PUT (+0x40) to the end of what it wrote and waits for GET
        // (+0x44) to catch up. For now the chip "executes" a buffer by taking it
        // in instantly: GET jumps to PUT. Real command execution comes next, and
        // will read the buffer between the old GET and the new PUT.
        if (USER_BASE..USER_END).contains(&aligned) && aligned & 0xFFFF == USER_DMA_PUT {
            self.regs.insert(aligned + 4, self.regs[&aligned]);
        }
        self.record(Access { offset, size, value, write: true });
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
    fn the_command_processor_catches_up_instantly() {
        let mut gpu = Nv2a::new();
        gpu.write(MMIO_BASE + 0x80_0040, 4, 0x1234);
        assert_eq!(gpu.read(MMIO_BASE + 0x80_0044, 4), 0x1234, "GET follows PUT on channel 0");
        gpu.write(MMIO_BASE + 0x81_0040, 4, 0x99);
        assert_eq!(gpu.read(MMIO_BASE + 0x81_0044, 4), 0x99, "and on channel 1");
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
