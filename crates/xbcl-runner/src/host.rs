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
        // Asking Windows about every access is slow (the GPU model reads and writes memory a
        // pixel at a time), so remember the last region that checked out as fully readable
        // and writable; nothing in this process ever un-maps such a region while a game runs.
        thread_local! { static CACHE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) }; }
        let end_addr = addr as u64 + len as u64;
        let (lo, hi) = CACHE.with(std::cell::Cell::get);
        if addr as u64 >= lo && end_addr <= hi {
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
            if info.protect & WRITABLE != 0 {
                CACHE.with(|c| c.set((info.base_address as u64, info.base_address as u64 + info.region_size as u64)));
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


/// What Windows says about the page at `addr`, for error messages.
pub fn describe(addr: u32) -> String {
    let mut info = MemoryBasicInformation { base_address: 0, allocation_base: 0, allocation_protect: 0, region_size: 0, state: 0, protect: 0, kind: 0 };
    // SAFETY: VirtualQuery only fills `info`.
    let got = unsafe { VirtualQuery(addr as usize as *const u8, &mut info, std::mem::size_of::<MemoryBasicInformation>()) };
    if got == 0 {
        return "unknown".into();
    }
    format!("region {:#x}..{:#x}, state {:#x}, type {:#x}, protect {:#x}", info.base_address, info.base_address + info.region_size, info.state, info.kind, info.protect)
}

// ---------------------------------------------------------------------------
// The console's RAM, visible at more than one address
// ---------------------------------------------------------------------------

extern "system" {
    fn CreateFileMappingW(file: isize, attributes: *const u8, protect: u32, size_high: u32, size_low: u32, name: *const u16) -> isize;
    fn MapViewOfFileEx(mapping: isize, access: u32, offset_high: u32, offset_low: u32, bytes: usize, base: *mut u8) -> *mut u8;
}

/// Makes `size` bytes of RAM and maps the *same* memory at each `(address, offset into the RAM,
/// length)` in `views`. The Xbox shows its RAM at 0x80000000 (ordinary) and again at
/// 0xF0000000 (a write-combining alias that games use for textures and
/// command buffers), and code freely mixes the two, so a write through one
/// must show up through the other. A file mapping backed by the page file
/// gives exactly that. Returns `false` if any address can't be had.
pub fn map_ram(size: usize, views: &[(u32, u32, usize)]) -> bool {
    // SAFETY: a page-file-backed mapping (handle -1), then views of it at fixed
    // addresses; each result is checked.
    unsafe {
        let mapping = CreateFileMappingW(-1, std::ptr::null(), PAGE_EXECUTE_READWRITE, 0, size as u32, std::ptr::null());
        if mapping == 0 {
            return false;
        }
        // FILE_MAP_ALL_ACCESS (0xF001F) plus FILE_MAP_EXECUTE (0x20).
        views.iter().all(|&(base, offset, len)| !MapViewOfFileEx(mapping, 0xF003F, 0, offset, len, base as usize as *mut u8).is_null())
    }
}
