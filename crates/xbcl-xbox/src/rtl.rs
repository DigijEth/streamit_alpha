//! The `Rtl*` helpers: string and memory routines the kernel exports so
//! every game doesn't have to bring its own.
//!
//! Two string types show up. An `ANSI_STRING` is bytes (`u16` length,
//! `u16` capacity, `u32` pointer). A `UNICODE_STRING` is the same shape but
//! the length and capacity count **bytes** of 16-bit characters, which is a
//! classic thing to get wrong by a factor of two. Neither is NUL-terminated
//! by contract; the converters add a terminator anyway when there's room,
//! because plenty of code assumes one.
//!
//! The conversions only handle what games really use: plain ASCII text.
//! Wider characters become `?` going down to ANSI, and ANSI bytes above
//! 0x7F are read as Latin-1 going up. If a game needs real code pages,
//! that's a later job.

use crate::files::read_ansi_string_bytes;
use crate::kernel::{Kernel, STATUS_BUFFER_OVERFLOW, STATUS_INVALID_PARAMETER, STATUS_NO_MEMORY, STATUS_SUCCESS};
use crate::memory::GuestMemory;

/// Reads a `UNICODE_STRING`'s characters.
fn read_unicode_string(mem: &dyn GuestMemory, ptr: u32) -> Option<Vec<u16>> {
    let byte_len = usize::from(mem.read_u16(ptr)?);
    let buffer = mem.read_u32(ptr.checked_add(4)?)?;
    let mut bytes = vec![0u8; byte_len - byte_len % 2];
    if !bytes.is_empty() && !mem.read(buffer, &mut bytes) {
        return None;
    }
    Some(bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect())
}

/// Writes an `ANSI_STRING`/`UNICODE_STRING` header: length, capacity, buffer.
fn write_string_header(mem: &mut dyn GuestMemory, ptr: u32, length: u16, capacity: u16, buffer: u32) -> bool {
    mem.write_u16(ptr, length) && mem.write_u16(ptr + 2, capacity) && mem.write_u32(ptr + 4, buffer)
}

impl Kernel {
    /// `RtlEqualString(a, b, case_insensitive)`: 1 if equal, else 0. A bad
    /// pointer counts as "not equal" (real code would fault; we'd rather not).
    pub(crate) fn rtl_equal_string(&mut self, mem: &mut dyn GuestMemory, a: u32, b: u32, case_insensitive: u32) -> u32 {
        let (Some(a), Some(b)) = (read_ansi_string_bytes(mem, a), read_ansi_string_bytes(mem, b)) else { return 0 };
        let equal = if case_insensitive & 0xFF != 0 { a.eq_ignore_ascii_case(&b) } else { a == b };
        u32::from(equal)
    }

    /// `RtlCompareMemoryUlong(source, length, pattern)`: how many bytes from
    /// the start are a repeat of the 32-bit `pattern`. Counts whole words
    /// only, so the answer is always a multiple of four.
    pub(crate) fn rtl_compare_memory_ulong(&mut self, mem: &mut dyn GuestMemory, source: u32, length: u32, pattern: u32) -> u32 {
        let mut matched = 0u32;
        while matched + 4 <= length {
            match source.checked_add(matched).and_then(|at| mem.read_u32(at)) {
                Some(word) if word == pattern => matched += 4,
                _ => break,
            }
        }
        matched
    }

    /// `RtlAnsiStringToUnicodeString(dest, source, allocate)`.
    ///
    /// With `allocate`, the buffer comes from the pool (free it with
    /// `RtlFreeUnicodeString`). Without it, the text goes into the buffer the
    /// caller already set up, and if that's too small we copy what fits and
    /// say `STATUS_BUFFER_OVERFLOW`, which is what NT does.
    pub(crate) fn rtl_ansi_to_unicode(&mut self, mem: &mut dyn GuestMemory, dest: u32, source: u32, allocate: u32) -> u32 {
        let Some(text) = read_ansi_string_bytes(mem, source) else { return STATUS_INVALID_PARAMETER };
        let units: Vec<u8> = text.iter().flat_map(|&b| u16::from(b).to_le_bytes()).collect();
        self.convert_into(mem, dest, &units, 2, allocate & 0xFF != 0)
    }

    /// `RtlUnicodeStringToAnsiString(dest, source, allocate)`; see above.
    pub(crate) fn rtl_unicode_to_ansi(&mut self, mem: &mut dyn GuestMemory, dest: u32, source: u32, allocate: u32) -> u32 {
        let Some(units) = read_unicode_string(mem, source) else { return STATUS_INVALID_PARAMETER };
        let bytes: Vec<u8> = units.iter().map(|&u| u8::try_from(u).unwrap_or(b'?')).collect();
        self.convert_into(mem, dest, &bytes, 1, allocate & 0xFF != 0)
    }

