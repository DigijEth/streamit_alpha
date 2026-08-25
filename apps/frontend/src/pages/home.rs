//! `/` — home: static hero + Continue Watching (pinned) + Recently Added /
//! genre / My List rows. See `docs/FRONTEND_DESIGN.md`'s "Home screen"
//! section and `docs/PHASE1_DESIGN.md`'s "User-agency features":
//!
//! - The hero is static (no autoplaying trailer/audio — nothing on this
//!   page ever autoplays video, regardless of the preference below) and
//!   shows the top Continue Watching item, with a visible "Previews:
//!   on"/"off" indicator reflecting `user_preferences.hero_previews_enabled`
//!   (default `false`).
//! - Continue Watching (`GET /me/watch-state`, `client_api::list_watch_state`)
//!   is pinned above every other row; each tile's remove button calls
//!   `DELETE /me/watch-state/{itemId}` (`delete_watch_state`) — clears the
//!   row entirely, not a client-side hide.
//! - Every other row is drag-reorderable; the order persists to
//!   `user_preferences.home_row_order` via `PATCH /me/preferences`
//!   (`patch_preferences`) on drop.
//!
//! Recently Added and the "genre" row are both built from plain per-library
//! `GET /items?library_id=...` pages (`list_items` /
//! `ListItemsParams::by_library`) — see the comment on `load_home_data` for
//! why (no recency ordering or genre/tag filter exists on the browse API
//! yet). My List comes from `GET /me/watchlist` (`list_watchlist`), each
//! entry joined with its item's title/poster via `GET /items/{id}`
//! (`WatchlistEntry`/`WatchState` only carry `media_item_id`, same join
//! `pages::my_list`/`pages::watched` already do).

use std::collections::HashMap;

use api_types::{
    AddToWatchlistRequest, MediaItem, MediaItemSummary, UpdatePreferencesRequest,
    UserPreferences, WatchStatus,
};
use client_api::{ApiClient, ListItemsParams};
use dioxus::prelude::*;
use uuid::Uuid;

use crate::auth::use_auth;
use crate::components::{MediaRow, MediaTile};
use crate::playback::{start_playback_and_navigate, PlaybackHandoff};
use crate::route::Route;

/// A poster-card's worth of display data. `MediaItemSummary`/`MediaItem`
/// both carry more than this; only what the tile/hero actually render.
#[derive(Clone, PartialEq)]
struct RowItem {
    id: Uuid,
    title: String,
    year: Option<i32>,
    poster_path: Option<String>,
    /// Carried so the home screen can build genre rows out of what it already
    /// fetched, instead of asking the server once per genre.
    genres: Vec<String>,
}

impl From<&MediaItemSummary> for RowItem {
    fn from(item: &MediaItemSummary) -> Self {
        Self {
            id: item.id,
            title: item.title.clone(),
            year: item.year,
            poster_path: item.primary_poster_path.clone(),
            genres: item.genres.clone(),
        }
    }
}

impl From<&MediaItem> for RowItem {
    fn from(item: &MediaItem) -> Self {
        Self {
            id: item.id,
            title: item.title.clone(),
            year: item.year,
            poster_path: item.primary_poster_path.clone(),
            // `MediaItem` carries no genres — only the listing summary does,
            // and this conversion is used for Continue Watching, which is not
            // grouped by genre.
            genres: Vec::new(),
        }
    }
}

#[derive(Clone, PartialEq)]
struct ContinueWatchingItem {
    item: RowItem,
    /// 0.0-100.0, approximated from `playback_position_ms` over the item's
    /// `runtime_minutes` (no per-file duration lookup on this pass) — `None`
    /// when the item has no runtime to divide by.
    progress_percent: Option<f64>,
}

/// One draggable row. `id` is the stable identifier persisted in
/// `home_row_order` — `"recently_added"`, `"my_list"`, or `"library:{uuid}"`
/// for a per-library row.
#[derive(Clone, PartialEq)]
struct HomeRow {
    id: String,
    title: String,
    items: Vec<RowItem>,
}

#[derive(Clone, PartialEq)]
struct HeroData {
    id: Uuid,
    title: String,
    year: Option<i32>,
    overview: Option<String>,
    backdrop_path: Option<String>,
    /// `true` when sourced from the top Continue Watching item (shows
    /// "Resume" instead of "Play" and a progress bar).
    resuming: bool,
    progress_percent: Option<f64>,
}

