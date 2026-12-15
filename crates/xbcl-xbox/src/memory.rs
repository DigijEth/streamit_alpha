//! The game's memory, as the kernel layer reads and writes it.
//!
//! The kernel functions take pointers into the game's address space (a
//! string to measure, a place to put a handle). [`GuestMemory`] is how this
//! layer reaches those bytes without knowing where they live: the real
//! runner implements it over the game's mapped memory, and tests implement it
//! over a plain buffer ([`FlatMemory`]). Every access is checked and returns
//! `None` or `false` for an address outside the memory, never panics.

/// Read and write access to the game's address space.
pub trait GuestMemory {
    fn read(&self, addr: u32, buf: &mut [u8]) -> bool;
    fn write(&mut self, addr: u32, data: &[u8]) -> bool;

    fn read_u16(&self, addr: u32) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read(addr, &mut b).then(|| u16::from_le_bytes(b))
    }

    fn read_u32(&self, addr: u32) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read(addr, &mut b).then(|| u32::from_le_bytes(b))
    }

    /// Xbox "LARGE_INTEGER"s (file offsets and sizes) are 64-bit, little-endian.
    fn read_u64(&self, addr: u32) -> Option<u64> {
        let mut b = [0u8; 8];
        self.read(addr, &mut b).then(|| u64::from_le_bytes(b))
    }

    fn write_u64(&mut self, addr: u32, value: u64) -> bool {
        self.write(addr, &value.to_le_bytes())
    }

    fn write_u16(&mut self, addr: u32, value: u16) -> bool {
        self.write(addr, &value.to_le_bytes())
    }

    fn write_u32(&mut self, addr: u32, value: u32) -> bool {
        self.write(addr, &value.to_le_bytes())
    }

    /// Reads a NUL-terminated string of at most `max` bytes (not counting
    /// the NUL). `None` if it runs off the memory or has no end within `max`.
    fn read_cstr(&self, addr: u32, max: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        for i in 0..=max as u32 {
            let mut b = [0u8; 1];
            if !self.read(addr.checked_add(i)?, &mut b) {
                return None;
            }
            if b[0] == 0 {
                return Some(out);
            }
            out.push(b[0]);
        }
        None
    }
}

/// One contiguous block of memory starting at `base`.
#[derive(Debug, Clone)]
pub struct FlatMemory {
    base: u32,
    data: Vec<u8>,
}

impl FlatMemory {
    pub fn new(base: u32, size: usize) -> Self {
        Self { base, data: vec![0; size] }
    }

    fn range(&self, addr: u32, len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(addr.checked_sub(self.base)?).ok()?;
        let end = start.checked_add(len)?;
        (end <= self.data.len()).then_some(start..end)
    }
}

impl GuestMemory for FlatMemory {
    fn read(&self, addr: u32, buf: &mut [u8]) -> bool {
        match self.range(addr, buf.len()) {
            Some(r) => {
                buf.copy_from_slice(&self.data[r]);
                true
            }
            None => false,
        }
    }

    fn write(&mut self, addr: u32, data: &[u8]) -> bool {
        match self.range(addr, data.len()) {
            Some(r) => {
                self.data[r].copy_from_slice(data);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_inside_the_memory_work_and_outside_fail() {
        let mut m = FlatMemory::new(0x1000, 16);
        assert!(m.write_u32(0x1004, 0xDEAD_BEEF));
        assert_eq!(m.read_u32(0x1004), Some(0xDEAD_BEEF));
        assert_eq!(m.read_u16(0x1004), Some(0xBEEF), "little-endian, like the Xbox");
        assert!(m.write_u64(0x1008, 0x0102_0304_0506_0708));
        assert_eq!(m.read_u64(0x1008), Some(0x0102_0304_0506_0708));
        assert_eq!(m.read_u32(0x1008), Some(0x0506_0708), "low half first");
        assert!(m.write_u16(0x100E, 1));
        assert!(!m.write_u32(0x100E, 1), "runs off the end");
        assert_eq!(m.read_u32(0xFFC), None, "below the base");
        assert_eq!(m.read_u32(u32::MAX - 1), None, "address arithmetic does not wrap");
    }

    #[test]
    fn strings_stop_at_the_nul_and_are_length_limited() {
        let mut m = FlatMemory::new(0, 32);
        m.write(8, b"hello\0").then_some(()).unwrap();
        assert_eq!(m.read_cstr(8, 16), Some(b"hello".to_vec()));
        m.write(16, b"abcdefgh").then_some(()).unwrap();
        assert_eq!(m.read_cstr(16, 4), None, "no NUL within the limit");
        m.write(28, b"wxyz").then_some(()).unwrap();
        assert_eq!(m.read_cstr(28, 64), None, "runs off the memory before a NUL");
        assert_eq!(m.read_cstr(0, 16), Some(Vec::new()), "an empty string");
    }
}