    /// The shared tail of both converters. `unit` is the character size in
    /// bytes (1 for ANSI, 2 for Unicode) and `data` is the converted text.
    fn convert_into(&mut self, mem: &mut dyn GuestMemory, dest: u32, data: &[u8], unit: usize, allocate: bool) -> u32 {
        let terminated = data.len() + unit; // room for the NUL we add
        let (buffer, capacity) = if allocate {
            let Ok(len) = u16::try_from(terminated) else { return STATUS_INVALID_PARAMETER };
            match self.pool.alloc(u32::from(len), 16) {
                Some(b) => (b, len),
                None => return STATUS_NO_MEMORY,
            }
        } else {
            // The caller's own buffer: its address and capacity are already in `dest`.
            let (Some(cap), Some(buf)) = (mem.read_u16(dest.wrapping_add(2)), mem.read_u32(dest.wrapping_add(4))) else {
                return STATUS_INVALID_PARAMETER;
            };
            (buf, cap)
        };
        let fit = data.len().min(usize::from(capacity) / unit * unit);
        let mut out = data[..fit].to_vec();
        if out.len() + unit <= usize::from(capacity) {
            out.extend(std::iter::repeat(0).take(unit)); // the terminator, when it fits
        }
        if !out.is_empty() && !mem.write(buffer, &out) {
            if allocate {
                self.pool.free(buffer);
            }
            return STATUS_INVALID_PARAMETER;
        }
        if !write_string_header(mem, dest, fit as u16, capacity, buffer) {
            if allocate {
                self.pool.free(buffer);
            }
            return STATUS_INVALID_PARAMETER;
        }
        if fit < data.len() {
            STATUS_BUFFER_OVERFLOW
        } else {
            STATUS_SUCCESS
        }
    }

