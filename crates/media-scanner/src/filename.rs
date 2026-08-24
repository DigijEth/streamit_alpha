//! Filename parsing for standard Scene/Radarr/Sonarr-style conventions —
//! PHASE1_DESIGN.md's locked decision #9 ("Filename parsing scope"):
//! `Title (Year)` for movies, `Title.SxxEyy.*` for TV. Anime
//! absolute-numbering and other exotic conventions are explicitly deferred;
//! an ambiguous name falls back to treating the whole (cleaned-up) stem as
//! the title "rather than failing closed", per the same decision, so the
//! item is still created and browsable/searchable even when parsing can't
//! extract structure from it.

use std::sync::LazyLock;

use api_types::StereoFormat;
use regex::Regex;

/// What [`parse_filename`] extracted from a file's stem (filename without
/// its extension).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedFilename {
    /// `Title (Year)` or the Scene-style dot-separated equivalent
    /// (`Title.Year.1080p...`). `year` is `None` when a title matched but
    /// no 4-digit year token was found near it.
    Movie { title: String, year: Option<i32> },
    /// `Title.SxxEyy.*`.
    Episode {
        title: String,
        season: i32,
        episode: i32,
    },
    /// Matched neither convention — the whole stem, cleaned up, is used as
    /// the title so the file still gets scanned rather than skipped.
    Unknown { title: String },
}

impl ParsedFilename {
    /// The best-effort title regardless of which variant this is —
    /// convenient for callers that just want *a* title to search with.
    pub fn title(&self) -> &str {
        match self {
            ParsedFilename::Movie { title, .. } => title,
            ParsedFilename::Episode { title, .. } => title,
            ParsedFilename::Unknown { title } => title,
        }
    }
}

// `Title.SxxEyy` — season/episode markers, 1-2 digit season, 1-3 digit
// episode. Whatever precedes the marker (after separator cleanup) is the
// show title. Lazy title quantifier so the match lands on the *first*
// SxxEyy-shaped run in the filename, not a later false positive further
// into the release-group tag.
static TV_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?P<title>.+?)[\s._-]+s(?P<season>\d{1,2})e(?P<episode>\d{1,3})")
        .expect("static TV_PATTERN regex is valid")
});

// `Title (Year)` or `Title.Year.` — a 19xx/20xx year, optionally
// parenthesized, bounded by a separator (or end of string) on the far side
// so it doesn't grab a stray 4-digit run out of a resolution/tag (e.g. a
// bitrate or a `2160p` token starting with `21`... doesn't collide since
// only 19xx/20xx are treated as years here).
static MOVIE_YEAR_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?P<title>.+?)[\s._-]*\(?(?P<year>19\d{2}|20\d{2})\)?(?:[\s._-]|$)")
        .expect("static MOVIE_YEAR_PATTERN regex is valid")
});

/// Parses a file's stem (no extension) per the conventions locked in
/// PHASE1_DESIGN.md decision #9. Never fails — an unrecognized shape
/// returns [`ParsedFilename::Unknown`] with the cleaned-up stem as the
/// title.
pub fn parse_filename(stem: &str) -> ParsedFilename {
    if let Some(captures) = TV_PATTERN.captures(stem) {
        let title = clean_title(&captures["title"]);
        if !title.is_empty() {
            let season: i32 = captures["season"].parse().unwrap_or(1);
            let episode: i32 = captures["episode"].parse().unwrap_or(1);
            return ParsedFilename::Episode {
                title,
                season,
                episode,
            };
        }
    }

    if let Some(captures) = MOVIE_YEAR_PATTERN.captures(stem) {
        let title = clean_title(&captures["title"]);
        if !title.is_empty() {
            let year = captures["year"].parse().ok();
            return ParsedFilename::Movie { title, year };
        }
    }

    ParsedFilename::Unknown {
        title: clean_title(stem),
    }
}

// Half side-by-side: `.HSBS.`, `.Half-SBS.`, `.Half.SBS.`, `.Half SBS.`,
// `.H-SBS.`, `.H.SBS.`, `.HSBS3D.`, etc. Checked *before* [`SBS_PATTERN`]
// (see [`detect_stereo_format`]) so a half-SBS release is reported as
// `Hsbs`, not double-counted as plain `Sbs` too.
static HSBS_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._-])(?:half[\s._-]?sbs|h[.\-]?sbs)(?:[\s._-]|$)")
        .expect("static HSBS_PATTERN regex is valid")
});

// Full side-by-side: `.SBS.`, `3D.SBS.`, `.Full-SBS.`, `.Full.SBS.`. Bounded
// by a separator (or string edge) on both sides so it can't match the "SBS"
// tail inside an "HSBS"/"Half-SBS" token — those have a letter (`H`/`f`)
// immediately before "SBS" instead of a separator, so this pattern's
// leading `(?:^|[\s._-])` never lines up there. [`detect_stereo_format`]
// still checks [`HSBS_PATTERN`] first regardless, as a second layer against
// ever reporting a half-SBS release as both formats.
static SBS_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._-])(?:full[\s._-]?sbs|sbs)(?:[\s._-]|$)")
        .expect("static SBS_PATTERN regex is valid")
});

/// Best-effort 3D stereo-format auto-detection from common Scene/3D-rip
/// release-naming conventions — same philosophy as skip-segment
/// auto-detection: no match found just means `None`, not an error. Only the
/// two side-by-side variants are recognized (over/under, anaglyph, and other
/// exotic 3D encodings are out of scope, mirroring [`parse_filename`]'s own
/// "common conventions only" scope).
pub fn detect_stereo_format(stem: &str) -> Option<StereoFormat> {
    if HSBS_PATTERN.is_match(stem) {
        Some(StereoFormat::Hsbs)
    } else if SBS_PATTERN.is_match(stem) {
        Some(StereoFormat::Sbs)
    } else {
        None
    }
}

