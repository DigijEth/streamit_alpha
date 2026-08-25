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
        /// The episode's own name, when the filename carries one after the
        /// marker. `None` for scene-style names, where what follows is
        /// release metadata rather than a title.
        episode_title: Option<String>,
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
    Regex::new(
        r"(?i)^(?P<title>.+?)[\s._-]+s(?P<season>\d{1,2})e(?P<episode>\d{1,3})(?:[\s._-]+(?P<name>.+))?$",
    )
        .expect("static TV_PATTERN regex is valid")
});

// `Show.SxxMyy.Movie Title` — the "TV movie" convention, where `M` (rather
// than `E`) marks a feature-length entry and the season number says which
// season it sits alongside: `S00M01` is a pilot movie, `S03M03` a movie set
// during season 3.
//
// These are catalogued by the metadata providers as MOVIES under their own
// title ("Babylon 5: The Gathering"), not as episodes of the series, so
// parsing them as episodes — or, as happened before this pattern existed,
// failing every pattern and keeping the raw stem with `S00M01` still in it —
// guarantees the lookup finds nothing and the entry can never be corrected.
static TV_MOVIE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?P<show>.+?)[\s._-]+s(?P<season>\d{1,2})m(?P<movie>\d{1,3})(?:[\s._-]+(?P<subtitle>.+))?$",
    )
    .expect("static TV_MOVIE_PATTERN regex is valid")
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
    if let Some(captures) = TV_MOVIE_PATTERN.captures(stem) {
        let show = clean_title(&captures["show"]);
        if !show.is_empty() {
            // The provider knows these as "<Series>: <Movie>", so the two
            // halves are recombined rather than searched separately: neither
            // "Babylon 5" nor "The Gathering" alone identifies the film.
            let (subtitle, year) = match captures.name("subtitle") {
                Some(rest) => split_trailing_year(rest.as_str()),
                None => (String::new(), None),
            };
            let title = if subtitle.is_empty() {
                show
            } else {
                format!("{show}: {subtitle}")
            };
            return ParsedFilename::Movie { title, year };
        }
    }

    if let Some(captures) = TV_PATTERN.captures(stem) {
        let title = clean_title(&captures["title"]);
        if !title.is_empty() {
            let season: i32 = captures["season"].parse().unwrap_or(1);
            let episode: i32 = captures["episode"].parse().unwrap_or(1);
            return ParsedFilename::Episode {
                title,
                season,
                episode,
                episode_title: captures
                    .name("name")
                    .and_then(|name| episode_name(name.as_str())),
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

/// Splits a trailing release tag into its title and, if present, its year.
///
/// `Thirdspace (1998 360p re-dvdrip)` yields `("Thirdspace", Some(1998))`;
/// `The Gathering` yields `("The Gathering", None)`. Reuses
/// [`MOVIE_YEAR_PATTERN`] so a year is recognised in exactly the same shapes
/// a plain movie filename allows.
fn split_trailing_year(rest: &str) -> (String, Option<i32>) {
    if let Some(captures) = MOVIE_YEAR_PATTERN.captures(rest) {
        let title = clean_title(&captures["title"]);
        if !title.is_empty() {
            return (title, captures["year"].parse().ok());
        }
    }
    (clean_title(rest), None)
}

/// The episode's own name out of what follows the `SxxEyy` marker, or `None`
/// when what follows is release metadata rather than a title.
///
/// `Babylon 5 S04E17 The Face of the Enemy` carries a real name;
/// `Show.S01E01.1080p.WEB-DL.x264-GROUP` carries none, and inventing one from
/// those tokens would be worse than the `Episode 17` placeholder it replaces.
/// Tokens are taken until the first that looks like release metadata, so a
/// name followed by tags (`The Face of the Enemy 1080p WEB`) still yields just
/// the name.
fn episode_name(rest: &str) -> Option<String> {
    let mut kept: Vec<&str> = Vec::new();
    for token in rest.split(|c: char| c == ' ' || c == '.' || c == '_' || c == '-') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if is_release_tag(token) {
            break;
        }
        kept.push(token);
    }
    let name = clean_title(&kept.join(" "));
    (!name.is_empty()).then_some(name)
}

/// Tokens that mark the start of release metadata: resolutions, sources,
/// codecs, audio formats and the bracketed junk that trails them.
fn is_release_tag(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    // `1080p`, `720i`, `2160p`, and bare years used as tags.
    if lower.len() >= 3 {
        let (digits, suffix) = lower.split_at(lower.len() - 1);
        if (suffix == "p" || suffix == "i") && digits.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    matches!(
        lower.as_str(),
        "web" | "webrip" | "web" | "webdl" | "bluray" | "brrip" | "bdrip" | "hdtv" | "dvdrip"
            | "dvd" | "remux" | "x264" | "x265" | "h264" | "h265" | "hevc" | "xvid" | "divx"
            | "aac" | "ac3" | "dts" | "flac" | "mp3" | "ddp5" | "atmos" | "hdr" | "sdr"
            | "proper" | "repack" | "internal" | "limited" | "extended" | "uncut" | "multi"
            | "dual" | "sub" | "subbed" | "dubbed"
    )
}

// Half over-under: `.HOU.`, `.Half-OU.`, `.Half.OU.`. Checked before
// [`OU_PATTERN`] for the same reason `HSBS_PATTERN` precedes `SBS_PATTERN`:
// a half release must not also register as a full one.
static HOU_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s._-])(?:half[\s._-]?ou|h[.\-]?ou)(?:[\s._-]|$)")
        .expect("static HOU_PATTERN regex is valid")
});

