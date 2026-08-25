//! The games library as the server's web UI shows it.
//!
//! # Why this exists separately from `rom_library`
//!
//! `rom_library` is the desktop page, and it is desktop-only for a real
//! reason: it launches games, which means an emulator core, a plugin
//! directory and a local filesystem. None of that exists in a browser.
//!
//! But the *library* is server-side — the ROMs live on the server and
//! `/api/v1/roms` already serves them — so there was no reason for the web UI
//! to have no games section at all, which is what it had. This is that
//! section: everything the desktop page shows about what is in the library,
//! and nothing about running it.
//!
//! # Grouping
//!
//! By system and by genre, both, because they answer different questions.
//! "What PlayStation games do I have" is a system question; "what racing
//! games do I have" crosses every console. A flat alphabetical list answers
//! neither once a library is more than a screenful.
//!
//! Genres arrive from whichever game metadata provider matched a title. A
//! library with none matched shows only system groups, and says why rather
//! than leaving an empty control — a game database needs credentials, and a
//! silent absence reads as a broken feature.

use std::collections::BTreeMap;

use api_types::{MediaItemType, RomSummary, RomSystem};
use dioxus::prelude::*;

use crate::auth::use_auth;

/// How the library is grouped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupBy {
    System,
    Genre,
}

/// A human label for a console.
///
/// The desktop page has a richer version of this, but it lives beside the
/// emulator plumbing and pulls in a native-only crate, so the web build keeps
/// its own. `as_wire` is deliberately not shown to people: `game_boy_advance`
/// is a protocol token, not a name.
fn system_label(system: &RomSystem) -> String {
    match system {
        RomSystem::Nes => "Nintendo Entertainment System".to_string(),
        RomSystem::Snes => "Super Nintendo".to_string(),
        RomSystem::N64 | RomSystem::Nintendo64 => "Nintendo 64".to_string(),
        RomSystem::GameBoy => "Game Boy".to_string(),
        RomSystem::GameBoyColor => "Game Boy Color".to_string(),
        RomSystem::GameBoyAdvance => "Game Boy Advance".to_string(),
        RomSystem::GameCube => "GameCube".to_string(),
        RomSystem::Wii => "Wii".to_string(),
        RomSystem::Ps1 => "PlayStation".to_string(),
        RomSystem::Ps2 => "PlayStation 2".to_string(),
        RomSystem::Psp => "PlayStation Portable".to_string(),
        RomSystem::Genesis => "Mega Drive / Genesis".to_string(),
        RomSystem::MasterSystem => "Master System".to_string(),
        RomSystem::Saturn => "Saturn".to_string(),
        RomSystem::Dreamcast => "Dreamcast".to_string(),
        RomSystem::Atari2600 => "Atari 2600".to_string(),
        // The scanner stores "Unknown" for a file it could not place. Said
        // plainly rather than dressed up, so the count is honest.
        RomSystem::Other(name) if name.eq_ignore_ascii_case("unknown") => {
            "Unrecognised".to_string()
        }
        RomSystem::Other(name) => name.clone(),
    }
}

/// Groups the library, largest group first.
///
/// A title with several genres appears under each — someone browsing "Racing"
/// wants everything that qualifies, not only what a single primary-genre
/// field recorded.
fn group(roms: &[RomSummary], by: GroupBy) -> Vec<(String, Vec<RomSummary>)> {
    let mut buckets: BTreeMap<String, Vec<RomSummary>> = BTreeMap::new();

    for rom in roms {
        match by {
            GroupBy::System => {
                buckets
                    .entry(system_label(&rom.system))
                    .or_default()
                    .push(rom.clone());
            }
            GroupBy::Genre => {
                if rom.genres.is_empty() {
                    buckets
                        .entry("No genre yet".to_string())
                        .or_default()
                        .push(rom.clone());
                } else {
                    for genre in &rom.genres {
                        let genre = genre.trim();
                        if !genre.is_empty() {
                            buckets
                                .entry(genre.to_string())
                                .or_default()
                                .push(rom.clone());
                        }
                    }
                }
            }
        }
    }

    let mut groups: Vec<(String, Vec<RomSummary>)> = buckets.into_iter().collect();
    groups.sort_by(|a, b| {
        // "No genre yet" is a leftover bucket, not a genre — it goes last
        // however large it is.
        let a_last = a.0 == "No genre yet";
        let b_last = b.0 == "No genre yet";
        a_last
            .cmp(&b_last)
            .then(b.1.len().cmp(&a.1.len()))
            .then(a.0.cmp(&b.0))
    });
    groups
}