/// Turns Scene-style separators (`.`, `_`) into spaces, collapses runs of
/// whitespace, and trims stray separator characters off each end (e.g. a
/// trailing `-` left behind by a release-group suffix that got cut off by
/// the year/episode match).
fn clean_title(raw: &str) -> String {
    let spaced: String = raw
        .chars()
        .map(|c| if c == '.' || c == '_' { ' ' } else { c })
        .collect();

    spaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c == '-' || c.is_whitespace())
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_movie_with_parenthesized_year() {
        let parsed = parse_filename("The Matrix (1999)");
        assert_eq!(
            parsed,
            ParsedFilename::Movie {
                title: "The Matrix".to_string(),
                year: Some(1999),
            }
        );
    }

    #[test]
    fn parses_scene_style_movie_with_dot_separated_year() {
        let parsed = parse_filename("The.Matrix.1999.1080p.BluRay.x264-GROUP");
        assert_eq!(
            parsed,
            ParsedFilename::Movie {
                title: "The Matrix".to_string(),
                year: Some(1999),
            }
        );
    }

    #[test]
    fn parses_scene_style_tv_episode() {
        let parsed = parse_filename("The.Office.US.S03E10.HDTV.x264-GROUP");
        assert_eq!(
            parsed,
            ParsedFilename::Episode {
                title: "The Office US".to_string(),
                season: 3,
                episode: 10,
            }
        );
    }

    #[test]
    fn parses_tv_episode_with_space_separators_and_lowercase_marker() {
        let parsed = parse_filename("Breaking Bad s05e14 Ozymandias");
        assert_eq!(
            parsed,
            ParsedFilename::Episode {
                title: "Breaking Bad".to_string(),
                season: 5,
                episode: 14,
            }
        );
    }

    #[test]
    fn falls_back_to_whole_stem_on_ambiguous_name() {
        let parsed = parse_filename("home_movie_from_the_lake_trip");
        assert_eq!(
            parsed,
            ParsedFilename::Unknown {
                title: "home movie from the lake trip".to_string(),
            }
        );
    }

    #[test]
    fn scene_style_year_token_is_still_recognized_as_a_movie() {
        // Not actually ambiguous: a bare 19xx/20xx run is exactly the
        // Scene-style year marker this parser is supposed to catch, even
        // without release-group tags following it.
        let parsed = parse_filename("home_movie_from_the_lake_2023_trip");
        assert_eq!(
            parsed,
            ParsedFilename::Movie {
                title: "home movie from the lake".to_string(),
                year: Some(2023),
            }
        );
    }

    #[test]
    fn empty_stem_never_panics() {
        let parsed = parse_filename("");
        assert_eq!(parsed, ParsedFilename::Unknown { title: String::new() });
    }

    #[test]
    fn detects_dot_separated_full_sbs() {
        let stem = "Avatar.2009.1080p.3D.SBS.BluRay.x264-GROUP";
        assert_eq!(detect_stereo_format(stem), Some(StereoFormat::Sbs));
    }

    #[test]
    fn detects_bare_sbs_token() {
        let stem = "Gravity 2013 SBS 1080p BluRay x264";
        assert_eq!(detect_stereo_format(stem), Some(StereoFormat::Sbs));
    }

    #[test]
    fn detects_dot_separated_hsbs() {
        let stem = "Avengers.Endgame.2019.1080p.HSBS.BluRay.x264-GROUP";
        assert_eq!(detect_stereo_format(stem), Some(StereoFormat::Hsbs));
    }

    #[test]
    fn detects_half_hyphen_sbs() {
        let stem = "Life.of.Pi.2012.1080p.Half-SBS.BluRay.x264-GROUP";
        assert_eq!(detect_stereo_format(stem), Some(StereoFormat::Hsbs));
    }

    #[test]
    fn detects_half_dot_sbs() {
        let stem = "Life.of.Pi.2012.1080p.Half.SBS.BluRay.x264-GROUP";
        assert_eq!(detect_stereo_format(stem), Some(StereoFormat::Hsbs));
    }

    #[test]
    fn hsbs_is_not_also_reported_as_plain_sbs() {
        // The exact "naive substring" trap: `"HSBS".contains("SBS")` is
        // true, so a bare-substring check would misreport this as `Sbs`
        // (or, worse, be ambiguous about which). It must resolve to `Hsbs`
        // only.
        let stem = "Movie.Title.2020.2160p.HSBS.HDR.x265-GROUP";
        assert_eq!(detect_stereo_format(stem), Some(StereoFormat::Hsbs));
    }

    #[test]
    fn space_separated_release_name_detects_hsbs() {
        let stem = "Movie Title 2020 Half SBS 1080p";
        assert_eq!(detect_stereo_format(stem), Some(StereoFormat::Hsbs));
    }

    #[test]
    fn ordinary_release_name_has_no_stereo_format() {
        let stem = "The.Matrix.1999.1080p.BluRay.x264-GROUP";
        assert_eq!(detect_stereo_format(stem), None);
    }

    #[test]
    fn title_merely_containing_sbs_as_a_substring_is_not_matched() {
        // "sbse" is not a separator-bounded "sbs" token — must not match.
        let stem = "Sbsequel.2020.1080p.BluRay.x264-GROUP";
        assert_eq!(detect_stereo_format(stem), None);
    }
}
