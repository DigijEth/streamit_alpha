//! The gear button on a title's detail page and the panel behind it: this
//! title's own playback preferences, overriding the ones on `/settings`.
//!
//! **Why a per-title layer exists at all.** The global preferences are about
//! *this machine and this link* ("cap me at 4 Mbps away from home"); a
//! per-title override is about *one piece of media* ("this one is a
//! subtitled foreign-language film", "this concert film is the one thing I
//! want at full bitrate"). Folding the second into the first would mean
//! re-setting a global preference before and after every such title, which
//! is exactly the friction this avoids.
//!
//! Written straight to the preferences file on every change — no Save
//! button. The panel is a small set of dropdowns with an explicit
//! "inherit" option in each, so there is no half-entered state a Save could
//! protect, and the next thing the user does is press Play, which reads the
//! file back (see `crate::playback::client_capabilities`).
//!
//! Desktop-only; `mod.rs` renders a do-nothing stub on wasm32 instead, the
//! same compile-time component swap `CorrectionSection` uses in the other
//! direction.

use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::client_prefs::{self, ClientPrefs, StreamingPrefs};
use crate::components::StreamingPrefsForm;

#[component]
pub fn ItemPrefsPanel(item_id: String, open_externally: bool) -> Element {
    let auth = use_auth();

    // Opened by the header's gear menu: "Transcode" and "Audio settings" both
    // lead here, because this panel IS the per-title transcode configuration.
    let mut open = use_signal(|| false);
    if open_externally && !*open.read() {
        open.set(true);
    }
    let mut prefs = use_signal(client_prefs::load);
    let mut save_error = use_signal(|| None::<String>);

    // Same best-effort read as the settings page: admin-gated, and a `403`
    // only costs us the ability to *display* the server's defaults next to
    // the inherit options — never the ability to set or clear an override.
    let server_settings = use_resource(move || {
        let client = auth.client.read().clone();
        async move { client.get_streaming_settings().await.ok() }
    });
    let server_defaults = server_settings.read().clone().flatten().unwrap_or_default();

    let layer = prefs.read().per_item.get(&item_id).cloned().unwrap_or_default();
    let has_override = !layer.is_empty();

    // The layer *below* this one is the user's own global preferences
    // resolved against the server — which is exactly `resolve` with no item
    // layer, so the "Use my settings (…)" wording on each row shows what
    // would actually happen if this title inherited.
    let below = client_prefs::resolve(&server_defaults, &prefs.read().global, None);

    let mut persist = move |next: ClientPrefs| match client_prefs::save(&next) {
        Ok(()) => {
            save_error.set(None);
            prefs.set(next);
        }
        Err(err) => save_error.set(Some(err)),
    };

    rsx! {
        div { class: "cs-item-prefs",
            button {
                r#type: "button",
                class: if has_override { "cs-gear-button has-override" } else { "cs-gear-button" },
                "aria-expanded": if *open.read() { "true" } else { "false" },
                title: "Playback settings for this title",
                onclick: move |_| {
                    let next = !*open.read();
                    open.set(next);
                },
                span { class: "cs-gear-glyph", "aria-hidden": "true", "\u{2699}" }
                span { class: "cs-gear-label",
                    {if has_override { "Playback settings (customised)" } else { "Playback settings" }}
                }
            }

            if *open.read() {
                div { class: "cs-card cs-item-prefs-panel",
                    div { class: "cs-card-heading",
                        h2 { "Just for this title" }
                        if has_override {
                            button {
                                r#type: "button",
                                class: "cs-button cs-button-quiet",
                                onclick: {
                                    let item_id = item_id.clone();
                                    move |_| {
                                        let mut next = prefs.read().clone();
                                        next.per_item.remove(&item_id);
                                        persist(next);
                                    }
                                },
                                "Reset to my settings"
                            }
                        }
                    }
                    p { class: "cs-pref-hint",
                        "Anything left inheriting follows your own playback settings, which in \
                         turn follow the server's."
                    }

                    if let Some(msg) = save_error.read().as_ref() {
                        div { class: "form-error", role: "alert", "Couldn't save: {msg}" }
                    }

                    StreamingPrefsForm {
                        layer: layer.clone(),
                        below: below.clone(),
                        layer_source: client_prefs::PrefSource::Item,
                        inherit_from: "my settings".to_string(),
                        id_prefix: "cs-item".to_string(),
                        on_change: {
                            let item_id = item_id.clone();
                            move |next_layer: StreamingPrefs| {
                                let mut next = prefs.read().clone();
                                // An override that inherits everything is
                                // dropped rather than stored: leaving an
                                // empty entry behind would keep this title
                                // listed as "customised" on the settings
                                // page forever.
                                if next_layer.is_empty() {
                                    next.per_item.remove(&item_id);
                                } else {
                                    next.per_item.insert(item_id.clone(), next_layer);
                                }
                                persist(next);
                            }
                        },
                    }
                }
            }
        }
    }
}
