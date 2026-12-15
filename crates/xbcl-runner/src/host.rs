//! The game's memory, as the kernel layer sees it.
//!
//! In the 32-bit helper process a guest address *is* a host address: the
//! image sits at its own base address, and the pool the kernel hands out
//! is ordinary process memory. So [`HostMemory`] is just checked pointer
//! access. The check matters: a game passing a bad pointer to the kernel
//! must get an error back, not crash our process, so every access asks
//! Windows (`VirtualQuery`) whether those bytes are really committed and
//! accessible first.

use xbcl_xbox::GuestMemory;

#[repr(C)]
struct MemoryBasicInformation {
    base_address: usize,
    allocation_base: usize,
    allocation_protect: u32,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

extern "system" {
    fn VirtualQuery(address: *const u8, buffer: *mut MemoryBasicInformation, length: usize) -> usize;
    pub fn VirtualAlloc(address: *mut u8, size: usize, alloc_type: u32, protect: u32) -> *mut u8;
}

pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;

const READABLE: u32 = 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80;
const WRITABLE: u32 = 0x04 | 0x08 | 0x40 | 0x80;
const GUARD: u32 = 0x100;

/// Allocates `size` committed read/write/execute bytes, at `at` if given
/// (null lets Windows choose). `None` if Windows says no.
pub fn alloc(at: u32, size: usize) -> Option<u32> {
    // SAFETY: plain VirtualAlloc; the result is checked for null.
    let p = unsafe { VirtualAlloc(at as usize as *mut u8, size, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
    (!p.is_null()).then_some(p as usize as u32)
}

#[derive(Default)]
pub struct HostMemory;

impl HostMemory {
    /// Are all of `addr..addr+len` committed and (writable if `write`)?
    fn accessible(addr: u32, len: usize, write: bool) -> bool {
        if len == 0 {
            return true;
        }
        let end = addr as u64 + len as u64;
        let mut at = addr as u64;
        while at < end {
            let mut info = MemoryBasicInformation { base_address: 0, allocation_base: 0, allocation_protect: 0, region_size: 0, state: 0, protect: 0, kind: 0 };
            // SAFETY: VirtualQuery only reads page tables and fills `info`.
            let got = unsafe { VirtualQuery(at as usize as *const u8, &mut info, std::mem::size_of::<MemoryBasicInformation>()) };
            if got == 0 || info.state != MEM_COMMIT || info.protect & GUARD != 0 || info.protect & READABLE == 0 || (write && info.protect & WRITABLE == 0) {
                return false;
            }
            at = info.base_address as u64 + info.region_size as u64;
        }
        true
    }
}

impl GuestMemory for HostMemory {
    fn read(&self, addr: u32, buf: &mut [u8]) -> bool {
        if !Self::accessible(addr, buf.len(), false) {
            return false;
        }
        // SAFETY: just checked that the whole range is committed and readable.
        unsafe { std::ptr::copy_nonoverlapping(addr as usize as *const u8, buf.as_mut_ptr(), buf.len()) };
        true
    }

    fn write(&mut self, addr: u32, data: &[u8]) -> bool {
        if !Self::accessible(addr, data.len(), true) {
            return false;
        }
        // SAFETY: just checked that the whole range is committed and writable.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), addr as usize as *mut u8, data.len()) };
        true
    }
}

// ---------------------------------------------------------------------------
// The guest's own FS segment
// ---------------------------------------------------------------------------
//
// Xbox code reaches per-thread data through FS (`fs:[0x28]` is the current
// thread, `fs:[4]` the TLS table, and so on). Windows uses FS for *its* own
// thread block, so the two can't share. Instead each guest thread gets a
// private segment of its own: an entry in the process's Local Descriptor
// Table, pointing at a block of memory laid out like the Xbox's per-processor
// control block. Game code runs with FS set to that segment; every time it
// calls into the kernel (see `stubs`) FS is switched back to Windows' for the
// Rust code and restored on return.

use std::sync::atomic::{AtomicU32, Ordering};

extern "system" {
    fn NtSetLdtEntries(sel1: u32, lo1: u32, hi1: u32, sel2: u32, lo2: u32, hi2: u32) -> i32;
}

extern "system" {
    fn NtSetInformationProcess(process: isize, class: u32, info: *const u8, length: u32) -> i32;
}

/// `ProcessLdtInformation`.
const PROCESS_LDT_INFORMATION: u32 = 10;
/// Where our LDT entries start: a safe distance from anything Windows might use.
static NEXT_LDT_INDEX: AtomicU32 = AtomicU32::new(16);

/// The FS selector Windows has set for this thread (its TEB).
pub fn current_fs() -> u16 {
    let v: u16;
    // SAFETY: reads a segment register.
    unsafe { std::arch::asm!("mov {0:x}, fs", out(reg) v, options(nomem, nostack)) };
    v
}

/// Makes a data segment of `size` bytes starting at `base` and returns its
/// selector (ring 3, in the LDT).
pub fn new_data_segment(base: u32, size: u32) -> Result<u16, String> {
    let index = NEXT_LDT_INDEX.fetch_add(1, Ordering::Relaxed);
    if index >= 8192 {
        return Err("out of descriptor table entries".into());
    }
    let limit = size - 1;
    // PROCESS_LDT_INFORMATION { Start (byte offset), Length (bytes), one 8-byte descriptor }
    let mut buf = [0u8; 16];
    buf[0..4].copy_from_slice(&(index * 8).to_le_bytes());
    buf[4..8].copy_from_slice(&8u32.to_le_bytes());
    buf[8..10].copy_from_slice(&(limit as u16).to_le_bytes()); // limit 15:0
    buf[10..12].copy_from_slice(&(base as u16).to_le_bytes()); // base 15:0
    buf[12] = (base >> 16) as u8; // base 23:16
    buf[13] = 0xF3; // present, ring 3, data segment, writable, accessed
    buf[14] = 0x40 | ((limit >> 16) as u8 & 0x0F); // 32-bit, byte granularity, limit 19:16
    buf[15] = (base >> 24) as u8; // base 31:24
    // SAFETY: the buffer matches the layout the call documents (-1 = this process).
    let status = unsafe { NtSetInformationProcess(-1, PROCESS_LDT_INFORMATION, buf.as_ptr(), buf.len() as u32) };
    let selector = ((index << 3) | 0b111) as u32; // table indicator = LDT, privilege level 3
    if status < 0 {
        // Some Windows setups answer the process call with "not implemented"
        // but take the older direct call.
        let lo = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        let hi = u32::from_le_bytes(buf[12..16].try_into().unwrap());
        // SAFETY: same descriptor, passed as the two halves the call wants.
        let status2 = unsafe { NtSetLdtEntries(selector, lo, hi, 0, 0, 0) };
        if status2 < 0 {
            return Err(format!("Windows refused to create a descriptor (process call {status:#x}, direct call {status2:#x})"));
        }
    }
    Ok(selector as u16) // table indicator = LDT, privilege level 3
}

/// What [`enter_guest`] needs, in one block so the assembly can reach it
/// through a single register.
#[repr(C)]
struct EnterBlock {
    guest_fs: u32,
    win_fs: u32,
    addr: u32,
    args: [u32; 4],
}

/// Calls a function in the game with FS set to its segment, then puts
/// Windows' FS back. `args` are pushed right to left (a callee that takes
/// fewer just ignores the rest; a stdcall callee pops its own, and we reset
/// the stack pointer afterwards either way). Returns EAX.
///
/// # Safety
/// `addr` must be a function in the loaded game and `guest_fs` a selector
/// from [`new_data_segment`].
#[inline(never)]
pub unsafe fn enter_guest(guest_fs: u16, addr: u32, args: [u32; 4]) -> u32 {
    let block = EnterBlock { guest_fs: u32::from(guest_fs), win_fs: u32::from(current_fs()), addr, args };
    let result: u32;
    std::arch::asm!(
        "push dword ptr [ecx + 4]",   // Windows' FS, parked on the stack
        "mov edi, esp",               // so we can undo whatever the callee leaves
        "push dword ptr [ecx + 24]",
        "push dword ptr [ecx + 20]",
        "push dword ptr [ecx + 16]",
        "push dword ptr [ecx + 12]",
        "mov eax, dword ptr [ecx + 8]",
        "mov edx, dword ptr [ecx]",
        "mov fs, dx",                 // now we're the game
        "call eax",
        "mov esp, edi",
        "pop edx",
        "mov fs, dx",                 // and now we're Rust again
        in("ecx") &block as *const EnterBlock,
        out("eax") result,
        out("edx") _,
        out("edi") _,
        clobber_abi("C"),
    );
    result
}
