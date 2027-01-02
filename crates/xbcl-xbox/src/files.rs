//! File and symbolic-link functions of the kernel.
//!
//! Everything here is synchronous: the call does its work and returns. Real
//! Xboxes can also queue overlapped I/O with an event and a callback, and a
//! game that asks for that (a non-null `Event` or `ApcRoutine`) will just
//! get the result immediately instead; nothing waits on it yet, so nothing
//! can tell the difference. If a game turns out to rely on the timing,
//! this is the place to revisit.
//!
//! Paths go through the [`Namespace`](crate::namespace::Namespace) to a
//! drive, then through [`Vfs`](xbcl_common::vfs::Vfs), which is what keeps
//! the game folder read-only. The one thing that needs care is **writing to
//! a file that only exists in the game folder**: we copy it into the
//! overlay first, so the original is never touched.
//!
//! Struct layouts and constants come from the public-domain `nxdk` header.
//! File times are reported as zero for now; nothing we've seen needs them.

use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

use crate::kernel::{
    Kernel, Object, STATUS_ACCESS_DENIED, STATUS_BUFFER_TOO_SMALL, STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_INFO_LENGTH_MISMATCH, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_HANDLE, STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER,
    STATUS_NO_MEMORY, STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_OBJECT_PATH_NOT_FOUND, STATUS_SUCCESS,
};
use crate::memory::GuestMemory;

// ---- NtCreateFile's dispositions (what to do if the file does / doesn't exist)
const FILE_SUPERSEDE: u32 = 0;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_OPEN_IF: u32 = 3;
const FILE_OVERWRITE: u32 = 4;
const FILE_OVERWRITE_IF: u32 = 5;

// ---- and what actually happened, reported back in IoStatusBlock.Information
const FILE_SUPERSEDED: u32 = 0;
const FILE_OPENED: u32 = 1;
const FILE_CREATED: u32 = 2;
const FILE_OVERWRITTEN: u32 = 3;

const FILE_DIRECTORY_FILE: u32 = 0x01;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

// ---- access bits that mean "I'm going to write"
const GENERIC_WRITE: u32 = 0x4000_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const FILE_WRITE_DATA: u32 = 0x0002;
const FILE_APPEND_DATA: u32 = 0x0004;

// ---- FILE_INFORMATION_CLASS values we handle
const FILE_STANDARD_INFORMATION: u32 = 5;
/// A file's unique id on its volume (we hash the path; it only has to be stable and nonzero).
const FILE_INTERNAL_INFORMATION: u32 = 6;
const FILE_DISPOSITION_INFORMATION: u32 = 13;
const FILE_POSITION_INFORMATION: u32 = 14;
const FILE_END_OF_FILE_INFORMATION: u32 = 20;
/// "Reserve this much space" (the file's length stays as it is). Halo sets one on every cache file and its save file.
const FILE_ALLOCATION_INFORMATION: u32 = 19;
const FILE_NETWORK_OPEN_INFORMATION: u32 = 34;

/// Sizes of the info structs as the kernel lays them out (with padding).
const STANDARD_INFO_LEN: u32 = 24;
const NETWORK_OPEN_INFO_LEN: u32 = 56;

/// The most we'll move in one read or write. Games ask for a few megabytes
/// at a time; this only stops a nonsense 4 GiB request from eating the host.
const MAX_IO: u32 = 256 << 20;

/// Allocation sizes are reported rounded up to this. **Assumed**: the real
/// number depends on the disc or the hard disk's cluster size.
const ALLOCATION_UNIT: u64 = 4096;

/// What a file handle remembers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFile {
    /// The `D:\...` path, as `Vfs` knows it.
    pub path: String,
    /// The real file on this PC that reads and writes go to.
    pub host: PathBuf,
    /// The file pointer: where the next read or write starts when the call
    /// doesn't say.
    pub pos: u64,
    pub writable: bool,
    pub directory: bool,
}

// ---------------------------------------------------------------------------
// Small helpers for the structs games pass by pointer
// ---------------------------------------------------------------------------

/// Reads an `ANSI_STRING` (`u16` length, `u16` maximum length, `u32`
/// buffer) and the bytes it points at.
pub(crate) fn read_ansi_string_bytes(mem: &dyn GuestMemory, ptr: u32) -> Option<Vec<u8>> {
    let len = usize::from(mem.read_u16(ptr)?);
    let buffer = mem.read_u32(ptr.checked_add(4)?)?;
    let mut bytes = vec![0u8; len];
    if len > 0 && !mem.read(buffer, &mut bytes) {
        return None;
    }
    Some(bytes)
}

/// The same, as text. Paths are ASCII in practice; lossy keeps a stray byte
/// from being fatal.
pub(crate) fn read_ansi_string_pub(mem: &dyn GuestMemory, ptr: u32) -> Option<String> {
    read_ansi_string(mem, ptr)
}

