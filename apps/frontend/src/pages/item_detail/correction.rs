//! Admin-only "Correction" panel embedded in `/item/:id`. Covers all three
//! correction paths from `docs/PHASE1_DESIGN.md`'s "Correction workflow"
//! section, all converging on a refetch-everything strategy after any
//! mutation rather than hand-rolled optimistic updates:
//!
//! - **Pick a different candidate** — `GET /items/{id}/matches` rendered as
//!   a list with a Select button per candidate (`POST
//!   /items/{id}/matches/{matchId}/select`).
//! - **Manual provider search** — a small form hitting `POST
//!   /items/{id}/matches/search`; results are already-persisted
//!   `provider_matches` rows per the design doc, so they render through the
//!   exact same candidate-card-with-Select-button path as the stored list.
//! - **Direct field edit** — `FieldEditRow` per editable field, PATCHing
//!   `/items/{id}/fields/{field}` with a lock checkbox (checked by default,
//!   matching the backend's lock-by-default rule).
//!
//! Also surfaces the field history audit log (`GET /items/{id}/history`)
//! and the item-level lock/unlock convenience toggle (`/items/{id}/lock`,
//! `/unlock`).
//!
//! **wasm32 (web) only.** Correcting metadata is a server-administration
//! action, not something the desktop client app should ever offer — same
//! reasoning/mechanism as `pages::admin` and `pages::watch`'s web-only
//! player. Gated at the `mod correction;` declaration in `item_detail/mod.rs`
//! so this file isn't compiled into the desktop build at all.

use api_types::{
    ArtworkType, ManualMatchSearchRequest, MediaItemDetail, MediaItemType,
    MetadataFieldHistoryEntry, PatchFieldRequest, ProviderMatch,
};
use dioxus::prelude::*;
use uuid::Uuid;

use crate::auth::use_auth;

