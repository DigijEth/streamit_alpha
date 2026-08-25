//! Filesystem walk over a library's configured paths, via `walkdir`.

use std::collections::HashSet;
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

/// Extensions treated as scannable ROM and disc-image files.
///
/// Covers every system in the ROM API's `RomSystem` enum plus the systems
/// `rom_identify::cartridge::system_from_extension` names through its
/// `Other(..)` variant, so a library holding any of them is not silently
/// half-empty. The entries fall into four groups:
///
/// - **Cartridge dumps**, one or more per system, matching
///   `rom_identify::cartridge::system_from_extension` entry for entry.
/// - **Raw disc images** — `iso`, `bin`, `img`, `gdi`, `cdi`, `nrg`, `mdf`
///   — which the identification crate reads directly.
/// - **Wrappers the identification crate recognises and declines**: `chd`,
///   `cso`, `zso`, `dax`, `rvz`, `wia`, `gcz`, `wbfs`, `ecm`. These are
///   included on purpose. The crate reports each one by name with an
///   explanation of what it would have to be converted to, and a user whose
///   collection is compressed is far better served by a list of files
///   saying "convert this to ISO first" than by an empty library.
/// - **Descriptors** — `cue`, `m3u`, `ccd`, `toc` — which name the data
///   files that hold the actual game. See [`discover_rom_files`] for how the
///   files they name are kept out of the listing. `pbp` sits with the raw
///   images rather than here: it holds the game itself, it does not point at
///   one.
///
/// Archives (`zip`, `7z`, `rar`) are included because cores for most
/// cartridge systems load a zipped ROM directly, so leaving them out would
/// hide a large share of a typical collection. The cost is that a non-game
/// archive sitting in a ROM folder appears as an unidentified entry — which
/// is visible and correctable, where a missing game is neither.
pub const ROM_EXTENSIONS: &[&str] = &[
    // Nintendo cartridge
    "nes", "unf", "unif", "fam", "fds", "sfc", "smc", "fig", "swc", "bs", "n64", "z64", "v64",
    "u64", "ndd", "gb", "gbc", "cgb", "gba", "agb", "srl", "vb", "vboy", "nds", "dsi", "3ds", "cia",
    // Sega cartridge
    "md", "gen", "smd", "32x", "sms", "gg", "sg",
    // Atari, NEC, SNK, Bandai and the rest of the cartridge systems the
    // identification crate names by extension.
    "a26", "a52", "a78", "lnx", "lyx", "j64", "jag", "pce", "sgx", "ws", "wsc", "ngp", "ngpc",
    "col", "int", "vec", "min",
    // Raw disc images
    "iso", "gcm", "bin", "img", "gdi", "cdi", "nrg", "mdf",
    // Descriptors naming the data files above
    "cue", "m3u", "ccd", "toc",
    // PSP/PS1 container holding a whole game in one file
    "pbp",
    // Wrappers the identification crate recognises and declines by name
    "chd", "cso", "zso", "dax", "rvz", "wia", "gcz", "wbfs", "ecm",
    // Archives most cores read directly
    "zip", "7z", "rar",
];

/// Recursively walks `root` for ROM files, with the same
/// missing-root-yields-empty and deterministic-order behavior as
/// [`discover_video_files`].
///
/// Data files named by a descriptor are dropped from the result. A PlayStation
/// disc dumped as `Game.cue` + `Game (Track 01).bin` + `Game (Track 02).bin`
/// is *one* game, and listing the tracks alongside the cue sheet would put
/// three entries in the library for it, two of which no emulator will boot.
/// Descriptors are read for the filenames they name — `FILE` lines in a cue
/// sheet, track lines in a GDI, plain paths in an M3U — and a `.ccd` claims
/// its same-stem `.img`/`.sub` companions. An M3U naming several cue sheets
/// (the multi-disc convention) therefore collapses the whole set to the
/// single M3U entry, which is exactly the file a core expects to be handed.
///
/// A descriptor that can't be read, or that names a file that doesn't exist,
/// costs nothing: the reference simply matches no discovered file.
pub fn discover_rom_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = WalkDir::new(root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .filter(|path| is_rom_file(path))
        .collect();
    files.sort();

    let claimed = files_claimed_by_descriptors(&files);
    files.retain(|path| !claimed.contains(&comparison_key(path)));
    files
}

