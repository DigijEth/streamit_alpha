//! Semaphores, mutants (mutexes) and directory listing: the rest of what the dashboard asks of the
//! object and file layers.

use crate::kernel::{Kernel, Object, Outcome, STATUS_INVALID_HANDLE, STATUS_INVALID_PARAMETER, STATUS_NO_MEMORY, STATUS_SUCCESS};
use crate::memory::GuestMemory;

/// "No more files" (the end of a directory listing).
pub const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
/// A semaphore released past its maximum.
const STATUS_SEMAPHORE_LIMIT_EXCEEDED: u32 = 0xC000_0047;
/// A mutant released by a thread that doesn't own it.
const STATUS_MUTANT_NOT_OWNED: u32 = 0xC000_0046;

/// Does `name` match a file mask with `*` and `?` wildcards (case-insensitive, as FATX is)?
fn matches_mask(mask: &str, name: &str) -> bool {
    fn go(m: &[u8], n: &[u8]) -> bool {
        match (m.first(), n.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&m[1..], n) || (!n.is_empty() && go(m, &n[1..])),
            (Some(b'?'), Some(_)) => go(&m[1..], &n[1..]),
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => go(&m[1..], &n[1..]),
            _ => false,
        }
    }
    go(mask.as_bytes(), name.as_bytes())
}

