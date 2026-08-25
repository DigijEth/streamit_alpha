//! ROM identification for the scan pipeline: one file in, one
//! [`RomIdentification`] out.
//!
//! All of the real work is `rom-identify`'s. What lives here is the ordering
//! between its two entry points, the fallbacks between them, and the rule
//! that none of it may fail a scan. An unidentified ROM is a normal outcome,
//! not an error: it is stored with a cleaned filename as its title and
//! `identified = false`, and it still lists, still streams, and still plays.
//!
//! Everything in this module is synchronous and reads from disk — hashing
//! reads the file in full. Call it from a blocking context; the pipeline
//! does so through `tokio::task::spawn_blocking`.

use std::path::Path;

use rom_identify::cartridge::{self, CartridgeInfo, FilenameInfo};
use rom_identify::disc::{self, ContainerFormat, DiscIdentity, DiscInfo, UnidentifiedReason};
use rom_identify::hash;
use rom_identify::{Region, RomSystem};

/// Everything a scan records about one ROM file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomIdentification {
    pub system: RomSystem,
    /// The title to display: the real game name where the file said what it
    /// is, else a cleaned filename.
    pub title: String,
    pub game_id: Option<String>,
    pub region: Option<Region>,
    /// `true` only when the file's own bytes named the game.
    pub identified: bool,
    /// The title the medium carries internally, kept even when the filename
    /// supplied the display title.
    pub internal_title: Option<String>,
    /// SHA-256 of the file exactly as stored, lowercase hex.
    pub content_hash: String,
    /// Why identification produced nothing, in wording fit to show a user.
    /// `None` on a clean identification.
    pub note: Option<String>,
}

/// Identify one ROM file.
///
/// The only failure is a genuine read failure on the file, which is the same
/// failure any other scanned file can have and is reported the same way. A
/// file that reads fine but cannot be named is a success with
/// `identified = false`.
///
/// # Order
///
/// Hashing runs first and unconditionally: `content_hash` is required for
/// every row, identified or not, and it is the one thing that must exist
/// before the file can be served and cached.
///
/// Identification then tries the disc reader before the cartridge reader.
/// Both are driven by the file's bytes rather than its name, and the disc
/// reader is the one that can say "definitely not a disc image" cheaply — it
/// probes six sector geometries for an ISO 9660 signature and gives up. The
/// reverse order would have the cartridge reader hand back a header parsed
/// out of the middle of a disc image's boot sector. `.bin` is the case that
/// settles it: the extension is both a Mega Drive cartridge dump and a
/// PlayStation data track, and only reading the bytes tells them apart.
pub fn identify_rom(path: &Path) -> rom_identify::Result<RomIdentification> {
    let hashed = hash::hash_file(path)?;
    let content_hash = hashed.content_hash();
    let filename = cartridge::clean_filename(path);

    let disc_outcome = match disc::identify_disc(path) {
        Ok(outcome) => outcome,
        Err(error) => {
            // Hashing already read the whole file, so a read failure here is
            // unlikely and is not worth failing a scan over. Treat it as
            // "the disc reader had nothing to say" and let the cartridge
            // reader and the filename carry it.
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "disc identification could not read the file; falling back to the cartridge reader"
            );
            DiscIdentity::Unidentified(UnidentifiedReason::NotADiscImage)
        }
    };

    let mut identification = match disc_outcome {
        DiscIdentity::Identified(info) => from_disc(info, &filename),
        DiscIdentity::Unsupported(container) => from_container(path, container, &filename),
        DiscIdentity::Unidentified(reason) => from_cartridge(path, reason, &filename),
    };

    identification.content_hash = content_hash;

    // A format hashing could not reduce to canonical bytes — an archive, a
    // compressed container — explains itself through the hashing notes, and
    // that explanation is better than nothing when identification had none.
    if identification.note.is_none() && hashed.form.opaque.is_some() {
        identification.note = hashed.notes.first().cloned();
    }

    identification.title = with_disc_suffix(identification.title, &filename);
    // The wire enum lists the same console twice (`N64` and `Nintendo64`);
    // folding them keeps one bucket per system in a library listing.
    identification.system = cartridge::canonical_system(identification.system);

    Ok(identification)
}

fn from_disc(info: DiscInfo, filename: &FilenameInfo) -> RomIdentification {
    RomIdentification {
        system: info.system,
        title: display_title(filename, info.internal_title.as_deref()),
        game_id: Some(info.game_id),
        region: info.region,
        identified: true,
        internal_title: info.internal_title,
        content_hash: String::new(),
        note: None,
    }
}

/// A wrapper the identification crate recognises but does not open.
///
/// The file is still a ROM and still lists; what it cannot do is say which
/// game it holds, because the bytes that would say so are compressed or
/// packed. The container's own explanation of what it is and what it would
/// have to become is stored as the note, so the user gets told which files
/// need converting rather than being left with an unexplained gap.
fn from_container(
    path: &Path,
    container: ContainerFormat,
    filename: &FilenameInfo,
) -> RomIdentification {
    RomIdentification {
        system: system_from_extension(path),
        title: display_title(filename, None),
        game_id: None,
        region: filename.region,
        identified: false,
        internal_title: None,
        content_hash: String::new(),
        note: Some(format!(
            "{}; convert it to {} to have it identified",
            container.explanation(),
            container.conversion_hint()
        )),
    }
}

