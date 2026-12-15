//! Virtual memory: `NtAllocateVirtualMemory` and friends.
//!
//! This is the "give me some pages" side of the kernel, as opposed to the
//! pool (`ExAllocatePool`), which is "give me a small block". Games use it
//! for big buffers and for their own heaps.
//!
//! How much of Windows' virtual-memory model do we copy? Deliberately little:
//!
//! - There is **no separate reserve step**. Reserving and committing both just
//!   claim the pages, because the memory behind them already exists on the PC.
//! - **Protection isn't tracked.** Everything reports as read/write. Nothing
//!   we've run depends on a page faulting.
//! - New pages are **zeroed**. This one matters: real kernels hand out
//!   zeroed pages and games lean on it (a fresh `calloc`-style heap).
//!
//! If a game ever needs real reserve/commit or protection, this is where
//! that gets added; the rest of the kernel won't notice.
//!
//! The pages come out of a range the runner sets with
//! [`Kernel::set_virtual_range`]; until then every allocation fails.

use crate::heap::GuestHeap;
use crate::kernel::{Kernel, STATUS_CONFLICTING_ADDRESSES, STATUS_INVALID_PARAMETER, STATUS_NO_MEMORY, STATUS_SUCCESS};
use crate::memory::GuestMemory;

const PAGE: u32 = 4096;

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_FREE: u32 = 0x10000;
const MEM_PRIVATE: u32 = 0x20000;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READWRITE: u32 = 0x04;

/// Rounds up to a whole number of pages, or `None` if that overflows.
fn round_up_to_page(n: u32) -> Option<u32> {
    n.checked_add(PAGE - 1).map(|v| v & !(PAGE - 1))
}

/// Writes zeros over `addr..addr+len` a chunk at a time (a 64 MiB buffer
/// shouldn't need a 64 MiB temporary). `false` if the memory isn't there.
fn zero(mem: &mut dyn GuestMemory, addr: u32, len: u32) -> bool {
    const CHUNK: usize = 64 * 1024;
    let zeros = [0u8; CHUNK];
    let mut done = 0u32;
    while done < len {
        let n = (len - done).min(CHUNK as u32);
        let Some(at) = addr.checked_add(done) else { return false };
        if !mem.write(at, &zeros[..n as usize]) {
            return false;
        }
        done += n;
    }
    true
}

impl Kernel {
    /// Tells the kernel which part of the game's address space virtual
    /// memory may use. Anything allocated before is forgotten.
    pub fn set_virtual_range(&mut self, start: u32, end: u32) {
        self.virtual_memory = GuestHeap::new(start, end);
    }

    /// `NtAllocateVirtualMemory(&base, zero_bits, &size, type, protect)`.
    /// `base` and `size` are in-out: asked-for values go in, what we really
    /// gave (page-aligned, rounded up) comes back.
    pub(crate) fn nt_allocate_virtual_memory(&mut self, mem: &mut dyn GuestMemory, base_ptr: u32, size_ptr: u32, alloc_type: u32) -> u32 {
        let (Some(requested), Some(size)) = (mem.read_u32(base_ptr), mem.read_u32(size_ptr)) else {
            return STATUS_INVALID_PARAMETER;
        };
        if size == 0 || alloc_type & (MEM_COMMIT | MEM_RESERVE) == 0 {
            return STATUS_INVALID_PARAMETER;
        }
        let Some(rounded) = round_up_to_page(size) else { return STATUS_NO_MEMORY };

        let address = if requested == 0 {
            // "Anywhere is fine."
            match self.virtual_memory.alloc(rounded, PAGE) {
                Some(a) => a,
                None => return STATUS_NO_MEMORY,
            }
        } else {
            let wanted = requested & !(PAGE - 1);
            if let Some((start, len)) = self.virtual_memory.block_containing(wanted) {
                // Committing inside pages we already gave out is a no-op that
                // succeeds: games reserve a big range, then commit it in pieces.
                // Gotcha: we must not zero it, it may already hold their data.
                let fits = u64::from(wanted) + u64::from(rounded) <= u64::from(start) + u64::from(len);
                if alloc_type & MEM_COMMIT != 0 && fits {
                    return self.report_region(mem, base_ptr, size_ptr, wanted, rounded);
                }
                return STATUS_CONFLICTING_ADDRESSES;
            }
            if !self.virtual_memory.alloc_at(wanted, rounded) {
                return STATUS_CONFLICTING_ADDRESSES;
            }
            wanted
        };

        // Fresh pages read as zero. If the runner hasn't mapped this part of
        // memory we find out here, and give the block back.
        if !zero(mem, address, rounded) {
            self.virtual_memory.free(address);
            return STATUS_NO_MEMORY;
        }
        self.report_region(mem, base_ptr, size_ptr, address, rounded)
    }

