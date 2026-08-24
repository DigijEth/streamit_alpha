//! Filesystem walk over a library's configured paths, via `walkdir`.

use std::io;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

/// Extensions treated as scannable video files. Deliberately permissive —
/// `transcode::probe()` (called next in the pipeline) is the real gate on
/// whether a file is actually playable media; this list just avoids
/// walking obviously irrelevant files (`.nfo`, `.jpg`, subtitle sidecars,
/// ...).
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "m4v", "ts", "m2ts", "webm", "flv", "mpg", "mpeg", "3gp",
];

/// Recursively walks `root`, returning every file whose extension is in
/// [`VIDEO_EXTENSIONS`] (case-insensitive), sorted for a deterministic scan
/// order. Symlink loops are not followed (`walkdir`'s default behavior).
/// A root that doesn't exist or can't be read yields an empty list rather
/// than an error — `walkdir` silently skips unreadable entries, and a
/// missing/misconfigured library path shouldn't abort the whole scan.
pub fn discover_video_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = WalkDir::new(root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .filter(|path| is_video_file(path))
        .collect();
    files.sort();
    files
}

/// Why a configured library path couldn't be walked at all — the
/// precondition [`discover_video_files`] itself silently swallows (see its
/// doc comment: a missing/unreadable root just yields an empty list) but
/// that a scan-level caller needs distinguished, so it can explain to a
/// user *why* a scan found zero items instead of reporting bare success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathAccessError {
    /// Nothing exists at this path at all.
    NotFound,
    /// The path exists but couldn't be listed — permission denied, or some
    /// other OS-level access error. `detail` is the raw `io::Error` message
    /// for diagnostics/logs; callers building a user-facing message should
    /// still lead with their own wording (see
    /// `pipeline::build_scan_error_message`), not just relay `detail` raw.
    AccessDenied { detail: String },
}

/// Classifies an `io::Error` from trying to read a library path into
/// [`PathAccessError`]'s two cases. Split out from [`check_path_accessible`]
/// as a pure function so it's testable against synthetic `io::Error`s
/// without needing to actually reproduce OS-level permission-denied
/// conditions (elevated/administrative test runners routinely bypass a
/// same-user deny ACL, which would make a real-filesystem-only test flaky).
fn classify_path_error(err: &io::Error) -> PathAccessError {
    match err.kind() {
        io::ErrorKind::NotFound => PathAccessError::NotFound,
        _ => PathAccessError::AccessDenied {
            detail: err.to_string(),
        },
    }
}

/// Checks whether `root` can actually be walked before
/// [`discover_video_files`] is asked to do so, distinguishing "doesn't
/// exist" from "exists but couldn't be read" from "fine, walk it." Checks
/// both `fs::metadata` (existence) and `fs::read_dir` (actually listable) —
/// a root can pass the former and still fail the latter, e.g. a directory
/// whose contents aren't listable even though `stat`-ing it succeeds.
pub fn check_path_accessible(root: &Path) -> std::result::Result<(), PathAccessError> {
    std::fs::metadata(root).map_err(|err| classify_path_error(&err))?;
    std::fs::read_dir(root).map_err(|err| classify_path_error(&err))?;
    Ok(())
}

fn is_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_video_files_recursively_and_skips_non_video_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("movie.mkv"), b"").unwrap();
        fs::write(dir.path().join("poster.jpg"), b"").unwrap();
        fs::write(dir.path().join("notes.nfo"), b"").unwrap();

        let sub = dir.path().join("Season 01");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("episode.MP4"), b"").unwrap();

        let found = discover_video_files(dir.path());
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|p| p.file_name().unwrap() == "movie.mkv"));
        assert!(found
            .iter()
            .any(|p| p.file_name().unwrap() == "episode.MP4"));
    }

    #[test]
    fn missing_root_returns_empty_rather_than_panicking() {
        let missing = Path::new("Z:/definitely/does/not/exist/streamit-test");
        assert!(discover_video_files(missing).is_empty());
    }

    #[test]
    fn check_path_accessible_is_ok_for_an_existing_readable_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(check_path_accessible(dir.path()), Ok(()));
    }

    #[test]
    fn check_path_accessible_reports_not_found_for_a_missing_path() {
        let missing = Path::new("Z:/definitely/does/not/exist/streamit-test");
        assert_eq!(check_path_accessible(missing), Err(PathAccessError::NotFound));
    }

    // A real OS-level permission-denied check_path_accessible() call would
    // require actually locking a directory down (fragile: an elevated/
    // administrative test runner routinely bypasses a same-user deny ACL,
    // making that flaky rather than reliably red/green). classify_path_error
    // is split out from check_path_accessible specifically so the
    // NotFound-vs-AccessDenied classification can be exercised against a
    // synthetic `io::Error` instead — a practical stand-in for triggering a
    // genuine permission-denied condition, per this crate's `PathAccessError`
    // doc comment.
    #[test]
    fn classify_path_error_maps_permission_denied_to_access_denied() {
        let err = io::Error::new(io::ErrorKind::PermissionDenied, "access is denied");
        assert_eq!(
            classify_path_error(&err),
            PathAccessError::AccessDenied {
                detail: err.to_string(),
            }
        );
    }

    #[test]
    fn classify_path_error_maps_other_io_errors_to_access_denied_too() {
        // Not every real-world access failure surfaces as
        // `ErrorKind::PermissionDenied` specifically (network share errors,
        // some Windows ACL failures, ...) — anything that isn't `NotFound`
        // should still land as `AccessDenied` rather than being dropped.
        let err = io::Error::new(io::ErrorKind::Other, "some other OS access failure");
        assert_eq!(
            classify_path_error(&err),
            PathAccessError::AccessDenied {
                detail: err.to_string(),
            }
        );
    }
}