/// Extensions that name other files rather than holding game data.
const DESCRIPTOR_EXTENSIONS: &[&str] = &["cue", "m3u", "gdi", "ccd", "toc"];

/// Descriptors are text files of a few hundred bytes. The cap is there so a
/// binary that happens to carry a descriptor extension can't be pulled into
/// memory whole.
const MAX_DESCRIPTOR_BYTES: u64 = 1 << 20;

/// Every discovered file that some descriptor names, keyed by
/// [`comparison_key`].
fn files_claimed_by_descriptors(files: &[PathBuf]) -> HashSet<String> {
    let mut claimed = HashSet::new();
    for descriptor in files.iter().filter(|path| is_descriptor(path)) {
        let Some(parent) = descriptor.parent() else {
            continue;
        };
        for referenced in references_in_descriptor(descriptor) {
            claimed.insert(comparison_key(&parent.join(referenced)));
        }
    }
    claimed
}

fn is_descriptor(path: &Path) -> bool {
    has_extension(path, DESCRIPTOR_EXTENSIONS)
}

/// The filenames one descriptor names.
///
/// Deliberately loose: any token that looks like a path with a known ROM
/// extension counts, wherever it appears in the line. The four descriptor
/// formats put the filename in four different places (quoted after `FILE` in
/// a cue sheet, fifth field of a GDI track line, alone on a line in an M3U),
/// and a parser precise about each one would be four parsers that all fail
/// the same way on the hand-edited files these formats collect in practice.
/// A false positive here only removes an entry that a descriptor mentions by
/// name, which is the intent anyway.
fn references_in_descriptor(descriptor: &Path) -> Vec<String> {
    let mut referenced = Vec::new();

    // A `.ccd` names nothing; its data lives in same-stem companions.
    if has_extension(descriptor, &["ccd"]) {
        if let Some(stem) = descriptor.file_stem().and_then(|s| s.to_str()) {
            for ext in ["img", "sub", "bin"] {
                referenced.push(format!("{stem}.{ext}"));
            }
        }
        return referenced;
    }

    let too_big = std::fs::metadata(descriptor)
        .map(|meta| meta.len() > MAX_DESCRIPTOR_BYTES)
        .unwrap_or(true);
    if too_big {
        return referenced;
    }
    let Ok(text) = std::fs::read_to_string(descriptor) else {
        // Not UTF-8, so not one of these formats in any usable sense.
        return referenced;
    };

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("REM ") {
            continue;
        }
        for token in split_tokens(line) {
            if has_extension(Path::new(&token), ROM_EXTENSIONS) {
                referenced.push(token);
            }
        }
    }
    referenced
}

/// Split a descriptor line into candidate filenames, keeping quoted runs
/// whole so a name with spaces survives.
fn split_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                if quoted {
                    tokens.push(std::mem::take(&mut current));
                }
                quoted = !quoted;
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    // A whole unquoted line is a candidate too: an M3U entry may contain
    // spaces without any quoting at all.
    let whole = line.trim().to_string();
    if !tokens.contains(&whole) {
        tokens.push(whole);
    }
    tokens
}

/// Case- and separator-insensitive key for comparing two paths.
///
/// Case because Windows filesystems are case-insensitive and cue sheets
/// written on one routinely disagree with the file's actual casing;
/// separators because a descriptor written on Windows names
/// `subdir\track.bin` and one written elsewhere names `subdir/track.bin` for
/// the same file.
fn comparison_key(path: &Path) -> String {
    path.to_string_lossy()
        .to_lowercase()
        .replace('\\', "/")
}

