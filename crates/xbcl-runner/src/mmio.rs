//! Carrying out one instruction that touched hardware.
//!
//! Game code reads and writes the GPU's registers with ordinary `mov`
//! instructions to addresses (0xFD000000 and up) that don't exist in this
//! process, so each such access raises an access violation. The crash
//! handler catches it, hands the faulting instruction to [`emulate`], which
//! does what the hardware access would have done (a read gives back a value
//! from the device model; a write passes the value to it) and steps past the
//! instruction. The game never notices.
//!
//! Only the instruction forms real games have been seen to use are
//! handled: `mov`, `movzx`/`movsx`, and the arithmetic/logic group
//! (`add`, `sub`, `and`, `or`, `xor`, `cmp`, `test`) with one memory
//! operand. Anything else comes back as an error naming the instruction, so
//! adding the next one is a matter of seeing it in a report.
//!
//! This module touches no real memory or registers of its own: it works on
//! a copy of the registers ([`Regs`]) and a trait for the device, so it is
//! tested on any machine.

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

/// Something that answers memory-mapped register accesses.
pub trait Device {
    fn read(&mut self, addr: u32, size: u8) -> u32;
    fn write(&mut self, addr: u32, size: u8, value: u32);

    /// Ordinary memory (not the device's own), for the other side of a block copy
    /// such as `rep movsd` into a device. `None` means "can't", and the copy is refused.
    fn ram_read(&mut self, _addr: u32, _size: u8) -> Option<u32> {
        None
    }
    fn ram_write(&mut self, _addr: u32, _size: u8, _value: u32) -> bool {
        false
    }
}

/// The CPU state an instruction can change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Regs {
    /// EAX, ECX, EDX, EBX, ESP, EBP, ESI, EDI: the order of the hardware's own numbering.
    pub gp: [u32; 8],
    pub eip: u32,
    pub eflags: u32,
}

const CF: u32 = 0x001;
const PF: u32 = 0x004;
const ZF: u32 = 0x040;
const SF: u32 = 0x080;
const OF: u32 = 0x800;

fn mask(size: u8) -> u32 {
    match size {
        1 => 0xFF,
        2 => 0xFFFF,
        _ => 0xFFFF_FFFF,
    }
}

fn sign_bit(size: u8) -> u32 {
    match size {
        1 => 0x80,
        2 => 0x8000,
        _ => 0x8000_0000,
    }
}

fn gp_index(r: Register) -> Option<usize> {
    Some(match r.full_register32() {
        Register::EAX => 0,
        Register::ECX => 1,
        Register::EDX => 2,
        Register::EBX => 3,
        Register::ESP => 4,
        Register::EBP => 5,
        Register::ESI => 6,
        Register::EDI => 7,
        _ => return None,
    })
}

fn is_high_byte(r: Register) -> bool {
    matches!(r, Register::AH | Register::CH | Register::DH | Register::BH)
}

impl Regs {
    fn get(&self, r: Register) -> Result<u32, String> {
        let i = gp_index(r).ok_or_else(|| format!("register {r:?} isn't supported"))?;
        let full = self.gp[i];
        Ok(match r.size() {
            1 if is_high_byte(r) => (full >> 8) & 0xFF,
            1 => full & 0xFF,
            2 => full & 0xFFFF,
            _ => full,
        })
    }

    fn set(&mut self, r: Register, value: u32) -> Result<(), String> {
        let i = gp_index(r).ok_or_else(|| format!("register {r:?} isn't supported"))?;
        let full = &mut self.gp[i];
        match r.size() {
            1 if is_high_byte(r) => *full = (*full & !0xFF00) | ((value & 0xFF) << 8),
            1 => *full = (*full & !0xFF) | (value & 0xFF),
            2 => *full = (*full & !0xFFFF) | (value & 0xFFFF),
            _ => *full = value,
        }
        Ok(())
    }

    fn set_flags(&mut self, result: u32, carry: bool, overflow: bool, size: u8) {
        let result = result & mask(size);
        let mut f = self.eflags & !(CF | PF | ZF | SF | OF);
        if carry {
            f |= CF;
        }
        if overflow {
            f |= OF;
        }
        if result == 0 {
            f |= ZF;
        }
        if result & sign_bit(size) != 0 {
            f |= SF;
        }
        // Parity looks only at the low byte, and the flag means "even".
        if (result & 0xFF).count_ones() % 2 == 0 {
            f |= PF;
        }
        self.eflags = f;
    }
}

