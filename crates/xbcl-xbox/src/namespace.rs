//! Where names go.
//!
//! A game never says "open the file on the DVD". It says `\??\D:\media\x.bin`
//! and the kernel works out what that means. Two lookups happen, in order:
//!
//! 1. **Symbolic links.** `\??\D:` is just a link that points at
//!    `\Device\CdRom0`. The game's startup code makes (and queries) these
//!    itself, so we keep a table instead of hard-wiring drive letters.
//! 2. **Devices.** Once the path starts with a device name, we know which of
//!    *our* drives it lives on (`D:` for the DVD, `E:` for the hard disk).
//!
//! What comes out is a drive letter plus the rest of the path, which is
//! exactly what [`xbcl_common::vfs::Vfs`] wants.
//!
//! The starting table below (D: is the disc, E: is the first hard-disk
//! partition) is the common-sense minimum for homebrew and for most games.
//! It is **assumed**, not checked against a real console; the other
//! partitions (C:, X:, Y:, Z:, F:) are left out on purpose until something
//! needs them.

use std::collections::HashMap;

/// How many links we'll follow before deciding a game made a loop.
/// Real paths need one or two; eight is generous.
const MAX_LINK_DEPTH: usize = 8;

/// A path that has been resolved to one of our drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VfsTarget {
    pub drive: char,
    /// Everything after the device name: empty, or starting with `\`.
    pub rest: String,
}

impl VfsTarget {
    /// The `D:\media\x.bin` form that `Vfs` takes.
    pub fn to_vfs_path(&self) -> String {
        format!("{}:{}", self.drive, self.rest)
    }
}

/// Why a path couldn't be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    /// The path doesn't start at any device we know.
    UnknownDevice,
    /// The links kept pointing at each other.
    LinkLoop,
}

#[derive(Debug, Clone)]
pub struct Namespace {
    /// Lowercased link name to the target (kept in its original case, so
    /// `NtQuerySymbolicLinkObject` hands back what the game stored).
    links: HashMap<String, String>,
    /// Device path to the drive letter it maps onto, longest names first
    /// so `...\Partition1` can't be shadowed by a shorter prefix.
    devices: Vec<(String, char)>,
}

impl Default for Namespace {
    fn default() -> Self {
        Self::new()
    }
}

/// If `path` starts with `prefix` (ignoring case) and the prefix ends on a
/// path boundary, returns what's left. `\Device\CdRom0` must not match
/// `\Device\CdRom01`; that's the whole reason for the boundary check.
fn after_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if path.len() < prefix.len() || !path.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = path.split_at(prefix.len());
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    (tail.is_empty() || tail.starts_with('\\')).then_some(tail)
}

/// Turns the friendly `D:\x` into the NT form `\??\D:\x`. Games that go
/// through the usual runtime library already send the NT form; this is
/// just a kindness for the ones that don't.
fn to_nt_form(path: &str) -> String {
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => format!(r"\??\{path}"),
        _ => path.to_string(),
    }
}

impl Namespace {
    pub fn new() -> Self {
        let mut ns = Namespace { links: HashMap::new(), devices: Vec::new() };
        ns.add_device(r"\Device\CdRom0", 'D');
        ns.add_device(r"\Device\Harddisk0\Partition1", 'E');
        // The rest of the fixed hard-drive layout: C is the system partition, and
        // X, Y, Z are the three game-cache partitions.
        ns.add_device(r"\Device\Harddisk0\Partition2", 'C');
        ns.add_device(r"\Device\Harddisk0\Partition3", 'X');
        ns.add_device(r"\Device\Harddisk0\Partition4", 'Y');
        ns.add_device(r"\Device\Harddisk0\Partition5", 'Z');
        ns.create_link(r"\??\D:", r"\Device\CdRom0");
        ns.create_link(r"\??\E:", r"\Device\Harddisk0\Partition1");
        ns
    }

    pub fn add_device(&mut self, device: &str, drive: char) {
        self.devices.push((device.to_string(), drive.to_ascii_uppercase()));
        self.devices.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    }

    /// Adds or replaces a link.
    /// Removes a link; whether it existed.
    pub fn remove_link(&mut self, name: &str) -> bool {
        self.links.remove(&name.to_ascii_lowercase()).is_some()
    }

    pub fn create_link(&mut self, name: &str, target: &str) {
        self.links.insert(name.to_ascii_lowercase(), target.to_string());
    }