fn is_rom_file(path: &Path) -> bool {
    has_extension(path, ROM_EXTENSIONS)
}

fn has_extension(path: &Path, allowlist: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| allowlist.iter().any(|known| known.eq_ignore_ascii_case(ext)))
        .unwrap_or(false)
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
    has_extension(path, VIDEO_EXTENSIONS)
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

    // --- ROM discovery ------------------------------------------------

    /// Every extension `rom_identify::cartridge::system_from_extension`
    /// names has to be walked, or a library of that system comes up empty.
    /// The list is written out rather than derived because the
    /// identification crate's table is a `match`, not something enumerable —
    /// so each entry is asserted against that function too, and an extension
    /// the crate drops fails here rather than silently going unchecked.
    #[test]
    fn rom_extensions_cover_every_cartridge_extension_the_identifier_knows() {
        const CARTRIDGE_EXTENSIONS: &[&str] = &[
            "nes", "unf", "unif", "fam", "sfc", "smc", "fig", "swc", "bs", "n64", "z64", "v64",
            "u64", "ndd", "gb", "gbc", "cgb", "gba", "agb", "srl", "md", "gen", "smd", "bin",
            "sms", "a26", "gg", "32x", "sg", "fds", "lnx", "lyx", "a78", "a52", "j64", "jag",
            "pce", "sgx", "ws", "wsc", "ngp", "ngpc", "col", "int", "vb", "vboy", "nds", "dsi",
            "3ds", "cia", "vec", "min",
        ];

        for extension in CARTRIDGE_EXTENSIONS {
            let path = PathBuf::from(format!("Some Game.{extension}"));
            assert!(
                rom_identify::cartridge::system_from_extension(&path).is_some(),
                ".{extension} is no longer named by the identification crate"
            );
            assert!(
                ROM_EXTENSIONS.contains(extension),
                ".{extension} is missing from ROM_EXTENSIONS"
            );
        }
    }

    /// One file per system in the contract's `RomSystem` enum, walked end to
    /// end. A system that produced nothing here would be a system whose
    /// library silently stayed empty.
    #[test]
    fn one_file_per_system_in_the_contract_is_discovered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let per_system = [
            ("Nes", "Super Mario Bros.nes"),
            ("Snes", "Chrono Trigger.sfc"),
            ("N64", "Ocarina of Time.z64"),
            ("GameBoy", "Tetris.gb"),
            ("GameBoyColor", "Oracle of Ages.gbc"),
            ("GameBoyAdvance", "Metroid Fusion.gba"),
            ("GameCube", "Melee.gcm"),
            ("Wii", "Twilight Princess.wbfs"),
            ("Ps1", "Crash Bandicoot.img"),
            ("Ps2", "Shadow of the Colossus.iso"),
            ("Psp", "Daxter.cso"),
            ("Genesis", "Sonic 2.md"),
            ("MasterSystem", "Wonder Boy.sms"),
            ("Saturn", "Panzer Dragoon.chd"),
            ("Dreamcast", "Jet Set Radio.gdi"),
            ("Atari2600", "Adventure.a26"),
            ("Other", "Sonic Chaos.gg"),
        ];
        for (_, file_name) in per_system {
            fs::write(dir.path().join(file_name), b"").unwrap();
        }

        let found = discover_rom_files(dir.path());
        for (system, file_name) in per_system {
            assert!(
                found.iter().any(|p| p.file_name().unwrap() == file_name),
                "{system}: {file_name} was not discovered"
            );
        }
    }

    #[test]
    fn rom_discovery_skips_files_that_are_not_roms() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("Chrono Trigger.sfc"), b"").unwrap();
        fs::write(dir.path().join("boxart.jpg"), b"").unwrap();
        fs::write(dir.path().join("readme.txt"), b"").unwrap();
        fs::write(dir.path().join("movie.mkv"), b"").unwrap();

        let found = discover_rom_files(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file_name().unwrap(), "Chrono Trigger.sfc");
    }

    /// A cue sheet and its tracks are one game. Listing the tracks as well
    /// would put three entries in the library, two of which will not boot.
    #[test]
    fn a_cue_sheet_hides_the_tracks_it_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("Wipeout.cue"),
            concat!(
                "FILE \"Wipeout (Track 01).bin\" BINARY\n",
                "  TRACK 01 MODE2/2352\n",
                "FILE \"Wipeout (Track 02).bin\" BINARY\n",
                "  TRACK 02 AUDIO\n",
            ),
        )
        .unwrap();
        fs::write(dir.path().join("Wipeout (Track 01).bin"), b"").unwrap();
        fs::write(dir.path().join("Wipeout (Track 02).bin"), b"").unwrap();

        let found = discover_rom_files(dir.path());
        assert_eq!(found.len(), 1, "found: {found:?}");
        assert_eq!(found[0].file_name().unwrap(), "Wipeout.cue");
    }

    /// The multi-disc convention: an M3U over cue sheets over tracks. The
    /// whole set has to collapse to the single file a core is handed.
    #[test]
    fn an_m3u_collapses_a_multi_disc_release_to_one_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("Final Fantasy VII.m3u"),
            "Final Fantasy VII (Disc 1).cue\nFinal Fantasy VII (Disc 2).cue\n",
        )
        .unwrap();
        for disc in 1..=2 {
            fs::write(
                dir.path()
                    .join(format!("Final Fantasy VII (Disc {disc}).cue")),
                format!("FILE \"Final Fantasy VII (Disc {disc}).bin\" BINARY\n"),
            )
            .unwrap();
            fs::write(
                dir.path()
                    .join(format!("Final Fantasy VII (Disc {disc}).bin")),
                b"",
            )
            .unwrap();
        }

        let found = discover_rom_files(dir.path());
        assert_eq!(found.len(), 1, "found: {found:?}");
        assert_eq!(found[0].file_name().unwrap(), "Final Fantasy VII.m3u");
    }

    /// A cue sheet written on another machine names its track with a
    /// different casing; the file it names still has to be recognised as the
    /// one on disk.
    #[test]
    fn descriptor_matching_ignores_case() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("Ridge Racer.cue"),
            "FILE \"RIDGE RACER.BIN\" BINARY\n",
        )
        .unwrap();
        fs::write(dir.path().join("Ridge Racer.bin"), b"").unwrap();

        let found = discover_rom_files(dir.path());
        assert_eq!(found.len(), 1, "found: {found:?}");
        assert_eq!(found[0].file_name().unwrap(), "Ridge Racer.cue");
    }

    /// A `.bin` with no cue sheet beside it is a game in its own right — a
    /// Mega Drive dump, or a single-track disc — and must not be dropped.
    #[test]
    fn a_bare_data_file_with_no_descriptor_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("Sonic 2.bin"), b"").unwrap();

        let found = discover_rom_files(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file_name().unwrap(), "Sonic 2.bin");
    }

    #[test]
    fn rom_discovery_recurses_and_is_case_insensitive_about_extensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("Nintendo 64");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("Mario 64.Z64"), b"").unwrap();

        let found = discover_rom_files(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file_name().unwrap(), "Mario 64.Z64");
    }

    #[test]
    fn a_missing_rom_root_returns_empty_rather_than_panicking() {
        let missing = Path::new("Z:/definitely/does/not/exist/streamit-roms");
        assert!(discover_rom_files(missing).is_empty());
    }

    #[test]
    fn classify_path_error_maps_other_io_errors_to_access_denied_too() {
        // Not every real-world access failure surfaces as
        // `ErrorKind::PermissionDenied` specifically (network share errors,
        // some Windows ACL failures, ...) — anything that isn't `NotFound`
        // should still land as `AccessDenied` rather than being dropped.
        let err = io::Error::other("some other OS access failure");
        assert_eq!(
            classify_path_error(&err),
            PathAccessError::AccessDenied {
                detail: err.to_string(),
            }
        );
    }
}