impl Kernel {
    fn put_handle(&mut self, mem: &mut dyn GuestMemory, out: u32, object: Object) -> u32 {
        let Ok(h) = self.handles.insert(object) else { return STATUS_NO_MEMORY };
        if out == 0 || !mem.write_u32(out, h) {
            let _ = self.handles.close(h);
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }

    /// `NtCreateSemaphore(&handle, attributes, initial, maximum)`.
    pub(crate) fn nt_create_semaphore(&mut self, mem: &mut dyn GuestMemory, out: u32, initial: u32, max: u32) -> u32 {
        let (initial, max) = (initial as i32, max as i32);
        if max <= 0 || initial < 0 || initial > max {
            return STATUS_INVALID_PARAMETER;
        }
        self.put_handle(mem, out, Object::Semaphore { count: initial, max })
    }

    /// `NtReleaseSemaphore(handle, count, &previous)`.
    pub(crate) fn nt_release_semaphore(&mut self, mem: &mut dyn GuestMemory, handle: u32, release: u32, previous_out: u32) -> u32 {
        let Ok(Object::Semaphore { count, max }) = self.handles.get_mut(handle) else { return STATUS_INVALID_HANDLE };
        let previous = *count;
        if release as i32 <= 0 || previous + release as i32 > *max {
            return STATUS_SEMAPHORE_LIMIT_EXCEEDED;
        }
        *count += release as i32;
        if previous_out != 0 && !mem.write_u32(previous_out, previous as u32) {
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }

    /// `NtCreateMutant(&handle, attributes, initial_owner)`.
    pub(crate) fn nt_create_mutant(&mut self, mem: &mut dyn GuestMemory, out: u32, initial_owner: u32) -> u32 {
        let me = self.current_thread;
        let object = if initial_owner & 0xFF != 0 { Object::Mutant { owner: me, depth: 1 } } else { Object::Mutant { owner: 0, depth: 0 } };
        self.put_handle(mem, out, object)
    }

    /// `NtReleaseMutant(handle, &previous)`: previous is how many times it had been taken, minus one... as NT reports it.
    pub(crate) fn nt_release_mutant(&mut self, mem: &mut dyn GuestMemory, handle: u32, previous_out: u32) -> u32 {
        let me = self.current_thread;
        let Ok(Object::Mutant { owner, depth }) = self.handles.get_mut(handle) else { return STATUS_INVALID_HANDLE };
        if *owner != me || *depth == 0 {
            return STATUS_MUTANT_NOT_OWNED;
        }
        let previous = *depth;
        *depth -= 1;
        if *depth == 0 {
            *owner = 0;
        }
        if previous_out != 0 && !mem.write_u32(previous_out, 1 - previous as i32 as u32) {
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }

    /// `NtQueryDirectoryFile(handle, event, apc, apc_context, iosb, info, length, class, &mask, restart)`.
    /// Returns one entry per call in the directory-information layout (names are ANSI on the Xbox).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nt_query_directory_file(&mut self, mem: &mut dyn GuestMemory, handle: u32, iosb: u32, info: u32, length: u32, mask_ptr: u32, restart: u32) -> u32 {
        let (host, pos, is_dir) = match self.handles.get(handle) {
            Ok(Object::File(f)) => (f.host.clone(), f.pos, f.directory),
            _ => return STATUS_INVALID_HANDLE,
        };
        if !is_dir {
            return STATUS_INVALID_PARAMETER;
        }
        let mask = if mask_ptr == 0 { None } else { crate::files::read_ansi_string_pub(mem, mask_ptr) };
        let mut names: Vec<(String, std::fs::Metadata)> = std::fs::read_dir(&host)
            .map(|rd| rd.flatten().filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.metadata().ok()?))).collect())
            .unwrap_or_default();
        names.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
        let start = if restart & 0xFF != 0 { 0 } else { pos as usize };
        let found = names.iter().enumerate().skip(start).find(|(_, (n, _))| mask.as_deref().is_none_or(|m| m == "*" || matches_mask(m, n)));
        let Some((index, (name, meta))) = found else {
            crate::files::write_iosb_pub(mem, iosb, STATUS_NO_MORE_FILES, 0);
            return STATUS_NO_MORE_FILES;
        };
        let needed = 64 + name.len() as u32;
        if length < needed {
            crate::files::write_iosb_pub(mem, iosb, crate::kernel::STATUS_BUFFER_OVERFLOW, 0);
            return crate::kernel::STATUS_BUFFER_OVERFLOW;
        }
        let nt_time = |t: std::io::Result<std::time::SystemTime>| -> u64 {
            t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| 116_444_736_000_000_000 + (d.as_nanos() / 100) as u64)
        };
        let mut b = vec![0u8; needed as usize];
        b[4..8].copy_from_slice(&(index as u32).to_le_bytes()); // file index
        for (i, t) in [meta.created(), meta.accessed(), meta.modified(), meta.modified()].into_iter().enumerate() {
            b[8 + 8 * i..16 + 8 * i].copy_from_slice(&nt_time(t).to_le_bytes());
        }
        let size = if meta.is_dir() { 0 } else { meta.len() };
        b[40..48].copy_from_slice(&size.to_le_bytes());
        b[48..56].copy_from_slice(&size.next_multiple_of(16384).to_le_bytes());
        b[56..60].copy_from_slice(&(if meta.is_dir() { 0x10u32 } else { 0x80 }).to_le_bytes());
        b[60..64].copy_from_slice(&(name.len() as u32).to_le_bytes());
        b[64..].copy_from_slice(name.as_bytes());
        if !mem.write(info, &b) {
            return STATUS_INVALID_PARAMETER;
        }
        if let Ok(Object::File(f)) = self.handles.get_mut(handle) {
            f.pos = index as u64 + 1;
        }
        crate::files::write_iosb_pub(mem, iosb, STATUS_SUCCESS, needed);
        STATUS_SUCCESS
    }

    /// `IoCreateDevice(driver, extension_size, name, type, exclusive, &device)`: a device object is
    /// just memory here (the structure's first fields point back at the driver); nothing is ever
    /// dispatched to it yet.
    pub(crate) fn io_create_device(&mut self, mem: &mut dyn GuestMemory, driver: u32, extension: u32, out: u32) -> Outcome {
        let Some(device) = self.pool.alloc(0x80 + extension, 16) else { return Outcome::Return(STATUS_NO_MEMORY) };
        mem.write(device, &vec![0u8; (0x80 + extension) as usize]);
        // DEVICE_OBJECT: type and size, reference count, driver, "mounted or self" (itself), current
        // IRP, flags, then the device extension pointer at +0x18.
        mem.write_u16(device, 3);
        mem.write_u16(device + 2, 0x80);
        mem.write_u32(device + 4, 1);
        mem.write_u32(device + 8, driver);
        mem.write_u32(device + 0xC, device);
        mem.write_u32(device + 0x18, device + 0x80);
        Outcome::Return(if out != 0 && mem.write_u32(out, device) { STATUS_SUCCESS } else { STATUS_INVALID_PARAMETER })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_match_with_wildcards_and_ignore_case() {
        assert!(matches_mask("*", "anything"));
        assert!(matches_mask("*.xbe", "Default.XBE"));
        assert!(matches_mask("fo?.txt", "FOO.txt"));
        assert!(!matches_mask("*.xbe", "default.xbx"));
    }
}