#[derive(Clone, PartialEq)]
struct HomeData {
    hero: Option<HeroData>,
    continue_watching: Vec<ContinueWatchingItem>,
    rows: Vec<HomeRow>,
}

async fn load_home_data(client: &ApiClient) -> Result<HomeData, String> {
    // Continue Watching, My List, and the per-library rows are three
    // independent top-level reads — none needs another's result — so fetch
    // all three concurrently instead of one after another.
    let (watch_states, watchlist_entries, libraries) = futures::join!(
        client.list_watch_state(),
        client.list_watchlist(),
        client.list_libraries(),
    );
    // `list_watch_state` already excludes watched items server-side
    // (`WatchStateRepository::list_continue_watching`); Abandoned gets its
    // own page per FRONTEND_DESIGN.md's "Library & recap" section, so filter
    // those out here too, then most-recently-played first.
    let mut watch_states = watch_states.map_err(|err| err.to_string())?;
    let watchlist_entries = watchlist_entries.map_err(|err| err.to_string())?;
    let libraries = libraries.map_err(|err| err.to_string())?;
    watch_states.retain(|state| state.status == WatchStatus::InProgress);
    watch_states.sort_by(|a, b| b.last_played_at.cmp(&a.last_played_at));

    // Each state's item detail is an independent read too — fetched
    // concurrently, with order preserved by `join_all` so hero-picking
    // ("first state whose item resolved") and display order still match
    // what the old sequential loop produced.
    let watch_details = futures::future::join_all(
        watch_states.iter().map(|state| client.get_item(state.media_item_id)),
    )
    .await;

    let mut continue_watching = Vec::with_capacity(watch_states.len());
    let mut hero = None;
    for (state, detail) in watch_states.iter().zip(watch_details) {
        // An item can be deleted/rescanned out from under a stale
        // watch_state row — skip it rather than failing the whole page
        // over one 404 (same defensive join `pages::watched` uses).
        let Ok(detail) = detail else { continue };
        let progress_percent = detail.item.runtime_minutes.and_then(|minutes| {
            let total_ms = f64::from(minutes) * 60_000.0;
            (total_ms > 0.0).then(|| {
                (state.playback_position_ms as f64 / total_ms * 100.0).clamp(0.0, 100.0)
            })
        });
        if hero.is_none() {
            hero = Some(HeroData {
                id: detail.item.id,
                title: detail.item.title.clone(),
                year: detail.item.year,
                overview: detail.item.overview.clone(),
                backdrop_path: detail.item.primary_backdrop_path.clone(),
                resuming: true,
                progress_percent,
            });
        }
        continue_watching
            .push(ContinueWatchingItem { item: RowItem::from(&detail.item), progress_percent });
    }

    // My List: same "independent per-entry reads" shape as Continue
    // Watching above.
    let my_list_details = futures::future::join_all(
        watchlist_entries.iter().map(|entry| client.get_item(entry.media_item_id)),
    )
    .await;
    let mut my_list_items = Vec::with_capacity(watchlist_entries.len());
    for detail in my_list_details {
        if let Ok(detail) = detail {
            my_list_items.push(RowItem::from(&detail.item));
        }
    }

    // Recently Added + one row per library. `list_items` has no recency
    // ordering and no genre/tag filter (genres live in
    // `metadata_field_values`, never denormalized onto `MediaItemSummary` —
    // see `crates/api-types/src/media_item.rs`), so both "Recently Added"
    // and the "genre" row are built from plain per-library browse pages —
    // the closest honest stand-in the current browse/list API supports. A
    // later agent can swap these for real recency/genre queries once the
    // backend grows them. One request per library, also independent of one
    // another, so fetched concurrently.
    let library_pages = futures::future::join_all(libraries.iter().map(|library| {
        let params = ListItemsParams::by_library(library.id).page_size(20);
        async move { client.list_items(&params).await }
    }))
    .await;
    let mut library_rows = Vec::with_capacity(libraries.len());
    for (library, page) in libraries.iter().zip(library_pages) {
        let page = page.map_err(|err| err.to_string())?;
        library_rows.push(HomeRow {
            id: format!("library:{}", library.id),
            title: library.name.clone(),
            items: page.items.iter().map(RowItem::from).collect(),
        });
    }

    // Genre rows, built from what the libraries already returned rather than
    // from extra requests. Grouping is what makes a large library browsable —
    // a flat "everything in this library" row stops being useful past a
    // screenful — and the listing API now carries genres, so this is a
    // regrouping of data already in hand.
    let all_items: Vec<RowItem> = library_rows
        .iter()
        .flat_map(|row| row.items.iter().cloned())
        .collect();
    let mut genre_rows = genre_rows_from(&all_items);

    let mut rows = Vec::with_capacity(library_rows.len() + genre_rows.len() + 2);
    if let Some(first) = library_rows.first() {
        rows.push(HomeRow {
            id: "recently_added".to_string(),
            title: "Recently Added".to_string(),
            items: first.items.clone(),
        });
    }
    rows.extend(library_rows);
    rows.append(&mut genre_rows);
    rows.push(HomeRow {
        id: "my_list".to_string(),
        title: "My List".to_string(),
        items: my_list_items,
    });

    // No Continue Watching history yet (fresh account/library) — fall back
    // to the first title in the first non-empty row so the hero isn't
    // blank.
    if hero.is_none() {
        if let Some(item) = rows.iter().flat_map(|row| row.items.first()).next() {
            if let Ok(detail) = client.get_item(item.id).await {
                hero = Some(HeroData {
                    id: detail.item.id,
                    title: detail.item.title.clone(),
                    year: detail.item.year,
                    overview: detail.item.overview.clone(),
                    backdrop_path: detail.item.primary_backdrop_path.clone(),
                    resuming: false,
                    progress_percent: None,
                });
            }
        }
    }

    Ok(HomeData { hero, continue_watching, rows })
}

