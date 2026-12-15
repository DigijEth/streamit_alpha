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
    pub accesses: u64,
    pub counts: HashMap<u32, u64>,
    /// The most recent accesses (a ring), for when a game is stuck on one.
    pub recent: std::collections::VecDeque<Access>,
}

const TRACE_LIMIT: usize = 100;

impl Peripherals {
    pub fn new() -> Self {
        Self {
            // An Xbox controller is plugged into the first port of the first controller.
            usb: [crate::usb::Ohci::new(true), crate::usb::Ohci::new(false)],
            plain: HashMap::new(),
            trace: Vec::new(),
            accesses: 0,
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
        for hc in &mut self.usb {
            hc.identity = ranges.clone();
        }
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
            None => {
                let old = self.plain.get(&aligned).copied().unwrap_or(0);
                let mut new = merged(old);
                // The AC'97 bus-master control registers (one each for audio in, audio
                // out, microphone and digital out, at +0x0B, +0x1B, +0x2B and +0x7B of the 0xFEC00100 block)
                // have a "reset registers" bit (bit 1) that the hardware clears when the
                // reset is done. Games write it and spin until it drops.
                if matches!(aligned, 0xFEC0_0108 | 0xFEC0_0118 | 0xFEC0_0128 | 0xFEC0_0178) {
                    new &= !(0x02 << 24);
                }
                self.plain.insert(aligned, new);
            }
        }
        self.record(Access { addr, size, value, write: true });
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
