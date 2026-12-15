//! The trampolines that sit where the Xbox kernel's functions would be.
//!
//! A game calls the kernel through a table of addresses (the "thunk
//! table"). The loader fills that table with the address of one tiny stub
//! per function. Each stub does the same thing: build a pointer to the
//! call's arguments, call our Rust dispatcher as
//! `dispatch(ordinal, args) -> u64` (an ordinary C-convention function
//! whose result comes back in EDX:EAX), then return to the game the way the
//! kernel function's own calling convention demands:
//!
//! - **stdcall**: the callee pops its arguments (`ret n`).
//! - **cdecl** (variable arguments like `DbgPrint`): the caller pops (`ret`).
//! - **fastcall**: the first two arguments arrive in ECX and EDX, the rest
//!   on the stack, and the callee pops the stack ones. The stub copies ECX
//!   and EDX onto the stack beside the others, so the dispatcher always sees
//!   one plain array of arguments whatever the convention was.
//!
//! This file only *produces bytes*, so it can be tested on any machine; the
//! bytes only run inside the 32-bit helper process.

use xbcl_xbox::exports::Abi;

/// How many 32-bit arguments the dispatcher should read for this function.
/// Variable-argument functions get a fixed generous count; the extra reads
/// are harmless stack memory.
pub fn arg_count(abi: Abi) -> usize {
    match abi {
        Abi::Stdcall { bytes } | Abi::Fastcall { bytes } => (bytes / 4) as usize,
        Abi::Cdecl => 8,
        Abi::Data => 0,
    }
}

/// Machine code for the stub of `ordinal`, calling `dispatch` (the address
/// of the Rust function). `win_fs` is the FS selector Windows uses: game code
/// runs with its own FS, so the stub switches to Windows' for the Rust side
/// and back afterwards. `None` for data exports, which have no code.
pub fn build(ordinal: u32, abi: Abi, dispatch: u32, win_fs: u16) -> Option<Vec<u8>> {
    let mut c: Vec<u8> = Vec::with_capacity(32);
    let call = |c: &mut Vec<u8>| {
        c.extend_from_slice(&[0x0F, 0xA0]); //                  push fs          (the game's FS, kept on the stack)
        c.extend_from_slice(&[0x66, 0xB8]); //                  mov ax, win_fs
        c.extend_from_slice(&win_fs.to_le_bytes());
        c.extend_from_slice(&[0x8E, 0xE0]); //                  mov fs, ax       (now Rust may run)
        c.extend_from_slice(&[0x8D, 0x44, 0x24, 0x08]); // lea eax,[esp+8]   (-> the argument array, past the saved FS)
        c.push(0x50); //                                    push eax          (args)
        c.push(0x68); //                                    push ordinal
        c.extend_from_slice(&ordinal.to_le_bytes());
        c.push(0xB8); //                                    mov eax, dispatch
        c.extend_from_slice(&dispatch.to_le_bytes());
        c.extend_from_slice(&[0xFF, 0xD0]); //              call eax
        c.extend_from_slice(&[0x83, 0xC4, 0x08]); //        add esp,8         (drop our two pushes)
        c.extend_from_slice(&[0x0F, 0xA1]); //                  pop fs           (back to the game's)
    };
    match abi {
        Abi::Data => return None,
        Abi::Cdecl => {
            call(&mut c);
            c.push(0xC3); // ret
        }
        Abi::Stdcall { bytes } => {
            call(&mut c);
            c.push(0xC2); // ret imm16
            c.extend_from_slice(&(bytes as u16).to_le_bytes());
        }
        Abi::Fastcall { bytes } => {
            c.push(0x58); // pop eax    (the return address)
            c.push(0x52); // push edx
            c.push(0x51); // push ecx
            c.push(0x50); // push eax   -> stack is [ret][ecx][edx][stack args...]
            call(&mut c);
            c.push(0x59); //                           pop ecx     (return address, now in ECX)
            c.extend_from_slice(&[0x83, 0xC4, 0x08]); // add esp,8  (drop the ECX/EDX copies)
            let stack_args = u32::from(bytes).saturating_sub(8);
            if stack_args > 0 {
                c.extend_from_slice(&[0x81, 0xC4]); //   add esp, imm32 (callee pops its stack args)
                c.extend_from_slice(&stack_args.to_le_bytes());
            }
            c.extend_from_slice(&[0xFF, 0xE1]); //       jmp ecx
        }
    }
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdcall_stub_returns_popping_its_arguments() {
        let code = build(0x42, Abi::Stdcall { bytes: 12 }, 0x1234_5678, 0).unwrap();
        assert!(code.ends_with(&[0xC2, 12, 0]), "ret 12");
        assert!(code.windows(5).any(|w| w == [0x68, 0x42, 0, 0, 0]), "pushes the ordinal");
        assert!(code.windows(5).any(|w| w == [0xB8, 0x78, 0x56, 0x34, 0x12]), "loads the dispatcher address");
    }

    #[test]
    fn cdecl_stub_leaves_cleanup_to_the_caller() {
        let code = build(1, Abi::Cdecl, 0, 0).unwrap();
        assert_eq!(code.last(), Some(&0xC3));
    }

    #[test]
    fn fastcall_stub_only_pops_the_stack_arguments() {
        let two_regs = build(1, Abi::Fastcall { bytes: 8 }, 0, 0).unwrap();
        assert!(two_regs.ends_with(&[0xFF, 0xE1]));
        assert!(!two_regs.windows(2).any(|w| w == [0x81, 0xC4]), "nothing on the stack to pop");
        let more = build(1, Abi::Fastcall { bytes: 16 }, 0, 0).unwrap();
        assert!(more.windows(6).any(|w| w == [0x81, 0xC4, 8, 0, 0, 0]), "pops the two stack arguments");
    }

    #[test]
    fn data_exports_have_no_code_and_argument_counts_follow_the_abi() {
        assert!(build(1, Abi::Data, 0, 0).is_none());
        assert_eq!(arg_count(Abi::Stdcall { bytes: 20 }), 5);
        assert_eq!(arg_count(Abi::Fastcall { bytes: 4 }), 1);
        assert_eq!(arg_count(Abi::Data), 0);
    }
}

