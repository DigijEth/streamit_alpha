//! Reading original Xbox executables (`.xbe`).
//!
//! An XBE is not a PE file: it has its own header at a fixed layout, a table
//! of sections, and a table of **kernel imports** the game calls by ordinal
//! number (there are no DLL names; every import is the Xbox kernel's).
//!
//! [`Xbe::parse`] reads the header, certificate and section table;
//! [`Xbe::kernel_imports`] lists the ordinals the game imports;
//! [`Xbe::map`] lays the image out as it sits in the Xbox's memory. Nothing
//! here runs the program, and every read is bounds-checked.
//!
//! Layout and the entry-point and thunk-table encodings follow the community
//! documentation of the format. They have been checked against hand-built
//! files, **not yet against a real XBE**.

const HEADER_LEN: usize = 0x178;
const SECTION_HEADER_LEN: usize = 56;
const MAX_SECTIONS: usize = 256;
const MAX_IMAGE: u64 = 128 << 20;
const MAX_KERNEL_IMPORTS: usize = 4096;

/// The entry point and the kernel thunk table address are stored XORed with
/// a key, one for retail builds and one for debug builds.
const ENTRY_KEY_RETAIL: u32 = 0xA8FC_57AB;
const ENTRY_KEY_DEBUG: u32 = 0x9485_9D4B;
const THUNK_KEY_RETAIL: u32 = 0x5B6D_40B6;
const THUNK_KEY_DEBUG: u32 = 0xEFB1_F152;

/// Why an XBE couldn't be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum XbeError {
    #[error("not an XBE: no XBEH header")]
    NotXbe,
    #[error("the file ends before a structure it describes")]
    Truncated,
    #[error("invalid: {0}")]
    Invalid(&'static str),
}

/// Whether the XBE was built for a retail or a debug (development) kit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    Retail,
    Debug,
}

/// One section of the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XbeSection {
    pub name: String,
    pub flags: u32,
    /// Address in Xbox memory.
    pub virtual_addr: u32,
    pub virtual_size: u32,
    /// Where its bytes are in the file.
    pub raw_addr: u32,
    pub raw_size: u32,
}

/// A parsed XBE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xbe {
    pub base_addr: u32,
    pub size_of_headers: u32,
    pub size_of_image: u32,
    pub build: Build,
    /// Where execution starts (decoded).
    pub entry_point: u32,
    /// The title id from the certificate, and the title's name.
    pub title_id: u32,
    pub title_name: String,
    pub sections: Vec<XbeSection>,
    kernel_thunk_addr: u32,
    /// Xbox address of the TLS directory (0 if none): the template for each
    /// thread's `__declspec(thread)` data.
    pub tls_addr: u32,
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, XbeError> {
    data.get(at..at.checked_add(4).ok_or(XbeError::Truncated)?)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(XbeError::Truncated)
}

impl Xbe {
    pub fn parse(data: &[u8]) -> Result<Xbe, XbeError> {
        if data.get(..4) != Some(b"XBEH") {
            return Err(XbeError::NotXbe);
        }
        if data.len() < HEADER_LEN {
            return Err(XbeError::Truncated);
        }
        let base_addr = u32_at(data, 0x104)?;
        let size_of_headers = u32_at(data, 0x108)?;
        let size_of_image = u32_at(data, 0x10C)?;
        if size_of_image == 0 || u64::from(size_of_image) > MAX_IMAGE || (size_of_headers as usize) < HEADER_LEN {
            return Err(XbeError::Invalid("header or image size"));
        }
        let cert_addr = u32_at(data, 0x118)?;
        let section_count = u32_at(data, 0x11C)? as usize;
        let sections_addr = u32_at(data, 0x120)?;
        if section_count > MAX_SECTIONS {
            return Err(XbeError::Invalid("too many sections"));
        }
        let in_image = |va: u32| va >= base_addr && va - base_addr < size_of_image;
        // Retail and debug builds encode the entry point and thunk table with
        // different keys; the right one gives an address inside the image.
        let (entry_point, build) = {
            let raw = u32_at(data, 0x128)?;
            let (retail, debug) = (raw ^ ENTRY_KEY_RETAIL, raw ^ ENTRY_KEY_DEBUG);
            if in_image(retail) {
                (retail, Build::Retail)
            } else if in_image(debug) {
                (debug, Build::Debug)
            } else {
                return Err(XbeError::Invalid("entry point is outside the image"));
            }
        };
        let tls_addr = u32_at(data, 0x12C)?;
        let thunk_raw = u32_at(data, 0x158)?;
        let kernel_thunk_addr = thunk_raw ^ if build == Build::Retail { THUNK_KEY_RETAIL } else { THUNK_KEY_DEBUG };

        let header_offset = |va: u32| -> Result<usize, XbeError> {
            let off = va.checked_sub(base_addr).ok_or(XbeError::Invalid("address below the base"))?;
            if off >= size_of_headers {
                return Err(XbeError::Invalid("address outside the headers"));
            }
            Ok(off as usize)
        };
        let (mut title_id, mut title_name) = (0, String::new());
        if let Ok(cert) = header_offset(cert_addr) {
            title_id = u32_at(data, cert + 8).unwrap_or(0);
            let units: Vec<u16> = data
                .get(cert + 12..cert + 12 + 80)
                .unwrap_or(&[])
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .take_while(|&u| u != 0)
                .collect();
            title_name = String::from_utf16_lossy(&units);
        }

        let table = header_offset(sections_addr)?;
        let mut sections = Vec::with_capacity(section_count);
        for i in 0..section_count {
            let at = table + i * SECTION_HEADER_LEN;
            let name_off = header_offset(u32_at(data, at + 20)?)?;
            let name_bytes = data.get(name_off..).ok_or(XbeError::Truncated)?;
            let len = name_bytes.iter().take(64).position(|&b| b == 0).ok_or(XbeError::Invalid("section name"))?;
            sections.push(XbeSection {
                name: String::from_utf8_lossy(&name_bytes[..len]).into_owned(),
                flags: u32_at(data, at)?,
                virtual_addr: u32_at(data, at + 4)?,
                virtual_size: u32_at(data, at + 8)?,
                raw_addr: u32_at(data, at + 12)?,
                raw_size: u32_at(data, at + 16)?,
            });
        }
        Ok(Xbe { base_addr, size_of_headers, size_of_image, build, entry_point, title_id, title_name, sections, kernel_thunk_addr, tls_addr })
    }

