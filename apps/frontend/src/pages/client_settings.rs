//! `/settings` — this desktop install's own streaming preferences, plus the
//! server/trust status the first-run wizard established.
//!
//! Not an admin page and deliberately not near one: `/admin/streaming` sets
//! what the *server* does for everybody, this sets what *this machine's*
//! player asks for. The two are layered, not alternatives, which is why
//! every control here can also say "use the server default" and shows what
//! that default currently is (`components::StreamingPrefsForm`).
//!
//! **The server defaults are fetched best-effort.**
//! `GET /admin/settings/streaming` is `AdminUser`-gated, so a non-admin
//! profile on a multi-user server gets a `403`. That is not an error worth
//! blocking this page over — the preferences below still work, since an
//! unset preference is resolved by the *server* at playback time, not here
//! (see `client_prefs`'s module doc). When the fetch fails, the page says
//! the shown defaults are the built-in ones rather than the live server
//! values, instead of quietly displaying a guess as fact.
//!
//! Desktop-only: `route.rs` only declares this route for
//! `#[cfg(not(target_arch = "wasm32"))]`, because playback (and therefore a
//! playback preference) only exists in the desktop app.

use api_types::StreamingSettings;
use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::client_prefs::{self, ClientPrefs, StreamingPrefs};
use crate::components::StreamingPrefsForm;
use crate::server_config;
use crate::trust;

