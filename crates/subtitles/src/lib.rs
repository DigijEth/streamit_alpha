//! `SubtitleProvider` trait + registry + provider implementations, per
//! PHASE1_DESIGN.md's "Metadata plugin contract" section and cargo
//! workspace layout entry for `subtitles`.

pub mod error;
pub mod opensubtitles;
pub mod provider;
pub mod registry;
pub mod storage_bridge;

pub use error::{Result, SubtitlesError};
pub use opensubtitles::OpenSubtitlesProvider;
pub use provider::SubtitleProvider;
pub use registry::SubtitleProviderRegistry;
pub use storage_bridge::downloaded_subtitle_active_model;

// Re-exported for convenience so downstream crates don't need a direct
// `api-types` dependency just to call into this crate's trait.
pub use api_types::{SubtitleCandidate, SubtitleFile, SubtitleQuery};