    /// The file offset of the byte at Xbox address `va`, if it has file
    /// contents (the headers, or the file-backed part of a section).
    pub fn va_to_offset(&self, va: u32) -> Option<usize> {
        if va >= self.base_addr && va - self.base_addr < self.size_of_headers {
            return Some((va - self.base_addr) as usize);
        }
        self.sections.iter().find_map(|s| {
            let into = va.checked_sub(s.virtual_addr)?;
            (into < s.raw_size && into < s.virtual_size).then(|| s.raw_addr as usize + into as usize)
        })
    }

    /// Where the kernel thunk table sits in Xbox memory: the game's imports
    /// are read from here, and a loader overwrites each entry with the
    /// address of the function.
    pub fn kernel_thunk_va(&self) -> u32 {
        self.kernel_thunk_addr
    }

    /// The Xbox kernel functions the game imports, by ordinal.
    pub fn kernel_imports(&self, data: &[u8]) -> Result<Vec<u32>, XbeError> {
        let start = self.va_to_offset(self.kernel_thunk_addr).ok_or(XbeError::Invalid("kernel thunk table address"))?;
        let mut ordinals = Vec::new();
        for i in 0..MAX_KERNEL_IMPORTS {
            let entry = u32_at(data, start + i * 4)?;
            if entry == 0 {
                return Ok(ordinals);
            }
            if entry & 0x8000_0000 == 0 {
                return Err(XbeError::Invalid("kernel thunk entry is not an ordinal"));
            }
            ordinals.push(entry & 0x7FFF_FFFF);
        }
        Err(XbeError::Invalid("kernel thunk table has no end"))
    }