#[component]
pub fn ClientSettingsPage() -> Element {
    let auth = use_auth();

    let mut prefs = use_signal(client_prefs::load);
    let mut save_error = use_signal(|| None::<String>);

    // Best-effort, per this module's doc comment. `Ok(settings)` is the live
    // server state; `Err(message)` means "showing built-in defaults, and
    // here's why we couldn't read the real ones".
    let server_settings = use_resource(move || {
        let client = auth.client.read().clone();
        async move {
            client
                .get_streaming_settings()
                .await
                .map_err(|err| err.to_string())
        }
    });

    // Read once on mount rather than re-derived per render: neither the
    // stored server choice nor the pinned certificate can change while this
    // page is on screen (both are written by the first-run wizard, which
    // runs before the router mounts at all).
    let stored_server = use_hook(server_config::load);
    let pinned = use_hook(|| {
        stored_server
            .as_ref()
            .and_then(|config| trust::pinned_fingerprint(&config.base_url))
    });

    let server_defaults: StreamingSettings = server_settings
        .read()
        .as_ref()
        .and_then(|result| result.as_ref().ok().cloned())
        .unwrap_or_default();
    let server_read_error: Option<String> = server_settings
        .read()
        .as_ref()
        .and_then(|result| result.as_ref().err().cloned());
    let loading_defaults = server_settings.read().is_none();

    // The layer below this page's own is the server's, and nothing else —
    // so the "use server default (…)" wording on each row shows the server's
    // value rather than echoing back whatever this page already set.
    let below = client_prefs::resolve(&server_defaults, &StreamingPrefs::default(), None);

    let mut persist = move |next: ClientPrefs| {
        match client_prefs::save(&next) {
            Ok(()) => {
                save_error.set(None);
                prefs.set(next);
            }
            // Keep the in-memory value unchanged on failure: showing the
            // new selection next to "couldn't save" would tell the user
            // their choice took effect when the next launch will disagree.
            Err(err) => save_error.set(Some(err)),
        }
    };

    let overrides: Vec<String> = prefs.read().per_item.keys().cloned().collect();

    rsx! {
        div { class: "page page-client-settings cs-page",
            header { class: "cs-page-header",
                h1 { "Playback settings" }
                p { class: "cs-page-subtitle",
                    "How this device plays your library. Anything left on "
                    em { "use server default" }
                    " follows the server, so it keeps up when the server's settings change."
                }
            }

            section { class: "cs-section",
                h2 { "Network" }
                label { class: "cs-toggle",
                    input {
                        r#type: "checkbox",
                        checked: prefs.read().http3_experimental,
                        onchange: move |evt| {
                            let mut next = prefs.read().clone();
                            next.http3_experimental = evt.checked();
                            match client_prefs::save(&next) {
                                Ok(()) => { prefs.set(next); save_error.set(None); }
                                Err(err) => save_error.set(Some(err)),
                            }
                        },
                    }
                    span { "Use HTTP/3 for video (experimental)" }
                }
                p { class: "cs-hint",
                    "Streams video over QUIC when the server has HTTP/3 turned on, which copes better with "
                    "Wi-Fi and internet connections that lose packets. If it can't connect, playback uses "
                    "HTTPS as usual. Applies to direct play; transcoded video always uses HTTPS."
                }
            }

            section { class: "cs-section",

                h2 { "Games" }

                label { class: "cs-toggle",

                    input {

                        r#type: "checkbox",

                        checked: prefs.read().local_game_library,

                        onchange: move |evt| {

                            let mut next = prefs.read().clone();

                            next.local_game_library = evt.checked();

                            match client_prefs::save(&next) {

                                Ok(()) => { prefs.set(next); save_error.set(None); }

                                Err(err) => save_error.set(Some(err)),

                            }

                        },

                    }

                    span { "Add local game library" }

                }

                p { class: "cs-hint",

                    "Lists the games already installed on this PC — Steam, GOG, Epic and "

                    "the others — alongside your ROMs, and launches them through their own "

                    "store. Nothing to configure: each store's own install records are read "

                    "from its usual location."

                }

            }


            if let Some(msg) = save_error.read().as_ref() {
                div { class: "form-error cs-save-error", role: "alert",
                    "Couldn't save your preferences: {msg}"
                }
            }

            section { class: "cs-card cs-server-card",
                h2 { "This server" }
                if let Some(config) = stored_server.as_ref() {
                    dl { class: "cs-facts",
                        div { class: "cs-fact",
                            dt { "Name" }
                            dd { {config.display_name.clone().unwrap_or_else(|| "—".to_string())} }
                        }
                        div { class: "cs-fact",
                            dt { "Address" }
                            dd { class: "cs-mono", "{config.base_url}" }
                        }
                        div { class: "cs-fact",
                            dt { "Certificate" }
                            dd {
                                if let Some(fingerprint) = pinned.as_ref() {
                                    span { class: "cs-mono cs-fingerprint", "{fingerprint}" }
                                    p { class: "cs-pref-hint",
                                        "Pinned on this device. If it ever changes you'll be \
                                         warned before anything connects."
                                    }
                                } else {
                                    span { class: "cs-muted", "Not encrypted — nothing pinned." }
                                }
                            }
                        }
                    }
                } else {
                    p { class: "cs-muted", "No server stored for this install." }
                }
            }

            section { class: "cs-card",
                div { class: "cs-card-heading",
                    h2 { "My preferences" }
                    if loading_defaults {
                        span { class: "cs-muted", "Reading the server's defaults…" }
                    }
                }
                if let Some(msg) = server_read_error.as_ref() {
                    p { class: "cs-inherit-warning", role: "status",
                        "Couldn't read this server's defaults ({msg}), so the "
                        em { "use server default" }
                        " options below show StreamIt's built-in defaults instead. Your own \
                         choices still apply exactly as shown; anything left inheriting is \
                         still decided by the server when you press play."
                    }
                }

                StreamingPrefsForm {
                    layer: prefs.read().global.clone(),
                    below: below.clone(),
                    layer_source: client_prefs::PrefSource::Client,
                    inherit_from: "server default".to_string(),
                    id_prefix: "cs-global".to_string(),
                    on_change: move |next_layer: StreamingPrefs| {
                        let mut next = prefs.read().clone();
                        next.global = next_layer;
                        persist(next);
                    },
                }
            }

            section { class: "cs-card",
                div { class: "cs-card-heading",
                    h2 { "Per-title overrides" }
                    if !overrides.is_empty() {
                        button {
                            r#type: "button",
                            class: "cs-button cs-button-quiet",
                            onclick: move |_| {
                                let mut next = prefs.read().clone();
                                next.per_item.clear();
                                persist(next);
                            },
                            "Clear all"
                        }
                    }
                }
                if overrides.is_empty() {
                    p { class: "cs-muted",
                        "None yet. Use the gear on any title's page to change these settings \
                         for that title alone."
                    }
                } else {
                    ul { class: "cs-override-list",
                        for item_id in overrides.iter().cloned() {
                            OverrideRow {
                                key: "{item_id}",
                                item_id: item_id.clone(),
                                on_clear: move |id: String| {
                                    let mut next = prefs.read().clone();
                                    next.per_item.remove(&id);
                                    persist(next);
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

/// One row of the per-title override list. Its own component purely so each
/// row can fetch its own title independently — the preferences file stores
/// item ids (a title can be renamed by a metadata refresh; an id can't), and
/// a list of bare UUIDs would be unusable for deciding what to clear.
#[component]
fn OverrideRow(item_id: String, on_clear: EventHandler<String>) -> Element {
    let auth = use_auth();
    let title = use_resource({
        let item_id = item_id.clone();
        move || {
            let client = auth.client.read().clone();
            let item_id = item_id.clone();
            async move { client.get_item(&item_id).await.ok().map(|detail| detail.item.title) }
        }
    });

    // A title that can't be fetched (deleted from the library, server
    // unreachable) still has to be clearable, so the id stands in rather
    // than the row disappearing.
    let label = title
        .read()
        .clone()
        .flatten()
        .unwrap_or_else(|| item_id.clone());

    rsx! {
        li { class: "cs-override-row",
            span { class: "cs-override-title", "{label}" }
            button {
                r#type: "button",
                class: "cs-button cs-button-quiet",
                onclick: {
                    let item_id = item_id.clone();
                    move |_| on_clear.call(item_id.clone())
                },
                "Reset to my settings"
            }
        }
    }
}