/// Not a disc image, or a disc image with nothing to read: try the cartridge
/// reader, and fall back to the filename if even opening the file fails.
fn from_cartridge(
    path: &Path,
    reason: UnidentifiedReason,
    filename: &FilenameInfo,
) -> RomIdentification {
    let info: CartridgeInfo = match cartridge::identify(path) {
        Ok(info) => info,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "cartridge identification could not read the file; using the filename alone"
            );
            return RomIdentification {
                system: system_from_extension(path),
                title: display_title(filename, None),
                game_id: None,
                region: filename.region,
                identified: false,
                internal_title: None,
                content_hash: String::new(),
                note: Some(format!("this file could not be read: {error}")),
            };
        }
    };

    let identified = info.identified();
    RomIdentification {
        note: unidentified_note(identified, &reason),
        internal_title: info.header_title().map(str::to_owned),
        system: info.system,
        title: info.title,
        game_id: info.game_id,
        region: info.region,
        identified,
        content_hash: String::new(),
    }
}

/// The note for a file neither reader could name.
///
/// `NotADiscImage` is the ordinary answer for every cartridge dump ever
/// scanned and says nothing a user needs to read, so it produces no note.
/// The other reasons describe a disc image that really was one and still
/// could not be named, which is worth surfacing.
fn unidentified_note(identified: bool, reason: &UnidentifiedReason) -> Option<String> {
    if identified || matches!(reason, UnidentifiedReason::NotADiscImage) {
        return None;
    }
    Some(reason.explanation())
}

/// Which title to show, for the paths where the choice is ours to make.
///
/// The same rule `rom_identify::cartridge::identify_source` applies, and for
/// the same reason: header title fields are fixed-width and truncate, while a
/// filename from any of the community sets is the full title with its
/// punctuation intact. The internal title is never discarded — it is stored
/// alongside — it just does not win the display slot unless the filename
/// produced nothing usable.
fn display_title(filename: &FilenameInfo, internal: Option<&str>) -> String {
    let cleaned = filename.title.trim();
    if cleaned.chars().count() >= 3 {
        return cleaned.to_string();
    }
    if let Some(internal) = internal.map(str::trim).filter(|t| !t.is_empty()) {
        return internal.to_string();
    }
    if !cleaned.is_empty() {
        return cleaned.to_string();
    }
    "Unknown game".to_string()
}

/// Put the disc number back on the title when the filename carried one.
///
/// The tag-stripping that produces a clean title removes `(Disc 2)` along
/// with everything else in parentheses, which would leave every disc of a
/// multi-disc release sharing one title. Since a `media_items` row is
/// resolved by title, that would also collapse the whole release onto a
/// single item. The suffix is added back only when the title does not
/// already say it, so a release whose real name contains the word survives
/// unchanged.
fn with_disc_suffix(title: String, filename: &FilenameInfo) -> String {
    let Some(disc) = filename.disc else {
        return title;
    };
    if title.to_lowercase().contains("disc") {
        return title;
    }
    format!("{title} (Disc {disc})")
}