    /// `RtlFreeAnsiString` / `RtlFreeUnicodeString`: gives back a buffer the
    /// converters allocated. Both are the same operation: free the pointer
    /// in the string header. Quietly ignores anything that isn't ours.
    pub(crate) fn rtl_free_string(&mut self, mem: &mut dyn GuestMemory, string: u32) {
        if let Some(buffer) = string.checked_add(4).and_then(|at| mem.read_u32(at)) {
            self.pool.free(buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exports;
    use crate::kernel::Outcome;
    use crate::memory::FlatMemory;

    fn rig() -> (Kernel, FlatMemory) {
        (Kernel::new((0x20000, 0x30000), (0x30000, 0x40000)), FlatMemory::new(0x10000, 0x100000))
    }

    fn call(kernel: &mut Kernel, mem: &mut FlatMemory, name: &str, args: &[u32]) -> u32 {
        match kernel.call(mem, u32::from(exports::by_name(name).unwrap().ordinal), args) {
            Outcome::Return(v) => v,
            other => panic!("{name}: {other:?}"),
        }
    }

    /// An ANSI_STRING at `at` pointing at `text` stored just after it.
    fn put_ansi(mem: &mut FlatMemory, at: u32, text: &[u8], capacity: u16) {
        mem.write(at + 16, text);
        mem.write_u16(at, text.len() as u16);
        mem.write_u16(at + 2, capacity);
        mem.write_u32(at + 4, at + 16);
    }

    /// A UNICODE_STRING at `at` holding `text` as UTF-16.
    fn put_unicode(mem: &mut FlatMemory, at: u32, text: &[u16], capacity_bytes: u16) {
        for (i, u) in text.iter().enumerate() {
            mem.write_u16(at + 16 + i as u32 * 2, *u);
        }
        mem.write_u16(at, (text.len() * 2) as u16);
        mem.write_u16(at + 2, capacity_bytes);
        mem.write_u32(at + 4, at + 16);
    }

    #[test]
    fn strings_compare_with_or_without_case() {
        let (mut kernel, mut mem) = rig();
        put_ansi(&mut mem, 0x40000, b"Default.XBE", 12);
        put_ansi(&mut mem, 0x40100, b"default.xbe", 12);
        put_ansi(&mut mem, 0x40200, b"default.xb", 11);
        assert_eq!(call(&mut kernel, &mut mem, "RtlEqualString", &[0x40000, 0x40100, 0]), 0);
        assert_eq!(call(&mut kernel, &mut mem, "RtlEqualString", &[0x40000, 0x40100, 1]), 1);
        assert_eq!(call(&mut kernel, &mut mem, "RtlEqualString", &[0x40000, 0x40000, 0]), 1);
        assert_eq!(call(&mut kernel, &mut mem, "RtlEqualString", &[0x40100, 0x40200, 1]), 0, "different lengths");
        assert_eq!(call(&mut kernel, &mut mem, "RtlEqualString", &[0, 0x40100, 1]), 0, "a bad pointer is just 'no'");
    }

    #[test]
    fn memory_is_compared_against_a_repeating_word() {
        let (mut kernel, mut mem) = rig();
        for i in 0..4 {
            mem.write_u32(0x40000 + i * 4, 0xCAFE_F00D);
        }
        mem.write_u32(0x40010, 0x1234_5678);
        assert_eq!(call(&mut kernel, &mut mem, "RtlCompareMemoryUlong", &[0x40000, 64, 0xCAFE_F00D]), 16);
        assert_eq!(call(&mut kernel, &mut mem, "RtlCompareMemoryUlong", &[0x40000, 10, 0xCAFE_F00D]), 8, "whole words only");
        assert_eq!(call(&mut kernel, &mut mem, "RtlCompareMemoryUlong", &[0x40000, 16, 0xDEAD_BEEF]), 0);
        assert_eq!(call(&mut kernel, &mut mem, "RtlCompareMemoryUlong", &[0xFFFF_0000, 16, 0]), 0, "bad memory stops the count");
    }

    #[test]
    fn ansi_turns_into_unicode_in_pool_memory_and_can_be_freed() {
        let (mut kernel, mut mem) = rig();
        let text = br"D:\game";
        let chars = text.len() as u16;
        put_ansi(&mut mem, 0x40000, text, chars + 1);
        assert_eq!(call(&mut kernel, &mut mem, "RtlAnsiStringToUnicodeString", &[0x40100, 0x40000, 1]), STATUS_SUCCESS);
        assert_eq!(mem.read_u16(0x40100), Some(chars * 2), "length counts bytes: two per character");
        assert_eq!(mem.read_u16(0x40102), Some(chars * 2 + 2), "with room for the terminator");
        let buffer = mem.read_u32(0x40104).unwrap();
        assert!(buffer >= 0x20000 && buffer < 0x30000, "it came from the pool");
        assert_eq!(mem.read_u16(buffer), Some(u16::from(b'D')));
        assert_eq!(mem.read_u16(buffer + 2 * (chars as u32 - 1)), Some(u16::from(b'e')), "the last character");
        assert_eq!(mem.read_u16(buffer + 2 * chars as u32), Some(0), "NUL-terminated");

        assert_eq!(kernel.pool.allocated_blocks(), 1);
        call(&mut kernel, &mut mem, "RtlFreeUnicodeString", &[0x40100]);
        assert_eq!(kernel.pool.allocated_blocks(), 0);
    }

    #[test]
    fn unicode_turns_back_into_ansi_with_question_marks_for_the_wide_ones() {
        let (mut kernel, mut mem) = rig();
        put_unicode(&mut mem, 0x40000, &[b'o' as u16, b'k' as u16, 0x263A], 8);
        assert_eq!(call(&mut kernel, &mut mem, "RtlUnicodeStringToAnsiString", &[0x40100, 0x40000, 1]), STATUS_SUCCESS);
        assert_eq!((mem.read_u16(0x40100), mem.read_u16(0x40102)), (Some(3), Some(4)));
        let buffer = mem.read_u32(0x40104).unwrap();
        let mut text = [0u8; 4];
        mem.read(buffer, &mut text);
        assert_eq!(&text, b"ok?\0");
        call(&mut kernel, &mut mem, "RtlFreeAnsiString", &[0x40100]);
        assert_eq!(kernel.pool.allocated_blocks(), 0);
    }

    #[test]
    fn a_caller_supplied_buffer_is_filled_or_reported_too_small() {
        let (mut kernel, mut mem) = rig();
        put_ansi(&mut mem, 0x40000, b"abcdef", 7);
        // Room for 5 characters (10 bytes), but the text is 6.
        put_unicode(&mut mem, 0x40100, &[], 10);
        assert_eq!(call(&mut kernel, &mut mem, "RtlAnsiStringToUnicodeString", &[0x40100, 0x40000, 0]), STATUS_BUFFER_OVERFLOW);
        assert_eq!(mem.read_u16(0x40100), Some(10), "what fit was copied");
        assert_eq!(mem.read_u16(0x40110), Some(u16::from(b'a')));
        // Plenty of room: the same call succeeds.
        put_unicode(&mut mem, 0x40200, &[], 64);
        assert_eq!(call(&mut kernel, &mut mem, "RtlAnsiStringToUnicodeString", &[0x40200, 0x40000, 0]), STATUS_SUCCESS);
        assert_eq!(mem.read_u16(0x40200), Some(12));
        // Bad pointers don't panic.
        assert_eq!(call(&mut kernel, &mut mem, "RtlAnsiStringToUnicodeString", &[0x40200, 0xFFFF_0000, 0]), STATUS_INVALID_PARAMETER);
        assert_eq!(call(&mut kernel, &mut mem, "RtlUnicodeStringToAnsiString", &[0xFFFF_0000, 0x40200, 0]), STATUS_INVALID_PARAMETER);
        call(&mut kernel, &mut mem, "RtlFreeAnsiString", &[0xFFFF_0000]);
    }
}
