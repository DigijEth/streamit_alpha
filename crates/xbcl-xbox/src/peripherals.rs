//! The rest of the Xbox's memory-mapped hardware (everything but the GPU):
//! the two USB host controllers the controller ports hang off, plus the
//! audio, network and system-controller windows.
//!
//! The USB controllers are OHCI, a public standard: a block of registers a
//! driver pokes to reset the controller, set up its schedules and look at
//! its root-hub ports. This model is enough for a game's input library to
//! start up and find that **no device is plugged in**; feeding it a
//! gamepad is the next job and slots in at the root-hub port registers.
//!
//! Every other window is a plain register file (writes are remembered, reads
//! return them, unwritten registers read 0), with every access recorded, so
//! a report shows what the game wanted from hardware not modelled yet.

use std::collections::HashMap;

/// USB host controller 0 and 1 (each 4 KB, each with two root-hub ports).
pub const OHCI0_BASE: u32 = 0xFED0_0000;
pub const OHCI1_BASE: u32 = 0xFED0_8000;
const OHCI_SIZE: u32 = 0x1000;

/// Whether `addr` is in a hardware window this module answers for: the audio
/// processor (0xFE800000), the AC'97 codec (0xFEC00000), USB, or the network
/// chip (0xFEF00000).
pub fn is_peripheral_address(addr: u32) -> bool {
    matches!(addr >> 20, 0xFE8 | 0xFEC | 0xFED | 0xFEF)
}

const AC97_GLOBAL_STATUS: u32 = 0xFEC0_0130;
const AC97_POWER_STATUS: u32 = 0xFEC0_0024; // the 16-bit register at +0x26 sits in this word
/// See the note where it is read.
const APU_FRONT_END_STATUS: u32 = 0xFE82_0010;
/// The audio chip's interrupt status (write 1 to clear) and enable registers (NV_PAPU_ISTS / NV_PAPU_IEN).
const APU_ISTS: u32 = 0xFE80_1000;
const APU_IEN: u32 = 0xFE80_1004;
/// Status bit 0 is "some enabled interrupt is pending". Bit 4 is the front end's *trap* (the driver
/// asks for it and then reads why), bit 5 a notify and bit 6 a voice event. Nothing raises them yet:
/// they are never periodic, so the audio chip stays quiet until a model of the front end exists.
const APU_ISTS_GLOBAL: u32 = 1;
pub const APU_ISTS_FRONT_END_TRAP: u32 = 1 << 4;

// OHCI register offsets (from the OpenHCI specification).
const HC_REVISION: u32 = 0x00;
const HC_CONTROL: u32 = 0x04;
const HC_COMMAND_STATUS: u32 = 0x08;
const HC_INTERRUPT_STATUS: u32 = 0x0C;
const HC_INTERRUPT_ENABLE: u32 = 0x10;
const HC_INTERRUPT_DISABLE: u32 = 0x14;
const HC_FM_INTERVAL: u32 = 0x34;
const HC_RH_DESCRIPTOR_A: u32 = 0x48;
const HC_RH_PORT_STATUS: u32 = 0x54; // first of the per-port registers

/// "Host controller reset" in HcCommandStatus: self-clearing.
const HCR: u32 = 1;

/// The controller registers (OpenHCI specification), as a view onto [`crate::usb::Ohci`].
fn ohci_read(o: &crate::usb::Ohci, offset: u32) -> u32 {
    match offset {
        HC_REVISION => 0x10, // OHCI 1.0
        HC_CONTROL => o.control,
        HC_COMMAND_STATUS => o.command_status,
        HC_INTERRUPT_STATUS => o.interrupt_status,
        HC_INTERRUPT_ENABLE | HC_INTERRUPT_DISABLE => o.interrupt_enable,
        0x18 => o.hcca,
        0x20 => o.control_head,
        0x28 => o.bulk_head,
        HC_FM_INTERVAL => o.fm_interval,
        0x3C => u32::from(o.frame),
        // Two downstream ports, power switched per port.
        HC_RH_DESCRIPTOR_A => 0x0000_0202,
        0x54 => o.port_status[0],
        0x58 => o.port_status[1],
        _ => 0,
    }
}

