//! The games this machine already has, from the PC storefronts.
//!
//! Separate from the ROM library above it because the two are nothing alike:
//! a ROM is streamed from the server and run in an emulator this app hosts,
//! while these are already installed locally and are started by handing their
//! own storefront a URL. Only the shelf they appear on is shared.
//!
//! Hidden unless the user turns it on. Reading the storefronts' install
//! manifests is not something to start doing to someone's machine
//! uninvited — see `client_prefs::ClientPrefs::local_game_library`.

use dioxus::prelude::*;

use crate::client_prefs;

#[component]
pub fn InstalledGamesSection() -> Element {
    let enabled = use_signal(|| client_prefs::load().local_game_library);

    // Scanning reads a few dozen small files, so it runs once when the section
    // mounts rather than on every render.
    let report = use_resource(move || async move {
        if !*enabled.read() {
            return None;
        }
        Some(local_games::scan())
    });

    if !*enabled.read() {
        return rsx! { Fragment {} };
    }

    rsx! {
        section { class: "installed-games",
            h2 { class: "rom-group-heading", "Installed on this PC" }
            {match &*report.read() {
                None => rsx! { p { class: "loading", "Looking for installed games…" } },
                Some(None) => rsx! { Fragment {} },
                Some(Some(report)) if report.games.is_empty() => rsx! {
                    div { class: "rom-empty",
                        p { "No installed games found." }
                        p { class: "rom-empty-hint",
                            "Steam, GOG, Epic and the other stores are checked in their "
                            "usual install locations. Nothing needs configuring — if a "
                            "store is installed, its games are read from its own records."
                        }
                    }
                },
                Some(Some(report)) => rsx! {
                    div { class: "rom-grid installed-grid",
                        for game in report.games.iter() {
                            button {
                                key: "{game.platform:?}-{game.app_id}",
                                class: "grid-tile rom-tile installed-tile",
                                r#type: "button",
                                title: "Launch through {game.platform.label()}",
                                onclick: {
                                    let url = game.launch_url.clone();
                                    move |_| {
                                        // Handed to the storefront rather than
                                        // run directly: DRM and anti-cheat
                                        // commonly refuse a direct launch, and
                                        // the store handles updates, cloud
                                        // saves and its own overlay.
                                        if let Err(err) = open::that(&url) {
                                            tracing::warn!(%url, %err, "could not launch");
                                        }
                                    }
                                },
                                span { class: "rom-tile-title", "{game.title}" }
                                span { class: "rom-tile-system", "{game.platform.label()}" }
                            }
                        }
                    }
                }
            }}
        }
    }
}
