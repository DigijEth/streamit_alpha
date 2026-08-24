use api_types::{SubtitleCandidate, SubtitleFile, SubtitleQuery};

use crate::error::Result;

/// Pluggable subtitle-source contract, exactly as specified in
/// `PHASE1_DESIGN.md`'s "Metadata plugin contract" section. `key()` is the
/// stable provider identifier persisted to `subtitles.provider_key` and
/// used to look the provider back up in a [`crate::SubtitleProviderRegistry`].
///
/// Note `download()` intentionally does not take a destination directory —
/// per the locked trait shape, where downloaded files land is a concern of
/// the concrete provider's own construction (see
/// [`crate::opensubtitles::OpenSubtitlesProvider::new`]), not the trait
/// signature.
#[async_trait::async_trait]
pub trait SubtitleProvider: Send + Sync {
    fn key(&self) -> &'static str;
    async fn search(&self, query: SubtitleQuery) -> Result<Vec<SubtitleCandidate>>;
    async fn download(&self, candidate: &SubtitleCandidate) -> Result<SubtitleFile>;
}