/// The value of operand `n` when it is a register or an immediate.
fn operand_value(i: &Instruction, n: u32, regs: &Regs) -> Result<u32, String> {
    match i.op_kind(n) {
        OpKind::Register => regs.get(i.op_register(n)),
        OpKind::Immediate8 | OpKind::Immediate16 | OpKind::Immediate32 | OpKind::Immediate8to16 | OpKind::Immediate8to32 => Ok(i.immediate(n) as u32),
        other => Err(format!("operand kind {other:?} isn't supported")),
    }
}

/// Carries out the instruction at the start of `code` (which sits at
/// `regs.eip`) whose memory operand is at `fault_addr`. On success `regs` is
/// updated, including stepping `eip` past the instruction.
pub fn emulate(code: &[u8], regs: &mut Regs, fault_addr: u32, dev: &mut dyn Device) -> Result<(), String> {
    let mut decoder = Decoder::with_ip(32, code, u64::from(regs.eip), DecoderOptions::NONE);
    let i = decoder.decode();
    if i.is_invalid() {
        return Err("the instruction couldn't be decoded".into());
    }
    let next = regs.eip.wrapping_add(i.len() as u32);
    let name = format!("{:?}", i.mnemonic()).to_lowercase();
    let unsupported = |why: &str| format!("{name}: {why}");

    // Block copies and fills (`rep movsd`, `rep stosd`): a game uploads the audio chip's
    // code and tables this way. The side that faulted is the device; the other is plain
    // memory. The whole repeat is done here, in one go, rather than one fault per element.
    if matches!(i.mnemonic(), Mnemonic::Movsb | Mnemonic::Movsw | Mnemonic::Movsd | Mnemonic::Stosb | Mnemonic::Stosw | Mnemonic::Stosd) {
        let size = i.memory_size().size() as u8;
        let stos = matches!(i.mnemonic(), Mnemonic::Stosb | Mnemonic::Stosw | Mnemonic::Stosd);
        let step = if regs.eflags & 0x400 != 0 { u32::from(size).wrapping_neg() } else { u32::from(size) };
        let (dst_is_device, src_is_device) = (regs.gp[7] == fault_addr, !stos && regs.gp[6] == fault_addr);
        let mut count = if i.has_rep_prefix() || i.has_repne_prefix() { regs.gp[1] } else { 1 };
        while count > 0 {
            let (src, dst) = (regs.gp[6], regs.gp[7]);
            let value = if stos {
                regs.gp[0] & mask(size)
            } else if src_is_device {
                dev.read(src, size)
            } else {
                dev.ram_read(src, size).ok_or_else(|| unsupported("the memory side of the copy isn't reachable"))?
            };
            if dst_is_device {
                dev.write(dst, size, value);
            } else if !dev.ram_write(dst, size, value) {
                return Err(unsupported("the memory side of the copy isn't reachable"));
            }
            regs.gp[7] = dst.wrapping_add(step);
            if !stos {
                regs.gp[6] = src.wrapping_add(step);
            }
            count -= 1;
            if i.has_rep_prefix() || i.has_repne_prefix() {
                regs.gp[1] = count;
            }
        }
        regs.eip = next;
        return Ok(());
    }

    let mem_size = |i: &Instruction| i.memory_size().size() as u8;
    let op0_mem = i.op_kind(0) == OpKind::Memory;
    let op1_mem = i.op_count() > 1 && i.op_kind(1) == OpKind::Memory;
    if !op0_mem && !op1_mem {
        return Err(unsupported("no memory operand"));
    }

    match i.mnemonic() {
        Mnemonic::Mov => {
            if op0_mem {
                let v = operand_value(&i, 1, regs)? & mask(mem_size(&i));
                dev.write(fault_addr, mem_size(&i), v);
            } else {
                let v = dev.read(fault_addr, mem_size(&i));
                regs.set(i.op_register(0), v)?;
            }
        }
        Mnemonic::Movzx | Mnemonic::Movsx => {
            if !op1_mem {
                return Err(unsupported("memory source expected"));
            }
            let size = mem_size(&i);
            let raw = dev.read(fault_addr, size) & mask(size);
            let v = if i.mnemonic() == Mnemonic::Movsx && raw & sign_bit(size) != 0 { raw | !mask(size) } else { raw };
            regs.set(i.op_register(0), v)?;
        }
        Mnemonic::Add | Mnemonic::Sub | Mnemonic::And | Mnemonic::Or | Mnemonic::Xor | Mnemonic::Cmp | Mnemonic::Test => {
            let size = if op0_mem { mem_size(&i) } else { i.op_register(0).size() as u8 };
            let m = mask(size);
            let a = if op0_mem { dev.read(fault_addr, size) } else { regs.get(i.op_register(0))? } & m;
            let b = if op1_mem { dev.read(fault_addr, size) } else { operand_value(&i, 1, regs)? } & m;
            let (result, carry, overflow) = match i.mnemonic() {
                Mnemonic::Add => {
                    let r = (u64::from(a) + u64::from(b)) as u32 & m;
                    (r, u64::from(a) + u64::from(b) > u64::from(m), (a ^ r) & (b ^ r) & sign_bit(size) != 0)
                }
                Mnemonic::Sub | Mnemonic::Cmp => {
                    let r = a.wrapping_sub(b) & m;
                    (r, a < b, (a ^ b) & (a ^ r) & sign_bit(size) != 0)
                }
                Mnemonic::And | Mnemonic::Test => (a & b, false, false),
                Mnemonic::Or => (a | b, false, false),
                _ => (a ^ b, false, false), // Xor
            };
            regs.set_flags(result, carry, overflow, size);
            if !matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test) {
                if op0_mem {
                    dev.write(fault_addr, size, result);
                } else {
                    regs.set(i.op_register(0), result)?;
                }
            }
        }
        _ => return Err(unsupported("not handled yet")),
    }
    regs.eip = next;
    Ok(())
}

