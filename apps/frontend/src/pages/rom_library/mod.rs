//! `/games` — the ROM library: browse what the server has, and play it.
//!
//! Desktop only, for the same reason `/watch` and `/settings` are: emulation
//! happens in the desktop app. A browser tab has no cores directory, no local
//! ROM cache and nothing to run a game in.
//!
//! # What the server decides and what this page decides
//!
//! The server owns identification. It walks the ROM library, reads PlayStation
//! serials out of ISO9660, GameCube/Wii ids out of disc headers and cartridge
//! headers out of their first bytes, hashes the content once, and hands all of
//! it over on `GET /api/v1/roms`. Nothing here re-derives any of that — no
//! hashing, no header parsing, no filename guessing. `game_id` arrives as the
//! key the per-game fixes databases are indexed by, and `content_hash` arrives
//! as the cache key.
//!
//! A game the server could not place (`identified: false`) is a completely
//! ordinary entry: homebrew, a translation patch, a prototype, a region no
//! database ever catalogued. It is listed, it is grouped with its system, and
//! it plays. The only difference on screen is a quiet note saying no database
//! recognised it, because the alternative — leaving it out, or marking it like
//! an error — would make the user hunt for a game that is right there.
//!
//! # One request per game for the artwork
//!
//! Box art lives on `RomDetail`, not on the listing, so each tile fetches its
//! own detail. That is the same shape as `pages::client_settings`'s override
//! rows, and it is not gratuitous here: the detail response also carries
//! `path_hint`, which is the server's own filename for the image and therefore
//! the name the cached copy has to be given — the extension is what tells a
//! core which format it is opening. A tile needs the detail to launch whether
//! or not it needs it to draw.
//!
//! # Progress is not hidden
//!
//! A cartridge arrives in under a second and gets no ceremony. A disc image is
//! gigabytes, is fetched progressively, and reaches a playable state long
//! before it finishes — so the panel says both things at once. Hiding the
//! second half would leave the player watching their disk fill with no
//! explanation.

mod launch;
mod plugin_paths;
mod systems;
mod transport;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use api_types::{MediaItemType, RomDetail, RomSummary, RomSystem};
use dioxus::prelude::*;
use futures::StreamExt;

use crate::auth::use_auth;
use launch::{human_bytes, LaunchEvent, LaunchFailure, LaunchHandle, LaunchJob, Preparation};
use plugin_paths::EmulationHome;

mod core_install;
mod core_settings;
mod core_store;
mod installed;
use core_store::CoreStore;
use installed::InstalledGamesSection;

use crate::route::Route;

/// The two tabs of My Games.
///
/// Carried in the URL (`/games?tab=cores`) rather than in a local signal, so
/// the store can be linked to directly — a launch that fails for want of a
/// core can send the user straight to it — and so Back returns to the tab
/// the user came from. Anything other than `cores` is the library, which
/// keeps `/games` itself meaning what it always has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GamesTab {
    Library,
    Cores,
}

impl GamesTab {
    fn from_query(tab: &str) -> GamesTab {
        if tab.eq_ignore_ascii_case("cores") {
            GamesTab::Cores
        } else {
            GamesTab::Library
        }
    }

    fn query(self) -> String {
        match self {
            GamesTab::Library => String::new(),
            GamesTab::Cores => "cores".to_string(),
        }
    }
}

/// One row of the server's listing, in the form the page passes around.
///
/// A near-copy of `RomSummary` for one reason: a Dioxus component's props must
/// be `PartialEq` (that comparison is what stops a tile re-rendering when
/// nothing about it changed) and the wire DTO does not implement it. Adding
/// the derive there would mean editing a shared crate another workflow owns,
/// for a requirement that belongs to this page.
#[derive(Clone, PartialEq)]
struct RomEntry {
    id: String,
    title: String,
    system: RomSystem,
    game_id: Option<String>,
    region: Option<String>,
    /// Clamped at zero. The wire type is signed because the database column
    /// is; a negative length is not a size this page can render.
    size_bytes: u64,
    content_hash: String,
    identified: bool,
}

