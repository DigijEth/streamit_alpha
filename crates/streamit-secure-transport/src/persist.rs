//! Crash-safe file writing, shared by the server identity and the client pin
//! store.
//!
//! Both files have the same failure mode if written naively: a process killed
//! (or a machine powered off) partway through the write leaves a truncated
//! file that the *next* start reads as authoritative. For the identity that
//! means an unusable key pair; for the pin store it means silently forgetting
//! which servers were trusted. Write-to-temp-then-rename makes the swap
//! atomic, so a reader ever only sees the old complete file or the new
//! complete file.

use std::path::Path;

use crate::error::TransportError;

/// Writes `contents` to `path` via a sibling temp file and a rename.
///
/// The temp file lives in the same directory as the target on purpose:
/// `rename` is only atomic within a filesystem, and a temp file in the
/// system temp directory can easily be on a different volume (very common on
/// Windows, where the data directory may sit on a second drive).
///
/// `secret` marks files that must not be world-readable. On Unix that is
/// enforced with mode 0600. On Windows it is a no-op: the equivalent would be
/// rewriting the file's ACL, and this crate deliberately does not touch
/// system security settings — the file inherits the data directory's ACL,
/// which is the same protection the server's database and JWT secret already
/// rely on.
pub(crate) fn write_atomically(
    path: &Path,
    contents: &[u8],
    secret: bool,
) -> Result<(), TransportError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| TransportError::io("creating directory", parent, e))?;
    }

    let mut temp_path = path.as_os_str().to_os_string();
    temp_path.push(".tmp");
    let temp_path = std::path::PathBuf::from(temp_path);

    std::fs::write(&temp_path, contents)
        .map_err(|e| TransportError::io("writing", &temp_path, e))?;

    if secret {
        restrict_permissions(&temp_path)?;
    }

    // Windows `rename` fails if the destination exists, unlike POSIX. Remove
    // first; the window this opens is the reason callers that must never lose
    // the old file (the identity) refuse to overwrite at all.
    if path.exists() {
        std::fs::remove_file(path).map_err(|e| TransportError::io("replacing", path, e))?;
    }
    std::fs::rename(&temp_path, path)
        .map_err(|e| TransportError::io("renaming into place", path, e))?;

    Ok(())
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<(), TransportError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| TransportError::io("restricting permissions on", path, e))
}

/// No-op on Windows — and deliberately so, but it *is* a real gap worth
/// naming rather than leaving as a silent empty function.
///
/// There is no one-line ACL equivalent of `chmod 600` in `std`: restricting
/// the key would mean building a DACL through `windows-sys`
/// (`SetNamedSecurityInfoW` with an explicit ACE for the current user and
/// inheritance disabled), which is a meaningful dependency and a lot of
/// unsafe for the benefit obtained. The key file therefore inherits the
/// ACL of its parent directory.
///
/// That is acceptable *because of where it lives*, not because permissions
/// don't matter: the identity directory sits under the server's own
/// `data_dir`, which on Windows is a per-user or service-owned location
/// already inaccessible to other unprivileged users. It is NOT acceptable
/// if that data directory is ever relocated somewhere world-readable
/// (a shared drive, `C:\` root, a synced folder) — do the DACL work before
/// that becomes possible.
#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<(), TransportError> {
    Ok(())
}

/// Reads a file, mapping "not found" to `None` rather than an error — the
/// shape both callers want on a first run.
pub(crate) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, TransportError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(TransportError::io("reading", path, e)),
    }
}