/// Carries out an `in` or `out` instruction (which a user-mode program is not
/// allowed to run, so it faults before doing anything). `dev` is addressed
/// by port number.
pub fn emulate_port(code: &[u8], regs: &mut Regs, dev: &mut dyn Device) -> Result<(), String> {
    let mut decoder = Decoder::with_ip(32, code, u64::from(regs.eip), DecoderOptions::NONE);
    let i = decoder.decode();
    if i.is_invalid() {
        return Err("the instruction couldn't be decoded".into());
    }
    let next = regs.eip.wrapping_add(i.len() as u32);
    let port_of = |i: &Instruction, n: u32, regs: &Regs| -> Result<u32, String> {
        match i.op_kind(n) {
            OpKind::Register => Ok(regs.get(i.op_register(n))? & 0xFFFF),
            _ => Ok(i.immediate(n) as u32 & 0xFF),
        }
    };
    match i.mnemonic() {
        Mnemonic::Out => {
            let port = port_of(&i, 0, regs)?;
            let data = i.op_register(1);
            let value = regs.get(data)?;
            dev.write(port, data.size() as u8, value);
        }
        Mnemonic::In => {
            let data = i.op_register(0);
            let port = port_of(&i, 1, regs)?;
            let value = dev.read(port, data.size() as u8);
            regs.set(data, value)?;
        }
        // Cache flushes and interrupt-flag changes: nothing to flush or mask here
        // (the PC's cache is coherent and no interrupts are delivered to the game).
        Mnemonic::Wbinvd | Mnemonic::Invd | Mnemonic::Cli | Mnemonic::Sti => {}
        other => return Err(format!("{other:?}: not a port instruction")),
    }
    regs.eip = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device that is a few numbered registers and remembers what it was told.
    #[derive(Default)]
    struct Fake {
        value: u32,
        wrote: Vec<(u32, u8, u32)>,
    }
    impl Device for Fake {
        fn read(&mut self, _addr: u32, _size: u8) -> u32 {
            self.value
        }
        fn write(&mut self, addr: u32, size: u8, value: u32) {
            self.wrote.push((addr, size, value));
            self.value = value;
        }
    }

    fn regs_at(eip: u32) -> Regs {
        Regs { eip, ..Regs::default() }
    }

    #[test]
    fn a_load_fills_the_register_and_steps_over_the_instruction() {
        // mov eax, [0xFD001804]
        let code = [0xA1, 0x04, 0x18, 0x00, 0xFD];
        let (mut r, mut d) = (regs_at(0x1000), Fake { value: 0x1234_5678, ..Fake::default() });
        emulate(&code, &mut r, 0xFD00_1804, &mut d).unwrap();
        assert_eq!(r.gp[0], 0x1234_5678);
        assert_eq!(r.eip, 0x1005);
    }

    #[test]
    fn a_store_of_an_immediate_reaches_the_device() {
        // mov dword ptr [0xFD000140], 0xFFFFFFFF
        let code = [0xC7, 0x05, 0x40, 0x01, 0x00, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF];
        let (mut r, mut d) = (regs_at(0x2000), Fake::default());
        emulate(&code, &mut r, 0xFD00_0140, &mut d).unwrap();
        assert_eq!(d.wrote, vec![(0xFD00_0140, 4, 0xFFFF_FFFF)]);
        assert_eq!(r.eip, 0x200A);
    }

    #[test]
    fn a_store_from_a_register_and_a_byte_access_use_the_right_sizes() {
        // mov [0xFD000200], cl      (88 0D disp32)
        let code = [0x88, 0x0D, 0x00, 0x02, 0x00, 0xFD];
        let (mut r, mut d) = (regs_at(0), Fake::default());
        r.gp[1] = 0x1234_56AB;
        emulate(&code, &mut r, 0xFD00_0200, &mut d).unwrap();
        assert_eq!(d.wrote, vec![(0xFD00_0200, 1, 0xAB)]);
    }

    #[test]
    fn or_into_a_register_modifies_the_device_and_sets_flags() {
        // or dword ptr [0xFD000200], 1   (83 0D disp32 imm8)
        let code = [0x83, 0x0D, 0x00, 0x02, 0x00, 0xFD, 0x01];
        let (mut r, mut d) = (regs_at(0), Fake { value: 0x10, ..Fake::default() });
        emulate(&code, &mut r, 0xFD00_0200, &mut d).unwrap();
        assert_eq!(d.wrote, vec![(0xFD00_0200, 4, 0x11)]);
        assert_eq!(r.eflags & ZF, 0);
    }

    #[test]
    fn test_and_cmp_set_flags_without_writing() {
        // test dword ptr [0xFD000300], 0x10   (F7 05 disp32 imm32)
        let code = [0xF7, 0x05, 0x00, 0x03, 0x00, 0xFD, 0x10, 0x00, 0x00, 0x00];
        let (mut r, mut d) = (regs_at(0), Fake { value: 0x20, ..Fake::default() });
        emulate(&code, &mut r, 0xFD00_0300, &mut d).unwrap();
        assert!(d.wrote.is_empty());
        assert_ne!(r.eflags & ZF, 0, "0x20 & 0x10 == 0");
        // cmp eax, [0xFD000300]  (3B 05 disp32): eax == value -> zero flag
        let code = [0x3B, 0x05, 0x00, 0x03, 0x00, 0xFD];
        let mut r = regs_at(0);
        r.gp[0] = 0x20;
        emulate(&code, &mut r, 0xFD00_0300, &mut d).unwrap();
        assert_ne!(r.eflags & ZF, 0);
        assert_eq!(r.eflags & CF, 0);
    }

    #[test]
    fn movzx_widens_a_byte_read() {
        // movzx eax, byte ptr [0xFD000400]  (0F B6 05 disp32)
        let code = [0x0F, 0xB6, 0x05, 0x00, 0x04, 0x00, 0xFD];
        let (mut r, mut d) = (regs_at(0), Fake { value: 0xFFFF_FF80, ..Fake::default() });
        emulate(&code, &mut r, 0xFD00_0400, &mut d).unwrap();
        assert_eq!(r.gp[0], 0x80);
    }

    #[test]
    fn port_instructions_reach_the_device_by_port_number() {
        // out dx, al  (EE) with dx = 0x80C0, al = 1
        let (mut r, mut d) = (regs_at(0x500), Fake::default());
        r.gp[2] = 0x80C0;
        r.gp[0] = 0x101;
        emulate_port(&[0xEE], &mut r, &mut d).unwrap();
        assert_eq!(d.wrote, vec![(0x80C0, 1, 1)]);
        assert_eq!(r.eip, 0x501);
        // in eax, dx  (ED)
        let mut d = Fake { value: 0xCAFE, ..Fake::default() };
        emulate_port(&[0xED], &mut r, &mut d).unwrap();
        assert_eq!(r.gp[0], 0xCAFE);
        // out 0x61, al  (E6 61)
        let mut d = Fake::default();
        r.gp[0] = 0x03;
        emulate_port(&[0xE6, 0x61], &mut r, &mut d).unwrap();
        assert_eq!(d.wrote, vec![(0x61, 1, 3)]);
    }

    /// A device with a little plain memory beside it, for block-copy tests.
    #[derive(Default)]
    struct WithRam {
        wrote: Vec<(u32, u8, u32)>,
        ram: std::collections::HashMap<u32, u32>,
    }
    impl Device for WithRam {
        fn read(&mut self, addr: u32, _size: u8) -> u32 {
            addr
        }
        fn write(&mut self, addr: u32, size: u8, value: u32) {
            self.wrote.push((addr, size, value));
        }
        fn ram_read(&mut self, addr: u32, _size: u8) -> Option<u32> {
            self.ram.get(&addr).copied()
        }
        fn ram_write(&mut self, addr: u32, _size: u8, value: u32) -> bool {
            self.ram.insert(addr, value);
            true
        }
    }

    #[test]
    fn rep_movsd_into_a_device_copies_every_word_and_steps_past() {
        let mut d = WithRam::default();
        for (n, v) in [0xAAu32, 0xBB, 0xCC].into_iter().enumerate() {
            d.ram.insert(0x1000 + 4 * n as u32, v);
        }
        let mut r = regs_at(0x5000);
        r.gp[6] = 0x1000; // esi: plain memory
        r.gp[7] = 0xFE83_0200; // edi: the device
        r.gp[1] = 3; // ecx
        emulate(&[0xF3, 0xA5], &mut r, 0xFE83_0200, &mut d).unwrap(); // rep movsd
        assert_eq!(d.wrote, vec![(0xFE83_0200, 4, 0xAA), (0xFE83_0204, 4, 0xBB), (0xFE83_0208, 4, 0xCC)]);
        assert_eq!((r.gp[1], r.gp[6], r.gp[7], r.eip), (0, 0x100C, 0xFE83_020C, 0x5002));
    }

    #[test]
    fn rep_stosd_fills_a_device_and_movsd_out_of_one_reads_it() {
        let mut d = WithRam::default();
        let mut r = regs_at(0x5000);
        r.gp[0] = 0x1234_5678; // eax
        r.gp[7] = 0xFE83_0000;
        r.gp[1] = 2;
        emulate(&[0xF3, 0xAB], &mut r, 0xFE83_0000, &mut d).unwrap(); // rep stosd
        assert_eq!(d.wrote, vec![(0xFE83_0000, 4, 0x1234_5678), (0xFE83_0004, 4, 0x1234_5678)]);
        // Device on the source side: the fake device answers a read with the address itself.
        let mut r = regs_at(0x6000);
        r.gp[6] = 0xFE83_0010;
        r.gp[7] = 0x2000;
        r.gp[1] = 1;
        emulate(&[0xF3, 0xA5], &mut r, 0xFE83_0010, &mut d).unwrap();
        assert_eq!(d.ram[&0x2000], 0xFE83_0010);
    }

    #[test]
    fn a_copy_whose_memory_side_is_unreachable_is_refused_not_faked() {
        let mut d = Fake::default();
        let mut r = regs_at(0x5000);
        r.gp[6] = 0x1000;
        r.gp[7] = 0xFE83_0200;
        r.gp[1] = 1;
        assert!(emulate(&[0xF3, 0xA5], &mut r, 0xFE83_0200, &mut d).is_err());
    }

    #[test]
    fn cache_flushes_are_skipped() {
        let (mut r, mut d) = (regs_at(0x700), Fake::default());
        emulate_port(&[0x0F, 0x09], &mut r, &mut d).unwrap(); // wbinvd
        assert_eq!(r.eip, 0x702);
        assert!(d.wrote.is_empty());
    }

    #[test]
    fn what_it_cannot_do_is_named_not_guessed() {
        // push dword ptr [0xFD000000]   (FF 35 disp32)
        let code = [0xFF, 0x35, 0x00, 0x00, 0x00, 0xFD];
        let (mut r, mut d) = (regs_at(0), Fake::default());
        let err = emulate(&code, &mut r, 0xFD00_0000, &mut d).unwrap_err();
        assert!(err.contains("push"), "{err}");
        assert_eq!(r.eip, 0, "nothing moved");
    }
}