impl RomEntry {
    fn from_summary(summary: &RomSummary) -> RomEntry {
        RomEntry {
            id: summary.id.to_string(),
            title: summary.title.clone(),
            system: summary.system.clone(),
            game_id: summary.game_id.clone(),
            region: summary.region.clone(),
            size_bytes: summary.size_bytes.max(0) as u64,
            content_hash: summary.content_hash.clone(),
            identified: summary.identified,
        }
    }
}

/// What a tile hands back when it is clicked: the entry, plus the one thing
/// only its own detail lookup knows.
#[derive(Clone)]
struct PlayRequest {
    entry: RomEntry,
    /// The server's own filename, taken from `RomDetail::path_hint`. `None`
    /// when the detail lookup failed — see [`local_file_name`].
    path_hint: Option<String>,
}

/// The one launch this page is currently running.
#[derive(Clone, PartialEq)]
struct ActiveLaunch {
    /// Which launch this is, counted from the first one on this page.
    ///
    /// Not the ROM's id, which is what this used to be and was wrong for the
    /// case that matters: pressing Play twice on the *same* game cancels the
    /// first attempt, and its cancellation event carries the same ROM id as
    /// the attempt now running. Matching on the id let that event land on the
    /// new panel and report "Download stopped" over a download that was in
    /// fact still going. A counter tells two attempts at one game apart.
    generation: u64,
    title: String,
    size_bytes: u64,
    prepared: Option<Preparation>,
    progress: Option<emu_romfetch::FetchProgress>,
    playable: bool,
    /// Where the image landed locally, once enough of it is present to start.
    /// Shown because it is the concrete thing the handoff below is waiting on,
    /// and because a user who wants to know where 6 GB went deserves an answer.
    cached_path: Option<PathBuf>,
    complete: bool,
    failure: Option<LaunchFailure>,
}