/// Applies the user's stored drag order to the row ids actually present
/// this load: known ids keep their stored relative order, anything new (a
/// library added since the order was last saved) is appended at the end
/// instead of vanishing.
fn reconcile_row_order(stored: &[String], current: &[String]) -> Vec<String> {
    let mut ordered: Vec<String> =
        stored.iter().filter(|id| current.contains(id)).cloned().collect();
    for id in current {
        if !ordered.contains(id) {
            ordered.push(id.clone());
        }
    }
    ordered
}

/// Moves `moved` to sit directly before `target` in `order` — the
/// drag-and-drop reorder applied on drop.
fn move_before(order: &mut Vec<String>, moved: &str, target: &str) {
    let Some(from) = order.iter().position(|id| id == moved) else { return };
    let item = order.remove(from);
    let to = order.iter().position(|id| id == target).unwrap_or(order.len());
    order.insert(to, item);
}

fn spawn_remove_watch_state(
    client: Signal<ApiClient>,
    mut home_resource: Resource<Result<HomeData, String>>,
    item_id: Uuid,
) {
    spawn(async move {
        let api = client.read().clone();
        let _ = api.delete_watch_state(item_id).await;
        home_resource.restart();
    });
}

fn spawn_remove_from_watchlist(
    client: Signal<ApiClient>,
    mut home_resource: Resource<Result<HomeData, String>>,
    item_id: Uuid,
) {
    spawn(async move {
        let api = client.read().clone();
        let _ = api.remove_from_watchlist(item_id).await;
        home_resource.restart();
    });
}

fn spawn_add_to_watchlist(
    client: Signal<ApiClient>,
    mut home_resource: Resource<Result<HomeData, String>>,
    item_id: Uuid,
) {
    spawn(async move {
        let api = client.read().clone();
        let _ = api.add_to_watchlist(&AddToWatchlistRequest { media_item_id: item_id }).await;
        home_resource.restart();
    });
}

/// Shared by every `MediaTile`'s `on_play` on this page — starts a playback
/// session for `item_id` and navigates straight to the player. See
/// `crate::playback`'s doc comment for why the session hand-off works this
/// way. Errors surface via `play_error`, the same single-status-message
/// pattern `pages::item_detail::episodes`'s Shuffle Play uses.
fn spawn_play(
    client: Signal<ApiClient>,
    handoff: PlaybackHandoff,
    nav: dioxus_router::Navigator,
    mut play_error: Signal<Option<String>>,
    item_id: Uuid,
) {
    spawn(async move {
        let api = client.read().clone();
        play_error.set(None);
        if let Err(err) = start_playback_and_navigate(&api, item_id, handoff, &nav).await {
            play_error.set(Some(err));
        }
    });
}

