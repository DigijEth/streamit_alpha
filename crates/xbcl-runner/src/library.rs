//! Taking over the parts of the XDK libraries that talk to hardware we don't have.
//!
//! An Xbox game links Microsoft's libraries (Direct3D, DirectSound, ...) into
//! itself, each in its own named section of the XBE (`DSOUND`, `D3D`, `XPP`).
//! That is useful to us: we know exactly which bytes are the audio library.
//!
//! DirectSound drives the audio chip (the APU) directly, and in a dozen places
//! it says "tell the chip to do X, then **spin until the chip has cleared this
//! flag in memory**". XBCL has no audio DSP, so nothing ever clears the flag and
//! the game hangs in the library's start-up before it ever draws a frame.
//!
//! The answer here is the simplest honest one: a chip that is never busy. When
//! the game is loaded, every such two-instruction poll loop in the `DSOUND`
//! section (`cmp/test [memory]` then a jump straight back to itself) has its
//! jump replaced with no-ops, so the wait falls through at once. Audio is silent
//! for now, but the game runs.
//!
//! Not touched: the loops that poll the chip's own registers at absolute
//! addresses (0xFD000000 and up), because those already get real answers from
//! the device models, and anything outside the named library section.

use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind};
use std::sync::atomic::{AtomicUsize, Ordering};

/// How many wait loops were neutralised in this run, for the report.
pub static NEUTRALISED: AtomicUsize = AtomicUsize::new(0);

/// Finds poll loops in `code` (which is loaded at `base`): a `cmp` or `test` with a memory
/// operand immediately followed by a conditional jump back to that very instruction.
/// Returns `(address of the jump, its length in bytes)` for each.
pub fn device_wait_loops(code: &[u8], base: u32) -> Vec<(u32, usize)> {
    let mut found = Vec::new();
    let mut decoder = Decoder::with_ip(32, code, u64::from(base), DecoderOptions::NONE);
    let mut previous: Option<iced_x86::Instruction> = None;
    while decoder.can_decode() {
        let i = decoder.decode();
        if i.is_invalid() {
            previous = None;
            continue;
        }
        if let Some(p) = previous {
            let is_poll = matches!(p.mnemonic(), Mnemonic::Cmp | Mnemonic::Test)
                && (0..p.op_count()).any(|n| p.op_kind(n) == OpKind::Memory)
                // A register-free address of 0xFD000000 and up is a chip register, answered by its model.
                && !(p.memory_base() == iced_x86::Register::None && p.memory_index() == iced_x86::Register::None && p.memory_displacement32() >= 0xFD00_0000);
            let jumps_back = i.is_jcc_short_or_near() && i.near_branch_target() == p.ip();
            if is_poll && jumps_back {
                found.push((i.ip() as u32, i.len()));
            }
        }
        previous = Some(i);
    }
    found
}

/// Applies the DirectSound take-over to a laid-out game `image` (the bytes that will sit at
/// `image_base`), given the library's section. Returns how many loops were neutralised.
pub fn neutralise_device_waits(image: &mut [u8], image_base: u32, section_va: u32, section_len: u32) -> usize {
    let start = section_va.wrapping_sub(image_base) as usize;
    let end = (start + section_len as usize).min(image.len());
    if start >= end {
        return 0;
    }
    let loops = device_wait_loops(&image[start..end], section_va);
    for &(at, len) in &loops {
        let offset = at.wrapping_sub(image_base) as usize;
        image[offset..offset + len].fill(0x90); // nop
    }
    NEUTRALISED.fetch_add(loops.len(), Ordering::Relaxed);
    loops.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_on_a_memory_flag_is_found_and_only_its_jump_is_replaced() {
        // mov eax, ecx ; cmp dword ptr [eax+10h], 0 ; jne short (back to the cmp) ; ret
        let mut code = vec![0x89, 0xC8, 0x83, 0x78, 0x10, 0x00, 0x75, 0xFA, 0xC3];
        let loops = device_wait_loops(&code, 0x1000);
        assert_eq!(loops, vec![(0x1006, 2)]);
        let len = code.len() as u32;
        let n = neutralise_device_waits(&mut code, 0x1000, 0x1000, len);
        assert_eq!(n, 1);
        assert_eq!(code, vec![0x89, 0xC8, 0x83, 0x78, 0x10, 0x00, 0x90, 0x90, 0xC3]);
    }

    #[test]
    fn a_test_against_a_bit_mask_counts_too() {
        // test dword ptr [eax], 0x100000 ; jne short back
        let code = [0xF7, 0x00, 0x00, 0x00, 0x10, 0x00, 0x75, 0xF8];
        assert_eq!(device_wait_loops(&code, 0x2000), vec![(0x2006, 2)]);
    }

    #[test]
    fn a_chip_register_poll_is_left_alone() {
        // cmp dword ptr [0xFE820010], 4 ; jb short back
        let code = [0x83, 0x3D, 0x10, 0x00, 0x82, 0xFE, 0x04, 0x72, 0xF7];
        assert!(device_wait_loops(&code, 0x3000).is_empty());
    }

    #[test]
    fn ordinary_loops_and_forward_jumps_are_left_alone() {
        // cmp eax, ebx ; jne short back   (no memory operand)
        assert!(device_wait_loops(&[0x39, 0xD8, 0x75, 0xFC], 0x4000).is_empty());
        // cmp dword ptr [eax], 0 ; jne short forward
        assert!(device_wait_loops(&[0x83, 0x38, 0x00, 0x75, 0x01, 0xC3, 0xC3], 0x5000).is_empty());
        // a loop body of two instructions (the jump goes back past the cmp)
        assert!(device_wait_loops(&[0x40, 0x83, 0x38, 0x00, 0x75, 0xF9], 0x6000).is_empty());
    }

    #[test]
    fn a_section_outside_the_image_is_ignored() {
        let mut image = vec![0u8; 16];
        assert_eq!(neutralise_device_waits(&mut image, 0x1000, 0x9000, 64), 0);
    }
}
