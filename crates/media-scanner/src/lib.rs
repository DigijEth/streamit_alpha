//! Filesystem walk, filename parsing, and the scan/auto-match pipeline —
//! the `media-scanner` crate per PHASE1_DESIGN.md's workspace layout.
//! Orchestrates `storage` (media_items/media_files/scan_jobs persistence),
//! `transcode` (`probe()` for technical fields), and `metadata` (provider
//! search + centralized confidence scoring) without owning any of that
//! logic itself — this crate is the glue, not a fourth home for any of it.
//!
//! A game library runs the same pipeline over `rom-identify` instead of
//! `transcode` + `metadata`: [`walker::ROM_EXTENSIONS`] for the walk,
//! [`rom::identify_rom`] for the identity, and a `rom_files` row to store it.
//!
//! See [`pipeline::scan_library`] for the entry point, [`filename`] for the
//! Scene/Radarr/Sonarr-style filename conventions this covers (locked
//! decision #9), and `docs/PHASE1_DESIGN.md`'s "Correction workflow (end to
//! end)" steps 1-2 for the behavior this crate implements.

pub mod error;
pub mod filename;
pub mod mapping;
pub mod pipeline;
pub mod rom;
pub mod walker;

pub use error::{Result, ScannerError};
pub use filename::{parse_filename, ParsedFilename};
pub use pipeline::{scan_library, ScanSummary, ScannerStorage};
pub use rom::{identify_rom, RomIdentification};
pub use walker::{
    check_path_accessible, discover_rom_files, discover_video_files, PathAccessError,
    ROM_EXTENSIONS, VIDEO_EXTENSIONS,
};