fn spawn_persist_row_order(
    client: Signal<ApiClient>,
    mut preferences: Signal<UserPreferences>,
    order: Vec<String>,
) {
    spawn(async move {
        let api = client.read().clone();
        let mut values = HashMap::new();
        values.insert("home_row_order".to_string(), serde_json::json!(order));
        if let Ok(updated) = api.patch_preferences(&UpdatePreferencesRequest { values }).await {
            preferences.set(updated);
        }
    });
}

#[component]
fn HomeHero(hero: Option<HeroData>, previews_enabled: bool) -> Element {
    let Some(hero) = hero else {
        return rsx! {
            section { class: "home-hero home-hero-empty",
                h1 { "Welcome to StreamIt" }
                p { "Nothing to show yet — add a library to get started." }
            }
        };
    };

    let previews_label = if previews_enabled { "on" } else { "off" };
    let backdrop_style = hero
        .backdrop_path
        .as_ref()
        .map(|path| {
            format!(
                "background-image: linear-gradient(180deg, rgba(10,11,15,0.2) 0%, rgba(10,11,15,0.95) 100%), url('{path}')"
            )
        })
        .unwrap_or_default();
    let item_route = Route::ItemDetail { id: hero.id.to_string() };
    let play_label = if hero.resuming { "▶ Resume" } else { "▶ Play" };

    rsx! {
        section { class: "home-hero", style: "{backdrop_style}",
            div { class: "home-hero-content",
                span { class: "home-hero-badge", "Previews: {previews_label}" }
                h1 { class: "home-hero-title", "{hero.title}" }
                if let Some(year) = hero.year {
                    span { class: "home-hero-year", "{year}" }
                }
                if let Some(overview) = hero.overview.as_ref() {
                    p { class: "home-hero-overview", "{overview}" }
                }
                div { class: "home-hero-actions",
                    Link { class: "home-hero-play", to: item_route.clone(), "{play_label}" }
                    Link { class: "home-hero-info", to: item_route, "ⓘ More info" }
                }
                if let Some(pct) = hero.progress_percent {
                    div { class: "home-hero-progress",
                        div {
                            class: "home-hero-progress-fill",
                            style: "width: {pct.clamp(0.0, 100.0)}%",
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn HomePage() -> Element {
    let auth = use_auth();
    let client_signal = auth.client;
    let nav = use_navigator();
    let handoff = crate::playback::use_playback_handoff();
    let play_error = use_signal(|| None::<String>);

    let home_resource = use_resource(move || {
        let client = client_signal.read().clone();
        async move { load_home_data(&client).await }
    });

    // Local drag order, seeded from `user_preferences.home_row_order` once
    // the row set is known (library rows aren't known until `home_resource`
    // resolves), then mutated directly on drop — this signal is what both
    // render order and drag persistence read from.
    let mut row_order = use_signal(Vec::<String>::new);
    let mut dragging_row = use_signal(|| None::<String>);

    use_effect(move || {
        // `.peek()` (not `.read()`): this only seeds the order once, it
        // must not itself react to `row_order` changing.
        if row_order.peek().is_empty() {
            if let Some(Ok(data)) = &*home_resource.read() {
                let stored: Vec<String> = auth
                    .user_preferences
                    .read()
                    .values
                    .get("home_row_order")
                    .and_then(|value| serde_json::from_value(value.clone()).ok())
                    .unwrap_or_default();
                let current: Vec<String> = data.rows.iter().map(|row| row.id.clone()).collect();
                row_order.set(reconcile_row_order(&stored, &current));
            }
        }
    });

    let hero_previews_enabled = auth
        .user_preferences
        .read()
        .values
        .get("hero_previews_enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    rsx! {
        div { class: "page page-home",
            {match &*home_resource.read() {
                None => rsx! { p { class: "page-loading", "Loading…" } },
                Some(Err(err)) => rsx! {
                    p { class: "page-error", "Couldn't load your home page: {err}" }
                },
                Some(Ok(data)) => rsx! {
                    HomeHero { hero: data.hero.clone(), previews_enabled: hero_previews_enabled }

                    if let Some(msg) = &*play_error.read() {
                        p { class: "error", "{msg}" }
                    }

                    div { class: "home-rows",
                        if !data.continue_watching.is_empty() {
                            MediaRow { title: "Continue Watching".to_string(), pinned: true,
                                for cw in data.continue_watching.iter().cloned() {
                                    MediaTile {
                                        key: "{cw.item.id}",
                                        id: cw.item.id,
                                        title: cw.item.title.clone(),
                                        year: cw.item.year,
                                        poster_path: cw.item.poster_path.clone(),
                                        progress_percent: cw.progress_percent,
                                        remove_label: Some("Remove from Continue Watching".to_string()),
                                        on_remove: move |_| spawn_remove_watch_state(client_signal, home_resource, cw.item.id),
                                        on_play: move |_| spawn_play(client_signal, handoff, nav, play_error, cw.item.id),
                                    }
                                }
                            }
                        }

                        for row_id in row_order.read().iter().cloned() {
                            if let Some(row) = data.rows.iter().find(|row| row.id == row_id).cloned() {
                                if !row.items.is_empty() {
                                    MediaRow {
                                        key: "{row.id}",
                                        title: row.title.clone(),
                                        dragging: dragging_row.read().as_deref() == Some(row.id.as_str()),
                                        ondragstart: {
                                            let row_id = row.id.clone();
                                            move |_| dragging_row.set(Some(row_id.clone()))
                                        },
                                        ondragend: move |_| dragging_row.set(None),
                                        ondrop: {
                                            let target_id = row.id.clone();
                                            move |_| {
                                                if let Some(dragged) = dragging_row.write().take() {
                                                    if dragged != target_id {
                                                        let mut order = row_order.read().clone();
                                                        move_before(&mut order, &dragged, &target_id);
                                                        row_order.set(order.clone());
                                                        spawn_persist_row_order(client_signal, auth.user_preferences, order);
                                                    }
                                                }
                                            }
                                        },
                                        for item in row.items.iter().cloned() {
                                            if row.id == "my_list" {
                                                MediaTile {
                                                    key: "{item.id}",
                                                    id: item.id,
                                                    title: item.title.clone(),
                                                    year: item.year,
                                                    poster_path: item.poster_path.clone(),
                                                    progress_percent: None,
                                                    remove_label: Some("Remove from My List".to_string()),
                                                    on_remove: move |_| spawn_remove_from_watchlist(client_signal, home_resource, item.id),
                                                    on_play: move |_| spawn_play(client_signal, handoff, nav, play_error, item.id),
                                                }
                                            } else {
                                                MediaTile {
                                                    key: "{item.id}",
                                                    id: item.id,
                                                    title: item.title.clone(),
                                                    year: item.year,
                                                    poster_path: item.poster_path.clone(),
                                                    progress_percent: None,
                                                    on_add_to_list: move |_| spawn_add_to_watchlist(client_signal, home_resource, item.id),
                                                    on_play: move |_| spawn_play(client_signal, handoff, nav, play_error, item.id),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            }}
        }
    }
}

/// One row per genre, ordered by how much of the library carries it.
///
/// A title with several genres appears in each of them, which is the point:
/// someone browsing "Science Fiction" wants everything that qualifies, not
/// only what a single primary-genre field happened to record.
///
/// Genres with only one or two titles are dropped — a row of one poster is
/// noise, and a library freshly scanned with no metadata yet would otherwise
/// produce dozens of them.
fn genre_rows_from(items: &[RowItem]) -> Vec<HomeRow> {
    use std::collections::BTreeMap;

    const MIN_TITLES_FOR_A_ROW: usize = 3;

    let mut by_genre: BTreeMap<String, Vec<RowItem>> = BTreeMap::new();
    for item in items {
        for genre in &item.genres {
            let genre = genre.trim();
            if genre.is_empty() {
                continue;
            }
            by_genre
                .entry(genre.to_string())
                .or_default()
                .push(item.clone());
        }
    }

    let mut rows: Vec<HomeRow> = by_genre
        .into_iter()
        .filter(|(_, items)| items.len() >= MIN_TITLES_FOR_A_ROW)
        .map(|(genre, items)| HomeRow {
            id: format!("genre:{genre}"),
            title: genre,
            items,
        })
        .collect();

    // Largest first: the genres someone actually has most of are the ones
    // worth putting near the top.
    rows.sort_by(|a, b| b.items.len().cmp(&a.items.len()).then(a.title.cmp(&b.title)));
    rows
}