fn read_ansi_string(mem: &dyn GuestMemory, ptr: u32) -> Option<String> {
    read_ansi_string_bytes(mem, ptr).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// The name out of an `OBJECT_ATTRIBUTES` (`u32` root handle, `u32` pointer
/// to the name, `u32` flags).
fn read_object_name(handles: &xbcl_common::handles::HandleTable<Object>, mem: &dyn GuestMemory, attributes: u32) -> Result<String, u32> {
    let root = mem.read_u32(attributes).ok_or(STATUS_INVALID_PARAMETER)?;
    let name = mem.read_u32(attributes.checked_add(4).ok_or(STATUS_INVALID_PARAMETER)?).ok_or(STATUS_INVALID_PARAMETER)?;
    let name = if name == 0 { String::new() } else { read_ansi_string(mem, name).ok_or(STATUS_INVALID_PARAMETER)? };
    // A full drive path (`D:\Media\x`) needs no root, whatever handle came with it.
    if root == 0 || is_drive_path(&name) {
        return Ok(name);
    }
    // A non-zero root means "relative to this open directory": games open the
    // game folder once and then ask for each file by its short name. The result
    // is spelled the way the file system layer wants it (`D:\folder\name`), and
    // [`vfs_path`] knows not to look such a path up in the device namespace.
    match handles.get(root) {
        Ok(Object::File(dir)) if dir.directory => {
            if name.is_empty() {
                Ok(dir.path.clone())
            } else {
                Ok(format!("{}\\{}", dir.path.trim_end_matches('\\'), name.trim_start_matches('\\')))
            }
        }
        _ => Err(STATUS_INVALID_HANDLE),
    }
}

/// Whether `path` is already a drive path (`D:\...`) rather than a device-namespace name.
fn is_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Fills in an `IO_STATUS_BLOCK` (status, then how many bytes / what
/// happened). A null pointer is allowed: some callers don't care.
pub(crate) fn write_iosb_pub(mem: &mut dyn GuestMemory, iosb: u32, status: u32, information: u32) {
    write_iosb(mem, iosb, status, information)
}

fn write_iosb(mem: &mut dyn GuestMemory, iosb: u32, status: u32, information: u32) {
    if iosb != 0 {
        let _ = mem.write_u32(iosb, status);
        if let Some(info_at) = iosb.checked_add(4) {
            let _ = mem.write_u32(info_at, information);
        }
    }
}

/// Sets the status block and hands the status back, so error paths read as
/// `return fail(...)`.
fn fail(mem: &mut dyn GuestMemory, iosb: u32, status: u32) -> u32 {
    write_iosb(mem, iosb, status, 0);
    status
}

/// A `ByteOffset` argument: `Some(offset)` for an explicit position, `None`
/// to use the file pointer. (The magic values -1 and -2 mean "current
/// position" and "end of file"; callers that care about append check
/// separately.)
fn explicit_offset(mem: &dyn GuestMemory, ptr: u32) -> Result<Option<u64>, u32> {
    if ptr == 0 {
        return Ok(None);
    }
    let value = mem.read_u64(ptr).ok_or(STATUS_INVALID_PARAMETER)?;
    Ok(if (value as i64) < 0 { None } else { Some(value) })
}

fn wants_write(access: u32) -> bool {
    access & (GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA | FILE_APPEND_DATA) != 0
}

/// Rounds a size up to the allocation unit, the way a file system reports
/// "space taken" as opposed to "bytes in the file".
fn allocation_size(size: u64) -> u64 {
    size.div_ceil(ALLOCATION_UNIT) * ALLOCATION_UNIT
}

impl Kernel {
    /// Turns a path the game gave into the file layer's `D:\x` form. A DOS-style path (`Y:\a`)
    /// may name a drive the *game* made with `IoCreateSymbolicLink` (the dashboard re-points
    /// `C:`, `Y:`, `X:` and `T:` to partitions and folders), so such a path is resolved through
    /// the link when one exists; otherwise the letter is a plain drive.
    fn to_vfs(&self, path: &str) -> Result<String, ()> {
        // Games mix / and \ freely; the file layer only knows \.
        let normalised = path.replace('/', "\\");
        let path = normalised.as_str();
        if is_drive_path(path) {
            let link = format!("\\??\\{}", &path[..2]);
            if self.namespace.link_exists(&link) {
                return self.namespace.resolve(&format!("\\??\\{path}")).map(|t| t.to_vfs_path()).map_err(|_| ());
            }
            return Ok(path.to_string());
        }
        self.namespace.resolve(path).map(|t| t.to_vfs_path()).map_err(|_| ())
    }

    // -----------------------------------------------------------------------
    // Opening and creating
    // -----------------------------------------------------------------------

    /// `NtCreateFile` and, with `FILE_OPEN`, `NtOpenFile`.
    pub(crate) fn nt_create_file(
        &mut self,
        mem: &mut dyn GuestMemory,
        handle_out: u32,
        access: u32,
        attributes: u32,
        iosb: u32,
        disposition: u32,
        options: u32,
    ) -> u32 {
        if handle_out == 0 {
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        let path = match read_object_name(&self.handles, mem, attributes) {
            Ok(p) => p,
            Err(status) => return fail(mem, iosb, status),
        };
        let (file, information) = match self.open_path(&path, access, disposition, options) {
            Ok(opened) => opened,
            Err(status) => return fail(mem, iosb, status),
        };
        let handle = match self.handles.insert(Object::File(file)) {
            Ok(h) => h,
            Err(_) => return fail(mem, iosb, STATUS_NO_MEMORY),
        };
        if !mem.write_u32(handle_out, handle) {
            // Gotcha: if we can't hand the handle back, closing it again
            // keeps a bad pointer from leaking table slots.
            let _ = self.handles.close(handle);
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        write_iosb(mem, iosb, STATUS_SUCCESS, information);
        STATUS_SUCCESS
    }

    /// The part of opening that's about the file system, not the guest's
    /// memory: resolve, apply the disposition, make the overlay copy if
    /// we're going to write. Returns the file and the `Information` value.
    fn open_path(&mut self, path: &str, access: u32, disposition: u32, options: u32) -> Result<(OpenFile, u32), u32> {
        // Partition 0 is the raw disk itself (the config sectors and the like).
        // There is no real disk, so it's a scratch file of zeros kept on the E:
        // drive under a name no game would pick; reads see zeros, writes stick.
        if path.eq_ignore_ascii_case(r"\Device\Harddisk0\Partition0") {
            let vpath = "E:\\$xbcl_partition0".to_string();
            if !self.vfs.exists(&vpath) {
                self.vfs.write(&vpath, &vec![0u8; 512 * 1024]).map_err(|_| STATUS_ACCESS_DENIED)?;
            }
            let host = self.vfs.resolve_write(&vpath).map_err(|_| STATUS_OBJECT_PATH_NOT_FOUND)?;
            return Ok((OpenFile { path: vpath, host, pos: 0, writable: true, directory: false }, FILE_OPENED));
        }
        let vpath = self.to_vfs(path).map_err(|_| STATUS_OBJECT_PATH_NOT_FOUND)?;
        let found = self.vfs.stat(&vpath).map_err(|_| STATUS_OBJECT_PATH_NOT_FOUND)?;
        let exists = found.is_some();
        let is_dir = found.is_some_and(|s| s.is_dir);

        // Directories: we can hand out a handle to one (games open the disc
        // root to check it's there) but not read it like a file.
        if is_dir {
            if options & FILE_NON_DIRECTORY_FILE != 0 {
                return Err(STATUS_FILE_IS_A_DIRECTORY);
            }
            if !matches!(disposition, FILE_OPEN | FILE_OPEN_IF) {
                return Err(STATUS_OBJECT_NAME_COLLISION);
            }
            let host = self.host_for(&vpath);
            return Ok((OpenFile { path: vpath, host, pos: 0, writable: false, directory: true }, FILE_OPENED));
        }
        if exists && options & FILE_DIRECTORY_FILE != 0 {
            return Err(STATUS_NOT_A_DIRECTORY);
        }

        // Asked for a directory that isn't there: that is how a game makes a
        // folder (its save area, for one). Create it in the overlay.
        if options & FILE_DIRECTORY_FILE != 0 && !exists {
            if !matches!(disposition, FILE_CREATE | FILE_OPEN_IF) {
                return Err(STATUS_OBJECT_NAME_NOT_FOUND);
            }
            self.require_parent(&vpath)?;
            let overlay = self.vfs.resolve_write(&vpath).map_err(|_| STATUS_OBJECT_PATH_NOT_FOUND)?;
            fs::create_dir_all(&overlay).map_err(|_| STATUS_ACCESS_DENIED)?;
            return Ok((OpenFile { path: vpath, host: overlay, pos: 0, writable: false, directory: true }, FILE_CREATED));
        }

        // What does the disposition say to do, given whether it's there?
        let (create, truncate, information) = match (disposition, exists) {
            (FILE_OPEN, true) => (false, false, FILE_OPENED),
            (FILE_OPEN, false) | (FILE_OVERWRITE, false) => return Err(STATUS_OBJECT_NAME_NOT_FOUND),
            (FILE_CREATE, true) => return Err(STATUS_OBJECT_NAME_COLLISION),
            (FILE_CREATE, false) | (FILE_OPEN_IF, false) | (FILE_OVERWRITE_IF, false) => (true, false, FILE_CREATED),
            (FILE_OPEN_IF, true) => (false, false, FILE_OPENED),
            (FILE_OVERWRITE, true) | (FILE_OVERWRITE_IF, true) => (false, true, FILE_OVERWRITTEN),
            (FILE_SUPERSEDE, true) => (false, true, FILE_SUPERSEDED),
            (FILE_SUPERSEDE, false) => (true, false, FILE_CREATED),
            _ => return Err(STATUS_INVALID_PARAMETER),
        };

        let writable = wants_write(access);
        let host = if create || truncate || writable {
            // This file is going to live in the overlay. The parent folder
            // has to exist first, like on a real file system.
            if create {
                self.require_parent(&vpath)?;
            }
            let overlay = self.vfs.resolve_write(&vpath).map_err(|_| STATUS_OBJECT_PATH_NOT_FOUND)?;
            if create || truncate {
                self.vfs.write(&vpath, b"").map_err(|_| STATUS_ACCESS_DENIED)?;
            } else if !overlay.exists() {
                // Copy-on-write: the original in the game folder (or on the disc) stays exactly as it was.
                if let Some(parent) = overlay.parent() {
                    fs::create_dir_all(parent).map_err(|_| STATUS_ACCESS_DENIED)?;
                }
                if exists {
                    self.vfs.materialize(&vpath).map_err(|_| STATUS_ACCESS_DENIED)?;
                }
            }
            overlay
        } else {
            self.host_for(&vpath)
        };
        Ok((OpenFile { path: vpath, host, pos: 0, writable, directory: false }, information))
    }

    /// The PC file behind a path, for a handle to remember: the game folder's (or the overlay's)
    /// file when there is one. A file that lives only on a disc image has no PC file, so this
    /// gives the overlay path it *would* have, which also keeps the handle's identity stable.
    /// Reads never trust this path alone; they go through [`Vfs::read_range`](xbcl_common::vfs::Vfs).
    fn host_for(&self, vpath: &str) -> PathBuf {
        match self.vfs.resolve_read(vpath) {
            Ok(Some(host)) => host,
            _ => self.vfs.resolve_write(vpath).unwrap_or_default(),
        }
    }

    /// A new file's folder must already exist. A drive root always does.
    fn require_parent(&self, vpath: &str) -> Result<(), u32> {
        match vpath.rsplit_once('\\') {
            Some((parent, _)) if !parent.ends_with(':') && !self.vfs.exists(parent) => Err(STATUS_OBJECT_PATH_NOT_FOUND),
            _ => Ok(()),
        }
    }

    // -----------------------------------------------------------------------
    // Reading and writing
    // -----------------------------------------------------------------------

    pub(crate) fn nt_read_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32, buffer: u32, length: u32, offset_ptr: u32) -> u32 {
        let (path, pos, directory) = match self.handles.get(handle) {
            Ok(Object::File(f)) => (f.path.clone(), f.pos, f.directory),
            _ => return STATUS_INVALID_HANDLE,
        };
        if directory {
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        let start = match explicit_offset(mem, offset_ptr) {
            Ok(offset) => offset.unwrap_or(pos),
            Err(status) => return fail(mem, iosb, status),
        };
        // Through the file layer, so a file read from a game folder, the overlay or a disc image all work.
        let Ok(data) = self.vfs.read_range(&path, start, length.min(MAX_IO) as usize) else {
            return fail(mem, iosb, STATUS_OBJECT_NAME_NOT_FOUND);
        };
        if !data.is_empty() && !mem.write(buffer, &data) {
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        if let Ok(Object::File(f)) = self.handles.get_mut(handle) {
            f.pos = start + data.len() as u64;
        }
        // Reading zero bytes because you're at the end is an error status
        // on NT, not a success; games rely on that to stop their loops.
        let status = if data.is_empty() && length > 0 { STATUS_END_OF_FILE } else { STATUS_SUCCESS };
        write_iosb(mem, iosb, status, data.len() as u32);
        status
    }

    pub(crate) fn nt_write_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32, buffer: u32, length: u32, offset_ptr: u32) -> u32 {
        let (host, pos, writable, directory) = match self.handles.get(handle) {
            Ok(Object::File(f)) => (f.host.clone(), f.pos, f.writable, f.directory),
            _ => return STATUS_INVALID_HANDLE,
        };
        if directory {
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        if !writable {
            return fail(mem, iosb, STATUS_ACCESS_DENIED);
        }
        // -2 is "append"; every other negative value means "current position".
        let append = offset_ptr != 0 && mem.read_u64(offset_ptr) == Some(u64::MAX - 1);
        let explicit = match explicit_offset(mem, offset_ptr) {
            Ok(o) => o,
            Err(status) => return fail(mem, iosb, status),
        };
        let mut data = vec![0u8; length.min(MAX_IO) as usize];
        if !data.is_empty() && !mem.read(buffer, &mut data) {
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        let written = fs::OpenOptions::new().write(true).open(&host).and_then(|mut f| {
            if append {
                f.seek(SeekFrom::End(0))?;
            } else {
                f.seek(SeekFrom::Start(explicit.unwrap_or(pos)))?;
            }
            f.write_all(&data)?;
            f.stream_position()
        });
        let Ok(end) = written else { return fail(mem, iosb, STATUS_ACCESS_DENIED) };
        if let Ok(Object::File(f)) = self.handles.get_mut(handle) {
            f.pos = end;
        }
        write_iosb(mem, iosb, STATUS_SUCCESS, data.len() as u32);
        STATUS_SUCCESS
    }

    /// `NtDeviceIoControlFile`: a game asking a device something. Only the questions every disc or
    /// disk answers are handled; the rest report "not supported" and show up in the failed-call
    /// list with their control code, so the next one to write is never a guess.
    pub(crate) fn nt_device_io_control_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32, code: u32, out: u32, out_len: u32) -> u32 {
        if !matches!(self.handles.get(handle), Ok(Object::File(_))) {
            return STATUS_INVALID_HANDLE;
        }
        // DISK_GEOMETRY: cylinders (i64), media type, tracks per cylinder, sectors per track, bytes per sector.
        let geometry = |cylinders: u64, media: u32, tracks: u32, sectors: u32, bytes: u32| {
            let mut b = Vec::with_capacity(24);
            b.extend_from_slice(&cylinders.to_le_bytes());
            for v in [media, tracks, sectors, bytes] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b
        };
        let answer: Vec<u8> = match code {
            // IOCTL_CDROM_CHECK_VERIFY: "is there a disc?" Yes, there always is.
            0x0002_4800 => Vec::new(),
            // IOCTL_DISK_GET_DRIVE_GEOMETRY (hard disk; 512-byte sectors; fixed media = 12).
            0x0007_0000 => geometry(0x4_0000, 12, 1, 63, 512),
            // IOCTL_CDROM_GET_DRIVE_GEOMETRY (a DVD: 2048-byte sectors; removable media = 11).
            0x0002_4000 => geometry(0x2_0000, 11, 1, 1, 2048),
            _ => return fail(mem, iosb, STATUS_INVALID_DEVICE_REQUEST),
        };
        if (out_len as usize) < answer.len() {
            return fail(mem, iosb, STATUS_BUFFER_TOO_SMALL);
        }
        if !answer.is_empty() && !mem.write(out, &answer) {
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        write_iosb(mem, iosb, STATUS_SUCCESS, answer.len() as u32);
        STATUS_SUCCESS
    }

    pub(crate) fn nt_flush_buffers_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32) -> u32 {
        // Writes already went straight to the host file; there's nothing
        // buffered on our side to flush. Just check the handle is real.
        if !matches!(self.handles.get(handle), Ok(Object::File(_))) {
            return STATUS_INVALID_HANDLE;
        }
        write_iosb(mem, iosb, STATUS_SUCCESS, 0);
        STATUS_SUCCESS
    }

    // -----------------------------------------------------------------------
    // Asking about files
    // -----------------------------------------------------------------------

    /// `NtQueryVolumeInformationFile(handle, iosb, info, length, class)`.
    /// Games ask how big and how full the drive is before saving. We report
    /// a roomy, mostly empty disk (assumed figures: 8 GB in 16 KB clusters)
    /// rather than measuring the PC's drive, since a PC drive would just
    /// look "full" to a game that expects 8 GB.
    pub(crate) fn nt_query_volume_information_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32, info: u32, length: u32, class: u32) -> u32 {
        let drive = match self.handles.get(handle) {
            Ok(Object::File(f)) => f.path.chars().next().unwrap_or('D').to_ascii_uppercase(),
            _ => return STATUS_INVALID_HANDLE,
        };
        let mut b = Vec::new();
        match class {
            // FileFsVolumeInformation: creation time, serial number, label length (0:
            // no label), "supports objects" flag, then the label itself (empty). The
            // serial is made up; games only compare it with itself.
            1 => {
                b.extend_from_slice(&0u64.to_le_bytes());
                b.extend_from_slice(&0x584243C0u32.to_le_bytes());
                b.extend_from_slice(&0u32.to_le_bytes());
                b.extend_from_slice(&[0u8; 8]);
            }
            // FileFsSizeInformation: total units, free units, sectors per unit, bytes per sector.
            3 => {
                let (total, free): (u64, u64) = if drive == 'D' { (0x0004_0000, 0) } else { (524_288, 480_000) };
                b.extend_from_slice(&total.to_le_bytes());
                b.extend_from_slice(&free.to_le_bytes());
                b.extend_from_slice(&32u32.to_le_bytes());
                b.extend_from_slice(&512u32.to_le_bytes());
            }
            // FileFsDeviceInformation: device type (2 = CD-ROM, 7 = disk) and characteristics.
            4 => {
                b.extend_from_slice(&(if drive == 'D' { 2u32 } else { 7 }).to_le_bytes());
                b.extend_from_slice(&(if drive == 'D' { 1u32 } else { 0 }).to_le_bytes()); // 1 = removable media
            }
            _ => return STATUS_INVALID_INFO_CLASS,
        }
        if (length as usize) < b.len() {
            return STATUS_INFO_LENGTH_MISMATCH;
        }
        if !mem.write(info, &b) {
            return STATUS_INVALID_PARAMETER;
        }
        write_iosb(mem, iosb, STATUS_SUCCESS, b.len() as u32);
        STATUS_SUCCESS
    }

    pub(crate) fn nt_query_information_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32, info: u32, length: u32, class: u32) -> u32 {
        let (host, path, pos, directory) = match self.handles.get(handle) {
            Ok(Object::File(f)) => (f.host.clone(), f.path.clone(), f.pos, f.directory),
            _ => return STATUS_INVALID_HANDLE,
        };
        let size = if directory { 0 } else { self.vfs.stat(&path).ok().flatten().map_or(0, |s| s.size) };
        let (needed, bytes) = match class {
            FILE_STANDARD_INFORMATION => {
                let mut b = vec![0u8; STANDARD_INFO_LEN as usize];
                b[0..8].copy_from_slice(&allocation_size(size).to_le_bytes());
                b[8..16].copy_from_slice(&size.to_le_bytes());
                b[16..20].copy_from_slice(&1u32.to_le_bytes()); // NumberOfLinks
                b[21] = u8::from(directory); // DeletePending is b[20], always 0
                (STANDARD_INFO_LEN, b)
            }
            FILE_INTERNAL_INFORMATION => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                host.hash(&mut h);
                (8, (h.finish() | 1).to_le_bytes().to_vec())
            }
            FILE_POSITION_INFORMATION => (8, pos.to_le_bytes().to_vec()),
            FILE_NETWORK_OPEN_INFORMATION => (NETWORK_OPEN_INFO_LEN, network_open_info(size, directory)),
            _ => return fail(mem, iosb, STATUS_INVALID_INFO_CLASS),
        };
        if length < needed {
            return fail(mem, iosb, STATUS_INFO_LENGTH_MISMATCH);
        }
        if !mem.write(info, &bytes) {
            return fail(mem, iosb, STATUS_INVALID_PARAMETER);
        }
        write_iosb(mem, iosb, STATUS_SUCCESS, needed);
        STATUS_SUCCESS
    }

    pub(crate) fn nt_set_information_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32, info: u32, length: u32, class: u32) -> u32 {
        let (host, path, writable, directory) = match self.handles.get(handle) {
            Ok(Object::File(f)) => (f.host.clone(), f.path.clone(), f.writable, f.directory),
            _ => return STATUS_INVALID_HANDLE,
        };
        if length < 8 && matches!(class, FILE_POSITION_INFORMATION | FILE_END_OF_FILE_INFORMATION) {
            return fail(mem, iosb, STATUS_INFO_LENGTH_MISMATCH);
        }
        match class {
            FILE_POSITION_INFORMATION => {
                let Some(new_pos) = mem.read_u64(info) else { return fail(mem, iosb, STATUS_INVALID_PARAMETER) };
                if let Ok(Object::File(f)) = self.handles.get_mut(handle) {
                    f.pos = new_pos;
                }
            }
            // "Delete this file when it's closed". Only ever the overlay's copy: the game folder
            // or disc is read-only, so a file that lives only there refuses with access denied.
            // We have no per-handle open file, so it goes now; a later read of it would fail, but a
            // game that marks a file for deletion is done with it.
            FILE_DISPOSITION_INFORMATION => {
                let mut flag = [0u8; 1];
                if !mem.read(info, &mut flag) {
                    return fail(mem, iosb, STATUS_INVALID_PARAMETER);
                }
                if flag[0] != 0 {
                    let overlay = self.vfs.resolve_write(&path).map_err(|_| STATUS_OBJECT_PATH_NOT_FOUND);
                    let Ok(overlay) = overlay else { return fail(mem, iosb, STATUS_OBJECT_PATH_NOT_FOUND) };
                    if !overlay.exists() {
                        return fail(mem, iosb, STATUS_ACCESS_DENIED);
                    }
                    let gone = if overlay.is_dir() { fs::remove_dir(&overlay) } else { fs::remove_file(&overlay) };
                    if gone.is_err() {
                        return fail(mem, iosb, STATUS_ACCESS_DENIED);
                    }
                }
            }
            FILE_END_OF_FILE_INFORMATION => {
                if !writable || directory {
                    return fail(mem, iosb, STATUS_ACCESS_DENIED);
                }
                let Some(new_len) = mem.read_u64(info) else { return fail(mem, iosb, STATUS_INVALID_PARAMETER) };
                let resized = fs::OpenOptions::new().write(true).open(&host).and_then(|f| f.set_len(new_len));
                if resized.is_err() {
                    return fail(mem, iosb, STATUS_ACCESS_DENIED);
                }
            }
            // Reserving space: the host file system grows files as they are written, so there is nothing
            // to do, but the call has to succeed (a game that sees it fail may treat the file as unusable).
            FILE_ALLOCATION_INFORMATION => {
                if !writable || directory {
                    return fail(mem, iosb, STATUS_ACCESS_DENIED);
                }
                if length < 8 || mem.read_u64(info).is_none() {
                    return fail(mem, iosb, STATUS_INFO_LENGTH_MISMATCH);
                }
            }
            _ => return fail(mem, iosb, STATUS_INVALID_INFO_CLASS),
        }
        write_iosb(mem, iosb, STATUS_SUCCESS, 0);
        STATUS_SUCCESS
    }

    /// `NtQueryFullAttributesFile`: size and attributes by *name*, without
    /// opening. Games use it to ask "is that file there, and how big?"
    pub(crate) fn nt_query_full_attributes_file(&mut self, mem: &mut dyn GuestMemory, attributes: u32, out: u32) -> u32 {
        let path = match read_object_name(&self.handles, mem, attributes) {
            Ok(p) => p,
            Err(status) => return status,
        };
        let Ok(vpath) = self.to_vfs(&path) else { return STATUS_OBJECT_PATH_NOT_FOUND };
        let found = match self.vfs.stat(&vpath) {
            Ok(Some(found)) => found,
            Ok(None) => return STATUS_OBJECT_NAME_NOT_FOUND,
            Err(_) => return STATUS_OBJECT_PATH_NOT_FOUND,
        };
        let (directory, size) = (found.is_dir, found.size);
        if mem.write(out, &network_open_info(size, directory)) {
            STATUS_SUCCESS
        } else {
            STATUS_INVALID_PARAMETER
        }
    }

    // -----------------------------------------------------------------------
    // Symbolic links
    // -----------------------------------------------------------------------

    /// `IoCreateSymbolicLink(name, target)`. Both are pointers to ANSI_STRINGs.
    pub(crate) fn io_create_symbolic_link(&mut self, mem: &mut dyn GuestMemory, name_ptr: u32, target_ptr: u32) -> u32 {
        let (Some(name), Some(target)) = (read_ansi_string(mem, name_ptr), read_ansi_string(mem, target_ptr)) else {
            return STATUS_INVALID_PARAMETER;
        };
        if self.namespace.link_exists(&name) {
            return STATUS_OBJECT_NAME_COLLISION;
        }
        self.namespace.create_link(&name, &target);
        STATUS_SUCCESS
    }

    pub(crate) fn nt_open_symbolic_link_object(&mut self, mem: &mut dyn GuestMemory, handle_out: u32, attributes: u32) -> u32 {
        let name = match read_object_name(&self.handles, mem, attributes) {
            Ok(n) => n,
            Err(status) => return status,
        };
        let Some(target) = self.namespace.link_target(&name).map(str::to_string) else { return STATUS_OBJECT_NAME_NOT_FOUND };
        let Ok(handle) = self.handles.insert(Object::SymbolicLink { target }) else { return STATUS_NO_MEMORY };
        if handle_out == 0 || !mem.write_u32(handle_out, handle) {
            let _ = self.handles.close(handle);
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }

    /// `NtQuerySymbolicLinkObject(handle, &ansi_string, &returned_length)`.
    /// The caller supplies the buffer (its address and size are already in
    /// the ANSI_STRING); we fill it in, or say how big it needed to be.
    pub(crate) fn nt_query_symbolic_link_object(&mut self, mem: &mut dyn GuestMemory, handle: u32, string_ptr: u32, returned_ptr: u32) -> u32 {
        let target = match self.handles.get(handle) {
            Ok(Object::SymbolicLink { target }) => target.clone(),
            _ => return STATUS_INVALID_HANDLE,
        };
        let bytes = target.as_bytes();
        if returned_ptr != 0 {
            let _ = mem.write_u32(returned_ptr, bytes.len() as u32);
        }
        let (Some(capacity), Some(buffer)) = (mem.read_u16(string_ptr.wrapping_add(2)), mem.read_u32(string_ptr.wrapping_add(4))) else {
            return STATUS_INVALID_PARAMETER;
        };
        if bytes.len() > usize::from(capacity) {
            return STATUS_BUFFER_TOO_SMALL;
        }
        if !mem.write(buffer, bytes) || !mem.write_u16(string_ptr, bytes.len() as u16) {
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }
}

/// A `FILE_NETWORK_OPEN_INFORMATION`: four times (zero for now), the
/// allocation size, the real size, and the attributes.
fn network_open_info(size: u64, directory: bool) -> Vec<u8> {
    let mut b = vec![0u8; NETWORK_OPEN_INFO_LEN as usize];
    b[32..40].copy_from_slice(&allocation_size(size).to_le_bytes());
    b[40..48].copy_from_slice(&size.to_le_bytes());
    let attributes = if directory { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    b[48..52].copy_from_slice(&attributes.to_le_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exports;
    use crate::kernel::Outcome;
    use crate::memory::FlatMemory;

    const GENERIC_READ: u32 = 0x8000_0000;
    const IOSB: u32 = 0x90000;
    const HANDLE_OUT: u32 = 0x90100;
    const BUFFER: u32 = 0x91000;

    /// A tiny game on a temp disk plus a kernel and some fake Xbox memory.
    /// `D:` is the disc (read-only, with `media\a.bin`), `E:` starts empty.
    struct Rig {
        _dir: tempfile::TempDir,
        game: PathBuf,
        kernel: Kernel,
        mem: FlatMemory,
        scratch: u32,
    }

    /// 1000 bytes that don't repeat for a while, so a misplaced read shows up.
    fn pattern() -> Vec<u8> {
        (0..1000u32).map(|i| (i % 251) as u8).collect()
    }

    impl Rig {
        fn new() -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let game = dir.path().join("game");
            fs::create_dir_all(game.join("media")).unwrap();
            fs::write(game.join("media").join("a.bin"), pattern()).unwrap();
            let mut kernel = Kernel::new((0x20000, 0x40000), (0x40000, 0x80000));
            kernel.vfs.mount('D', Some(game.clone()), dir.path().join("overlay-d"));
            kernel.vfs.mount('E', None, dir.path().join("saves"));
            Rig { _dir: dir, game, kernel, mem: FlatMemory::new(0x10000, 0x100000), scratch: 0x70000 }
        }

        /// Reserves scratch space in the fake memory.
        fn alloc(&mut self, n: u32) -> u32 {
            let at = self.scratch;
            self.scratch += (n + 15) & !15;
            at
        }

        /// An ANSI_STRING pointing at a copy of `text`, with `capacity` bytes
        /// of room (what a caller-supplied output buffer looks like).
        fn ansi_with_capacity(&mut self, text: &str, capacity: u16) -> u32 {
            let buffer = self.alloc(u32::from(capacity.max(1)));
            self.mem.write(buffer, text.as_bytes());
            let at = self.alloc(8);
            self.mem.write_u16(at, text.len() as u16);
            self.mem.write_u16(at + 2, capacity);
            self.mem.write_u32(at + 4, buffer);
            at
        }

        fn ansi(&mut self, text: &str) -> u32 {
            self.ansi_with_capacity(text, text.len() as u16 + 1)
        }

        /// An OBJECT_ATTRIBUTES for `path`.
        fn attrs(&mut self, path: &str) -> u32 {
            let name = self.ansi(path);
            let at = self.alloc(12);
            self.mem.write_u32(at, 0);
            self.mem.write_u32(at + 4, name);
            self.mem.write_u32(at + 8, 0);
            at
        }

        fn call(&mut self, function: &str, args: &[u32]) -> u32 {
            let ordinal = u32::from(exports::by_name(function).unwrap().ordinal);
            match self.kernel.call(&mut self.mem, ordinal, args) {
                Outcome::Return(status) => status,
                other => panic!("{function}: {other:?}"),
            }
        }

        /// NtCreateFile; returns the status and the handle (0 on failure).
        fn open(&mut self, path: &str, access: u32, disposition: u32, options: u32) -> (u32, u32) {
            let attrs = self.attrs(path);
            self.mem.write_u32(HANDLE_OUT, 0);
            let status = self.call("NtCreateFile", &[HANDLE_OUT, access, attrs, IOSB, 0, 0, 0, disposition, options]);
            (status, self.mem.read_u32(HANDLE_OUT).unwrap())
        }

        fn information(&self) -> u32 {
            self.mem.read_u32(IOSB + 4).unwrap()
        }

        /// Reads `n` bytes (at `offset`, if given) and returns status and bytes.
        fn read(&mut self, handle: u32, n: u32, offset: Option<u64>) -> (u32, Vec<u8>) {
            let offset_ptr = match offset {
                Some(o) => {
                    let p = self.alloc(8);
                    self.mem.write_u64(p, o);
                    p
                }
                None => 0,
            };
            let status = self.call("NtReadFile", &[handle, 0, 0, 0, IOSB, BUFFER, n, offset_ptr]);
            let got = self.information() as usize;
            let mut data = vec![0u8; got];
            self.mem.read(BUFFER, &mut data);
            (status, data)
        }

        fn write(&mut self, handle: u32, bytes: &[u8], offset: Option<u64>) -> u32 {
            self.mem.write(BUFFER, bytes);
            let offset_ptr = match offset {
                Some(o) => {
                    let p = self.alloc(8);
                    self.mem.write_u64(p, o);
                    p
                }
                None => 0,
            };
            self.call("NtWriteFile", &[handle, 0, 0, 0, IOSB, BUFFER, bytes.len() as u32, offset_ptr])
        }

        fn set_position(&mut self, handle: u32, pos: u64) -> u32 {
            let p = self.alloc(8);
            self.mem.write_u64(p, pos);
            self.call("NtSetInformationFile", &[handle, IOSB, p, 8, FILE_POSITION_INFORMATION])
        }
    }

    #[test]
    fn reading_follows_the_file_pointer_explicit_offsets_and_the_end() {
        let mut rig = Rig::new();
        let (status, h) = rig.open(r"\??\D:\media\a.bin", GENERIC_READ, FILE_OPEN, 0);
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(rig.information(), FILE_OPENED);

        let (status, first) = rig.read(h, 16, None);
        assert_eq!((status, &first[..]), (STATUS_SUCCESS, &pattern()[0..16]));
        let (_, second) = rig.read(h, 16, None);
        assert_eq!(&second[..], &pattern()[16..32], "the file pointer moved on");

        let (_, middle) = rig.read(h, 4, Some(500));
        assert_eq!(&middle[..], &pattern()[500..504], "an explicit offset wins");
        let (_, after) = rig.read(h, 4, None);
        assert_eq!(&after[..], &pattern()[504..508], "and moves the pointer too");

        let (status, tail) = rig.read(h, 100, Some(980));
        assert_eq!((status, tail.len()), (STATUS_SUCCESS, 20), "a short read at the end is still a success");
        let (status, none) = rig.read(h, 10, Some(1000));
        assert_eq!((status, none.len()), (STATUS_END_OF_FILE, 0), "but reading *at* the end is not");
        assert_eq!(rig.read(h, 0, None).0, STATUS_SUCCESS, "asking for nothing at the end is fine");
        assert_eq!(rig.call("NtClose", &[h]), STATUS_SUCCESS);
        assert_eq!(rig.call("NtReadFile", &[h, 0, 0, 0, IOSB, BUFFER, 4, 0]), STATUS_INVALID_HANDLE);
    }

    #[test]
    fn the_ways_opening_can_go_wrong_each_get_their_own_status() {
        let mut rig = Rig::new();
        assert_eq!(rig.open(r"\??\D:\media\nope.bin", GENERIC_READ, FILE_OPEN, 0).0, STATUS_OBJECT_NAME_NOT_FOUND);
        assert_eq!(rig.open(r"\??\D:\media\a.bin", GENERIC_READ, FILE_CREATE, 0).0, STATUS_OBJECT_NAME_COLLISION);
        assert_eq!(rig.open(r"\Device\Nope\x", GENERIC_READ, FILE_OPEN, 0).0, STATUS_OBJECT_PATH_NOT_FOUND);
        assert_eq!(rig.open(r"\??\E:\nodir\x.dat", GENERIC_READ | GENERIC_WRITE, FILE_CREATE, 0).0, STATUS_OBJECT_PATH_NOT_FOUND);
        assert_eq!(rig.open(r"\??\D:\media", GENERIC_READ, FILE_OPEN, FILE_NON_DIRECTORY_FILE).0, STATUS_FILE_IS_A_DIRECTORY);
        assert_eq!(rig.open(r"\??\D:\media\a.bin", GENERIC_READ, FILE_OPEN, FILE_DIRECTORY_FILE).0, STATUS_NOT_A_DIRECTORY);
        assert_eq!(rig.open(r"\??\D:\media\a.bin", GENERIC_READ, 9, 0).0, STATUS_INVALID_PARAMETER, "not a real disposition");
        assert!(rig.kernel.handles.is_empty(), "a failed open leaves no handle behind");
        // Bad pointers are statuses, not panics.
        assert_eq!(rig.call("NtCreateFile", &[0, GENERIC_READ, 0, 0, 0, 0, 0, 1, 0]), STATUS_INVALID_PARAMETER);
        assert_eq!(rig.call("NtCreateFile", &[HANDLE_OUT, GENERIC_READ, 0xFFFF_0000, IOSB, 0, 0, 0, 1, 0]), STATUS_INVALID_PARAMETER);
    }

    #[test]
    fn a_directory_can_be_opened_but_not_read() {
        let mut rig = Rig::new();
        let (status, h) = rig.open(r"\??\D:\media", GENERIC_READ, FILE_OPEN, FILE_DIRECTORY_FILE);
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(rig.read(h, 4, None).0, STATUS_INVALID_PARAMETER);
        let (root, _) = rig.open(r"\??\D:", GENERIC_READ, FILE_OPEN, 0);
        assert_eq!(root, STATUS_SUCCESS, "the disc root opens, like any game's first check");
    }

    #[test]
    fn saves_are_created_written_rewound_and_read_back() {
        let mut rig = Rig::new();
        let rw = GENERIC_READ | GENERIC_WRITE;
        let (status, h) = rig.open(r"\??\E:\save.dat", rw, FILE_CREATE, 0);
        assert_eq!((status, rig.information()), (STATUS_SUCCESS, FILE_CREATED));
        assert_eq!(rig.write(h, b"hello", None), STATUS_SUCCESS);
        assert_eq!(rig.information(), 5);
        assert_eq!(rig.write(h, b", world", None), STATUS_SUCCESS, "the pointer carried on from 5");

        assert_eq!(rig.set_position(h, 0), STATUS_SUCCESS);
        assert_eq!(rig.read(h, 64, None).1, b"hello, world");
        assert_eq!(rig.write(h, b"!", Some(u64::MAX - 1)), STATUS_SUCCESS, "offset -2 means append");
        assert_eq!(rig.read(h, 64, Some(0)).1, b"hello, world!");
        assert!(rig.kernel.vfs.exists(r"E:\save.dat"));

        // Opening it again, and the two flavours of "start over".
        let (_, again) = rig.open(r"\??\E:\save.dat", rw, FILE_OPEN_IF, 0);
        assert_eq!(rig.information(), FILE_OPENED);
        assert_eq!(rig.read(again, 5, None).1, b"hello");
        let (_, wiped) = rig.open(r"\??\E:\save.dat", rw, FILE_OVERWRITE_IF, 0);
        assert_eq!(rig.information(), FILE_OVERWRITTEN);
        assert_eq!(rig.read(wiped, 5, None).0, STATUS_END_OF_FILE, "it's empty now");
        let (_, fresh) = rig.open(r"\??\E:\other.dat", rw, FILE_OPEN_IF, 0);
        assert_eq!(rig.information(), FILE_CREATED);
        assert!(fresh != 0);
    }

    #[test]
    fn writing_to_a_disc_file_leaves_the_original_untouched() {
        let mut rig = Rig::new();
        let (status, h) = rig.open(r"\??\D:\media\a.bin", GENERIC_READ | FILE_WRITE_DATA, FILE_OPEN, 0);
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(rig.write(h, b"ZZ", Some(0)), STATUS_SUCCESS);

        // The game sees its change...
        assert_eq!(&rig.kernel.vfs.read(r"D:\media\a.bin").unwrap()[..4], &[b'Z', b'Z', 2, 3]);
        // ...but the real game folder is exactly as it was.
        assert_eq!(fs::read(rig.game.join("media").join("a.bin")).unwrap(), pattern());
        // A fresh read-only open sees the changed copy.
        let (_, reader) = rig.open(r"\??\D:\media\a.bin", GENERIC_READ, FILE_OPEN, 0);
        assert_eq!(rig.read(reader, 4, None).1, [b'Z', b'Z', 2, 3]);
    }

    #[test]
    fn a_read_only_handle_cannot_write_and_a_bad_handle_is_just_bad() {
        let mut rig = Rig::new();
        let (_, h) = rig.open(r"\??\D:\media\a.bin", GENERIC_READ, FILE_OPEN, 0);
        assert_eq!(rig.write(h, b"x", None), STATUS_ACCESS_DENIED);
        assert_eq!(rig.write(0x1234, b"x", None), STATUS_INVALID_HANDLE);
        assert_eq!(fs::read(rig.game.join("media").join("a.bin")).unwrap(), pattern());
    }

    #[test]
    fn file_information_reports_sizes_position_and_attributes() {
        let mut rig = Rig::new();
        let (_, h) = rig.open(r"\??\D:\media\a.bin", GENERIC_READ, FILE_OPEN, 0);
        let info = 0x92000;

        assert_eq!(rig.call("NtQueryInformationFile", &[h, IOSB, info, 24, FILE_STANDARD_INFORMATION]), STATUS_SUCCESS);
        assert_eq!(rig.information(), 24);
        assert_eq!(rig.mem.read_u64(info), Some(4096), "allocation size is rounded up");
        assert_eq!(rig.mem.read_u64(info + 8), Some(1000), "end of file is the real size");
        assert_eq!(rig.mem.read_u32(info + 16), Some(1));

        rig.read(h, 10, None);
        assert_eq!(rig.call("NtQueryInformationFile", &[h, IOSB, info, 8, FILE_POSITION_INFORMATION]), STATUS_SUCCESS);
        assert_eq!(rig.mem.read_u64(info), Some(10));

        assert_eq!(rig.call("NtQueryInformationFile", &[h, IOSB, info, 56, FILE_NETWORK_OPEN_INFORMATION]), STATUS_SUCCESS);
        assert_eq!((rig.mem.read_u64(info + 32), rig.mem.read_u64(info + 40), rig.mem.read_u32(info + 48)), (Some(4096), Some(1000), Some(FILE_ATTRIBUTE_NORMAL)));

        assert_eq!(rig.call("NtQueryInformationFile", &[h, IOSB, info, 4, FILE_STANDARD_INFORMATION]), STATUS_INFO_LENGTH_MISMATCH, "buffer too small");
        assert_eq!(rig.call("NtQueryInformationFile", &[h, IOSB, info, 64, 99]), STATUS_INVALID_INFO_CLASS);
        assert_eq!(rig.call("NtQueryInformationFile", &[0x5555, IOSB, info, 24, FILE_STANDARD_INFORMATION]), STATUS_INVALID_HANDLE);
    }

    #[test]
    fn the_end_of_file_can_be_moved_only_on_a_writable_handle() {
        let mut rig = Rig::new();
        let end = rig.alloc(8);
        rig.mem.write_u64(end, 100);
        let (_, reader) = rig.open(r"\??\D:\media\a.bin", GENERIC_READ, FILE_OPEN, 0);
        assert_eq!(rig.call("NtSetInformationFile", &[reader, IOSB, end, 8, FILE_END_OF_FILE_INFORMATION]), STATUS_ACCESS_DENIED);
        let (_, writer) = rig.open(r"\??\D:\media\a.bin", GENERIC_READ | GENERIC_WRITE, FILE_OPEN, 0);
        assert_eq!(rig.call("NtSetInformationFile", &[writer, IOSB, end, 8, FILE_END_OF_FILE_INFORMATION]), STATUS_SUCCESS);
        assert_eq!(rig.kernel.vfs.read(r"D:\media\a.bin").unwrap().len(), 100, "the overlay copy was cut");
        assert_eq!(fs::read(rig.game.join("media").join("a.bin")).unwrap().len(), 1000, "the original wasn't");
        assert_eq!(rig.call("NtSetInformationFile", &[writer, IOSB, end, 4, FILE_POSITION_INFORMATION]), STATUS_INFO_LENGTH_MISMATCH);
        assert_eq!(rig.call("NtFlushBuffersFile", &[writer, IOSB]), STATUS_SUCCESS);
        assert_eq!(rig.call("NtFlushBuffersFile", &[0x777, IOSB]), STATUS_INVALID_HANDLE);
    }

    #[test]
    fn attributes_can_be_asked_for_by_name_without_opening() {
        let mut rig = Rig::new();
        let out = 0x93000;
        let file = rig.attrs(r"\??\D:\media\a.bin");
        assert_eq!(rig.call("NtQueryFullAttributesFile", &[file, out]), STATUS_SUCCESS);
        assert_eq!((rig.mem.read_u64(out + 40), rig.mem.read_u32(out + 48)), (Some(1000), Some(FILE_ATTRIBUTE_NORMAL)));
        let dir = rig.attrs(r"\??\D:\media");
        assert_eq!(rig.call("NtQueryFullAttributesFile", &[dir, out]), STATUS_SUCCESS);
        assert_eq!(rig.mem.read_u32(out + 48), Some(FILE_ATTRIBUTE_DIRECTORY));
        let missing = rig.attrs(r"\??\D:\media\gone.bin");
        assert_eq!(rig.call("NtQueryFullAttributesFile", &[missing, out]), STATUS_OBJECT_NAME_NOT_FOUND);
        assert!(rig.kernel.handles.is_empty(), "asking by name opens nothing");
    }

    #[test]
    fn symbolic_links_can_be_made_queried_and_followed() {
        let mut rig = Rig::new();
        let (name, target) = (rig.ansi(r"\??\Q:"), rig.ansi(r"\??\E:"));
        assert_eq!(rig.call("IoCreateSymbolicLink", &[name, target]), STATUS_SUCCESS);
        assert_eq!(rig.call("IoCreateSymbolicLink", &[name, target]), STATUS_OBJECT_NAME_COLLISION, "a name can only be linked once");

        // Open the link object and ask where it points.
        let attrs = rig.attrs(r"\??\Q:");
        assert_eq!(rig.call("NtOpenSymbolicLinkObject", &[HANDLE_OUT, attrs]), STATUS_SUCCESS);
        let link = rig.mem.read_u32(HANDLE_OUT).unwrap();
        let (out, returned) = (rig.ansi_with_capacity("", 64), rig.alloc(4));
        assert_eq!(rig.call("NtQuerySymbolicLinkObject", &[link, out, returned]), STATUS_SUCCESS);
        assert_eq!(rig.mem.read_u16(out), Some(6), r"\??\E: is six characters");
        assert_eq!(rig.mem.read_u32(returned), Some(6));
        let buffer = rig.mem.read_u32(out + 4).unwrap();
        let mut text = [0u8; 6];
        rig.mem.read(buffer, &mut text);
        assert_eq!(&text, br"\??\E:");

        let tiny = rig.ansi_with_capacity("", 3);
        assert_eq!(rig.call("NtQuerySymbolicLinkObject", &[link, tiny, 0]), STATUS_BUFFER_TOO_SMALL);
        assert_eq!(rig.call("NtQuerySymbolicLinkObject", &[0x4444, out, 0]), STATUS_INVALID_HANDLE);
        let unknown = rig.attrs(r"\??\W:");
        assert_eq!(rig.call("NtOpenSymbolicLinkObject", &[HANDLE_OUT, unknown]), STATUS_OBJECT_NAME_NOT_FOUND);

        // And the new link is really used when a path goes through it.
        let (status, h) = rig.open(r"\??\Q:\via_link.dat", GENERIC_READ | GENERIC_WRITE, FILE_CREATE, 0);
        assert_eq!(status, STATUS_SUCCESS);
        assert!(h != 0 && rig.kernel.vfs.exists(r"E:\via_link.dat"));
    }
}
