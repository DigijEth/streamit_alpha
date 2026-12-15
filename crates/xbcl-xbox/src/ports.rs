//! The Xbox's I/O ports (the `in` and `out` instructions).
//!
//! x86 has a second address space for hardware, reached only with `in` and
//! `out`. Games touch it rarely, mostly through library code that talks to
//! the chipset (power-management ports around 0x8000, the PCI configuration
//! ports 0xCF8/0xCFC, the SMBus at 0xC000). This is a small model: ports we
//! know answer as the hardware does, and the rest remember the last value
//! written, so code that writes a setting and reads it back works.
//!
//! Like [`crate::nv2a`], every access is recorded so a report can show what
//! the game actually asked for.

use std::collections::HashMap;

/// PCI configuration mechanism #1: write an address to 0xCF8, then read or
/// write the data through 0xCFC.
const PCI_ADDRESS: u16 = 0xCF8;
const PCI_DATA: u16 = 0xCFC;

/// One recorded port access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortAccess {
    pub port: u16,
    pub size: u8,
    pub value: u32,
    pub write: bool,
}

#[derive(Debug, Default)]
pub struct Ports {
    stored: HashMap<u16, u32>,
    pci_address: u32,
    pub trace: Vec<PortAccess>,
    pub accesses: u64,
}

const TRACE_LIMIT: usize = 200;

impl Ports {
    pub fn new() -> Self {
        Self::default()
    }

    /// The 32-bit PCI configuration register the latched address points at.
    /// Only the graphics chip (bus 1, device 0) is modelled; everything
    /// else reads as an empty slot (all ones), which is what real PCI does.
    fn pci_config(&self) -> u32 {
        let a = self.pci_address;
        if a & 0x8000_0000 == 0 {
            return 0xFFFF_FFFF;
        }
        let (bus, device, function, register) = ((a >> 16) & 0xFF, (a >> 11) & 0x1F, (a >> 8) & 0x7, a & 0xFC);
        match (bus, device, function, register) {
            (1, 0, 0, 0x00) => 0x02A0_10DE, // device 0x02A0, vendor NVIDIA
            (1, 0, 0, 0x04) => 0x02B0_0007, // status, command: memory + I/O + bus master
            (1, 0, 0, 0x10) => crate::nv2a::MMIO_BASE, // BAR0: the register window
            _ => 0xFFFF_FFFF,
        }
    }

    pub fn read(&mut self, port: u16, size: u8) -> u32 {
        let whole = match port {
            PCI_DATA => self.pci_config(),
            PCI_ADDRESS => self.pci_address,
            _ => self.stored.get(&port).copied().unwrap_or(0),
        };
        let value = match size {
            1 => whole & 0xFF,
            2 => whole & 0xFFFF,
            _ => whole,
        };
        self.record(PortAccess { port, size, value, write: false });
        value
    }

    pub fn write(&mut self, port: u16, size: u8, value: u32) {
        match port {
            PCI_ADDRESS => self.pci_address = value,
            _ => {
                let mask = match size {
                    1 => 0xFF,
                    2 => 0xFFFF,
                    _ => 0xFFFF_FFFF,
                };
                let old = self.stored.get(&port).copied().unwrap_or(0);
                self.stored.insert(port, (old & !mask) | (value & mask));
            }
        }
        self.record(PortAccess { port, size, value, write: true });
    }

    fn record(&mut self, a: PortAccess) {
        self.accesses += 1;
        if self.trace.len() < TRACE_LIMIT {
            self.trace.push(a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_ports_remember_what_was_written() {
        let mut p = Ports::new();
        p.write(0x80C0, 1, 1);
        assert_eq!(p.read(0x80C0, 1), 1);
        assert_eq!(p.read(0x1234, 4), 0);
    }

    #[test]
    fn the_graphics_chip_is_found_through_pci_configuration() {
        let mut p = Ports::new();
        p.write(0xCF8, 4, 0x8001_0000); // bus 1, device 0, function 0, register 0
        assert_eq!(p.read(0xCFC, 4), 0x02A0_10DE);
        p.write(0xCF8, 4, 0x8001_0010); // register 0x10, BAR0
        assert_eq!(p.read(0xCFC, 4), crate::nv2a::MMIO_BASE);
        p.write(0xCF8, 4, 0x8003_0000); // bus 3: nothing there
        assert_eq!(p.read(0xCFC, 4), 0xFFFF_FFFF);
    }

    #[test]
    fn accesses_are_counted() {
        let mut p = Ports::new();
        p.write(1, 1, 1);
        p.read(1, 1);
        assert_eq!(p.accesses, 2);
        assert!(p.trace[0].write);
    }
}
