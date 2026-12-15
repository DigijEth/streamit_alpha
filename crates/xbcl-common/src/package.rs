//! Looking inside `.appx` / `.msix` packages.
//!
//! These are plain zip files. All we need for now is the table of contents
//! (names and sizes), which lives in the zip's "central directory" at the
//! end of the file, so this reads only that: no decompression, no extra
//! dependency. Zip64 packages (which every signed .appx is) are read; sizes
//! over 4 GB in the zip64 record are not.

/// One file inside a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageEntry {
    pub name: String,
    /// Uncompressed size in bytes.
    pub size: u64,
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

/// The files in a zip, in archive order.
pub fn list_entries(data: &[u8]) -> Result<Vec<PackageEntry>, String> {
    // The end-of-central-directory record is 22 bytes plus an optional
    // comment of up to 64 KB, so scan backwards for its signature.
    let earliest = data.len().saturating_sub(22 + 0xFFFF);
    let eocd = (earliest..=data.len().saturating_sub(22))
        .rev()
        .find(|&i| data.get(i..i + 4) == Some(b"PK\x05\x06"))
        .ok_or("not a zip file: no end-of-archive record")?;
    let mut count = u16_at(data, eocd + 10).ok_or("truncated zip")? as usize;
    let mut dir_at = u32_at(data, eocd + 16).ok_or("truncated zip")? as usize;
    // Big or signed packages (every real .appx has a signature appended)
    // mark the old fields 0xFFFF / 0xFFFFFFFF and keep the true values in a
    // zip64 record, whose locator sits right before the normal one.
    if count == 0xFFFF || dir_at == 0xFFFF_FFFF {
        let loc = eocd.checked_sub(20).filter(|&l| data.get(l..l + 4) == Some(b"PK\x06\x07")).ok_or("zip64 archive without its locator")?;
        let rec = u32_at(data, loc + 8).ok_or("truncated zip")? as usize; // low half of the offset; files under 4 GB
        if data.get(rec..rec + 4) != Some(b"PK\x06\x06") {
            return Err("damaged zip64 record".into());
        }
        count = u32_at(data, rec + 32).ok_or("truncated zip")? as usize;
        dir_at = u32_at(data, rec + 48).ok_or("truncated zip")? as usize;
    }
    let mut entries = Vec::with_capacity(count);
    let mut at = dir_at;
    for _ in 0..count {
        if data.get(at..at + 4) != Some(b"PK\x01\x02") {
            return Err("damaged zip: bad central directory entry".into());
        }
        let mut size = u64::from(u32_at(data, at + 24).ok_or("truncated zip")?);
        let (name_len, extra_len, comment_len) =
            (u16_at(data, at + 28).ok_or("truncated zip")? as usize, u16_at(data, at + 30).ok_or("truncated zip")? as usize, u16_at(data, at + 32).ok_or("truncated zip")? as usize);
        let name = data.get(at + 46..at + 46 + name_len).ok_or("truncated zip")?;
        if size == 0xFFFF_FFFF {
            // The real size is the first value in the zip64 extra field (id 1).
            let mut x = at + 46 + name_len;
            let end = x + extra_len;
            while x + 4 <= end {
                let (id, len) = (u16_at(data, x).unwrap_or(0), u16_at(data, x + 2).unwrap_or(0) as usize);
                if id == 1 {
                    size = data.get(x + 4..x + 12).and_then(|b| b.try_into().ok()).map_or(size, u64::from_le_bytes);
                    break;
                }
                x += 4 + len;
            }
        }
        entries.push(PackageEntry { name: String::from_utf8_lossy(name).into_owned(), size });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal zip with stored (uncompressed) entries, so the
    /// test doesn't depend on any zip library.
    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut dir = Vec::new();
        for (name, body) in files {
            let offset = out.len() as u32;
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // version, flags, method, time, date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked here)
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(body);

            dir.extend_from_slice(b"PK\x01\x02");
            dir.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            dir.extend_from_slice(&0u32.to_le_bytes());
            dir.extend_from_slice(&(body.len() as u32).to_le_bytes());
            dir.extend_from_slice(&(body.len() as u32).to_le_bytes());
            dir.extend_from_slice(&(name.len() as u16).to_le_bytes());
            dir.extend_from_slice(&[0; 12]); // extra, comment, disk, attrs
            dir.extend_from_slice(&offset.to_le_bytes());
            dir.extend_from_slice(name.as_bytes());
        }
        let dir_at = out.len() as u32;
        out.extend_from_slice(&dir);
        out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
        out.extend_from_slice(&dir_at.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn lists_names_and_sizes() {
        let z = zip(&[("AppxManifest.xml", b"<Package/>"), ("Assets/logo.png", b"12345")]);
        let e = list_entries(&z).unwrap();
        assert_eq!(e, vec![PackageEntry { name: "AppxManifest.xml".into(), size: 10 }, PackageEntry { name: "Assets/logo.png".into(), size: 5 }]);
    }

    #[test]
    fn junk_is_an_error_never_a_panic() {
        assert!(list_entries(b"not a zip at all").is_err());
        let mut z = zip(&[("a", b"b")]);
        z.truncate(z.len() - 5);
        assert!(list_entries(&z).is_err());
    }
}
