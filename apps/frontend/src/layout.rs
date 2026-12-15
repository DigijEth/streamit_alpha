//! Shared chrome for every authenticated, non-player route (`crate::route`'s
//! `#[layout(AppShell)]` block): a persistent top nav — Home / Movies /
//! Shows / My List / Watched, a search box, and a profile menu with an
//! admin link (admins only, wasm32/web builds only — see `AdminMenuEntry`
//! below) and a logout action — plus the auth gate itself. A caller with no
//! session sees nothing behind this layout; they are redirected to `/login`
//! before any page content underneath it renders. Mirrors
//! `pages::admin::layout::AdminLayout`'s `is_admin` gate one level up: this
//! one only requires *a* session, not an admin one.
//!
//! Wraps `/admin/*` too on wasm32/web builds (nested inside `AdminLayout`'s
//! own sub-nav, per `route.rs`), so logout and the rest of the app stay one
//! click away even while in the admin area — `/admin/*` doesn't exist as a
//! route at all on desktop (see `route.rs`'s doc comment), same "server
//! administration is not a client-app concern" reasoning as everywhere else
//! it's cfg-gated out. `/watch/:sessionId` and `/login`/`/setup` deliberately
//! sit outside this layout in `route.rs` — the player wants an unobstructed,
//! chrome-free viewport, and login/setup are exactly the pages a logged-out
//! caller needs to be able to reach.

use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::pages::WindowControls;
use crate::route::Route;

const BRAND_MARK: Asset = asset!("/assets/streamit-mark.svg");

#[component]
pub fn AppShell() -> Element {
    let mut auth = use_auth();
    let nav = use_navigator();

    // Same pattern as `AdminLayout`: check on every render (not just
    // mount), so a session that ends while this layout is already mounted
    // (logout in another tab, a future token-expiry handler) still bounces
    // the caller instead of leaving stale page content on screen.
    use_effect(move || {
        if !auth.is_authenticated() {
            nav.replace(Route::Login {});
        }
    });

    if !auth.is_authenticated() {
        return rsx! { Fragment {} };
    }

    let mut profile_menu_open = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    // Palette override. `Theme::System` (the default) deliberately emits no
    // attribute at all, leaving the stylesheet's `prefers-color-scheme`
    // rules to follow the OS — see `crate::theme`.
    let mut theme = use_signal(crate::theme::load);
    let username = auth.current_user.read().as_ref().map(|user| user.username.clone());
    let is_admin = *auth.is_admin.read();

    let mut submit_search = move || {
        let value = search_query.read().trim().to_string();
        if !value.is_empty() {
            profile_menu_open.set(false);
            nav.push(Route::Search { q: value });
        }
    };

    rsx! {
        div {
            class: "theme-root",
            // Omitted entirely for `System`, which is what lets the
            // stylesheet's media query keep control in that case.
            "data-theme": theme.read().attribute(),

        div { class: "app-shell",
            header { class: "top-nav",
                Link { class: "top-nav-brand", to: Route::Home {},
                    img { class: "top-nav-brand-mark", src: BRAND_MARK, alt: "" }
                    span { class: "top-nav-brand-word",
                        "Stream"
                        span { class: "top-nav-brand-word-accent", "It" }
                    }
                }

                nav { class: "top-nav-links",
                    Link { class: "top-nav-link", to: Route::Home {}, "Home" }
                    Link { class: "top-nav-link", to: Route::BrowseMovies {}, "Movies" }
                    Link { class: "top-nav-link", to: Route::BrowseTv {}, "Shows" }
                    GamesNavLink {}
                    ChannelsNavLink {}
                    Link { class: "top-nav-link", to: Route::MyList {}, "My List" }
                    Link { class: "top-nav-link", to: Route::Watched {}, "Watched" }
                }

                form {
                    class: "top-nav-search",
                    onsubmit: move |evt| {
                        evt.prevent_default();
                        submit_search();
                    },
                    input {
                        r#type: "search",
                        placeholder: "Search titles…",
                        value: "{search_query}",
                        oninput: move |evt| search_query.set(evt.value()),
                    }
                    button { r#type: "submit", "Search" }
                }

                button {
                    r#type: "button",
                    class: "top-nav-theme-toggle",
                    title: "Theme: {theme.read().label()}",
                    "aria-label": "Theme: {theme.read().label()}",
                    onclick: move |_| {
                        let next = theme.read().next();
                        theme.set(next);
                        crate::theme::save(next);
                    },
                    {theme.read().icon()}
                }

                WindowControls {}

                div { class: "top-nav-profile",
                    button {
                        class: "top-nav-profile-toggle",
                        r#type: "button",
                        onclick: move |_| {
                            let open = *profile_menu_open.read();
                            profile_menu_open.set(!open);
                        },
                        {username.clone().unwrap_or_else(|| "Account".to_string())}
                        " \u{25be}"
                    }
                    if *profile_menu_open.read() {
                        div { class: "top-nav-profile-menu", role: "menu",
                            Link {
                                class: "top-nav-profile-menu-item",
                                to: Route::Account {},
                                onclick: move |_| profile_menu_open.set(false),
                                "Account"
                            }
                            SettingsMenuEntry {
                                on_navigate: move |_| profile_menu_open.set(false),
                            }
                            ControllerMenuEntry {
                                on_navigate: move |_| profile_menu_open.set(false),
                            }
                            AdminMenuEntry {
                                is_admin,
                                on_navigate: move |_| profile_menu_open.set(false),
                            }
                            button {
                                class: "top-nav-profile-menu-item",
                                r#type: "button",
                                onclick: move |_| {
                                    profile_menu_open.set(false);
                                    auth.clear_session();
                                    nav.push(Route::Login {});
                                },
                                "Log out"
                            }
                        }
                    }
                }
            }

            div { class: "app-shell-content",
                Outlet::<Route> {}
            }
        }
        }
    }
}

/// The top nav's "My Games" entry, next to Movies and Shows because a ROM library
/// is a library like the others rather than a mode the app switches into.
///
/// Two full implementations picked by target, the same compile-time component
/// swap as `SettingsMenuEntry` below and for the same reason:
/// `Route::RomLibrary` is declared `#[cfg(not(target_arch = "wasm32"))]`
/// (emulation runs in the desktop app), so on wasm32 there is no variant to
/// name and a runtime check could not compile.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn GamesNavLink() -> Element {
    rsx! {
        Link { class: "top-nav-link", to: Route::RomLibrary { tab: String::new() }, "My Games" }
    }
}

