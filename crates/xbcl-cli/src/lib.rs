//! The `xbcl` tool's commands, as functions that return text so they can be
//! tested.
//!
//! `inspect` reports what a game file is, what it imports from the console,
//! and how much of that XBCL covers. It reads files and runs nothing.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use xbcl_common::detect::{detect_path, Console};
use xbcl_common::pe::{Import, PeImage};
use xbcl_common::xbe::{Build, Xbe};
use xbcl_xbox::exports::Abi;
use xbcl_xbox::kernel::is_implemented;

/// DLLs only a console has: a PC doesn't, so XBCL has to provide them.
const CONSOLE_LIBRARIES: &[&str] = &["kernelx.dll", "xgameruntime.dll", "d3d12_xs.dll"];

/// The file to inspect for `path`: the file itself, or the main executable
/// of a game folder.
pub fn resolve_target(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(format!("{} does not exist", path.display()));
    }
    let entries: Vec<_> = std::fs::read_dir(path).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    let by_name = |name: &str| {
        entries.iter().find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))).cloned()
    };
    if let Some(found) = by_name("default.xbe").or_else(|| by_name("default.xex")) {
        return Ok(found);
    }
    if by_name("MicrosoftGame.Config").is_some() {
        let mut exes: Vec<_> = entries
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
            .cloned()
            .collect();
        exes.sort();
        if let Some(exe) = exes.into_iter().next() {
            return Ok(exe);
        }
        return Err("this looks like a GDK game folder, but it has no .exe at its top level; point at the game's .exe".into());
    }
    Err(format!("{} is not a recognised game folder", path.display()))
}

/// The `inspect` report for `path`.
pub fn inspect(path: &Path) -> Result<String, String> {
    let target = resolve_target(path)?;
    let data = std::fs::read(&target).map_err(|e| format!("couldn't read {}: {e}", target.display()))?;
    let mut out = String::new();
    let _ = writeln!(out, "File: {}", target.display());
    let console = detect_path(&target).map(|d| d.console);
    match console {
        Some(Console::Xbox) => inspect_xbe(&data, &mut out)?,
        Some(Console::Xbox360) => {
            let _ = writeln!(out, "Console: {}", Console::Xbox360.name());
            let _ = writeln!(out, "Xbox 360 executables are recognised, but the 360 core and its PowerPC translator are not built yet.");
        }
        Some(Console::Gdk) if data.starts_with(b"PK") => inspect_package(&data, &mut out)?,
        Some(Console::Gdk) => inspect_pe(&data, &mut out)?,
        None => return Err(format!("{} is not a recognised Xbox game file", target.display())),
    }
    Ok(out)
}

fn inspect_xbe(data: &[u8], out: &mut String) -> Result<(), String> {
    let xbe = Xbe::parse(data).map_err(|e| format!("not a readable XBE: {e}"))?;
    let _ = writeln!(out, "Console: {}", Console::Xbox.name());
    let _ = writeln!(out, "Title: {:?} (id {:08X}), {} build", xbe.title_name, xbe.title_id, match xbe.build {
        Build::Retail => "retail",
        Build::Debug => "debug",
    });
    let _ = writeln!(out, "Base {:#x}, image {:#x} bytes, entry {:#x}", xbe.base_addr, xbe.size_of_image, xbe.entry_point);
    let _ = writeln!(out, "Sections:");
    for s in &xbe.sections {
        let _ = writeln!(out, "  {:<10} at {:#010x}, {:#x} bytes ({:#x} in the file)", s.name, s.virtual_addr, s.virtual_size, s.raw_size);
    }
    let imports = xbe.kernel_imports(data).map_err(|e| format!("couldn't read the kernel imports: {e}"))?;
    let have = imports.iter().filter(|&&o| is_implemented(o)).count();
    let _ = writeln!(out, "Kernel imports: {} (XBCL implements {have} of them)", imports.len());
    let _ = writeln!(out, "  ordinals: {}", imports.iter().map(u32::to_string).collect::<Vec<_>>().join(", "));
    // The work list: every import, named, with what XBCL does about it.
    for &ordinal in &imports {
        let (name, abi) = match xbcl_xbox::exports::by_ordinal(ordinal) {
            Some(e) => (e.name, if matches!(e.abi, Abi::Data) { " (data)" } else { "" }),
            None => ("<not a kernel export>", ""),
        };
        let state = if is_implemented(ordinal) { "implemented" } else { "missing" };
        let _ = writeln!(out, "  {ordinal:>4}  {name}{abi}  [{state}]");
    }
    Ok(())
}