/// System from the extension, for the files whose bytes could not be read.
///
/// Extends `rom_identify::cartridge::system_from_extension` — which covers
/// the cartridge systems — with the optical extensions that name exactly one
/// system. `.iso`, `.bin`, `.chd`, `.rvz`, `.wia` and `.gcz` are deliberately
/// absent: every one of them is used by more than one console, and a guess
/// there would file a game under the wrong system with nothing to correct it
/// by. Those land as `Other("Unknown")`, which is what the note alongside
/// them is for.
fn system_from_extension(path: &Path) -> RomSystem {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);

    match extension.as_deref() {
        Some("cso" | "zso" | "dax") => RomSystem::Psp,
        Some("wbfs") => RomSystem::Wii,
        Some("gcm") => RomSystem::GameCube,
        Some("gdi" | "cdi") => RomSystem::Dreamcast,
        // Dolphin's compressed disc formats. Content identification declines
        // these — the disc bytes are compressed, so the header cannot be read
        // without decompressing — but the extension alone still names the
        // console family, and a library that lists 400 GameCube dumps as
        // "Unknown" is worse than one that names them from the only evidence
        // available. `wbfs` above is the Wii-specific container; these three
        // are used for both, and GameCube is the overwhelmingly common case
        // (Wii dumps circulate as `.wbfs` or `.nkit.iso`). Whenever the bytes
        // *can* be read, identification overrides this guess.
        Some("rvz" | "wia" | "gcz") => RomSystem::GameCube,
        _ => cartridge::system_from_extension(path)
            .unwrap_or_else(|| RomSystem::Other("Unknown".to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("write fixture");
        path
    }

    /// A file whose bytes say nothing at all still has to come back with a
    /// usable title, a content hash and `identified = false` — that is the
    /// fallback the whole scan path depends on.
    #[test]
    fn an_unreadable_dump_falls_back_to_the_cleaned_filename() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write(
            &dir,
            "Legend of Zelda, The - A Link to the Past (USA) [!].sfc",
            &[0u8; 4096],
        );

        let identification = identify_rom(&path).expect("identify");
        assert!(!identification.identified);
        // The identification crate's filename cleaner also un-inverts the
        // "Title, The" convention the community sets write.
        assert_eq!(
            identification.title,
            "The Legend of Zelda - A Link to the Past"
        );
        assert_eq!(identification.system, RomSystem::Snes);
        assert_eq!(identification.region, Some(Region::Usa));
        assert_eq!(identification.content_hash.len(), 64);
        assert!(identification.game_id.is_none());
    }

    /// Zero bytes is the degenerate case every scan eventually meets.
    #[test]
    fn an_empty_file_is_an_ordinary_unidentified_result() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write(&dir, "Some Game (Europe).gba", &[]);

        let identification = identify_rom(&path).expect("identify");
        assert!(!identification.identified);
        assert_eq!(identification.title, "Some Game");
        assert_eq!(identification.system, RomSystem::GameBoyAdvance);
    }

    /// A recognised wrapper has to name itself and say what to do about it,
    /// rather than disappearing from the library unexplained.
    #[test]
    fn a_recognised_container_is_stored_with_an_explanation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut bytes = b"MComprHD".to_vec();
        bytes.resize(4096, 0);
        let path = write(&dir, "Final Fantasy VII (USA) (Disc 1).chd", &bytes);

        let identification = identify_rom(&path).expect("identify");
        assert!(!identification.identified);
        let note = identification.note.expect("a container explains itself");
        assert!(note.contains("CHD"), "note was: {note}");
        assert!(note.contains("bin/cue"), "note was: {note}");
    }

    /// The disc tag is stripped by tag cleaning and has to come back, or
    /// every disc of a release collapses onto one title and one item.
    #[test]
    fn a_multi_disc_release_keeps_its_disc_number_in_the_title() {
        let dir = tempfile::tempdir().expect("tempdir");
        let disc1 = write(&dir, "Final Fantasy VII (USA) (Disc 1).bin", &[0u8; 4096]);
        let disc2 = write(&dir, "Final Fantasy VII (USA) (Disc 2).bin", &[0u8; 4096]);

        assert_eq!(
            identify_rom(&disc1).expect("identify").title,
            "Final Fantasy VII (Disc 1)"
        );
        assert_eq!(
            identify_rom(&disc2).expect("identify").title,
            "Final Fantasy VII (Disc 2)"
        );
    }

    #[test]
    fn a_title_that_already_names_its_disc_is_not_given_a_second_suffix() {
        let filename = FilenameInfo {
            title: "Parasite Eve - Disc 2".to_string(),
            disc: Some(2),
            ..Default::default()
        };
        assert_eq!(
            with_disc_suffix("Parasite Eve - Disc 2".to_string(), &filename),
            "Parasite Eve - Disc 2"
        );
    }

    #[test]
    fn optical_extensions_that_name_one_system_resolve_to_it() {
        assert_eq!(
            system_from_extension(Path::new("game.cso")),
            RomSystem::Psp
        );
        assert_eq!(
            system_from_extension(Path::new("game.wbfs")),
            RomSystem::Wii
        );
        assert_eq!(
            system_from_extension(Path::new("game.gdi")),
            RomSystem::Dreamcast
        );
    }

    /// `.iso` spans GameCube, Wii, PS2 and PSP with nothing in the extension
    /// to separate them, so it stays unguessed and waits for content
    /// identification.
    #[test]
    fn a_container_extension_shared_across_vendors_is_not_guessed_at() {
        assert_eq!(
            system_from_extension(Path::new("game.iso")),
            RomSystem::Other("Unknown".to_string())
        );
    }

    /// Dolphin's compressed formats are a deliberate exception to the rule
    /// above. They are used by GameCube and Wii only — never another vendor —
    /// and their contents are compressed, so identification always declines
    /// them. Leaving a shelf of 400 GameCube dumps labelled "Unknown" when the
    /// extension already narrows them to two consoles is the worse outcome, so
    /// the common case is named. A Wii dump in one of these formats is
    /// mislabelled until its bytes can be read; Wii images overwhelmingly
    /// circulate as `.wbfs` (handled above) or `.nkit.iso`.
    #[test]
    fn dolphin_compressed_formats_are_named_from_the_extension() {
        for ext in ["rvz", "wia", "gcz"] {
            assert_eq!(
                system_from_extension(Path::new(&format!("game.{ext}"))),
                RomSystem::GameCube,
                ".{ext} should be named rather than left Unknown"
            );
        }
    }

    #[test]
    fn a_file_with_no_title_left_after_cleaning_still_gets_one() {
        let filename = FilenameInfo::default();
        assert_eq!(display_title(&filename, None), "Unknown game");
        assert_eq!(display_title(&filename, Some("ZELDA")), "ZELDA");
    }
}
