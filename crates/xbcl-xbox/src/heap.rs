//! The allocator behind the kernel's memory functions.
//!
//! The game asks the kernel for memory (`ExAllocatePool`,
//! `MmAllocateContiguousMemory`) and gets back an address in its own address
//! space. [`GuestHeap`] hands out blocks from a fixed range of that space.
//! Its bookkeeping lives on the host, not in the game's memory, so a game
//! that scribbles past a block can't corrupt the allocator.

use std::collections::BTreeMap;

/// A first-fit allocator over `start..end` of the game's address space.
#[derive(Debug, Clone)]
pub struct GuestHeap {
    start: u32,
    end: u32,
    /// Allocated blocks: address to size (already rounded up).
    blocks: BTreeMap<u32, u32>,
}

fn align_up(value: u64, align: u64) -> u64 {
    value.div_ceil(align) * align
}

impl GuestHeap {
    pub fn new(start: u32, end: u32) -> Self {
        Self { start, end: end.max(start), blocks: BTreeMap::new() }
    }

    /// Allocates `size` bytes (at least 1), aligned to `align` (a power of
    /// two, at least 16), rounding the size up to the alignment. `None` when
    /// no gap is big enough.
    pub fn alloc(&mut self, size: u32, align: u32) -> Option<u32> {
        let align = u64::from(align.max(16).next_power_of_two());
        let need = align_up(u64::from(size.max(1)), align);
        let mut cursor = align_up(u64::from(self.start), align);
        for (&addr, &len) in &self.blocks {
            if u64::from(addr) >= cursor + need {
                break;
            }
            cursor = align_up(u64::from(addr) + u64::from(len), align).max(cursor);
        }
        if cursor + need > u64::from(self.end) {
            return None;
        }
        let addr = cursor as u32;
        self.blocks.insert(addr, need as u32);
        Some(addr)
    }

    /// Claims exactly `addr..addr+size` if nothing else is using any of it.
    /// (Virtual-memory callers sometimes ask for a particular address.)
    pub fn alloc_at(&mut self, addr: u32, size: u32) -> bool {
        let end = u64::from(addr) + u64::from(size);
        if size == 0 || addr < self.start || end > u64::from(self.end) {
            return false;
        }
        let clash = self.blocks.iter().any(|(&a, &l)| u64::from(a) < end && u64::from(addr) < u64::from(a) + u64::from(l));
        if !clash {
            self.blocks.insert(addr, size);
        }
        !clash
    }

    /// The block (start, size) that contains `addr`, if any.
    pub fn block_containing(&self, addr: u32) -> Option<(u32, u32)> {
        let (&start, &len) = self.blocks.range(..=addr).next_back()?;
        (u64::from(addr) < u64::from(start) + u64::from(len)).then_some((start, len))
    }

    /// Where the next block after `addr` starts, or the end of the heap.
    pub fn next_block_start(&self, addr: u32) -> u32 {
        self.blocks.range(addr.saturating_add(1)..).next().map_or(self.end, |(&a, _)| a)
    }

    /// Frees the block at `addr`, returning its size; `None` if `addr` is
    /// not the start of an allocated block (a bad or repeated free).
    pub fn free(&mut self, addr: u32) -> Option<u32> {
        self.blocks.remove(&addr)
    }

    /// The size of the block at `addr`.
    pub fn size_of(&self, addr: u32) -> Option<u32> {
        self.blocks.get(&addr).copied()
    }

    pub fn allocated_blocks(&self) -> usize {
        self.blocks.len()
    }

    pub fn bytes_in_use(&self) -> u64 {
        self.blocks.values().map(|&l| u64::from(l)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_aligned_distinct_and_inside_the_range() {
        let mut heap = GuestHeap::new(0x1000, 0x2000);
        let a = heap.alloc(10, 16).unwrap();
        let b = heap.alloc(100, 16).unwrap();
        assert_eq!((a % 16, b % 16), (0, 0));
        assert!(a >= 0x1000 && b >= a + 16 && b + 112 <= 0x2000);
        assert_eq!(heap.size_of(a), Some(16));
        assert_eq!(heap.size_of(b), Some(112), "rounded up to the alignment");
        assert_eq!(heap.allocated_blocks(), 2);
    }

    #[test]
    fn a_freed_gap_is_reused_and_a_bad_free_is_refused() {
        let mut heap = GuestHeap::new(0x1000, 0x2000);
        let a = heap.alloc(64, 16).unwrap();
        let b = heap.alloc(64, 16).unwrap();
        assert_eq!(heap.free(a), Some(64));
        assert_eq!(heap.free(a), None, "freeing twice");
        assert_eq!(heap.free(b + 1), None, "not a block start");
        assert_eq!(heap.alloc(32, 16), Some(a), "first fit takes the freed gap");
        assert_eq!(heap.bytes_in_use(), 32 + 64);
    }

    #[test]
    fn page_alignment_and_exhaustion() {
        let mut heap = GuestHeap::new(0x1010, 0x4000);
        let page = heap.alloc(1, 4096).unwrap();
        assert_eq!(page % 4096, 0);
        assert_eq!(heap.size_of(page), Some(4096));
        assert!(heap.alloc(0x10000, 16).is_none(), "bigger than the whole heap");
        assert!(heap.alloc(0, 16).is_some(), "a zero-byte request still gets a block");
        let mut tiny = GuestHeap::new(0, 32);
        assert!(tiny.alloc(32, 16).is_some());
        assert!(tiny.alloc(1, 16).is_none(), "full");
    }

    #[test]
    fn a_specific_address_can_be_claimed_and_blocks_can_be_found() {
        let mut heap = GuestHeap::new(0x1000, 0x9000);
        assert!(heap.alloc_at(0x3000, 0x2000));
        assert!(!heap.alloc_at(0x4000, 0x1000), "overlaps the first");
        assert!(!heap.alloc_at(0x2800, 0x1000), "overlaps its start");
        assert!(!heap.alloc_at(0x8000, 0x2000), "runs past the end");
        assert!(!heap.alloc_at(0x500, 0x100), "starts before the heap");
        assert!(!heap.alloc_at(0x6000, 0), "zero-sized");
        assert!(heap.alloc_at(0x5000, 0x1000), "touching is fine");

        assert_eq!(heap.block_containing(0x3000), Some((0x3000, 0x2000)));
        assert_eq!(heap.block_containing(0x4FFF), Some((0x3000, 0x2000)));
        assert_eq!(heap.block_containing(0x5000), Some((0x5000, 0x1000)));
        assert_eq!(heap.block_containing(0x2FFF), None);
        assert_eq!(heap.block_containing(0x6000), None, "one past the end is outside");
        assert_eq!(heap.next_block_start(0x1000), 0x3000);
        assert_eq!(heap.next_block_start(0x6000), 0x9000, "no more blocks: the end of the heap");
    }

    #[test]
    fn extreme_sizes_do_not_overflow() {
        let mut heap = GuestHeap::new(0xFFFF_0000, u32::MAX);
        assert!(heap.alloc(u32::MAX, 16).is_none());
        assert!(heap.alloc(16, 0x8000_0000).is_none());
    }
}
