//! Real `MetadataProvider` implementations.
//!
//! Film/TV sources (TMDB, OMDb, TVmaze, TUIMDB, TVDB) and game sources
//! (IGDB for text and rich art, libretro thumbnails for keyless box art)
//! sit side by side here; which ones answer a given query is decided by
//! each provider's `supports()`, not by anything in this module.

pub mod igdb;
pub mod libretro;
pub mod omdb;
pub mod tmdb;
pub mod tuimdb;
pub mod tvdb;
pub mod tvmaze;

pub use igdb::IgdbProvider;
pub use libretro::LibretroThumbnailsProvider;
pub use omdb::OmdbProvider;
pub use tmdb::TmdbProvider;
pub use tuimdb::TuimdbProvider;
pub use tvdb::TvdbProvider;
pub use tvmaze::TvmazeProvider;