    pub fn link_exists(&self, name: &str) -> bool {
        self.links.contains_key(&name.to_ascii_lowercase())
    }

    /// What `name` points at, in the case it was stored with.
    pub fn link_target(&self, name: &str) -> Option<&str> {
        self.links.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    /// Follows links, then finds the device, and says which drive and path
    /// that is.
    pub fn resolve(&self, path: &str) -> Result<VfsTarget, ResolveError> {
        let mut current = to_nt_form(path);
        for _ in 0..=MAX_LINK_DEPTH {
            // If more than one link matches, the longest name wins: a link
            // for `\??\D:\save` should beat the one for `\??\D:`.
            let hit = self
                .links
                .iter()
                .filter_map(|(name, target)| after_prefix(&current, name).map(|tail| (name.len(), format!("{target}{tail}"))))
                .max_by_key(|(len, _)| *len);
            match hit {
                Some((_, next)) => current = next,
                None => return self.device_target(&current),
            }
        }
        Err(ResolveError::LinkLoop)
    }

    fn device_target(&self, path: &str) -> Result<VfsTarget, ResolveError> {
        self.devices
            .iter()
            .find_map(|(device, drive)| after_prefix(path, device).map(|tail| VfsTarget { drive: *drive, rest: tail.to_string() }))
            .ok_or(ResolveError::UnknownDevice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(ns: &Namespace, path: &str) -> String {
        ns.resolve(path).unwrap().to_vfs_path()
    }

    #[test]
    fn the_usual_ways_of_naming_the_disc_all_land_on_d() {
        let ns = Namespace::new();
        assert_eq!(target(&ns, r"\??\D:\media\a.bin"), r"D:\media\a.bin");
        assert_eq!(target(&ns, r"\Device\CdRom0\media\a.bin"), r"D:\media\a.bin");
        assert_eq!(target(&ns, r"D:\media\a.bin"), r"D:\media\a.bin", "the friendly form works too");
        assert_eq!(target(&ns, r"\??\d:\MEDIA\a.bin"), r"D:\MEDIA\a.bin", "case in the device part doesn't matter");
        assert_eq!(target(&ns, r"\??\D:"), "D:", "the drive root");
        assert_eq!(target(&ns, r"\??\E:\saves\1.dat"), r"E:\saves\1.dat");
        assert_eq!(target(&ns, r"\Device\Harddisk0\Partition1\x"), r"E:\x");
    }

    #[test]
    fn a_device_name_only_matches_on_a_path_boundary() {
        let ns = Namespace::new();
        assert_eq!(ns.resolve(r"\Device\CdRom01\x"), Err(ResolveError::UnknownDevice));
        assert_eq!(ns.resolve(r"\Device\Harddisk0\Partition9\x"), Err(ResolveError::UnknownDevice));
        assert_eq!(ns.resolve(r"\Somewhere\Else"), Err(ResolveError::UnknownDevice));
        assert_eq!(ns.resolve(""), Err(ResolveError::UnknownDevice));
    }

    #[test]
    fn games_can_add_their_own_links_and_the_longest_one_wins() {
        let mut ns = Namespace::new();
        ns.create_link(r"\??\T:", r"\Device\Harddisk0\Partition1\temp");
        assert_eq!(target(&ns, r"\??\T:\scratch.bin"), r"E:\temp\scratch.bin");
        ns.create_link(r"\??\D:\patched", r"\Device\Harddisk0\Partition1\patch");
        assert_eq!(target(&ns, r"\??\D:\patched\a.bin"), r"E:\patch\a.bin", "the more specific link is used");
        assert_eq!(target(&ns, r"\??\D:\other\a.bin"), r"D:\other\a.bin");
        assert_eq!(ns.link_target(r"\??\t:"), Some(r"\Device\Harddisk0\Partition1\temp"), "looked up without regard to case");
        assert!(ns.link_exists(r"\??\T:") && !ns.link_exists(r"\??\Q:"));
    }

    #[test]
    fn links_that_chase_each_other_are_caught() {
        let mut ns = Namespace::new();
        ns.create_link(r"\??\A:", r"\??\B:");
        ns.create_link(r"\??\B:", r"\??\A:");
        assert_eq!(ns.resolve(r"\??\A:\x"), Err(ResolveError::LinkLoop));
    }
}