fn ohci_write(o: &mut crate::usb::Ohci, offset: u32, value: u32) {
    match offset {
        HC_CONTROL => o.control = value,
        HC_COMMAND_STATUS => {
            // A controller reset finishes at once; the list-filled bits are only hints to us.
            o.command_status = value & !HCR;
            if value & HCR != 0 {
                o.control = 0;
            }
        }
        HC_INTERRUPT_ENABLE => o.interrupt_enable |= value,
        HC_INTERRUPT_DISABLE => o.interrupt_enable &= !value,
        HC_INTERRUPT_STATUS => o.interrupt_status &= !value, // write 1 to acknowledge
        0x18 => o.hcca = value,
        0x20 => o.control_head = value,
        0x28 => o.bulk_head = value,
        HC_FM_INTERVAL => o.fm_interval = value,
        0x54 => o.write_port(0, value),
        0x58 => o.write_port(1, value),
        _ => {}
    }
}

/// One recorded access, for the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub addr: u32,
    pub size: u8,
    pub value: u32,
    pub write: bool,
}

#[derive(Debug)]
pub struct Peripherals {
    pub usb: [crate::usb::Ohci; 2],
    plain: HashMap<u32, u32>,
    pub trace: Vec<Access>,
    /// The audio chip's (0xFE800000) accesses, in order, for working out what a game's audio start-up is waiting for.
    pub apu_trace: Vec<Access>,
    /// Milliseconds of audio engine time run.
    pub audio_ticks: u64,
    /// Which of the audio chip's interrupts are pending (NV_PAPU_ISTS, without the derived global bit).
    apu_pending: u32,
    identity: Vec<(u32, u32)>,
    pub accesses: u64,
    pub counts: HashMap<u32, u64>,
    /// The most recent accesses (a ring), for when a game is stuck on one.
    pub recent: std::collections::VecDeque<Access>,
}

const TRACE_LIMIT: usize = 100;
const APU_TRACE_LIMIT: usize = 3000;

impl Peripherals {
    pub fn new() -> Self {
        Self {
            // An Xbox controller is plugged into the first port of the first controller.
            usb: [crate::usb::Ohci::new(true), crate::usb::Ohci::new(false)],
            plain: HashMap::new(),
            trace: Vec::new(),
            apu_trace: Vec::new(),
            accesses: 0,
            audio_ticks: 0,
            apu_pending: 0,
            identity: Vec::new(),
            counts: HashMap::new(),
            recent: std::collections::VecDeque::new(),
        }
    }

    /// The registers touched most often, busiest first (a polling loop shows up here).
    pub fn busiest(&self, n: usize) -> Vec<(u32, u64)> {
        let mut all: Vec<_> = self.counts.iter().map(|(&a, &c)| (a, c)).collect();
        all.sort_by_key(|&(a, c)| (std::cmp::Reverse(c), a));
        all.truncate(n);
        all
    }

    /// Runs one millisecond of both USB controllers against the game's memory (walking
    /// their transfer lists), and says which are now raising their interrupt line.
    pub fn process_usb(&mut self, mem: &mut dyn crate::memory::GuestMemory) -> [bool; 2] {
        let mut asserted = [false; 2];
        for (i, hc) in self.usb.iter_mut().enumerate() {
            hc.process(mem);
            asserted[i] = hc.interrupt_asserted();
        }
        asserted
    }

    /// Address ranges where "physical" and game addresses are the same number (the image, the pool,
    /// general virtual memory), for the USB controllers' memory access.
    pub fn set_identity_ranges(&mut self, ranges: Vec<(u32, u32)>) {
        self.identity = ranges.clone();
        for hc in &mut self.usb {
            hc.identity = ranges.clone();
        }
    }