    /// Lays the image out as it sits in Xbox memory: the headers at the base
    /// address, each section at its virtual address, and the part of a
    /// section that has no file bytes zeroed. Returns `size_of_image` bytes.
    pub fn map(&self, data: &[u8]) -> Result<Vec<u8>, XbeError> {
        let mut image = vec![0u8; self.size_of_image as usize];
        let headers = (self.size_of_headers as usize).min(image.len());
        image[..headers].copy_from_slice(data.get(..headers).ok_or(XbeError::Truncated)?);
        for s in &self.sections {
            let dest = s.virtual_addr.checked_sub(self.base_addr).ok_or(XbeError::Invalid("section below the base"))? as usize;
            let copy = s.raw_size.min(s.virtual_size) as usize;
            let src = data.get(s.raw_addr as usize..(s.raw_addr as usize).saturating_add(copy)).ok_or(XbeError::Truncated)?;
            image
                .get_mut(dest..dest.saturating_add(copy))
                .ok_or(XbeError::Invalid("section outside the image"))?
                .copy_from_slice(src);
        }
        Ok(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u32 = 0x1_0000;

    fn put32(v: &mut [u8], at: usize, x: u32) {
        v[at..at + 4].copy_from_slice(&x.to_le_bytes());
    }

    /// A hand-built XBE: two sections, a certificate, and a kernel thunk
    /// table importing ordinals 1 and 0x42.
    fn sample(build: Build) -> Vec<u8> {
        let (ek, tk) = match build {
            Build::Retail => (ENTRY_KEY_RETAIL, THUNK_KEY_RETAIL),
            Build::Debug => (ENTRY_KEY_DEBUG, THUNK_KEY_DEBUG),
        };
        let mut f = vec![0u8; 0x2100];
        f[..4].copy_from_slice(b"XBEH");
        put32(&mut f, 0x104, BASE);
        put32(&mut f, 0x108, 0x1000); // headers
        put32(&mut f, 0x10C, 0x4000); // image
        put32(&mut f, 0x118, BASE + 0x200); // certificate
        put32(&mut f, 0x11C, 2); // sections
        put32(&mut f, 0x120, BASE + 0x300);
        put32(&mut f, 0x128, (BASE + 0x1000) ^ ek); // entry: start of .text
        put32(&mut f, 0x158, (BASE + 0x2040) ^ tk); // thunk table in .data
        // Certificate: title id and a UTF-16 name.
        put32(&mut f, 0x200 + 8, 0x4D53_0004);
        for (i, c) in "Test Title".encode_utf16().enumerate() {
            f[0x200 + 12 + i * 2..0x200 + 14 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        // Section headers: (flags, vaddr, vsize, raw, rsize, name at).
        for (i, (va, vs, raw, rs, name_at)) in
            [(BASE + 0x1000, 0x1000u32, 0x1000u32, 0x1000u32, 0x3C0u32), (BASE + 0x2000, 0x2000, 0x2000, 0x100, 0x3C8)].iter().enumerate()
        {
            let at = 0x300 + i * SECTION_HEADER_LEN;
            put32(&mut f, at, 7);
            put32(&mut f, at + 4, *va);
            put32(&mut f, at + 8, *vs);
            put32(&mut f, at + 12, *raw);
            put32(&mut f, at + 16, *rs);
            put32(&mut f, at + 20, BASE + *name_at);
        }
        f[0x3C0..0x3C6].copy_from_slice(b".text\0");
        f[0x3C8..0x3CE].copy_from_slice(b".data\0");
        f[0x1000] = 0xC3; // a "ret" at the entry point
        put32(&mut f, 0x2040, 0x8000_0001);
        put32(&mut f, 0x2044, 0x8000_0042);
        f
    }

    #[test]
    fn the_header_certificate_and_sections_are_read() {
        let xbe = Xbe::parse(&sample(Build::Retail)).unwrap();
        assert_eq!((xbe.base_addr, xbe.size_of_image), (BASE, 0x4000));
        assert_eq!(xbe.build, Build::Retail);
        assert_eq!(xbe.entry_point, BASE + 0x1000);
        assert_eq!((xbe.title_id, xbe.title_name.as_str()), (0x4D53_0004, "Test Title"));
        let names: Vec<_> = xbe.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, [".text", ".data"]);
        assert_eq!(xbe.sections[1].virtual_size, 0x2000);
        assert_eq!(xbe.sections[1].raw_size, 0x100);
    }

    #[test]
    fn debug_builds_use_the_other_keys() {
        let file = sample(Build::Debug);
        let xbe = Xbe::parse(&file).unwrap();
        assert_eq!(xbe.build, Build::Debug);
        assert_eq!(xbe.entry_point, BASE + 0x1000);
        assert_eq!(xbe.kernel_imports(&file).unwrap(), vec![1, 0x42]);
    }

    #[test]
    fn kernel_imports_are_listed_by_ordinal() {
        let file = sample(Build::Retail);
        assert_eq!(Xbe::parse(&file).unwrap().kernel_imports(&file).unwrap(), vec![1, 0x42]);
    }

    #[test]
    fn the_image_is_laid_out_with_zeroed_tails() {
        let file = sample(Build::Retail);
        let xbe = Xbe::parse(&file).unwrap();
        let image = xbe.map(&file).unwrap();
        assert_eq!(image.len(), 0x4000);
        assert_eq!(&image[..4], b"XBEH");
        assert_eq!(image[0x1000], 0xC3, "the code sits at its virtual address, 0x1000 above the base");
        assert_eq!(u32::from_le_bytes(image[0x2040..0x2044].try_into().unwrap()), 0x8000_0001);
        assert!(image[0x2100..0x4000].iter().all(|&b| b == 0), "the unbacked part of .data is zero");
    }

    #[test]
    fn bad_files_are_errors_and_never_panic() {
        assert_eq!(Xbe::parse(b"MZ\0\0"), Err(XbeError::NotXbe));
        assert_eq!(Xbe::parse(b"XBEH"), Err(XbeError::Truncated));
        let mut no_entry = sample(Build::Retail);
        put32(&mut no_entry, 0x128, 0x1234_5678);
        assert!(matches!(Xbe::parse(&no_entry), Err(XbeError::Invalid(_))));

        let full = sample(Build::Retail);
        for len in 0..full.len() {
            let cut = &full[..len];
            if let Ok(xbe) = Xbe::parse(cut) {
                let _ = xbe.kernel_imports(cut);
                let _ = xbe.map(cut);
            }
        }
        for at in 0..0x400 {
            let mut bad = full.clone();
            bad[at] = bad[at].wrapping_add(0x55);
            if let Ok(xbe) = Xbe::parse(&bad) {
                let _ = xbe.kernel_imports(&bad);
                let _ = xbe.map(&bad);
            }
        }
    }
}