// Full over-under, and the top-and-bottom spellings. A separator is required
// on both sides: bare `ou` and `tab` occur inside ordinary words and release
// group names, and matching those would put a 2D film into a 3D mode.
static OU_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s._-])(?:full[\s._-]?ou|ou|tab|top[\s._-]?(?:and[\s._-]?)?bottom)(?:[\s._-]|$)",
    )
    .expect("static OU_PATTERN regex is valid")
});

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
    // Halves before fulls in each family, so a "Half-OU" release is not also
    // read as a full one. Over-under is tested before side-by-side because
    // `OU_PATTERN` is the narrower match of the two.
    if HOU_PATTERN.is_match(stem) {
        Some(StereoFormat::Hou)
    } else if HSBS_PATTERN.is_match(stem) {
        Some(StereoFormat::Hsbs)
    } else if OU_PATTERN.is_match(stem) {
        Some(StereoFormat::Ou)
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
                // Only release tags follow the marker, so there is no name.
                episode_title: None,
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
                episode_title: Some("Ozymandias".to_string()),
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
    /// The `SxxMyy` convention marks a feature-length entry that the metadata
    /// providers catalogue as a movie under its own title, not as an episode.
    /// Before this was handled, every pattern missed and the raw stem — with
    /// `S00M01` still embedded — became the search query, which matched
    /// nothing and left the entry uncorrectable.
    #[test]
    fn a_tv_movie_marker_parses_as_a_movie_not_an_episode() {
        match parse_filename("Babylon 5 S00M01 The Gathering") {
            ParsedFilename::Movie { title, year } => {
                assert_eq!(title, "Babylon 5: The Gathering");
                assert_eq!(year, None);
            }
            other => panic!("expected a movie, got {other:?}"),
        }
    }

    #[test]
    fn a_tv_movie_takes_the_year_out_of_its_release_tag() {
        match parse_filename("Babylon 5 S05M02 Thirdspace (1998 360p re-dvdrip)") {
            ParsedFilename::Movie { title, year } => {
                assert_eq!(title, "Babylon 5: Thirdspace");
                assert_eq!(year, Some(1998));
            }
            other => panic!("expected a movie, got {other:?}"),
        }
    }

    /// `E` must still mean episode — the two conventions differ by one letter.
    #[test]
    fn an_episode_marker_is_still_an_episode() {
        match parse_filename("Babylon 5 S04E17 The Face of the Enemy") {
            ParsedFilename::Episode { title, season, episode, .. } => {
                assert_eq!(title, "Babylon 5");
                assert_eq!(season, 4);
                assert_eq!(episode, 17);
            }
            other => panic!("expected an episode, got {other:?}"),
        }
    }

    /// The filename already knows the episode's name; showing "Episode 17"
    /// instead is a placeholder the user has to correct by hand.
    #[test]
    fn an_episode_name_is_taken_from_the_filename() {
        match parse_filename("Babylon 5 S04E17 The Face of the Enemy") {
            ParsedFilename::Episode { episode_title, .. } => {
                assert_eq!(episode_title.as_deref(), Some("The Face of the Enemy"));
            }
            other => panic!("expected an episode, got {other:?}"),
        }
    }

    /// A scene release carries no episode name — only tags. Inventing
    /// "1080p WEB-DL x264-GROUP" as a title would be worse than the
    /// placeholder it replaces.
    #[test]
    fn release_tags_are_never_mistaken_for_an_episode_name() {
        match parse_filename("Some.Show.S01E01.1080p.WEB-DL.x264-GROUP") {
            ParsedFilename::Episode { episode_title, .. } => {
                assert_eq!(episode_title, None, "tags must not become a title");
            }
            other => panic!("expected an episode, got {other:?}"),
        }
    }

    /// A real name followed by tags keeps the name and drops the tags.
    #[test]
    fn an_episode_name_is_cut_where_the_release_tags_begin() {
        match parse_filename("Babylon 5 S04E17 The Face of the Enemy 1080p WEB x264") {
            ParsedFilename::Episode { episode_title, .. } => {
                assert_eq!(episode_title.as_deref(), Some("The Face of the Enemy"));
            }
            other => panic!("expected an episode, got {other:?}"),
        }
    }

    /// The reported file: a Half-OU release that had no format to play as.
    #[test]
    fn a_half_over_under_release_is_detected() {
        assert_eq!(
            detect_stereo_format(
                "Doctor Who The Day of the Doctor 2013 1080p 3D BluRay Half-OU DTS x264-HDMaNiAcS"
            ),
            Some(StereoFormat::Hou)
        );
        assert_eq!(detect_stereo_format("Film.2019.1080p.HOU.x264"), Some(StereoFormat::Hou));
    }

    #[test]
    fn full_over_under_and_top_bottom_spellings_are_detected() {
        assert_eq!(detect_stereo_format("Film.2019.1080p.OU.x264"), Some(StereoFormat::Ou));
        assert_eq!(detect_stereo_format("Film.2019.1080p.TAB.x264"), Some(StereoFormat::Ou));
        assert_eq!(
            detect_stereo_format("Film 2019 1080p Top-Bottom x264"),
            Some(StereoFormat::Ou)
        );
    }

    /// A half release must not also register as a full one.
    #[test]
    fn half_over_under_is_not_also_read_as_full() {
        assert_eq!(detect_stereo_format("Film.Half-OU.1080p"), Some(StereoFormat::Hou));
    }

    /// `ou` and `tab` appear inside ordinary words; a separator is required
    /// on both sides so a 2D film is never put into a 3D mode.
    #[test]
    fn words_merely_containing_ou_or_tab_are_not_matched() {
        assert_eq!(detect_stereo_format("The.Bourne.Identity.1080p"), None);
        assert_eq!(detect_stereo_format("Tabula.Rasa.2019.1080p"), None);
        assert_eq!(detect_stereo_format("About.Time.2013.1080p"), None);
    }

}