    /// Runs one millisecond of the AC'97 "PCM out" DMA engine (the interface the audio chip's output
    /// goes through). The game hands it a ring of up to 32 buffers (a "buffer descriptor list" in
    /// memory); the engine plays them in order at 48 kHz, tracks its position, and reports a buffer
    /// finishing or the list running out, with an interrupt when the game asked for one. Returns
    /// whether the interrupt line is raised. The samples played are appended to `audio_out`.
    /// Register layout (the PCM-out block at +0x110) is the Intel AC'97 bus-master standard.
    pub fn process_audio(&mut self, mem: &mut dyn crate::memory::GuestMemory) -> bool {
        const BASE: u32 = 0xFEC0_0110;
        let get = |s: &Self, off: u32| s.plain.get(&(BASE + off)).copied().unwrap_or(0);
        let (bdbar, w1, w2) = (get(self, 0), get(self, 4), get(self, 8));
        let (mut civ, lvi, mut sr) = (w1 & 0xFF, (w1 >> 8) & 0xFF, (w1 >> 16) & 0xFFFF);
        let (mut picb, cr) = (w2 & 0xFFFF, w2 >> 24);
        if cr & 1 == 0 || bdbar == 0 {
            sr |= 1; // DMA controller halted
        } else {
            sr &= !1;
            // 48 stereo samples pass each millisecond; a fresh buffer is loaded when the last one ended.
            let mut budget = 48u32;
            while budget > 0 {
                if picb == 0 {
                    let entry = self.phys(bdbar.wrapping_add(8 * civ));
                    let (Some(_ptr), Some(ctl)) = (mem.read_u32(entry), mem.read_u32(entry + 4)) else { break };
                    picb = ctl & 0xFFFF; // length in samples (two channels per sample slot pair)
                    if picb == 0 {
                        picb = 0x10000 / 2;
                    }
                }
                let step = budget.min(picb);
                picb -= step;
                budget -= step;
                if picb == 0 {
                    let entry = self.phys(bdbar.wrapping_add(8 * civ));
                    let ctl = mem.read_u32(entry + 4).unwrap_or(0);
                    if ctl & (1 << 31) != 0 {
                        sr |= 1 << 3; // buffer completion (IOC) status
                    }
                    if civ == lvi {
                        sr |= (1 << 2) | 1; // last valid buffer done, controller halts
                        self.plain.insert(BASE + 8, picb | (get(self, 8) & 0x00FF_0000) | ((cr & !1) << 24));
                        break;
                    }
                    civ = (civ + 1) & 31;
                }
            }
        }
        self.plain.insert(BASE + 4, civ | (lvi << 8) | (sr << 16));
        let cr_now = self.plain.get(&(BASE + 8)).copied().unwrap_or(w2) >> 24;
        let keep = self.plain.get(&(BASE + 8)).copied().unwrap_or(w2) & 0x00FF_0000;
        self.plain.insert(BASE + 8, picb | keep | (cr_now << 24));
        self.audio_ticks += 1;
        (sr & (1 << 3) != 0 && cr_now & (1 << 3) != 0) || (sr & (1 << 2) != 0 && cr_now & (1 << 2) != 0)
    }

    /// The PCM-out registers as (list base, current index, last valid index, status, control), for reports.
    pub fn audio_state(&self) -> (u32, u32, u32, u32, u32) {
        let g = |o: u32| self.plain.get(&(0xFEC0_0110 + o)).copied().unwrap_or(0);
        (g(0), g(4) & 0xFF, (g(4) >> 8) & 0xFF, (g(4) >> 16) & 0xFFFF, g(8) >> 24)
    }

    /// A physical address as an address in this process (see the USB controllers' equivalent).
    fn phys(&self, p: u32) -> u32 {
        if p >= 0x8000_0000 || self.identity.iter().any(|&(s, e)| p >= s && p < e) { p } else { 0x8000_0000 + p }
    }

    /// Sets what the plugged-in gamepad reports.
    pub fn set_pad(&mut self, pad: crate::usb::Pad) {
        self.usb[0].set_pad(pad);
    }

    /// Which USB controller and register offset this address is, if it is one.
    fn usb(addr: u32) -> Option<(usize, u32)> {
        if (OHCI0_BASE..OHCI0_BASE + OHCI_SIZE).contains(&addr) {
            Some((0, addr - OHCI0_BASE))
        } else if (OHCI1_BASE..OHCI1_BASE + OHCI_SIZE).contains(&addr) {
            Some((1, addr - OHCI1_BASE))
        } else {
            None
        }
    }

    pub fn read(&mut self, addr: u32, size: u8) -> u32 {
        let aligned = addr & !3;
        let shift = (addr & 3) * 8;
        let whole = match Self::usb(aligned) {
            Some((n, off)) => ohci_read(&self.usb[n], off),
            // The audio chip's front-end processor: DirectSound's start-up spins on this
            // until it reads 0x20 or more (the front end has finished booting), and later
            // compares it (divided by 4) with three times a voice count, so it also stands
            // for "free room in the command queue" and has to be big. We
            // report it already well past that. (The register's meaning is inferred
            // from that loop, not documented.)
            None if aligned == APU_FRONT_END_STATUS => 0x1000,
            None if aligned == APU_ISTS => self.apu_status(),
            // The AC'97 audio codec: "primary codec ready" in the global status register
            // (bit 8), and "all sections ready" (low four bits) in the codec's power
            // status register. DirectSound waits for both before it will start.
            None if aligned == AC97_GLOBAL_STATUS => self.plain.get(&aligned).copied().unwrap_or(0) | 0x100,
            None if aligned == AC97_POWER_STATUS => 0x000F_0000, // the register is the upper half of this word
            None => self.plain.get(&aligned).copied().unwrap_or(0),
        } >> shift;
        let value = match size {
            1 => whole & 0xFF,
            2 => whole & 0xFFFF,
            _ => whole,
        };
        self.record(Access { addr, size, value, write: false });
        value
    }

