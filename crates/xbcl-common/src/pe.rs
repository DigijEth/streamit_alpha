//! Reading Windows PE executables (`.exe` / `.dll`), the format the GDK
//! (Xbox One / Series) games use and the one the other consoles' formats build
//! on.
//!
//! [`PeImage::parse`] reads the headers and section table and checks every
//! offset against the file; [`PeImage::imports`] lists what the program
//! imports; [`PeImage::map`] lays the sections out as they sit in memory and
//! applies base relocations for a chosen load address. **Nothing here runs
//! the program**: it only produces bytes. Every read is bounds-checked, so a
//! truncated or hostile file gives an error, never a panic.
//!
//! Little-endian PE32 and PE32+ only. (The Xbox 360's PowerPC images are
//! big-endian and belong to its own core.)

const MAX_SECTIONS: usize = 96;
const MAX_IMAGE: u64 = 2 << 30;
const MAX_IMPORT_MODULES: usize = 1024;
const MAX_IMPORTS_PER_MODULE: usize = 65_536;
const MAX_STRING: usize = 512;

/// Why an image couldn't be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PeError {
    #[error("not a PE file: {0}")]
    NotPe(&'static str),
    #[error("the file ends before a structure it describes")]
    Truncated,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("invalid: {0}")]
    Invalid(&'static str),
}

/// A section of the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

/// One imported function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Import {
    Name { hint: u16, name: String },
    Ordinal(u16),
}

/// The imports from one DLL, with where the loader should write each address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedModule {
    pub dll: String,
    pub imports: Vec<Import>,
    /// RVA of the first slot of this module's import address table; slot `i`
    /// is at `iat_rva + i * pointer_size`.
    pub iat_rva: u32,
}

/// A parsed header set. Holds no copy of the file; pass the same bytes to the
/// methods that read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeImage {
    pub is_64: bool,
    pub machine: u16,
    pub image_base: u64,
    pub entry_rva: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub sections: Vec<Section>,
    import_dir: (u32, u32),
    reloc_dir: (u32, u32),
}