#[component]
pub fn GamesBrowsePage() -> Element {
    let auth = use_auth();
    let mut group_by = use_signal(|| GroupBy::System);

    let libraries = use_resource(move || {
        let client = auth.client.read().clone();
        async move { client.list_libraries().await }
    });

    let roms = use_resource(move || {
        let client = auth.client.read().clone();
        let libraries = libraries.read().clone();
        async move {
            let Some(Ok(libraries)) = libraries else {
                return Ok(Vec::new());
            };
            let mut all = Vec::new();
            for library in libraries.iter().filter(|l| l.item_type == MediaItemType::Game) {
                match client.list_roms(library.id).await {
                    Ok(page) => all.extend(page.roms),
                    Err(err) => return Err(err),
                }
            }
            Ok(all)
        }
    });

    rsx! {
        section { class: "games-browse",
            header { class: "games-browse-header",
                h1 { "Games" }
                div { class: "games-group-toggle",
                    button {
                        class: if *group_by.read() == GroupBy::System { "active" } else { "" },
                        r#type: "button",
                        onclick: move |_| group_by.set(GroupBy::System),
                        "By system"
                    }
                    button {
                        class: if *group_by.read() == GroupBy::Genre { "active" } else { "" },
                        r#type: "button",
                        onclick: move |_| group_by.set(GroupBy::Genre),
                        "By genre"
                    }
                }
            }

            {match &*roms.read() {
                None => rsx! { p { class: "loading", "Loading games…" } },
                Some(Err(err)) => {
                    let msg = err.to_string();
                    rsx! { p { class: "error", "{msg}" } }
                }
                Some(Ok(list)) if list.is_empty() => rsx! {
                    p { class: "empty",
                        "No games yet. Add a library with the Games type and scan it."
                    }
                },
                Some(Ok(list)) => {
                    let by = *group_by.read();
                    let groups = group(list, by);
                    let ungrouped = by == GroupBy::Genre
                        && groups.iter().all(|(name, _)| name == "No genre yet");
                    rsx! {
                        if ungrouped {
                            p { class: "notice",
                                "None of these games have genres yet. Game metadata comes from "
                                "IGDB, which needs a Twitch client ID and secret in API "
                                "Management before anything can be looked up."
                            }
                        }
                        for (name, entries) in groups.iter() {
                            section { class: "games-group",
                                h2 { "{name}" }
                                span { class: "games-group-count", "{entries.len()}" }
                                div { class: "games-grid",
                                    for rom in entries.iter() {
                                        article { class: "game-tile",
                                            h3 { "{rom.title}" }
                                            p { class: "game-tile-system",
                                                "{system_label(&rom.system)}"
                                            }
                                            if let Some(region) = &rom.region {
                                                span { class: "game-tile-region", "{region}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(title: &str, system: RomSystem, genres: &[&str]) -> RomSummary {
        RomSummary {
            id: uuid::Uuid::nil(),
            title: title.to_string(),
            system,
            game_id: None,
            region: None,
            size_bytes: 0,
            content_hash: String::new(),
            genres: genres.iter().map(|g| g.to_string()).collect(),
        }
    }

    #[test]
    fn grouping_by_system_uses_human_names_not_wire_tokens() {
        let roms = vec![rom("A", RomSystem::GameBoyAdvance, &[])];
        let groups = group(&roms, GroupBy::System);
        assert_eq!(groups[0].0, "Game Boy Advance");
    }

    /// A game in two genres belongs in both, because someone browsing either
    /// one expects to find it.
    #[test]
    fn a_game_appears_under_every_genre_it_has() {
        let roms = vec![rom("A", RomSystem::Ps1, &["Racing", "Sports"])];
        let groups = group(&roms, GroupBy::Genre);
        let names: Vec<_> = groups.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"Racing"));
        assert!(names.contains(&"Sports"));
    }

    /// Unmatched games are collected rather than dropped, and that bucket
    /// sorts last however big it is — it is not a genre.
    #[test]
    fn games_with_no_genre_are_collected_last() {
        let roms = vec![
            rom("A", RomSystem::Ps1, &[]),
            rom("B", RomSystem::Ps1, &[]),
            rom("C", RomSystem::Ps1, &[]),
            rom("D", RomSystem::Ps1, &["Racing"]),
        ];
        let groups = group(&roms, GroupBy::Genre);
        assert_eq!(groups.last().expect("a group").0, "No genre yet");
        assert_eq!(groups[0].0, "Racing");
    }

    /// The scanner's "Unknown" is a placeholder, not a console name.
    #[test]
    fn an_unidentified_system_is_labelled_plainly() {
        let roms = vec![rom("A", RomSystem::Other("Unknown".to_string()), &[])];
        let groups = group(&roms, GroupBy::System);
        assert_eq!(groups[0].0, "Unrecognised");
    }
}