/// A UWP / MSIX package: list what's inside and point out the interesting files.
fn inspect_package(data: &[u8], out: &mut String) -> Result<(), String> {
    let entries = xbcl_common::package::list_entries(data)?;
    let _ = writeln!(out, "Console: {} (UWP package)", Console::Gdk.name());
    let total: u64 = entries.iter().map(|e| u64::from(e.size)).sum();
    let _ = writeln!(out, "{} files, {} bytes unpacked", entries.len(), total);
    let has_manifest = entries.iter().any(|e| e.name.eq_ignore_ascii_case("AppxManifest.xml"));
    let _ = writeln!(out, "App manifest: {}", if has_manifest { "present" } else { "MISSING" });
    for e in entries.iter().filter(|e| matches!(e.name.rsplit('.').next().map(str::to_ascii_lowercase).as_deref(), Some("exe" | "dll" | "winmd"))) {
        let _ = writeln!(out, "  code: {} ({} bytes)", e.name, e.size);
    }
    Ok(())
}

fn inspect_pe(data: &[u8], out: &mut String) -> Result<(), String> {
    let pe = PeImage::parse(data).map_err(|e| format!("not a readable PE file: {e}"))?;
    let _ = writeln!(out, "Console: {}", Console::Gdk.name());
    let _ = writeln!(
        out,
        "{} image, machine {:#06x}, base {:#x}, entry rva {:#x}",
        if pe.is_64 { "PE32+" } else { "PE32" },
        pe.machine,
        pe.image_base,
        pe.entry_rva
    );
    let _ = writeln!(out, "Sections:");
    for s in &pe.sections {
        let _ = writeln!(out, "  {:<8} rva {:#010x}, {:#x} bytes", s.name, s.virtual_address, s.virtual_size);
    }
    let modules = pe.imports(data).map_err(|e| format!("couldn't read the imports: {e}"))?;
    let _ = writeln!(out, "Imports ({} modules):", modules.len());
    let mut console_imports = 0;
    for m in &modules {
        let console = CONSOLE_LIBRARIES.iter().any(|c| m.dll.eq_ignore_ascii_case(c));
        let by_name = m.imports.iter().filter(|i| matches!(i, Import::Name { .. })).count();
        if console {
            console_imports += m.imports.len();
        }
        let _ = writeln!(
            out,
            "  {:<28} {:>5} imports ({by_name} by name){}",
            m.dll,
            m.imports.len(),
            if console { "   <- console library: XBCL must provide it" } else { "" }
        );
    }
    let _ = writeln!(out, "Console-only imports XBCL must implement: {console_imports} (implemented: 0)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u32 = 0x1_0000;
    fn put32(v: &mut [u8], at: usize, x: u32) {
        v[at..at + 4].copy_from_slice(&x.to_le_bytes());
    }

    /// A small retail XBE built by hand (see `xbcl_common::xbe`'s tests).
    fn xbe_file() -> Vec<u8> {
        let mut f = vec![0u8; 0x2100];
        f[..4].copy_from_slice(b"XBEH");
        put32(&mut f, 0x104, BASE);
        put32(&mut f, 0x108, 0x1000);
        put32(&mut f, 0x10C, 0x4000);
        put32(&mut f, 0x118, BASE + 0x200);
        put32(&mut f, 0x11C, 2);
        put32(&mut f, 0x120, BASE + 0x300);
        put32(&mut f, 0x128, (BASE + 0x1000) ^ 0xA8FC_57AB);
        put32(&mut f, 0x158, (BASE + 0x2040) ^ 0x5B6D_40B6);
        put32(&mut f, 0x200 + 8, 0xABCD_0001);
        for (i, c) in "Homebrew Demo".encode_utf16().enumerate() {
            f[0x200 + 12 + i * 2..0x200 + 14 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        put32(&mut f, 0x300, 7);
        put32(&mut f, 0x304, BASE + 0x1000);
        put32(&mut f, 0x308, 0x1000);
        put32(&mut f, 0x30C, 0x1000);
        put32(&mut f, 0x310, 0x1000);
        put32(&mut f, 0x314, BASE + 0x3C0);
        f[0x3C0..0x3C6].copy_from_slice(b".text\0");
        // .data holds the kernel thunk table.
        put32(&mut f, 0x338, 7);
        put32(&mut f, 0x33C, BASE + 0x2000);
        put32(&mut f, 0x340, 0x2000);
        put32(&mut f, 0x344, 0x2000);
        put32(&mut f, 0x348, 0x100);
        put32(&mut f, 0x34C, BASE + 0x3C8);
        f[0x3C8..0x3CE].copy_from_slice(b".data\0");
        put32(&mut f, 0x2040, 0x8000_000E); // ExAllocatePool: implemented
        put32(&mut f, 0x2044, 0x8000_00C8); // NtFsControlFile (200): not yet
        put32(&mut f, 0x2048, 0x8000_0FFF); // not a kernel export
        f
    }

    #[test]
    fn an_xbe_report_names_the_title_sections_and_imports() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("default.xbe"), xbe_file()).unwrap();
        let report = inspect(dir.path()).unwrap();
        assert!(report.contains("Console: Xbox"), "{report}");
        assert!(report.contains("\"Homebrew Demo\" (id ABCD0001), retail build"), "{report}");
        assert!(report.contains(".text"), "{report}");
        assert!(report.contains("Kernel imports: 3 (XBCL implements 1 of them)"), "{report}");
        assert!(report.contains("ordinals: 14, 200, 4095"), "{report}");
        assert!(report.contains("14  ExAllocatePool  [implemented]"), "{report}");
        assert!(report.contains("200  NtFsControlFile  [missing]"), "{report}");
        assert!(report.contains("<not a kernel export>"), "{report}");
    }

    #[test]
    fn a_360_file_is_recognised_but_not_yet_runnable() {
        let dir = tempfile::tempdir().unwrap();
        let xex = dir.path().join("default.xex");
        std::fs::write(&xex, b"XEX2....").unwrap();
        let report = inspect(&xex).unwrap();
        assert!(report.contains("Xbox 360"), "{report}");
        assert!(report.contains("not built yet"), "{report}");
    }

    #[test]
    fn unrecognised_and_missing_paths_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert!(inspect(&dir.path().join("nothing")).unwrap_err().contains("does not exist"));
        let junk = dir.path().join("junk.bin");
        std::fs::write(&junk, b"hello").unwrap();
        assert!(inspect(&junk).unwrap_err().contains("not a recognised"));
        assert!(inspect(dir.path()).unwrap_err().contains("not a recognised game folder"));
    }

    #[test]
    fn a_gdk_folder_inspects_its_exe_and_flags_console_libraries() {
        // A real Windows DLL stands in for a game's executable: it is a PE
        // file with imports. Only run where Windows is present.
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let Ok(bytes) = std::fs::read(Path::new(&root).join("System32").join("kernel32.dll")) else { return };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("MicrosoftGame.Config"), b"<Game/>").unwrap();
        std::fs::write(dir.path().join("Game.exe"), bytes).unwrap();
        let report = inspect(dir.path()).unwrap();
        assert!(report.contains("Xbox One / Series (GDK)"), "{report}");
        assert!(report.contains("PE32+"), "{report}");
        assert!(report.contains("Imports ("), "{report}");
        assert!(report.contains("Console-only imports XBCL must implement: 0"), "a PC DLL needs no console libraries: {report}");

        let empty = tempfile::tempdir().unwrap();
        std::fs::write(empty.path().join("MicrosoftGame.Config"), b"<Game/>").unwrap();
        assert!(inspect(empty.path()).unwrap_err().contains("no .exe"));
    }

    /// Checks the loader against a real XBE: set `XBCL_TEST_XBE` to its path
    /// and run `cargo test -p xbcl-cli -- --ignored real_xbe`. Every import must
    /// name a real kernel export, and the entry point must sit in a section; a
    /// wrongly decoded thunk table or entry point would fail one of these.
    #[test]
    #[ignore = "needs XBCL_TEST_XBE to point at a real .xbe"]
    fn real_xbe_parses_and_its_imports_are_real_kernel_exports() {
        let Some(path) = std::env::var_os("XBCL_TEST_XBE") else { panic!("set XBCL_TEST_XBE") };
        let data = std::fs::read(&path).unwrap();
        let xbe = Xbe::parse(&data).unwrap();
        assert!(!xbe.sections.is_empty());
        assert!(
            xbe.sections.iter().any(|s| xbe.entry_point >= s.virtual_addr && xbe.entry_point - s.virtual_addr < s.virtual_size),
            "the entry point is inside a section"
        );
        assert_eq!(xbe.map(&data).unwrap().len(), xbe.size_of_image as usize);
        let imports = xbe.kernel_imports(&data).unwrap();
        assert!(!imports.is_empty());
        for ordinal in &imports {
            assert!(xbcl_xbox::exports::by_ordinal(*ordinal).is_some(), "ordinal {ordinal} is not a kernel export");
        }
        eprintln!("{} sections, {} kernel imports, all real exports", xbe.sections.len(), imports.len());
    }
}

