//! The Xbox as a machine: RAM, the flash chip holding the BIOS, and the device bus.

use crate::whp::{self, reg, Bus, Vm};
use std::collections::HashMap;
use std::fmt::Write as _;

const RAM: usize = 64 << 20;
/// The BIOS flash is 256 KB and appears at the very top of the 4 GB address space (where an x86
/// processor starts executing), repeated below it.
const FLASH_SIZE: usize = 256 << 10;
const FLASH_TOP: u64 = 0x1_0000_0000 - FLASH_SIZE as u64;

#[derive(Default)]
struct Devices {
    /// The first accesses, in order, for the report.
    log: Vec<String>,
    counts: HashMap<(bool, u64), u64>,
    pci_address: u32,
    io_total: u64,
    mmio_total: u64,
}

impl Devices {
    fn note(&mut self, line: String) {
        if self.log.len() < 400 {
            self.log.push(line);
        }
    }
}

impl Bus for Devices {
    fn io(&mut self, port: u16, size: u16, write: bool, data: u32) -> u32 {
        self.io_total += 1;
        *self.counts.entry((true, u64::from(port))).or_insert(0) += 1;
        let value = match (port, write) {
            (0xCF8, true) => {
                self.pci_address = data;
                0
            }
            (0xCF8, false) => self.pci_address,
            // PCI configuration data: nothing is there yet, which reads as all ones.
            (0xCFC..=0xCFF, false) => 0xFFFF_FFFF,
            _ => 0,
        };
        self.note(format!("io {} port {port:#06x} ({size}) {}{:#x}", if write { "out" } else { "in " }, if write { "<- " } else { "-> " }, if write { data } else { value }));
        value
    }

    fn mmio(&mut self, gpa: u64, size: u8, write: bool, data: u64) -> u64 {
        self.mmio_total += 1;
        *self.counts.entry((false, gpa & !0xFFF)).or_insert(0) += 1;
        self.note(format!("mmio {} {gpa:#010x} ({size}) {}{:#x}", if write { "write" } else { "read " }, if write { "<- " } else { "-> " }, data));
        0
    }
}

/// Boots the firmware and runs until it stops or `max_exits` bus accesses have happened.
pub fn boot(mcpx: &[u8], bios: &[u8], max_exits: u64) -> Result<String, String> {
    if bios.len() != FLASH_SIZE {
        return Err(format!("a BIOS image should be {FLASH_SIZE} bytes, this is {}", bios.len()));
    }
    let mut vm = Vm::new(RAM)?;
    // The boot ROM overlays the last bytes of the flash while the machine starts.
    let mut flash = bios.to_vec();
    let at = FLASH_SIZE - mcpx.len();
    flash[at..].copy_from_slice(mcpx);
    // The 256 KB chip is decoded across the whole 16 MB window below 4 GB, so it appears 64 times
    // (the boot code reads its second stage through the low copies). Only the topmost copy has the
    // boot ROM laid over its end.
    let mut copy = FLASH_TOP - 63 * FLASH_SIZE as u64;
    while copy < FLASH_TOP {
        vm.map_rom(bios, copy)?;
        copy += FLASH_SIZE as u64;
    }
    vm.map_rom(&flash, FLASH_TOP)?;
    // A processor starts in 16-bit real mode with CS at 0xF000 (base 0xFFFF0000) and EIP 0xFFF0.
    vm.set_regs(
        &[reg::CS, reg::RIP, reg::RFLAGS],
        &[whp::segment(0xFFFF_0000, 0xFFFF, 0xF000, 0x9B), whp::Value([0xFFF0, 0]), whp::Value([0x2, 0])],
    )?;

    let mut devices = Devices::default();
    let mut out = String::new();
    let mut exits = 0u64;
    let end = loop {
        let ctx = vm.run(&mut devices)?;
        exits += 1;
        match ctx.reason {
            whp::EXIT_IO | whp::EXIT_MEMORY => {}
            other => break format!("stopped with exit reason {other:#x} at rip {:#x} (cs base {:#x})", ctx.vp.rip, ctx.vp.cs.base),
        }
        if devices.io_total + devices.mmio_total >= max_exits {
            break format!("stopped after {max_exits} device accesses; rip {:#x}", ctx.vp.rip);
        }
    };
    let regs = vm.get_regs(&[reg::RAX, reg::RBX, reg::RCX, reg::RDX, reg::RSP, reg::RIP, reg::CR0])?;
    let _ = writeln!(out, "{end}");
    let _ = writeln!(out, "exits {exits}, I/O accesses {}, memory-mapped accesses {}", devices.io_total, devices.mmio_total);
    let _ = writeln!(out, "rax={:#x} rbx={:#x} rcx={:#x} rdx={:#x} rsp={:#x} rip={:#x} cr0={:#x}", regs[0].0[0], regs[1].0[0], regs[2].0[0], regs[3].0[0], regs[4].0[0], regs[5].0[0], regs[6].0[0]);
    let mut busiest: Vec<_> = devices.counts.iter().collect();
    busiest.sort_by_key(|(k, c)| (std::cmp::Reverse(**c), **k));
    let _ = writeln!(out, "busiest: {}", busiest.iter().take(10).map(|((io, a), c)| format!("{}{a:#x} x{c}", if *io { "port " } else { "mmio " })).collect::<Vec<_>>().join(", "));
    let _ = writeln!(out, "first accesses:");
    for l in devices.log.iter().take(80) {
        let _ = writeln!(out, "  {l}");
    }
    Ok(out)
}