#[cfg(target_arch = "wasm32")]
#[component]
fn GamesNavLink() -> Element {
    // The web build has a games section too now — browse-only, since a
    // browser cannot launch anything, but the library itself is server-side
    // and there was no reason to hide it from the admin UI.
    rsx! {
        Link { class: "top-nav-link", to: Route::RomLibrary {}, "My Games" }
    }
}

/// The top nav's "Channels" entry. Desktop-only, like `Route::Channels`;
/// the web build renders nothing.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn ChannelsNavLink() -> Element {
    rsx! {
        Link { class: "top-nav-link", to: Route::Channels {}, "Channels" }
    }
}

#[cfg(target_arch = "wasm32")]
#[component]
fn ChannelsNavLink() -> Element {
    rsx! {}
}

/// The profile menu's "Playback settings" entry. Same compile-time
/// component swap as `AdminMenuEntry` below and for the mirror-image reason:
/// `Route::ClientSettings` is declared `#[cfg(not(target_arch = "wasm32"))]`
/// (playback, and therefore a playback preference, only exists in the
/// desktop app), so a runtime check couldn't compile on web — the variant
/// isn't there to name.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn SettingsMenuEntry(on_navigate: EventHandler<()>) -> Element {
    rsx! {
        Link {
            class: "top-nav-profile-menu-item",
            to: Route::ClientSettings {},
            onclick: move |_| on_navigate.call(()),
            "Playback settings"
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[component]
fn SettingsMenuEntry(on_navigate: EventHandler<()>) -> Element {
    let _ = on_navigate;
    rsx! { Fragment {} }
}

/// The profile menu's "Controllers" entry, beside the playback settings
/// because both are this install's own preferences rather than the server's.
///
/// Shown unconditionally on desktop rather than only when a controller is
/// plugged in: the screen is also where the input backend and raw-HID access
/// are chosen, and a menu entry that appears and disappears with a USB cable
/// is one a player cannot find twice. Same compile-time component swap as
/// `SettingsMenuEntry` above, and for the same reason —
/// `Route::ControllerSettings` is declared
/// `#[cfg(not(target_arch = "wasm32"))]`, so on wasm32 there is no variant to
/// name and a runtime check could not compile.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn ControllerMenuEntry(on_navigate: EventHandler<()>) -> Element {
    rsx! {
        Link {
            class: "top-nav-profile-menu-item",
            to: Route::ControllerSettings {},
            onclick: move |_| on_navigate.call(()),
            "Controllers"
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[component]
fn ControllerMenuEntry(on_navigate: EventHandler<()>) -> Element {
    let _ = on_navigate;
    rsx! { Fragment {} }
}

/// The profile menu's "Admin" entry. Two full implementations picked by
/// target — same "swap the whole component at compile time" pattern as
/// `pages::watch::WatchPage` — rather than a `#[cfg]` inside the `rsx!`
/// tree itself (this codebase's own stated preference; see
/// `pages::connect`'s doc comment on its `discovered` signal for why).
/// **wasm32 (web) only** for real content: `Route::AdminOverview` (and the
/// rest of `/admin/*`) doesn't exist as a route at all on desktop (see
/// `route.rs`'s doc comment), so this can't just check `is_admin` at
/// runtime there — the desktop build gets the do-nothing stub below
/// instead, and no "Admin" entry exists in that binary regardless of
/// account privilege.
#[cfg(target_arch = "wasm32")]
#[component]
fn AdminMenuEntry(is_admin: bool, on_navigate: EventHandler<()>) -> Element {
    if !is_admin {
        return rsx! { Fragment {} };
    }
    rsx! {
        Link {
            class: "top-nav-profile-menu-item",
            to: Route::AdminOverview {},
            onclick: move |_| on_navigate.call(()),
            "Admin"
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[component]
fn AdminMenuEntry(is_admin: bool, on_navigate: EventHandler<()>) -> Element {
    let _ = (is_admin, on_navigate);
    rsx! { Fragment {} }
}