/// The retail Xbox hard drive's fixed partition map: (letter, byte offset, byte size; 0 = to the end of the disk).
/// From the community's documentation of the layout.
const PARTITIONS: [(char, u64, u64); 5] = [
    ('X', 0x0008_0000, 0x2EE8_0000),
    ('Y', 0x2EF8_0000, 0x2EE8_0000),
    ('Z', 0x5DE8_0000, 0x2EE8_0000),
    ('C', 0x8CA8_0000, 0x1F40_0000),
    ('E', 0xABE8_0000, 0),
];

/// `xbcl iso <disc.iso> [ls [path] | get <path> <out file>]`: look inside an
/// Xbox disc image without extracting it. With no command, prints a summary.
pub fn iso(args: &[String]) -> Result<String, String> {
    use xbcl_common::xiso::Xiso;
    let image = args.first().ok_or("usage: xbcl iso <disc.iso> [ls [path] | get <path> <out>]")?;
    let mut disc = Xiso::open_file(Path::new(image)).map_err(|e| e.to_string())?;
    let mut out = String::new();
    match args.get(1).map(String::as_str) {
        None => {
            let files = disc.walk().map_err(|e| e.to_string())?;
            let bytes: u64 = files.iter().filter(|(_, e)| !e.is_dir).map(|(_, e)| u64::from(e.size)).sum();
            let _ = writeln!(out, "Xbox disc: game partition at {:#x}, {} files, {} bytes of game data", disc.partition_offset(), files.iter().filter(|(_, e)| !e.is_dir).count(), bytes);
            let _ = writeln!(out, "has default.xbe: {}", disc.find("default.xbe").is_ok());
        }
        Some("ls") => {
            for e in disc.read_dir(args.get(2).map_or("", String::as_str)).map_err(|e| e.to_string())? {
                let _ = writeln!(out, "{:>10}  {}{}", e.size, e.name, if e.is_dir { "\\" } else { "" });
            }
        }
        Some("get") => {
            let entry = disc.find(args.get(2).ok_or("which file?")?).map_err(|e| e.to_string())?;
            let dest = args.get(3).ok_or("write it where?")?;
            let mut file = std::fs::File::create(dest).map_err(|e| e.to_string())?;
            let (mut at, mut buf) = (0u64, vec![0u8; 1 << 20]);
            loop {
                let n = disc.read_file_at(&entry, at, &mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                std::io::Write::write_all(&mut file, &buf[..n]).map_err(|e| e.to_string())?;
                at += n as u64;
            }
            let _ = writeln!(out, "{at} bytes written");
        }
        Some(other) => return Err(format!("unknown iso command {other}")),
    }
    Ok(out)
}

/// `xbcl hdd <image.qcow2> [ls <drive> [path] | get <drive> <path> <out file>]`.
pub fn hdd(args: &[String]) -> Result<String, String> {
    use xbcl_common::{fatx::Fatx, qcow2::Qcow2};
    let image = args.first().ok_or("usage: xbcl hdd <image.qcow2> [ls <drive> [path] | get <drive> <path> <out>]")?;
    let mut disk = Qcow2::open(Path::new(image)).map_err(|e| e.to_string())?;
    let total = disk.size;
    let mut out = String::new();
    let part = |letter: &str| -> Result<(u64, u64), String> {
        let l = letter.chars().next().ok_or("which drive?")?.to_ascii_uppercase();
        PARTITIONS.iter().find(|p| p.0 == l).map(|&(_, o, s)| (o, if s == 0 { total - o } else { s })).ok_or_else(|| format!("no drive {l}"))
    };
    match args.get(1).map(String::as_str) {
        None => {
            for &(letter, offset, size) in &PARTITIONS {
                let size = if size == 0 { total - offset } else { size };
                match Fatx::open(&mut disk, offset, size) {
                    Ok(mut fs) => {
                        let names: Vec<String> = fs.root().unwrap_or_default().into_iter().map(|e| e.name).collect();
                        let _ = writeln!(out, "{letter}: FATX at {offset:#x}, root: {}", names.join(" "));
                    }
                    Err(_) => {
                        let _ = writeln!(out, "{letter}: nothing at {offset:#x}");
                    }
                }
            }
        }
        Some("ls") => {
            let (offset, size) = part(args.get(2).ok_or("which drive?")?)?;
            let mut fs = Fatx::open(&mut disk, offset, size)?;
            let dir = fs.find(args.get(3).map_or("", String::as_str))?;
            for e in fs.list(dir.first_cluster)? {
                let _ = writeln!(out, "{:>10}  {}{}", e.size, e.name, if e.is_dir { "\\" } else { "" });
            }
        }
        Some("get") => {
            let (offset, size) = part(args.get(2).ok_or("which drive?")?)?;
            let mut fs = Fatx::open(&mut disk, offset, size)?;
            let entry = fs.find(args.get(3).ok_or("which file?")?)?;
            let data = fs.read_file(&entry)?;
            std::fs::write(args.get(4).ok_or("write it where?")?, &data).map_err(|e| e.to_string())?;
            let _ = writeln!(out, "{} bytes written", data.len());
        }
        Some(other) => return Err(format!("unknown hdd command {other}")),
    }
    Ok(out)
}
