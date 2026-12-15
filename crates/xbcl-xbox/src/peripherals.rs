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

/// One OHCI controller.
#[derive(Debug, Default)]
struct Ohci {
    regs: HashMap<u32, u32>,
    interrupt_enable: u32,
    interrupt_status: u32,
}

impl Ohci {
    fn read(&self, offset: u32) -> u32 {
        match offset {
            HC_REVISION => 0x10, // OHCI 1.0
            HC_INTERRUPT_ENABLE | HC_INTERRUPT_DISABLE => self.interrupt_enable,
            HC_INTERRUPT_STATUS => self.interrupt_status,
            // The default frame interval from the specification.
            HC_FM_INTERVAL => self.regs.get(&offset).copied().unwrap_or(0x2EDF),
            // Two downstream ports, power switched per port.
            HC_RH_DESCRIPTOR_A => 0x0000_0202,
            // Port status: nothing connected, nothing changed.
            o if (HC_RH_PORT_STATUS..HC_RH_PORT_STATUS + 8).contains(&o) => 0,
            _ => self.regs.get(&offset).copied().unwrap_or(0),
        }
    }

    fn write(&mut self, offset: u32, value: u32) {
        match offset {
            HC_COMMAND_STATUS => {
                // A reset finishes at once, so the bit never reads back set.
                self.regs.insert(offset, value & !HCR);
            }
            HC_INTERRUPT_ENABLE => self.interrupt_enable |= value,
            HC_INTERRUPT_DISABLE => self.interrupt_enable &= !value,
            HC_INTERRUPT_STATUS => self.interrupt_status &= !value, // write 1 to acknowledge
            _ => {
                self.regs.insert(offset, value);
            }
        }
        let _ = HC_CONTROL;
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

#[derive(Debug, Default)]
pub struct Peripherals {
    ohci: [Ohci; 2],
    plain: HashMap<u32, u32>,
    pub trace: Vec<Access>,
    pub accesses: u64,
    pub counts: HashMap<u32, u64>,
}

const TRACE_LIMIT: usize = 100;

impl Peripherals {
    pub fn new() -> Self {
        Self::default()
    }

    /// The registers touched most often, busiest first (a polling loop shows up here).
    pub fn busiest(&self, n: usize) -> Vec<(u32, u64)> {
        let mut all: Vec<_> = self.counts.iter().map(|(&a, &c)| (a, c)).collect();
        all.sort_by_key(|&(a, c)| (std::cmp::Reverse(c), a));
        all.truncate(n);
        all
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
            Some((n, off)) => self.ohci[n].read(off),
            // The audio chip's front-end processor: DirectSound's start-up spins on this
            // until it reads 0x20 or more (the front end has finished booting). We
            // report it already well past that. (The register's meaning is inferred
            // from that loop, not documented.)
            None if aligned == APU_FRONT_END_STATUS => 0x40,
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
                let old = self.ohci[n].regs.get(&off).copied().unwrap_or(0);
                // Registers with side effects see only the bits actually written.
                let v = if size == 4 { value } else { merged(old) };
                self.ohci[n].write(off, v);
            }
            None => {
                let old = self.plain.get(&aligned).copied().unwrap_or(0);
                self.plain.insert(aligned, merged(old));
            }
        }
        self.record(Access { addr, size, value, write: true });
    }

    fn record(&mut self, a: Access) {
        self.accesses += 1;
        *self.counts.entry(a.addr & !3).or_insert(0) += 1;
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
    fn a_usb_controller_identifies_itself_and_has_nothing_plugged_in() {
        let mut p = Peripherals::new();
        assert_eq!(p.read(OHCI0_BASE, 4), 0x10);
        assert_eq!(p.read(OHCI0_BASE + 0x48, 4) & 0xFF, 2, "two ports");
        assert_eq!(p.read(OHCI0_BASE + 0x54, 4), 0, "port 1: no device");
        assert_eq!(p.read(OHCI1_BASE + 0x58, 4), 0, "controller 1, port 2: no device");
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
    fn other_windows_are_remembered_registers() {
        let mut p = Peripherals::new();
        p.write(0xFE80_0100, 4, 0xABCD);
        assert_eq!(p.read(0xFE80_0100, 4), 0xABCD);
        assert_eq!(p.read(0xFEF0_0000, 4), 0);
        assert_eq!(p.accesses, 3);
    }
}