fn u16_at(data: &[u8], at: usize) -> Result<u16, PeError> {
    data.get(at..at.checked_add(2).ok_or(PeError::Truncated)?)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or(PeError::Truncated)
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, PeError> {
    data.get(at..at.checked_add(4).ok_or(PeError::Truncated)?)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(PeError::Truncated)
}

fn u64_at(data: &[u8], at: usize) -> Result<u64, PeError> {
    data.get(at..at.checked_add(8).ok_or(PeError::Truncated)?)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        .ok_or(PeError::Truncated)
}

impl PeImage {
    /// Parses the headers and section table of `data`.
    pub fn parse(data: &[u8]) -> Result<PeImage, PeError> {
        if data.get(..2) != Some(b"MZ") {
            return Err(PeError::NotPe("no MZ header"));
        }
        let pe = u32_at(data, 0x3C)? as usize;
        if data.get(pe..pe.saturating_add(4)) != Some(b"PE\0\0") {
            return Err(PeError::NotPe("no PE signature"));
        }
        let coff = pe + 4;
        let machine = u16_at(data, coff)?;
        let section_count = usize::from(u16_at(data, coff + 2)?);
        let optional_size = usize::from(u16_at(data, coff + 16)?);
        if section_count > MAX_SECTIONS {
            return Err(PeError::Invalid("too many sections"));
        }
        let opt = coff + 20;
        let is_64 = match u16_at(data, opt)? {
            0x10B => false,
            0x20B => true,
            other => return Err(PeError::Unsupported(format!("optional header magic {other:#x}"))),
        };
        let entry_rva = u32_at(data, opt + 16)?;
        let image_base = if is_64 { u64_at(data, opt + 24)? } else { u64::from(u32_at(data, opt + 28)?) };
        let size_of_image = u32_at(data, opt + 56)?;
        let size_of_headers = u32_at(data, opt + 60)?;
        if u64::from(size_of_image) > MAX_IMAGE || size_of_image == 0 {
            return Err(PeError::Invalid("image size"));
        }
        let dirs_at = opt + if is_64 { 112 } else { 96 };
        let dir_count = u32_at(data, dirs_at - 4)?.min(16) as usize;
        let dir = |index: usize| -> Result<(u32, u32), PeError> {
            if index >= dir_count {
                return Ok((0, 0));
            }
            Ok((u32_at(data, dirs_at + index * 8)?, u32_at(data, dirs_at + index * 8 + 4)?))
        };
        let import_dir = dir(1)?;
        let reloc_dir = dir(5)?;

        let table = opt + optional_size;
        let mut sections = Vec::with_capacity(section_count);
        for i in 0..section_count {
            let at = table + i * 40;
            let name_bytes = data.get(at..at + 8).ok_or(PeError::Truncated)?;
            let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(8);
            sections.push(Section {
                name: String::from_utf8_lossy(&name_bytes[..end]).into_owned(),
                virtual_size: u32_at(data, at + 8)?,
                virtual_address: u32_at(data, at + 12)?,
                raw_size: u32_at(data, at + 16)?,
                raw_offset: u32_at(data, at + 20)?,
                characteristics: u32_at(data, at + 36)?,
            });
        }
        Ok(PeImage { is_64, machine, image_base, entry_rva, size_of_image, size_of_headers, sections, import_dir, reloc_dir })
    }

    fn pointer_size(&self) -> usize {
        if self.is_64 {
            8
        } else {
            4
        }
    }

    /// Where in the file the byte at `rva` lives, if it has file contents.
    pub fn rva_to_offset(&self, rva: u32) -> Option<usize> {
        if rva < self.size_of_headers {
            return Some(rva as usize);
        }
        self.sections.iter().find_map(|s| {
            let into = rva.checked_sub(s.virtual_address)?;
            (into < s.raw_size && into < s.virtual_size.max(s.raw_size)).then(|| s.raw_offset as usize + into as usize)
        })
    }

    fn cstr_at_rva(&self, data: &[u8], rva: u32) -> Result<String, PeError> {
        let start = self.rva_to_offset(rva).ok_or(PeError::Invalid("string outside the image"))?;
        let bytes = data.get(start..).ok_or(PeError::Truncated)?;
        let len = bytes.iter().take(MAX_STRING).position(|&b| b == 0).ok_or(PeError::Invalid("unterminated string"))?;
        Ok(String::from_utf8_lossy(&bytes[..len]).into_owned())
    }

    /// Lists every module the image imports from, and which functions.
    pub fn imports(&self, data: &[u8]) -> Result<Vec<ImportedModule>, PeError> {
        let (dir_rva, _) = self.import_dir;
        if dir_rva == 0 {
            return Ok(Vec::new());
        }
        let start = self.rva_to_offset(dir_rva).ok_or(PeError::Invalid("import directory outside the image"))?;
        let width = self.pointer_size();
        let mut modules = Vec::new();
        for i in 0..MAX_IMPORT_MODULES {
            let at = start + i * 20;
            let (ilt, name_rva, iat) = (u32_at(data, at)?, u32_at(data, at + 12)?, u32_at(data, at + 16)?);
            if ilt == 0 && name_rva == 0 && iat == 0 {
                return Ok(modules);
            }
            let dll = self.cstr_at_rva(data, name_rva)?;
            let thunks = if ilt != 0 { ilt } else { iat };
            let base = self.rva_to_offset(thunks).ok_or(PeError::Invalid("import table outside the image"))?;
            let mut imports = Vec::new();
            for n in 0..MAX_IMPORTS_PER_MODULE {
                let entry = if self.is_64 { u64_at(data, base + n * width)? } else { u64::from(u32_at(data, base + n * width)?) };
                if entry == 0 {
                    break;
                }
                let ordinal_flag = if self.is_64 { 1u64 << 63 } else { 1u64 << 31 };
                if entry & ordinal_flag != 0 {
                    imports.push(Import::Ordinal((entry & 0xFFFF) as u16));
                } else {
                    let rva = u32::try_from(entry & 0x7FFF_FFFF).map_err(|_| PeError::Invalid("import name"))?;
                    let off = self.rva_to_offset(rva).ok_or(PeError::Invalid("import name outside the image"))?;
                    imports.push(Import::Name { hint: u16_at(data, off)?, name: self.cstr_at_rva(data, rva + 2)? });
                }
            }
            modules.push(ImportedModule { dll, imports, iat_rva: iat });
        }
        Err(PeError::Invalid("too many imported modules"))
    }

    /// Lays the image out in memory as it would sit at `base` and applies the
    /// base relocations. Returns `size_of_image` bytes.
    pub fn map(&self, data: &[u8], base: u64) -> Result<Vec<u8>, PeError> {
        let size = self.size_of_image as usize;
        let mut image = vec![0u8; size];
        let headers = (self.size_of_headers as usize).min(size);
        image[..headers].copy_from_slice(data.get(..headers).ok_or(PeError::Truncated)?);
        for s in &self.sections {
            let (va, raw) = (s.virtual_address as usize, s.raw_size as usize);
            let copy = raw.min(s.virtual_size.max(s.raw_size) as usize);
            let src = data.get(s.raw_offset as usize..(s.raw_offset as usize).saturating_add(copy)).ok_or(PeError::Truncated)?;
            let dst = image.get_mut(va..va.saturating_add(copy)).ok_or(PeError::Invalid("section outside the image"))?;
            dst.copy_from_slice(src);
        }
        let delta = base.wrapping_sub(self.image_base);
        if delta == 0 {
            return Ok(image);
        }
        let (rva, size) = self.reloc_dir;
        if rva == 0 || size == 0 {
            return Err(PeError::Unsupported("the image has no relocations, so it can only load at its own base".into()));
        }
        let (mut at, end) = (rva as usize, (rva as usize).saturating_add(size as usize));
        while at + 8 <= end {
            let page = u32_at(&image, at)? as usize;
            let block = u32_at(&image, at + 4)? as usize;
            if block < 8 || at + block > end {
                return Err(PeError::Invalid("relocation block"));
            }
            for e in 0..(block - 8) / 2 {
                let entry = u16_at(&image, at + 8 + e * 2)?;
                let target = page + usize::from(entry & 0x0FFF);
                match entry >> 12 {
                    0 => {}
                    3 => {
                        let v = u32_at(&image, target)?.wrapping_add(delta as u32);
                        image.get_mut(target..target + 4).ok_or(PeError::Truncated)?.copy_from_slice(&v.to_le_bytes());
                    }
                    10 => {
                        let v = u64_at(&image, target)?.wrapping_add(delta);
                        image.get_mut(target..target + 8).ok_or(PeError::Truncated)?.copy_from_slice(&v.to_le_bytes());
                    }
                    other => return Err(PeError::Unsupported(format!("relocation type {other}"))),
                }
            }
            at += block;
        }
        Ok(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1_4000_0000;

    fn put16(v: &mut [u8], at: usize, x: u16) {
        v[at..at + 2].copy_from_slice(&x.to_le_bytes());
    }
    fn put32(v: &mut [u8], at: usize, x: u32) {
        v[at..at + 4].copy_from_slice(&x.to_le_bytes());
    }
    fn put64(v: &mut [u8], at: usize, x: u64) {
        v[at..at + 8].copy_from_slice(&x.to_le_bytes());
    }

    /// A small valid PE32+ built by hand: `.text` (holds an absolute pointer
    /// at 0x1010), `.idata` (imports `CreateFileW` and ordinal 5 from
    /// KERNEL32.dll) and `.reloc` (one DIR64 entry for that pointer).
    fn sample() -> Vec<u8> {
        let mut f = vec![0u8; 0x800];
        f[..2].copy_from_slice(b"MZ");
        put32(&mut f, 0x3C, 0x40);
        f[0x40..0x44].copy_from_slice(b"PE\0\0");
        put16(&mut f, 0x44, 0x8664); // machine
        put16(&mut f, 0x46, 3); // sections
        put16(&mut f, 0x54, 0xF0); // optional header size
        let opt = 0x58;
        put16(&mut f, opt, 0x20B);
        put32(&mut f, opt + 16, 0x1000); // entry
        put64(&mut f, opt + 24, BASE);
        put32(&mut f, opt + 32, 0x1000);
        put32(&mut f, opt + 36, 0x200);
        put32(&mut f, opt + 56, 0x4000); // size of image
        put32(&mut f, opt + 60, 0x200); // size of headers
        put32(&mut f, opt + 108, 16);
        put32(&mut f, opt + 112 + 8, 0x2000); // import dir
        put32(&mut f, opt + 112 + 12, 40);
        put32(&mut f, opt + 112 + 40, 0x3000); // reloc dir
        put32(&mut f, opt + 112 + 44, 12);
        let table = opt + 0xF0;
        for (i, (name, va, raw)) in [(".text", 0x1000u32, 0x200u32), (".idata", 0x2000, 0x400), (".reloc", 0x3000, 0x600)]
            .iter()
            .enumerate()
        {
            let at = table + i * 40;
            f[at..at + name.len()].copy_from_slice(name.as_bytes());
            put32(&mut f, at + 8, 0x200);
            put32(&mut f, at + 12, *va);
            put32(&mut f, at + 16, 0x200);
            put32(&mut f, at + 20, *raw);
        }
        // .text: an absolute pointer to image + 0x1500 at RVA 0x1010.
        put64(&mut f, 0x200 + 0x10, BASE + 0x1500);
        // .idata (file 0x400): descriptor, ILT, IAT, hint/name, dll name.
        put32(&mut f, 0x400, 0x2040); // OriginalFirstThunk
        put32(&mut f, 0x400 + 12, 0x20A0); // Name
        put32(&mut f, 0x400 + 16, 0x2060); // FirstThunk
        for base in [0x440usize, 0x460] {
            put64(&mut f, base, 0x2080); // by name
            put64(&mut f, base + 8, (1u64 << 63) | 5); // ordinal 5
        }
        put16(&mut f, 0x480, 7); // hint
        f[0x482..0x482 + 12].copy_from_slice(b"CreateFileW\0");
        f[0x4A0..0x4A0 + 13].copy_from_slice(b"KERNEL32.dll\0");
        // .reloc (file 0x600): page 0x1000, one DIR64 at +0x10, one padding.
        put32(&mut f, 0x600, 0x1000);
        put32(&mut f, 0x604, 12);
        put16(&mut f, 0x608, (10 << 12) | 0x010);
        put16(&mut f, 0x60A, 0);
        f
    }

    #[test]
    fn the_headers_and_sections_are_read() {
        let pe = PeImage::parse(&sample()).unwrap();
        assert!(pe.is_64);
        assert_eq!((pe.machine, pe.image_base, pe.entry_rva, pe.size_of_image), (0x8664, BASE, 0x1000, 0x4000));
        let names: Vec<_> = pe.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, [".text", ".idata", ".reloc"]);
        assert_eq!(pe.rva_to_offset(0x1010), Some(0x210));
        assert_eq!(pe.rva_to_offset(0x10), Some(0x10), "inside the headers");
        assert_eq!(pe.rva_to_offset(0x3F00), None, "past the section's data");
    }

    #[test]
    fn imports_list_names_ordinals_and_the_table_address() {
        let file = sample();
        let modules = PeImage::parse(&file).unwrap().imports(&file).unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].dll, "KERNEL32.dll");
        assert_eq!(modules[0].iat_rva, 0x2060);
        assert_eq!(
            modules[0].imports,
            vec![Import::Name { hint: 7, name: "CreateFileW".into() }, Import::Ordinal(5)]
        );
    }

    #[test]
    fn mapping_at_the_preferred_base_leaves_pointers_alone() {
        let file = sample();
        let pe = PeImage::parse(&file).unwrap();
        let image = pe.map(&file, BASE).unwrap();
        assert_eq!(image.len(), 0x4000);
        assert_eq!(u64::from_le_bytes(image[0x1010..0x1018].try_into().unwrap()), BASE + 0x1500);
        assert_eq!(&image[..2], b"MZ");
    }

    #[test]
    fn mapping_elsewhere_applies_the_relocations() {
        let file = sample();
        let pe = PeImage::parse(&file).unwrap();
        let moved = 0x2_0000_0000u64;
        let image = pe.map(&file, moved).unwrap();
        assert_eq!(u64::from_le_bytes(image[0x1010..0x1018].try_into().unwrap()), moved + 0x1500);
        // Moving down works too (the delta wraps).
        let down = pe.map(&file, 0x1000_0000).unwrap();
        assert_eq!(u64::from_le_bytes(down[0x1010..0x1018].try_into().unwrap()), 0x1000_0000 + 0x1500);
    }

    #[test]
    fn an_image_without_relocations_only_loads_at_its_own_base() {
        let mut file = sample();
        put32(&mut file, 0x58 + 112 + 40, 0); // clear the reloc dir
        let pe = PeImage::parse(&file).unwrap();
        assert!(pe.map(&file, BASE).is_ok());
        assert!(matches!(pe.map(&file, BASE + 0x10000), Err(PeError::Unsupported(_))));
    }

    /// Against real files: the Windows system DLLs on this PC. Run with
    /// `cargo test -p xbcl-common -- --ignored real_windows`.
    #[test]
    #[ignore = "reads Windows system DLLs"]
    fn real_windows_dlls_parse_list_imports_and_relocate() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        for name in ["kernel32.dll", "user32.dll", "ntdll.dll", "d3d12.dll"] {
            let path = std::path::Path::new(&root).join("System32").join(name);
            let Ok(file) = std::fs::read(&path) else { continue };
            let pe = PeImage::parse(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(pe.is_64 && pe.machine == 0x8664, "{name}");
            let imports = pe.imports(&file).unwrap_or_else(|e| panic!("{name} imports: {e}"));
            let total: usize = imports.iter().map(|m| m.imports.len()).sum();
            // ntdll is the lowest layer of Windows and imports nothing.
            assert!(total > 0 || name == "ntdll.dll", "{name} imports nothing");
            let at_base = pe.map(&file, pe.image_base).unwrap_or_else(|e| panic!("{name} map: {e}"));
            let moved = pe.map(&file, pe.image_base + 0x1000_0000).unwrap_or_else(|e| panic!("{name} relocate: {e}"));
            assert_eq!(at_base.len(), moved.len());
            assert_ne!(at_base, moved, "{name}: relocation changed nothing");
            eprintln!("{name}: {} sections, {} modules, {total} imports, image {} bytes", pe.sections.len(), imports.len(), at_base.len());
        }
    }

    #[test]
    fn bad_files_are_errors_and_never_panic() {
        assert!(matches!(PeImage::parse(b""), Err(PeError::NotPe(_))));
        assert!(matches!(PeImage::parse(b"XBEHjunk"), Err(PeError::NotPe(_))));
        let mut no_sig = sample();
        no_sig[0x40] = b'X';
        assert!(matches!(PeImage::parse(&no_sig), Err(PeError::NotPe(_))));
        let mut odd = sample();
        put16(&mut odd, 0x58, 0x107);
        assert!(matches!(PeImage::parse(&odd), Err(PeError::Unsupported(_))));

        // Cut the file at every length: every outcome must be Ok or Err.
        let full = sample();
        for len in 0..full.len() {
            let cut = &full[..len];
            if let Ok(pe) = PeImage::parse(cut) {
                let _ = pe.imports(cut);
                let _ = pe.map(cut, BASE);
                let _ = pe.map(cut, BASE + 0x1000);
            }
        }
        // Corrupt every single byte of the header area the same way.
        for at in 0..0x200 {
            let mut bad = full.clone();
            bad[at] = bad[at].wrapping_add(0x55);
            if let Ok(pe) = PeImage::parse(&bad) {
                let _ = pe.imports(&bad);
                let _ = pe.map(&bad, BASE + 0x1000);
            }
        }
    }
}
