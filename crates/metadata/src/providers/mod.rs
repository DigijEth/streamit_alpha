//! Real `MetadataProvider` implementations.

pub mod omdb;
pub mod tmdb;
pub mod tuimdb;
pub mod tvdb;
pub mod tvmaze;

pub use omdb::OmdbProvider;
pub use tmdb::TmdbProvider;
pub use tuimdb::TuimdbProvider;
pub use tvdb::TvdbProvider;
pub use tvmaze::TvmazeProvider;