    /// Writes the real base and size back to the caller's variables.
    fn report_region(&mut self, mem: &mut dyn GuestMemory, base_ptr: u32, size_ptr: u32, base: u32, size: u32) -> u32 {
        if mem.write_u32(base_ptr, base) && mem.write_u32(size_ptr, size) {
            STATUS_SUCCESS
        } else {
            STATUS_INVALID_PARAMETER
        }
    }

    /// `NtFreeVirtualMemory(&base, &size, type)`. `MEM_RELEASE` gives the
    /// whole block back (the base must be where it started); `MEM_DECOMMIT`
    /// just succeeds, since we never really committed anything.
    pub(crate) fn nt_free_virtual_memory(&mut self, mem: &mut dyn GuestMemory, base_ptr: u32, size_ptr: u32, free_type: u32) -> u32 {
        let Some(base) = mem.read_u32(base_ptr) else { return STATUS_INVALID_PARAMETER };
        match free_type {
            MEM_RELEASE => match self.virtual_memory.free(base) {
                Some(len) => self.report_region(mem, base_ptr, size_ptr, base, len),
                None => STATUS_INVALID_PARAMETER,
            },
            MEM_DECOMMIT => match self.virtual_memory.block_containing(base) {
                Some(_) => STATUS_SUCCESS,
                None => STATUS_INVALID_PARAMETER,
            },
            _ => STATUS_INVALID_PARAMETER,
        }
    }