#[component]
pub fn RomLibraryPage(tab: String) -> Element {
    let auth = use_auth();
    let navigator = use_navigator();
    let current_tab = GamesTab::from_query(&tab);

    // The ROM library's id is not known statically, so it is resolved from the
    // library list first and the ROM listing chains off it — same two-step as
    // `pages::browse_movies`.
    let mut libraries_resource = use_resource(move || {
        let client = auth.client.read().clone();
        async move { client.list_libraries().await }
    });

    // Read inside the closure, not hoisted into a plain `let`: a `use_resource`
    // body only re-runs on signal reads that happen inside itself, and this is
    // what makes the listing re-fetch once the library list lands.
    let mut roms_resource = use_resource(move || {
        let client = auth.client.read().clone();
        let library_id = libraries_resource.read().as_ref().and_then(|result| {
            result.as_ref().ok().and_then(|libraries| {
                libraries
                    .iter()
                    .find(|library| library.item_type == MediaItemType::Game)
                    .map(|library| library.id)
            })
        });
        async move {
            match library_id {
                Some(id) => Some(client.list_roms(id).await),
                None => None,
            }
        }
    });

    let mut search = use_signal(String::new);
    let mut system_filter = use_signal(|| None::<String>);
    let mut active = use_signal(|| None::<ActiveLaunch>);

    // Resolved once: neither the environment variable nor the platform
    // directory can change while the page is on screen.
    let home = use_hook(EmulationHome::locate);

    // Not a signal: a `LaunchHandle` is a live cancellation handle for a
    // running thread, nothing renders from it, and it is not `Send` in spirit
    // even where it is in fact — the `Rc<RefCell<_>>` hook is this codebase's
    // established shape for exactly that (see `pages::watch`).
    let handle: Rc<RefCell<Option<LaunchHandle>>> = use_hook(|| Rc::new(RefCell::new(None)));

    // Counts launches so a worker can tell whether the panel on screen is
    // still its own — see [`ActiveLaunch::generation`]. A plain `Cell`, not a
    // signal: nothing renders from it, so a write must not schedule a redraw.
    let generation: Rc<Cell<u64>> = use_hook(|| Rc::new(Cell::new(0)));

    let start_play = {
        let home = home.clone();
        let handle = handle.clone();
        let generation = generation.clone();
        move |request: PlayRequest| {
            // One game at a time. Stopping the previous transfer keeps whatever
            // already arrived on disk, so this discards no work.
            if let Some(previous) = handle.borrow_mut().take() {
                previous.cancel();
            }

            let entry = request.entry;
            let rom_id = entry.id.clone();
            let known_hint = request.path_hint;
            let this_launch = generation.get().wrapping_add(1);
            generation.set(this_launch);

            active.set(Some(ActiveLaunch {
                generation: this_launch,
                title: entry.title.clone(),
                size_bytes: entry.size_bytes,
                prepared: None,
                progress: None,
                playable: false,
                cached_path: None,
                complete: false,
                failure: None,
            }));

            let client = auth.client.read().clone();
            let home = home.clone();
            let handle = handle.clone();

            spawn(async move {
                // The tile fetches its own detail for the box art, and that is
                // usually already here. When it is not — the library was
                // clicked the instant it drew — the name is asked for now
                // rather than guessed: the cache files the image under this
                // name inside the entry for its hash, so a guessed name is a
                // *second* file in that entry, which for a disc image means
                // downloading the same six gigabytes twice.
                let path_hint = match known_hint {
                    Some(hint) => Some(hint),
                    None => client
                        .get_rom(&rom_id)
                        .await
                        .ok()
                        .and_then(|detail| detail.path_hint),
                };
                let file_name = local_file_name(&entry, path_hint.as_deref());

                // What the server is holding for this game. A failure here is
                // not a launch failure: the game still runs, the panel simply
                // says nothing about saves.
                let cloud_states = client
                    .list_rom_save_states(&rom_id)
                    .await
                    .map(|listing| listing.states.len())
                    .unwrap_or(0);

                let (rom_transport, pump) = transport::channel_pair();
                spawn(pump.run(client));

                let (events_tx, mut events_rx) = futures::channel::mpsc::unbounded();
                let job = LaunchJob {
                    rom_id: rom_id.clone(),
                    system: entry.system.clone(),
                    game_id: entry.game_id.clone(),
                    content_hash: entry.content_hash.clone(),
                    size_bytes: entry.size_bytes,
                    file_name,
                    cloud_states,
                };
                *handle.borrow_mut() = Some(launch::start(job, home, rom_transport, events_tx));

                while let Some(event) = events_rx.next().await {
                    let Some(mut state) = active.read().clone() else {
                        break;
                    };
                    // A newer launch has taken over; these events belong to a
                    // panel that is no longer on screen. This holds even when
                    // the newer launch is the same game — see
                    // [`ActiveLaunch::generation`].
                    if state.generation != this_launch {
                        break;
                    }
                    match event {
                        LaunchEvent::Prepared(preparation) => state.prepared = Some(*preparation),
                        LaunchEvent::Progress(progress) => state.progress = Some(progress),
                        LaunchEvent::Playable { path, complete } => {
                            state.playable = true;
                            state.cached_path = Some(path);
                            state.complete = complete;
                        }
                        LaunchEvent::Complete => state.complete = true,
                        LaunchEvent::Failed(failure) => state.failure = Some(failure),
                    }
                    active.set(Some(state));
                }
            });
        }
    };

    let entries: Vec<RomEntry> = roms_resource
        .read()
        .as_ref()
        .and_then(|outer| outer.as_ref())
        .and_then(|result| result.as_ref().ok())
        .map(|listing| listing.roms.iter().map(RomEntry::from_summary).collect())
        .unwrap_or_default();

    // Built from what actually arrived rather than from the enum, so a library
    // of three SNES games offers one choice instead of seventeen.
    let present_systems: Vec<(String, String)> = {
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for entry in &entries {
            seen.insert(
                systems::group_key(&entry.system),
                systems::label(&entry.system),
            );
        }
        let mut list: Vec<(String, String)> = seen.into_iter().collect();
        list.sort_by(|a, b| a.1.cmp(&b.1));
        list
    };

    let panel = active.read().clone();

    // The Library tab — the game grid exactly as it was before the page had
    // tabs. Built ahead of the page so the page itself reads as header, tab
    // bar, then whichever tab is showing.
    let library_tab = rsx! {
        // Games this machine already has, when the setting is on. Listed
        // above the ROM library because on a handheld they are the ones
        // most likely to be launched.
        InstalledGamesSection {}

        // `browse-filters` first: this is the same search-plus-filter row
        // the movie and show pages use, so it takes their layout rather
        // than restating it, and `rom-toolbar` adds only what is different.
        div { class: "browse-filters rom-toolbar",
                input {
                    class: "filter-search",
                    r#type: "search",
                    placeholder: "Search games…",
                    value: "{search}",
                    oninput: move |evt| search.set(evt.value()),
                }
                select {
                    class: "filter-system",
                    onchange: move |evt| {
                        let value = evt.value();
                        system_filter.set(if value.is_empty() { None } else { Some(value) });
                    },
                    option { value: "", "All systems" }
                    for (key, label) in present_systems.iter() {
                        option { key: "{key}", value: "{key}", "{label}" }
                    }
                }
                button {
                    class: "filter-refresh",
                    r#type: "button",
                    onclick: move |_| {
                        libraries_resource.restart();
                        roms_resource.restart();
                    },
                    "Refresh"
                }
            }

            {match &*roms_resource.read() {
                None => rsx! { p { class: "loading", "Loading your libraries…" } },
                Some(None) => rsx! {
                    div { class: "rom-empty",
                        p { class: "empty", "No game library configured on this server yet." }
                        p { class: "rom-empty-hint",
                            "A ROM library is added on the server, the same way a movie or show \
                             library is. Once it has been scanned, the games appear here."
                        }
                    }
                },
                Some(Some(Err(err))) => {
                    let message = err.to_string();
                    rsx! {
                        div { class: "rom-empty",
                            p { class: "error", "Couldn't load your games: {message}" }
                            p { class: "rom-empty-hint",
                                "The library list itself arrived, so the server is reachable — \
                                 this is the ROM listing specifically. Refresh to try again."
                            }
                        }
                    }
                }
                Some(Some(Ok(_))) => {
                    let query = search.read().to_lowercase();
                    let system = system_filter.read().clone();

                    let filtered: Vec<&RomEntry> = entries
                        .iter()
                        .filter(|entry| {
                            let matches_search = query.is_empty()
                                || entry.title.to_lowercase().contains(&query)
                                || entry
                                    .game_id
                                    .as_deref()
                                    .is_some_and(|id| id.to_lowercase().contains(&query));
                            let matches_system = system
                                .as_ref()
                                .is_none_or(|key| &systems::group_key(&entry.system) == key);
                            matches_search && matches_system
                        })
                        .collect();

                    if filtered.is_empty() {
                        rsx! {
                            p { class: "empty",
                                if entries.is_empty() {
                                    "This game library is empty. Scan it on the server and the \
                                     games appear here."
                                } else {
                                    "No games match what you're looking for."
                                }
                            }
                        }
                    } else {
                        // Grouped by system, systems alphabetical, games
                        // alphabetical within one: a ROM library is browsed by
                        // console first — nobody looks for "some game, on
                        // whichever machine".
                        let mut groups: BTreeMap<String, (String, Vec<&RomEntry>)> = BTreeMap::new();
                        for entry in filtered {
                            groups
                                .entry(systems::group_key(&entry.system))
                                .or_insert_with(|| (systems::label(&entry.system), Vec::new()))
                                .1
                                .push(entry);
                        }
                        let mut ordered: Vec<(String, String, Vec<&RomEntry>)> = groups
                            .into_iter()
                            .map(|(key, (label, mut items))| {
                                items.sort_by(|a, b| a.title.cmp(&b.title));
                                (key, label, items)
                            })
                            .collect();
                        ordered.sort_by(|a, b| a.1.cmp(&b.1));

                        rsx! {
                            for (key, label, items) in ordered.into_iter() {
                                section { key: "{key}", class: "rom-group",
                                    h2 { class: "rom-group-heading",
                                        "{label}"
                                        span { class: "rom-group-count", "{items.len()}" }
                                    }
                                    div { class: "browse-grid",
                                        for entry in items.into_iter() {
                                            RomTile {
                                                key: "{entry.id}",
                                                entry: entry.clone(),
                                                on_play: start_play.clone(),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }}
    };

    rsx! {
        div { class: "page",
            header { class: "rom-page-header",
                h1 { "Games" }
                p { class: "rom-page-subtitle",
                    "Your ROM library, streamed from your server. Press play and the image \
                     downloads, the right settings load and the game starts — a large disc \
                     begins before its download has finished."
                }
            }

            nav { class: "games-tabs", role: "tablist", "aria-label": "My Games",
                for (which, label) in [(GamesTab::Library, "Library"), (GamesTab::Cores, "Cores")] {
                    button {
                        key: "{label}",
                        r#type: "button",
                        role: "tab",
                        class: if which == current_tab { "games-tab active" } else { "games-tab" },
                        "aria-selected": if which == current_tab { "true" } else { "false" },
                        onclick: move |_| {
                            // `replace`, not `push`: switching tabs is not a
                            // page the user would expect Back to step through.
                            navigator.replace(Route::RomLibrary { tab: which.query() });
                        },
                        "{label}"
                    }
                }
            }

            // The launch in progress stays visible on both tabs: switching to
            // the store mid-download does not stop the download, so it should
            // not hide it either.
            if let Some(state) = panel {
                LaunchPanel {
                    state,
                    on_dismiss: move |_| {
                        if let Some(running) = handle.borrow_mut().take() {
                            running.cancel();
                        }
                        active.set(None);
                    },
                }
            }

            // Without a core nothing in the library can start, so the store
            // that adds one is a tab of the same page as the games it enables.
            if current_tab == GamesTab::Cores {
                CoreStore {}
            } else {
                {library_tab}
            }
        }
    }
}

/// One game. Fetches its own detail for the box art and the server's filename
/// — see this module's doc comment for why that is one request per tile.
#[component]
fn RomTile(entry: RomEntry, on_play: EventHandler<PlayRequest>) -> Element {
    let auth = use_auth();

    let detail = use_resource({
        let rom_id = entry.id.clone();
        move || {
            let client = auth.client.read().clone();
            let rom_id = rom_id.clone();
            async move { client.get_rom(&rom_id).await.ok() }
        }
    });

    let detail_value: Option<RomDetail> = detail.read().clone().flatten();
    let box_art = detail_value
        .as_ref()
        .and_then(|value| value.box_art_url.clone());
    let year = detail_value.as_ref().and_then(|value| value.release_year);
    let path_hint = detail_value
        .as_ref()
        .and_then(|value| value.path_hint.clone());

    let size = human_bytes(entry.size_bytes);
    let clicked = entry.clone();

    rsx! {
        button {
            class: "grid-tile rom-tile",
            r#type: "button",
            onclick: move |_| {
                on_play.call(PlayRequest {
                    entry: clicked.clone(),
                    path_hint: path_hint.clone(),
                });
            },
            div { class: "grid-tile-poster rom-tile-art",
                if let Some(art) = box_art.as_ref() {
                    img { src: "{art}", alt: "{entry.title}" }
                } else {
                    div { class: "poster-placeholder rom-tile-art-placeholder", "{entry.title}" }
                }
                span { class: "rom-tile-play", "aria-hidden": "true", "▶" }
            }
            div { class: "grid-tile-title", "{entry.title}" }
            div { class: "rom-tile-meta",
                if let Some(year) = year {
                    span { "{year}" }
                }
                span { "{size}" }
                if let Some(region) = entry.region.as_ref() {
                    span { "{region}" }
                }
            }
            // Stated, not warned about: an unidentified game plays exactly as
            // well as an identified one, it simply runs on core defaults.
            if !entry.identified {
                span {
                    class: "rom-tile-unknown",
                    title: "No database recognised this file, so it runs on the core's own \
                            defaults. It plays normally.",
                    "Not in any database"
                }
            }
        }
    }
}

/// The panel that follows one launch from click to running game.
#[component]
fn LaunchPanel(state: ActiveLaunch, on_dismiss: EventHandler<()>) -> Element {
    let settled = state.failure.is_some() || state.complete;

    rsx! {
        section { class: "rom-launch", role: "status",
            div { class: "rom-launch-head",
                h2 { class: "rom-launch-title", "{state.title}" }
                button {
                    class: "rom-launch-dismiss",
                    r#type: "button",
                    onclick: move |_| on_dismiss.call(()),
                    if settled { "Close" } else { "Stop" }
                }
            }

            if let Some(failure) = state.failure.as_ref() {
                div { class: "rom-launch-failure",
                    h3 { class: "rom-launch-failure-title", {failure.title()} }
                    p { {failure.advice()} }
                }
            } else {
                {launch_body(&state)}
            }
        }
    }
}

/// The non-failure half of the panel, split out so the failure path above
/// reads as the single early return it is.
fn launch_body(state: &ActiveLaunch) -> Element {
    let progress = state.progress.clone();
    let total = progress
        .as_ref()
        .map(|p| p.total_bytes)
        .unwrap_or(state.size_bytes);
    let fetched = progress.as_ref().map(|p| p.fetched_bytes).unwrap_or(0);
    let percent = if total == 0 {
        0
    } else {
        (((fetched as f64 / total as f64) * 100.0).round() as u64).min(100)
    };
    let verifying = progress
        .as_ref()
        .is_some_and(|p| p.state == emu_romfetch::FetchState::Verifying);

    // The honest reading of where this launch is. "Playing, still downloading"
    // is a real state and is named as one.
    let status = if state.complete && state.playable {
        "Ready to play".to_string()
    } else if state.playable {
        format!("Playing — still downloading, {percent}%")
    } else if verifying {
        "Checking the download arrived intact…".to_string()
    } else if state.prepared.is_some() {
        format!("Downloading — {percent}%")
    } else {
        "Getting things ready…".to_string()
    };

    rsx! {
        p { class: "rom-launch-status", "{status}" }

        // A cartridge is here and gone before a bar could draw; a disc is a bar
        // the player watches for minutes. Drawing one only once bytes are
        // actually moving keeps the first case quiet.
        if total > 0 && (state.progress.is_some() || state.playable) {
            div { class: "rom-launch-bar",
                div {
                    class: if state.complete { "rom-launch-bar-fill complete" } else { "rom-launch-bar-fill" },
                    style: "width: {percent}%",
                }
            }
            p { class: "rom-launch-bytes",
                {format!("{} of {}", human_bytes(fetched), human_bytes(total))}
            }
        }

        if state.playable && !state.complete {
            p { class: "rom-launch-note",
                "The rest of the disc keeps downloading in the background. You can play now; a \
                 part of the game that hasn't arrived yet waits for it rather than loading \
                 something wrong."
            }
        }

        if let Some(prepared) = state.prepared.as_ref() {
            dl { class: "rom-launch-facts",
                div { class: "rom-launch-fact",
                    dt { "Core" }
                    dd {
                        span { class: "rom-mono", "{prepared.core}" }
                        span { class: "rom-launch-muted", " — {prepared.core_choice.label()}" }
                    }
                }
                if !prepared.fixes.is_empty() {
                    div { class: "rom-launch-fact",
                        dt { "Per-game settings" }
                        dd {
                            ul { class: "rom-launch-list",
                                for line in prepared.fixes.iter() {
                                    li { key: "{line}", class: "rom-mono", "{line}" }
                                }
                            }
                            if !prepared.credits.is_empty() {
                                p { class: "rom-launch-muted",
                                    {format!("From {}", prepared.credits.join(", "))}
                                }
                            }
                        }
                    }
                }
                if let Some(rating) = prepared.compatibility.as_ref() {
                    div { class: "rom-launch-fact",
                        dt { "Known to be" }
                        dd { "{rating}" }
                    }
                }
                if !prepared.known_issues.is_empty() {
                    div { class: "rom-launch-fact",
                        dt { "Worth knowing" }
                        dd {
                            ul { class: "rom-launch-list",
                                for issue in prepared.known_issues.iter() {
                                    li { key: "{issue}", "{issue}" }
                                }
                            }
                        }
                    }
                }
                if prepared.cloud_states > 0 {
                    div { class: "rom-launch-fact",
                        dt { "Saved on your server" }
                        dd {
                            {format!(
                                "{} save state{}",
                                prepared.cloud_states,
                                if prepared.cloud_states == 1 { "" } else { "s" },
                            )}
                        }
                    }
                }
                // Where the bytes went. A disc image is gigabytes of somebody's
                // disk, and the one question a full drive prompts is which
                // directory to look in.
                if let Some(path) = state.cached_path.as_ref() {
                    div { class: "rom-launch-fact",
                        dt { "Cached at" }
                        dd { class: "rom-mono", {path.display().to_string()} }
                    }
                }
            }
        }

        // Said once the game is otherwise ready, because that is the moment it
        // becomes the only thing between the user and playing.
        if state.playable {
            p { class: "rom-launch-blocked", role: "alert",
                "This build can't start the emulator yet. Everything else is done — the image is \
                 in your local cache, the core is installed and the settings are resolved — but \
                 the emulation plugin that runs the core is not part of this build."
            }
        }
    }
}

/// The name the cached image is given on disk.
///
/// Three candidates are tried in order and the first usable one wins:
///
/// 1. the server's own filename, from `RomDetail::path_hint` — preferred,
///    because the extension is what tells a core which format it is opening
///    and, for a disc set, what a `.cue` sheet's references resolve against;
/// 2. the game's title with the system's usual extension, which stays
///    recognisable in the cache directory;
/// 3. the content hash, which is 64 hex characters and therefore always
///    usable, so this function cannot come up empty.
///
/// # Why the server's name is checked rather than trusted
///
/// It becomes a path component under the cache root. `emu_romfetch` refuses a
/// name that could escape that root — `..`, a separator, a Windows device name
/// — and refusing is the right thing for it to do, but a refusal there aborts
/// the launch and reads to the user as a storage failure. So the name is
/// checked here first, and a server filename that could not be used falls
/// through to the title instead of stopping the game from running.
fn local_file_name(entry: &RomEntry, path_hint: Option<&str>) -> String {
    // `path_hint` is the *server's* path and carries the server's separators,
    // which need not be this machine's. Splitting on both is what makes a
    // Linux server's path work on a Windows client and the reverse.
    let from_server = path_hint.and_then(|hint| {
        hint.rsplit(['/', '\\'])
            .map(str::trim)
            .find(|segment| !segment.is_empty())
            .and_then(usable_component)
    });
    if let Some(name) = from_server {
        return name;
    }

    let extension = systems::fallback_extension(&entry.system);
    let stem: String = entry
        .title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = stem.trim().trim_matches('_').trim();
    if let Some(name) = usable_component(&format!("{stem}.{extension}")) {
        return name;
    }

    format!("{}.{extension}", entry.content_hash)
}

/// Whether a string can be one path component and survive being read back.
///
/// Deliberately the same rule `emu_romfetch` applies at its own boundary,
/// applied one step earlier so a name that fails it can be replaced rather than
/// becoming an error. The two must agree: a name accepted here and refused
/// there would fail every launch of that game.
fn usable_component(candidate: &str) -> Option<String> {
    let candidate = candidate.trim();
    if candidate.is_empty() || candidate.len() > 200 {
        return None;
    }
    // A leading dot hides the file on Unix; trailing dots and spaces are
    // silently stripped by Windows, leaving a file under a name that no longer
    // matches the index that points at it.
    if candidate.starts_with('.') || candidate.ends_with('.') || candidate.ends_with(' ') {
        return None;
    }
    let rejected = |c: char| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    };
    if candidate.chars().any(rejected) {
        return None;
    }
    // A name with no letter or digit in it — a title that was all punctuation,
    // now all underscores — is unfindable in a directory listing.
    if !candidate.chars().any(char::is_alphanumeric) {
        return None;
    }
    // The DOS device names are still reserved on Windows whatever extension
    // follows them, and this client is not Windows-only.
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = candidate
        .split('.')
        .next()
        .unwrap_or(candidate)
        .to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return None;
    }
    Some(candidate.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, system: RomSystem) -> RomEntry {
        RomEntry {
            id: "11111111-1111-1111-1111-111111111111".to_string(),
            title: title.to_string(),
            system,
            game_id: None,
            region: None,
            size_bytes: 1024,
            content_hash: "a".repeat(64),
            identified: false,
        }
    }

    /// `/games` with no query, or any query other than `cores`, must keep
    /// meaning the library — old links and the nav entry depend on it.
    #[test]
    fn only_tab_cores_opens_the_store() {
        assert_eq!(GamesTab::from_query(""), GamesTab::Library);
        assert_eq!(GamesTab::from_query("library"), GamesTab::Library);
        assert_eq!(GamesTab::from_query("nonsense"), GamesTab::Library);
        assert_eq!(GamesTab::from_query("cores"), GamesTab::Cores);
        assert_eq!(GamesTab::from_query("Cores"), GamesTab::Cores);
        for tab in [GamesTab::Library, GamesTab::Cores] {
            assert_eq!(GamesTab::from_query(&tab.query()), tab);
        }
    }

    /// A Linux server's path has to yield a usable name on a Windows client,
    /// and the reverse, so both separators are split on regardless of host.
    #[test]
    fn the_servers_own_filename_wins_whatever_its_separators() {
        let rom = entry("Chrono Trigger", RomSystem::Snes);
        assert_eq!(
            local_file_name(&rom, Some("/srv/roms/snes/Chrono Trigger.sfc")),
            "Chrono Trigger.sfc"
        );
        assert_eq!(
            local_file_name(&rom, Some(r"D:\ROMs\SNES\Chrono Trigger.sfc")),
            "Chrono Trigger.sfc"
        );
    }

    #[test]
    fn a_missing_hint_falls_back_to_the_title_and_the_systems_extension() {
        let rom = entry("Chrono Trigger", RomSystem::Snes);
        assert_eq!(local_file_name(&rom, None), "Chrono Trigger.sfc");
    }

    /// The name becomes a path component under the cache root, so anything
    /// that could escape it has to be gone before it gets there.
    #[test]
    fn a_title_that_could_escape_the_cache_directory_is_flattened() {
        let rom = entry("../../etc/passwd", RomSystem::Nes);
        let name = local_file_name(&rom, None);
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
        assert!(!name.contains(".."));
    }

    #[test]
    fn a_title_with_nothing_usable_in_it_falls_back_to_the_hash() {
        let rom = entry("///", RomSystem::Nes);
        assert!(local_file_name(&rom, None).starts_with(&"a".repeat(64)));
    }

    /// A hint whose last segment cannot be a filename must not become one, and
    /// must not abort the launch either — the game still has a title to fall
    /// back on.
    #[test]
    fn a_server_name_that_could_not_be_written_falls_through_to_the_title() {
        let rom = entry("Chrono Trigger", RomSystem::Snes);
        for hint in ["/srv/roms/..", "/srv/roms/.", "/srv/roms/.hidden", "   "] {
            assert_eq!(
                local_file_name(&rom, Some(hint)),
                "Chrono Trigger.sfc",
                "{hint} should not have been used as a filename"
            );
        }
    }

    /// Windows still reserves the DOS device names whatever extension follows
    /// them, and a Linux server is free to hand one over.
    #[test]
    fn a_reserved_device_name_is_not_used_on_any_platform() {
        let rom = entry("Chrono Trigger", RomSystem::Snes);
        assert_eq!(
            local_file_name(&rom, Some("/srv/roms/nul.sfc")),
            "Chrono Trigger.sfc"
        );
    }

    /// The last resort has to be usable by construction, or a game with an
    /// awkward title and no server filename could not be cached at all.
    #[test]
    fn a_reserved_title_with_no_server_name_still_yields_a_usable_name() {
        let rom = entry("CON", RomSystem::Nes);
        let name = local_file_name(&rom, None);
        assert!(name.starts_with(&"a".repeat(64)));
        assert!(usable_component(&name).is_some());
    }

    /// The listing's size column is signed because its database column is.
    /// Rendering a negative length is not something this page has to do, but
    /// wrapping one into a colossal unsigned number is something it must not.
    #[test]
    fn a_negative_size_clamps_to_zero_rather_than_wrapping() {
        let summary = RomSummary {
            genres: Vec::new(),
            id: uuid::Uuid::nil(),
            title: "Broken row".to_string(),
            system: RomSystem::Nes,
            game_id: None,
            region: None,
            size_bytes: -1,
            content_hash: "a".repeat(64),
            identified: false,
        };
        assert_eq!(RomEntry::from_summary(&summary).size_bytes, 0);
    }
}