/// These run the generated machine code for real, which only the 32-bit
/// Windows build can do.
#[cfg(all(test, windows, target_arch = "x86"))]
mod run_for_real {
    use super::*;
    use crate::host;

    /// Stands in for the real dispatcher: returns a number computed from
    /// the ordinal and every argument, so a wrong argument array shows up.
    extern "C" fn fake_dispatch(ordinal: u32, args: *const u32) -> u64 {
        let words: Vec<u32> = (0..4).map(|i| unsafe { *args.add(i) }).collect();
        u64::from(ordinal * 1000 + words[0] * 100 + words[1] * 10 + words[2])
    }

    fn load(code: &[u8]) -> usize {
        let at = host::alloc(0, 4096).unwrap() as usize;
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
        at
    }

    #[test]
    fn a_stdcall_stub_passes_its_arguments_and_cleans_the_stack() {
        let code = build(7, Abi::Stdcall { bytes: 12 }, fake_dispatch as *const () as usize as u32, host::current_fs()).unwrap();
        let f: extern "stdcall" fn(u32, u32, u32) -> u32 = unsafe { std::mem::transmute(load(&code)) };
        assert_eq!(f(1, 2, 3), 7000 + 100 + 20 + 3);
        // Called twice: if the stub left the stack off by even 4 bytes the second call would crash.
        assert_eq!(f(4, 5, 6), 7000 + 400 + 50 + 6);
    }

    #[test]
    fn a_fastcall_stub_sees_register_and_stack_arguments_as_one_array() {
        let code = build(9, Abi::Fastcall { bytes: 12 }, fake_dispatch as *const () as usize as u32, host::current_fs()).unwrap();
        let f: extern "fastcall" fn(u32, u32, u32) -> u32 = unsafe { std::mem::transmute(load(&code)) };
        assert_eq!(f(1, 2, 3), 9000 + 100 + 20 + 3);
        assert_eq!(f(4, 5, 6), 9000 + 400 + 50 + 6);
    }

    #[test]
    fn a_cdecl_stub_leaves_the_stack_to_the_caller() {
        let code = build(3, Abi::Cdecl, fake_dispatch as *const () as usize as u32, host::current_fs()).unwrap();
        let f: extern "C" fn(u32, u32, u32) -> u32 = unsafe { std::mem::transmute(load(&code)) };
        assert_eq!(f(1, 2, 3), 3000 + 100 + 20 + 3);
        assert_eq!(f(7, 8, 9), 3000 + 700 + 80 + 9);
    }
}
