//! Scores a title has from the rating sites.
//!
//! Lives in `api-types` rather than in `metadata` because the same shape
//! travels the whole way: a provider produces it, storage keeps it, the API
//! returns it and the UI renders it. One type end to end means the badge on
//! screen cannot drift from what the provider actually said.

use serde::{Deserialize, Serialize};

/// Who gave a score. Kept as an enum rather than a free string so a UI can
/// pick the right badge without string-matching, and so two providers naming
/// the same critic differently ("Rotten Tomatoes" vs "rottentomatoes") land in
/// one bucket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatingSource {
    /// The Tomatometer — critics. Reaches this crate through OMDb; TMDB's API
    /// does not carry it.
    RottenTomatoes,
    Imdb,
    Metacritic,
    /// TMDB's own user score.
    Tmdb,
    Other(String),
}

impl RatingSource {
    /// The label a UI shows next to the number.
    pub fn label(&self) -> &str {
        match self {
            RatingSource::RottenTomatoes => "Rotten Tomatoes",
            RatingSource::Imdb => "IMDb",
            RatingSource::Metacritic => "Metacritic",
            RatingSource::Tmdb => "TMDB",
            RatingSource::Other(name) => name,
        }
    }

    /// Maps the names the providers actually use onto the enum.
    pub fn parse(raw: &str) -> RatingSource {
        match raw.trim().to_ascii_lowercase().replace(' ', "").as_str() {
            "rottentomatoes" | "tomatometer" => RatingSource::RottenTomatoes,
            "imdb" | "internetmoviedatabase" => RatingSource::Imdb,
            "metacritic" => RatingSource::Metacritic,
            "tmdb" | "themoviedb" => RatingSource::Tmdb,
            _ => RatingSource::Other(raw.trim().to_string()),
        }
    }
}

/// One score for a title.
///
/// Every provider states its score on its own scale — a percentage, out of
/// ten, out of a hundred — so `percent` carries a single normalised 0-100
/// value a UI can compare and sort on, while `display` preserves the form the
/// source actually publishes ("7.4", "65%") because that is what viewers
/// recognise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rating {
    pub source: RatingSource,
    /// Normalised to 0-100.
    pub percent: f32,
    /// As the source writes it.
    pub display: String,
    pub votes: Option<i64>,
}

impl Rating {
    /// Parses one of OMDb's `Ratings` entries: `"65%"`, `"7.4/10"`,
    /// `"67/100"`. Returns `None` for anything it cannot read rather than
    /// guessing, since a wrong score is worse than a missing one.
    pub fn parse(source: &str, value: &str) -> Option<Rating> {
        let value = value.trim();
        let percent = if let Some(pct) = value.strip_suffix('%') {
            pct.trim().parse::<f32>().ok()?
        } else if let Some((num, den)) = value.split_once('/') {
            let num: f32 = num.trim().parse().ok()?;
            let den: f32 = den.trim().parse().ok()?;
            if den <= 0.0 {
                return None;
            }
            num / den * 100.0
        } else {
            return None;
        };

        (0.0..=100.0).contains(&percent).then(|| Rating {
            source: RatingSource::parse(source),
            percent,
            display: value.to_string(),
            votes: None,
        })
    }
}