    pub fn write(&mut self, addr: u32, size: u8, value: u32) {
        let aligned = addr & !3;
        let shift = (addr & 3) * 8;
        let mask = match size {
            1 => 0xFFu32,
            2 => 0xFFFF,
            _ => 0xFFFF_FFFF,
        } << shift;
        let merged = |old: u32| (old & !mask) | ((value << shift) & mask);
        match Self::usb(aligned) {
            Some((n, off)) => {
                // OHCI registers are 32-bit; the library always writes whole words.
                ohci_write(&mut self.usb[n], off, value);
            }
            // Writing a 1 to a status bit acknowledges (clears) it; the value is never stored.
            None if aligned == APU_ISTS => self.apu_pending &= !((value << shift) & mask),
            None => {
                let old = self.plain.get(&aligned).copied().unwrap_or(0);
                let mut new = merged(old);
                // The AC'97 bus-master control registers (one each for audio in, audio
                // out, microphone and digital out, at +0x0B, +0x1B, +0x2B and +0x7B of the 0xFEC00100 block)
                // have a "reset registers" bit (bit 1) that the hardware clears when the
                // reset is done. Games write it and spin until it drops.
                // The PCM-out status register (upper half of this word) clears bits written as 1; the
                // current-buffer index (low byte) is read-only; the last-valid index is plain.
                if aligned == 0xFEC0_0114 {
                    let written_sr = ((value << shift) & mask) >> 16;
                    let sr = (old >> 16) & !(written_sr & 0x1C);
                    let lvi_part = if mask & 0xFF00 != 0 { merged(old) & 0xFF00 } else { old & 0xFF00 };
                    new = (old & 0xFF) | lvi_part | (sr << 16);
                }
                if matches!(aligned, 0xFEC0_0108 | 0xFEC0_0118 | 0xFEC0_0128 | 0xFEC0_0178) {
                    new &= !(0x02 << 24);
                }
                self.plain.insert(aligned, new);
            }
        }
        self.record(Access { addr, size, value, write: true });
    }

    /// NV_PAPU_ISTS as the game reads it: the pending bits, plus bit 0 when any of them is also enabled.
    fn apu_status(&self) -> u32 {
        let enabled = self.plain.get(&APU_IEN).copied().unwrap_or(0);
        self.apu_pending | if self.apu_pending & enabled & !APU_ISTS_GLOBAL != 0 { APU_ISTS_GLOBAL } else { 0 }
    }

    /// Marks one of the audio chip's interrupts pending (`APU_ISTS_*`).
    pub fn raise_apu(&mut self, bit: u32) {
        self.apu_pending |= bit;
    }

    /// Whether the audio chip's interrupt line is asserted: something is pending and enabled.
    /// Called every millisecond; the runner then runs the game's handler.
    pub fn process_apu(&mut self) -> bool {
        let enabled = self.plain.get(&APU_IEN).copied().unwrap_or(0);
        self.apu_pending & enabled & !APU_ISTS_GLOBAL != 0
    }