#[component]
pub fn CorrectionPanel(item_id: String, on_changed: EventHandler<()>) -> Element {
    let auth = use_auth();

    let mut detail_resource = use_resource({
        let item_id = item_id.clone();
        move || {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            async move { client.get_item(item_id).await }
        }
    });

    let mut matches_resource = use_resource({
        let item_id = item_id.clone();
        move || {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            async move { client.list_matches(item_id).await }
        }
    });

    let mut history_resource = use_resource({
        let item_id = item_id.clone();
        move || {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            async move { client.list_history(item_id).await }
        }
    });

    // Which providers can actually answer a search. Typing a provider key by
    // hand let a user pick `tvdb` (no search implemented) or `omdb` (no API
    // key), both of which fail with an error that reads like the feature is
    // broken. The server now reports usability per provider, so only workable
    // ones are offered.
    let providers_resource = use_resource(move || {
        let client = auth.client.read().clone();
        async move { client.admin_providers().await }
    });

    // What to search as. Defaults to the item's own type, but must be
    // overridable: a TV movie filed in a show library ("Babylon 5 S00M01 The
    // Gathering") is catalogued by the providers as a MOVIE, so searching it
    // as a show finds nothing and the entry can never be corrected. That was
    // reported as "the correction field doesn't work".
    let mut search_type = use_signal(|| None::<MediaItemType>);

    let mut manual_results = use_signal(Vec::<ProviderMatch>::new);
    let mut manual_error = use_signal(|| None::<String>);
    let mut manual_pending = use_signal(|| false);
    let mut source_key = use_signal(|| "tmdb".to_string());
    let mut query = use_signal(String::new);
    let mut year_input = use_signal(String::new);
    let mut lock_pending = use_signal(|| false);

    // Re-fetch everything this panel (and, via `on_changed`, the parent's
    // header) shows after any mutation — one strategy shared by all three
    // correction paths and the lock toggle instead of a bespoke optimistic
    // update per action.
    let mut refresh_all = move || {
        detail_resource.restart();
        matches_resource.restart();
        history_resource.restart();
        on_changed.call(());
    };

    let item_type: Option<MediaItemType> = detail_resource
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|d: &MediaItemDetail| d.item.item_type);
    let locked: Option<bool> = detail_resource
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|d: &MediaItemDetail| d.item.locked);

    let select_match = {
        let item_id = item_id.clone();
        move |match_id: Uuid| {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            spawn(async move {
                if client.select_match(item_id, match_id).await.is_ok() {
                    refresh_all();
                }
            });
        }
    };

    let toggle_lock = {
        let item_id = item_id.clone();
        move |_| {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            let currently_locked = locked.unwrap_or(false);
            spawn(async move {
                lock_pending.set(true);
                let result = if currently_locked {
                    client.unlock_item(item_id).await.map(|_| ())
                } else {
                    client.lock_item(item_id).await.map(|_| ())
                };
                if result.is_ok() {
                    refresh_all();
                }
                lock_pending.set(false);
            });
        }
    };

    let do_manual_search = {
        let item_id = item_id.clone();
        move |evt: FormEvent| {
            evt.prevent_default();
            let Some(item_type) = item_type else {
                manual_error.set(Some("Item metadata hasn't loaded yet.".to_string()));
                return;
            };
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            let req = ManualMatchSearchRequest {
                source_key: source_key.read().clone(),
                query: query.read().clone(),
                year: year_input.read().parse::<i32>().ok(),
                item_type: search_type.read().unwrap_or(item_type),
            };
            spawn(async move {
                manual_pending.set(true);
                manual_error.set(None);
                match client.manual_search(item_id, &req).await {
                    Ok(resp) => manual_results.set(resp.candidates),
                    Err(err) => manual_error.set(Some(err.to_string())),
                }
                manual_pending.set(false);
            });
        }
    };

    // Only providers that are configured, actually implement search, and
    // handle this item's type. A picker offering anything else is a control
    // that cannot work.
    let wanted_type = match &*detail_resource.read() {
        Some(Ok(detail)) => Some(detail.item.item_type),
        _ => None,
    };
    let usable_providers: Vec<String> = match &*providers_resource.read() {
        Some(Ok(json)) => json
            .get("metadata_providers")
            .and_then(|value| value.as_array())
            .map(|entries| {
                entries
                    .iter()
                    .filter(|entry| {
                        entry
                            .get("configured")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                            && entry
                                .get("can_search")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false)
                            && match wanted_type {
                                Some(item_type) => entry
                                    .get("supports")
                                    .and_then(|v| v.as_array())
                                    .map(|kinds| {
                                        kinds.iter().any(|kind| {
                                            kind.as_str() == Some(item_type_token(item_type))
                                        })
                                    })
                                    .unwrap_or(true),
                                None => true,
                            }
                    })
                    .filter_map(|entry| {
                        entry.get("key").and_then(|v| v.as_str()).map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    // Keep the selection on something that exists.
    if !usable_providers.is_empty() && !usable_providers.contains(&source_key.read().clone()) {
        source_key.set(usable_providers[0].clone());
    }

    rsx! {
        section { class: "correction-panel",
            h2 { "Correction (admin)" }

            div { class: "item-lock-toggle",
                button {
                    disabled: *lock_pending.read(),
                    onclick: toggle_lock,
                    if locked.unwrap_or(false) { "Unlock item" } else { "Lock item" }
                }
                span { class: "item-lock-hint",
                    " Locking an item skips it entirely on rescans, independent of the per-field locks below."
                }
            }

            section { class: "candidate-matches",
                h3 { "Candidate matches" }
                {match &*matches_resource.read() {
                    None => rsx! { p { class: "loading", "Loading candidates…" } },
                    Some(Err(err)) => {
                        let msg = err.to_string();
                        rsx! { p { class: "error", "Failed to load candidates: {msg}" } }
                    }
                    Some(Ok(candidates)) if candidates.is_empty() => rsx! {
                        p { class: "empty", "No candidates on file yet — try a manual search below." }
                    },
                    Some(Ok(candidates)) => rsx! {
                        div { class: "candidate-list",
                            for m in candidates.iter() {
                                {render_candidate(m, select_match.clone())}
                            }
                        }
                    },
                }}
            }

            section { class: "manual-search",
                h3 { "Manual provider search" }
                form { onsubmit: do_manual_search,
                    select {
                        class: "manual-source",
                        value: "{source_key}",
                        onchange: move |e| source_key.set(e.value()),
                        if usable_providers.is_empty() {
                            option { value: "", disabled: true,
                                "No provider is configured for this item"
                            }
                        }
                        for key in usable_providers.iter() {
                            option { value: "{key}", "{key}" }
                        }
                    }
                    select {
                        class: "manual-type",
                        title: "What to search as. A TV movie inside a show library has to be searched as a movie.",
                        onchange: move |e| {
                            search_type.set(match e.value().as_str() {
                                "movie" => Some(MediaItemType::Movie),
                                "show" => Some(MediaItemType::Show),
                                "season" => Some(MediaItemType::Season),
                                "episode" => Some(MediaItemType::Episode),
                                "game" => Some(MediaItemType::Game),
                                _ => None,
                            });
                        },
                        option { value: "", "Same as this item" }
                        option { value: "movie", "Movie" }
                        option { value: "show", "Show" }
                        option { value: "season", "Season" }
                        option { value: "episode", "Episode" }
                        option { value: "game", "Game" }
                    }
                    input {
                        class: "manual-query",
                        placeholder: "Search title",
                        value: "{query}",
                        oninput: move |e| query.set(e.value()),
                    }
                    input {
                        class: "manual-year",
                        placeholder: "Year (optional)",
                        value: "{year_input}",
                        oninput: move |e| year_input.set(e.value()),
                    }
                    button { r#type: "submit", disabled: *manual_pending.read(), "Search" }
                }
                if let Some(err) = &*manual_error.read() {
                    p { class: "error", "{err}" }
                }
                if !manual_results.read().is_empty() {
                    div { class: "candidate-list manual-results",
                        for m in manual_results.read().iter() {
                            {render_candidate(m, select_match.clone())}
                        }
                    }
                }
            }

            section { class: "field-edit",
                h3 { "Edit fields" }
                {match &*detail_resource.read() {
                    None => rsx! { p { class: "loading", "Loading fields…" } },
                    Some(Err(err)) => {
                        let msg = err.to_string();
                        rsx! { p { class: "error", "Failed to load fields: {msg}" } }
                    }
                    Some(Ok(detail)) => {
                        let item = &detail.item;
                        rsx! {
                            div { class: "field-editors",
                                FieldEditRow {
                                    key: "title:{item.title}",
                                    item_id: item_id.clone(),
                                    field_name: "title",
                                    label: "Title",
                                    initial_value: item.title.clone(),
                                    kind: FieldKind::Text,
                                    on_saved: move |_| refresh_all(),
                                }
                                FieldEditRow {
                                    key: "sort_title:{item.sort_title:?}",
                                    item_id: item_id.clone(),
                                    field_name: "sort_title",
                                    label: "Sort title",
                                    initial_value: item.sort_title.clone().unwrap_or_default(),
                                    kind: FieldKind::Text,
                                    on_saved: move |_| refresh_all(),
                                }
                                FieldEditRow {
                                    key: "overview:{item.overview:?}",
                                    item_id: item_id.clone(),
                                    field_name: "overview",
                                    label: "Overview",
                                    initial_value: item.overview.clone().unwrap_or_default(),
                                    kind: FieldKind::LongText,
                                    on_saved: move |_| refresh_all(),
                                }
                                FieldEditRow {
                                    key: "year:{item.year:?}",
                                    item_id: item_id.clone(),
                                    field_name: "year",
                                    label: "Year",
                                    initial_value: item.year.map(|y| y.to_string()).unwrap_or_default(),
                                    kind: FieldKind::Number,
                                    on_saved: move |_| refresh_all(),
                                }
                                FieldEditRow {
                                    key: "runtime_minutes:{item.runtime_minutes:?}",
                                    item_id: item_id.clone(),
                                    field_name: "runtime_minutes",
                                    label: "Runtime (minutes)",
                                    initial_value: item.runtime_minutes.map(|r| r.to_string()).unwrap_or_default(),
                                    kind: FieldKind::Number,
                                    on_saved: move |_| refresh_all(),
                                }
                            }
                        }
                    }
                }}
            }

            section { class: "field-history",
                h3 { "Field history" }
                {match &*history_resource.read() {
                    None => rsx! { p { class: "loading", "Loading history…" } },
                    Some(Err(err)) => {
                        let msg = err.to_string();
                        rsx! { p { class: "error", "Failed to load history: {msg}" } }
                    }
                    Some(Ok(entries)) if entries.is_empty() => rsx! {
                        p { class: "empty", "No field changes recorded yet." }
                    },
                    Some(Ok(entries)) => rsx! {
                        table { class: "history-table",
                            thead {
                                tr {
                                    th { "Field" }
                                    th { "Change" }
                                    th { "Old value" }
                                    th { "New value" }
                                    th { "Source" }
                                    th { "When" }
                                }
                            }
                            tbody {
                                for entry in entries.iter() {
                                    {render_history_row(entry)}
                                }
                            }
                        }
                    },
                }}
            }
        }
    }
}

/// One candidate card — used for both the stored candidate list and a
/// manual search's (already-persisted) results, since both follow the same
/// select flow. Plain function rather than `#[component]`: `ProviderMatch`
/// isn't `PartialEq` (see `api-types`), which a `#[component]`'s generated
/// `Props` would require.
fn render_candidate(m: &ProviderMatch, on_select: impl Fn(Uuid) + 'static) -> Element {
    let poster = m
        .normalized
        .artwork_urls
        .iter()
        .find(|a| a.image_type == ArtworkType::Poster)
        .map(|a| a.url.clone());
    let confidence_pct = (m.confidence * 100.0).round() as i32;
    let match_id = m.id;

    rsx! {
        div {
            class: if m.is_selected { "candidate-card selected" } else { "candidate-card" },
            if let Some(poster) = &poster {
                img { class: "candidate-poster", src: "{poster}", alt: "" }
            } else {
                div { class: "candidate-poster-placeholder" }
            }
            div { class: "candidate-info",
                div { class: "candidate-title",
                    "{m.normalized.title}"
                    if let Some(y) = m.normalized.year {
                        " ({y})"
                    }
                }
                div { class: "candidate-meta", "{m.source_key} · {confidence_pct}% confidence" }
            }
            if m.is_selected {
                span { class: "candidate-selected-badge", "Selected" }
            } else {
                button { class: "candidate-select", onclick: move |_| on_select(match_id), "Select" }
            }
        }
    }
}

/// Plain function for the same reason as `render_candidate`:
/// `MetadataFieldHistoryEntry` isn't `PartialEq`.
fn render_history_row(entry: &MetadataFieldHistoryEntry) -> Element {
    let old_value = entry
        .old_value
        .as_ref()
        .map(|v| v.to_string())
        .unwrap_or_else(|| "—".to_string());
    let new_value = entry
        .new_value
        .as_ref()
        .map(|v| v.to_string())
        .unwrap_or_else(|| "—".to_string());
    let source = entry.source_key.clone().unwrap_or_else(|| "—".to_string());
    let change_kind = format!("{:?}", entry.change_kind);
    let when = format_dt(&entry.changed_at);

    rsx! {
        tr {
            td { "{entry.field_name}" }
            td { "{change_kind}" }
            td { class: "history-value", "{old_value}" }
            td { class: "history-value", "{new_value}" }
            td { "{source}" }
            td { "{when}" }
        }
    }
}

/// `time`'s `OffsetDateTime` doesn't implement `Display` under this
/// workspace's enabled feature set (no `formatting` feature) — this builds
/// a plain `YYYY-MM-DD HH:MM` string from the always-available component
/// accessors instead.
fn format_dt(dt: &time::OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute()
    )
}

#[derive(Clone, Copy, PartialEq)]
enum FieldKind {
    Text,
    LongText,
    Number,
}

/// One editable metadata field: an input (or textarea for long text), a
/// lock checkbox (checked by default — matches the backend's lock-by-default
/// rule for manual edits), and a Save button that `PATCH`es
/// `/items/{id}/fields/{field}`.
#[component]
fn FieldEditRow(
    item_id: String,
    field_name: &'static str,
    label: &'static str,
    initial_value: String,
    kind: FieldKind,
    on_saved: EventHandler<()>,
) -> Element {
    let auth = use_auth();
    let mut value = use_signal(|| initial_value.clone());
    let mut lock = use_signal(|| true);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let save = move |_| {
        let raw = value.read().clone();
        let trimmed = raw.trim();
        let parsed: Result<serde_json::Value, String> = match kind {
            FieldKind::Text | FieldKind::LongText => {
                if trimmed.is_empty() {
                    Ok(serde_json::Value::Null)
                } else {
                    Ok(serde_json::Value::String(trimmed.to_string()))
                }
            }
            FieldKind::Number => {
                if trimmed.is_empty() {
                    Ok(serde_json::Value::Null)
                } else {
                    match trimmed.parse::<i64>() {
                        Ok(n) => Ok(serde_json::Value::Number(n.into())),
                        Err(_) => Err("Must be a whole number.".to_string()),
                    }
                }
            }
        };

        match parsed {
            Ok(json_value) => {
                let client = auth.client.read().clone();
                let item_id = item_id.clone();
                let do_lock = *lock.read();
                spawn(async move {
                    saving.set(true);
                    error.set(None);
                    let req = PatchFieldRequest { value: json_value, lock: do_lock };
                    match client.patch_field(item_id, field_name, &req).await {
                        Ok(_) => on_saved.call(()),
                        Err(err) => error.set(Some(err.to_string())),
                    }
                    saving.set(false);
                });
            }
            Err(msg) => error.set(Some(msg)),
        }
    };

    rsx! {
        div { class: "field-edit-row",
            label { class: "field-label", "{label}" }
            if matches!(kind, FieldKind::LongText) {
                textarea {
                    class: "field-input",
                    value: "{value}",
                    oninput: move |e| value.set(e.value()),
                }
            } else {
                input {
                    class: "field-input",
                    r#type: if matches!(kind, FieldKind::Number) { "number" } else { "text" },
                    value: "{value}",
                    oninput: move |e| value.set(e.value()),
                }
            }
            label { class: "field-lock-toggle",
                input {
                    r#type: "checkbox",
                    checked: *lock.read(),
                    onchange: move |e| lock.set(e.checked()),
                }
                "Lock"
            }
            button { class: "field-save", disabled: *saving.read(), onclick: save, "Save" }
            if let Some(err) = &*error.read() {
                span { class: "field-error", "{err}" }
            }
        }
    }
}

/// The token `GET /admin/providers` uses for each item type.
fn item_type_token(item_type: MediaItemType) -> &'static str {
    match item_type {
        MediaItemType::Movie => "movie",
        MediaItemType::Show => "show",
        MediaItemType::Season => "season",
        MediaItemType::Episode => "episode",
        MediaItemType::Game => "game",
    }
}