    /// `NtQueryVirtualMemory(address, &info)`: fills in a
    /// `MEMORY_BASIC_INFORMATION` (seven 32-bit words) about the run of
    /// pages around `address`.
    pub(crate) fn nt_query_virtual_memory(&mut self, mem: &mut dyn GuestMemory, address: u32, out: u32) -> u32 {
        let page = address & !(PAGE - 1);
        let words: [u32; 7] = match self.virtual_memory.block_containing(page) {
            Some((start, len)) => {
                // Inside something we handed out: from this page to the end of that block.
                let size = (u64::from(start) + u64::from(len) - u64::from(page)) as u32;
                [page, start, PAGE_READWRITE, size, MEM_COMMIT, PAGE_READWRITE, MEM_PRIVATE]
            }
            // Free: the gap up to the next block (or the end of the range).
            None => [page, 0, 0, self.virtual_memory.next_block_start(page).saturating_sub(page), MEM_FREE, PAGE_NOACCESS, 0],
        };
        let mut bytes = [0u8; 28];
        for (i, w) in words.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        if mem.write(out, &bytes) {
            STATUS_SUCCESS
        } else {
            STATUS_INVALID_PARAMETER
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exports;
    use crate::kernel::Outcome;
    use crate::memory::FlatMemory;

    const BASE_VAR: u32 = 0x30000;
    const SIZE_VAR: u32 = 0x30008;

    fn rig() -> (Kernel, FlatMemory) {
        let mut kernel = Kernel::new((0x20000, 0x28000), (0x28000, 0x30000));
        kernel.set_virtual_range(0x100000, 0x180000);
        let mut mem = FlatMemory::new(0x10000, 0x200000);
        // Dirty the pages first so "new pages are zeroed" is a real test.
        mem.write(0x100000, &vec![0xAAu8; 0x80000]);
        (kernel, mem)
    }

    fn call(kernel: &mut Kernel, mem: &mut FlatMemory, name: &str, args: &[u32]) -> u32 {
        match kernel.call(mem, u32::from(exports::by_name(name).unwrap().ordinal), args) {
            Outcome::Return(status) => status,
            other => panic!("{name}: {other:?}"),
        }
    }

    fn allocate(kernel: &mut Kernel, mem: &mut FlatMemory, base: u32, size: u32, ty: u32) -> u32 {
        mem.write_u32(BASE_VAR, base);
        mem.write_u32(SIZE_VAR, size);
        call(kernel, mem, "NtAllocateVirtualMemory", &[BASE_VAR, 0, SIZE_VAR, ty, 4])
    }

    #[test]
    fn pages_come_back_page_aligned_rounded_up_and_zeroed() {
        let (mut kernel, mut mem) = rig();
        assert_eq!(allocate(&mut kernel, &mut mem, 0, 5000, MEM_COMMIT | MEM_RESERVE), STATUS_SUCCESS);
        let (base, size) = (mem.read_u32(BASE_VAR).unwrap(), mem.read_u32(SIZE_VAR).unwrap());
        assert_eq!((base % 4096, size), (0, 8192));
        assert!(base >= 0x100000 && base + size <= 0x180000);
        let mut page = vec![0xFFu8; size as usize];
        mem.read(base, &mut page);
        assert!(page.iter().all(|&b| b == 0), "the memory was dirty before; fresh pages must read as zero");

        assert_eq!(allocate(&mut kernel, &mut mem, 0, 4096, MEM_COMMIT), STATUS_SUCCESS);
        assert_ne!(mem.read_u32(BASE_VAR), Some(base), "a second allocation doesn't overlap the first");
    }

    #[test]
    fn a_requested_address_is_honoured_or_refused() {
        let (mut kernel, mut mem) = rig();
        assert_eq!(allocate(&mut kernel, &mut mem, 0x140000, 0x2000, MEM_RESERVE), STATUS_SUCCESS);
        assert_eq!(mem.read_u32(BASE_VAR), Some(0x140000));
        assert_eq!(allocate(&mut kernel, &mut mem, 0x141000, 0x1000, MEM_RESERVE), STATUS_CONFLICTING_ADDRESSES, "overlaps");
        assert_eq!(allocate(&mut kernel, &mut mem, 0x300000, 0x1000, MEM_RESERVE), STATUS_CONFLICTING_ADDRESSES, "outside the range");

        // Reserve a big range, then commit a piece of it. The piece must not be wiped.
        assert_eq!(allocate(&mut kernel, &mut mem, 0x150000, 0x10000, MEM_RESERVE), STATUS_SUCCESS);
        mem.write(0x151000, b"keep me");
        assert_eq!(allocate(&mut kernel, &mut mem, 0x151000, 0x1000, MEM_COMMIT), STATUS_SUCCESS);
        assert_eq!((mem.read_u32(BASE_VAR), mem.read_u32(SIZE_VAR)), (Some(0x151000), Some(0x1000)));
        let mut text = [0u8; 7];
        mem.read(0x151000, &mut text);
        assert_eq!(&text, b"keep me", "committing inside a reserved range doesn't zero it");
    }

    #[test]
    fn bad_requests_are_statuses() {
        let (mut kernel, mut mem) = rig();
        assert_eq!(allocate(&mut kernel, &mut mem, 0, 0, MEM_COMMIT), STATUS_INVALID_PARAMETER, "zero size");
        assert_eq!(allocate(&mut kernel, &mut mem, 0, 4096, 0), STATUS_INVALID_PARAMETER, "neither commit nor reserve");
        assert_eq!(allocate(&mut kernel, &mut mem, 0, 0x10_0000, MEM_COMMIT), STATUS_NO_MEMORY, "bigger than the range");
        assert_eq!(allocate(&mut kernel, &mut mem, 0, u32::MAX, MEM_COMMIT), STATUS_NO_MEMORY, "rounding overflows");
        assert_eq!(call(&mut kernel, &mut mem, "NtAllocateVirtualMemory", &[0, 0, 0, MEM_COMMIT, 4]), STATUS_INVALID_PARAMETER, "null pointers");
        // Before the runner sets a range, there's nothing to give out.
        let mut bare = Kernel::new((0x20000, 0x28000), (0x28000, 0x30000));
        assert_eq!(allocate(&mut bare, &mut mem, 0, 4096, MEM_COMMIT), STATUS_NO_MEMORY);
    }

    #[test]
    fn freeing_releases_the_block_and_decommit_just_succeeds() {
        let (mut kernel, mut mem) = rig();
        allocate(&mut kernel, &mut mem, 0, 0x4000, MEM_COMMIT);
        let base = mem.read_u32(BASE_VAR).unwrap();

        mem.write_u32(SIZE_VAR, 0);
        assert_eq!(call(&mut kernel, &mut mem, "NtFreeVirtualMemory", &[BASE_VAR, SIZE_VAR, MEM_DECOMMIT]), STATUS_SUCCESS);
        assert_eq!(kernel.virtual_memory.size_of(base), Some(0x4000), "decommit doesn't give the block back");

        mem.write_u32(BASE_VAR, base + 0x1000);
        assert_eq!(call(&mut kernel, &mut mem, "NtFreeVirtualMemory", &[BASE_VAR, SIZE_VAR, MEM_RELEASE]), STATUS_INVALID_PARAMETER, "not where it started");
        mem.write_u32(BASE_VAR, base);
        assert_eq!(call(&mut kernel, &mut mem, "NtFreeVirtualMemory", &[BASE_VAR, SIZE_VAR, MEM_RELEASE]), STATUS_SUCCESS);
        assert_eq!(mem.read_u32(SIZE_VAR), Some(0x4000), "told how much was released");
        assert_eq!(call(&mut kernel, &mut mem, "NtFreeVirtualMemory", &[BASE_VAR, SIZE_VAR, MEM_RELEASE]), STATUS_INVALID_PARAMETER, "twice");
        assert_eq!(call(&mut kernel, &mut mem, "NtFreeVirtualMemory", &[BASE_VAR, SIZE_VAR, 0x77]), STATUS_INVALID_PARAMETER, "unknown free type");
    }

    #[test]
    fn querying_describes_allocated_and_free_pages() {
        let (mut kernel, mut mem) = rig();
        allocate(&mut kernel, &mut mem, 0x140000, 0x3000, MEM_COMMIT);
        let info = 0x31000;

        // Two pages into the block: reports from that page to the block's end.
        assert_eq!(call(&mut kernel, &mut mem, "NtQueryVirtualMemory", &[0x141234, info]), STATUS_SUCCESS);
        let word = |mem: &FlatMemory, i: u32| mem.read_u32(info + i * 4).unwrap();
        assert_eq!(word(&mem, 0), 0x141000, "base address of the page");
        assert_eq!(word(&mem, 1), 0x140000, "allocation base");
        assert_eq!(word(&mem, 3), 0x2000, "size from here to the end");
        assert_eq!((word(&mem, 4), word(&mem, 6)), (MEM_COMMIT, MEM_PRIVATE));

        // Free space: from the first free page up to the next block.
        assert_eq!(call(&mut kernel, &mut mem, "NtQueryVirtualMemory", &[0x143000, info]), STATUS_SUCCESS);
        assert_eq!((word(&mem, 4), word(&mem, 5), word(&mem, 1)), (MEM_FREE, PAGE_NOACCESS, 0));
        assert_eq!(word(&mem, 3), 0x180000 - 0x143000, "free up to the end of the range");
        assert_eq!(call(&mut kernel, &mut mem, "NtQueryVirtualMemory", &[0x143000, 0xFFFF_0000]), STATUS_INVALID_PARAMETER);
    }
}