    fn record(&mut self, a: Access) {
        self.accesses += 1;
        *self.counts.entry(a.addr & !3).or_insert(0) += 1;
        if self.recent.len() == 16 {
            self.recent.pop_front();
        }
        self.recent.push_back(a);
        if self.trace.len() < TRACE_LIMIT {
            self.trace.push(a);
        }
        if a.addr >> 19 == 0xFE8_00000u32 >> 19 && self.apu_trace.len() < APU_TRACE_LIMIT {
            self.apu_trace.push(a);
            // `XBCL_APU_TRACE=<file>` also writes each one out as it happens (the report can't always get at this).
            if let Some(path) = std::env::var_os("XBCL_APU_TRACE") {
                use std::io::Write;
                match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                    Ok(mut f) => {
                        let _ = writeln!(f, "{} {:#010x} {:#x}", if a.write { "w" } else { "r" }, a.addr, a.value);
                    }
                    Err(e) if self.apu_trace.len() == 1 => eprintln!("can't write the audio trace to {}: {e}", path.to_string_lossy()),
                    Err(_) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_audio_chip_raises_an_interrupt_only_when_enabled_and_a_write_of_one_acknowledges() {
        let mut p = Peripherals::new();
        p.raise_apu(APU_ISTS_FRONT_END_TRAP);
        assert!(!p.process_apu(), "not enabled yet");
        assert_eq!(p.read(APU_ISTS, 4), APU_ISTS_FRONT_END_TRAP, "pending, but no global bit without the enable");
        p.write(APU_IEN, 4, 0x11);
        assert!(p.process_apu());
        let status = p.read(APU_ISTS, 4);
        assert_eq!(status, APU_ISTS_GLOBAL | APU_ISTS_FRONT_END_TRAP);
        p.write(APU_ISTS, 4, status); // acknowledge what was seen
        assert_eq!(p.read(APU_ISTS, 4), 0);
        assert!(!p.process_apu());
    }

    #[test]
    fn the_windows_are_recognised() {
        assert!(is_peripheral_address(0xFED0_0000));
        assert!(is_peripheral_address(0xFED0_8054));
        assert!(is_peripheral_address(0xFE80_0000));
        assert!(!is_peripheral_address(0xFD00_0000));
        assert!(!is_peripheral_address(0x0001_0000));
    }

    #[test]
    fn a_usb_controller_identifies_itself_and_shows_the_plugged_in_controller() {
        let mut p = Peripherals::new();
        assert_eq!(p.read(OHCI0_BASE, 4), 0x10);
        assert_eq!(p.read(OHCI0_BASE + 0x48, 4) & 0xFF, 2, "two ports");
        assert_eq!(p.read(OHCI0_BASE + 0x54, 4) & 1, 1, "port 1 of controller 0: the pad is connected");
        assert_eq!(p.read(OHCI0_BASE + 0x58, 4), 0, "port 2: nothing");
        assert_eq!(p.read(OHCI1_BASE + 0x54, 4), 0, "controller 1: nothing");
    }

    #[test]
    fn a_controller_reset_completes_at_once() {
        let mut p = Peripherals::new();
        p.write(OHCI0_BASE + 0x08, 4, 1);
        assert_eq!(p.read(OHCI0_BASE + 0x08, 4) & 1, 0);
    }

    #[test]
    fn interrupt_enable_and_disable_work_as_a_pair() {
        let mut p = Peripherals::new();
        p.write(OHCI0_BASE + 0x10, 4, 0b0110);
        p.write(OHCI0_BASE + 0x14, 4, 0b0010);
        assert_eq!(p.read(OHCI0_BASE + 0x10, 4), 0b0100);
    }

    #[test]
    fn the_audio_front_end_reports_booted() {
        let mut p = Peripherals::new();
        assert!(p.read(0xFE82_0010, 4) >= 0x20);
    }

    #[test]
    fn the_audio_reset_bit_clears_itself() {
        let mut p = Peripherals::new();
        p.write(0xFEC0_011B, 1, 0x02); // reset registers, on the "audio out" control
        assert_eq!(p.read(0xFEC0_011B, 1) & 0x02, 0);
    }

    #[test]
    fn the_pcm_out_engine_plays_a_buffer_list_and_interrupts() {
        use crate::memory::{FlatMemory, GuestMemory};
        let mut mem = FlatMemory::new(0xFE00_0000, 0x1000);
        let mut p = Peripherals::new();
        // two buffers of 96 samples (2 ms each); the second ends the list and asks for an interrupt
        mem.write_u32(0xFE00_0000, 0x1000);
        mem.write_u32(0xFE00_0004, 96);
        mem.write_u32(0xFE00_0008, 0x2000);
        mem.write_u32(0xFE00_000C, (1 << 31) | 96);
        p.write(0xFEC0_0110, 4, 0xFE00_0000); // list base
        p.write(0xFEC0_0115, 1, 1); // last valid index = 1
        p.write(0xFEC0_011B, 1, 0x09); // run + interrupt on completion
        let mut raised = false;
        for _ in 0..4 {
            raised |= p.process_audio(&mut mem);
        }
        assert!(raised);
        let status = p.read(0xFEC0_0116, 2);
        assert!(status & 0x08 != 0 && status & 0x04 != 0, "completion and last-buffer flags: {status:#x}");
        p.write(0xFEC0_0116, 2, 0x1C); // acknowledge
        assert_eq!(p.read(0xFEC0_0116, 2) & 0x1C, 0);
    }

    #[test]
    fn the_audio_codec_reports_ready() {
        let mut p = Peripherals::new();
        assert_eq!(p.read(0xFEC0_0130, 4) & 0x100, 0x100);
        assert_eq!(p.read(0xFEC0_0026, 2) & 0xF, 0xF);
    }

    #[test]
    fn other_windows_are_remembered_registers() {
        let mut p = Peripherals::new();
        p.write(0xFE80_0100, 4, 0xABCD);
        assert_eq!(p.read(0xFE80_0100, 4), 0xABCD);
        assert_eq!(p.read(0xFEF0_0000, 4), 0);
        assert_eq!(p.accesses, 3);
    }
}
