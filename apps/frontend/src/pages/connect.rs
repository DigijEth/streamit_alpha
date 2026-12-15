//! First-launch "connect to server" screen — shown before `/login` (indeed
//! before the router mounts at all) whenever no server has been chosen yet.
//! Gated at the app root (`crate::app::App`), which checks
//! `server_config::load()` once the same way `AuthContext`'s own session
//! state gates `crate::layout::AppShell` one level down: check once, render
//! this instead of anything else when the check fails, rather than letting
//! any route (deep link, back button, a bookmarked `/watch/...`) reach a
//! screen that would try to talk to a server nobody's picked yet.
//!
//! **Desktop build:** auto-discovers servers on the LAN via mDNS/DNS-SD
//! (`crate::discovery`, browsing for `_streamit._tcp.local.`) and renders
//! any found as a pickable list — name + address, both read from the
//! resolved record's TXT properties (see that module's doc comment for the
//! exact contract). One click there fills in and submits the manual field
//! below.
//!
//! **Web build:** browsers have no raw-mDNS API at all (`discovery`'s own
//! doc comment explains why that module's real implementation is
//! desktop-only), so nothing ever calls into it — the `discovered` signal
//! below simply never gets populated on that target, and the "found on
//! your network" section never renders (its visibility is driven purely by
//! that signal being non-empty, not by a `#[cfg]` in this file). Every
//! build, both targets, always renders the manual "enter server address"
//! field — the one path guaranteed to work everywhere, and the *only*
//! path on web.
//!
//! Once a server is chosen (picked from the list, or typed + submitted),
//! this persists it (`server_config::save`) and repoints the shared
//! `AuthContext` client at it (`ApiClient::set_base_url`) before calling
//! `on_connected`. `crate::app::App` flips its gate on that callback and
//! mounts the router, which lands on the normal `/setup`-or-`/login` flow
//! exactly as if a server had always been configured.

use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::discovery::DiscoveredServer;
use crate::server_config::{self, StoredServerConfig};

#[component]
pub fn ConnectPage(on_connected: EventHandler<()>) -> Element {
    let mut auth = use_auth();
    let mut address = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);

    // Populated only on the desktop build (see module doc comment) — stays
    // permanently empty on web, which is exactly what keeps the
    // "found on your network" section below from ever rendering there
    // without needing a `#[cfg]` inside the `rsx!` itself. `mut` is only
    // actually needed where `.write()` gets called, in the desktop-only
    // effect just below — hence the target-split declaration, rather than
    // an unconditional `mut` the web build would warn is unused.
    #[cfg(not(target_arch = "wasm32"))]
    let mut discovered = use_signal(Vec::<DiscoveredServer>::new);
    #[cfg(target_arch = "wasm32")]
    let discovered = use_signal(Vec::<DiscoveredServer>::new);

    // Desktop only: kick off a background mDNS browse once, on mount. The
    // spawned task keeps running (and the `ServiceDaemon` it owns keeps
    // listening) until this component unmounts — a server gets picked and
    // `app::App` swaps this whole page out for the router — at which point
    // Dioxus cancels the task and the daemon drops with it.
    #[cfg(not(target_arch = "wasm32"))]
    use_effect(move || {
        spawn(async move {
            let _ = crate::discovery::browse(move |server| {
                let mut list = discovered.write();
                if !list.iter().any(|existing| existing.address == server.address) {
                    list.push(server);
                }
            })
            .await;
        });
    });

    let mut connect_to = move |base_url: String, display_name: Option<String>| {
        let trimmed = base_url.trim().trim_end_matches('/').to_string();
        if trimmed.is_empty() {
            error.set(Some("Enter a server address.".to_string()));
            return;
        }
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            error.set(Some(
                "Server address must start with http:// or https://".to_string(),
            ));
            return;
        }

        let config = StoredServerConfig {
            base_url: trimmed.clone(),
            display_name,
        };
        if let Err(err) = server_config::save(&config) {
            error.set(Some(format!("Couldn't save server choice: {err}")));
            return;
        }

        auth.client.write().set_base_url(trimmed);
        error.set(None);
        on_connected.call(());
    };

    rsx! {
        div { class: "page page-connect",
            div { class: "connect-card",
                h1 { "Connect to your StreamIt server" }
                p { class: "connect-subtitle",
                    "First launch — pick a server found on your network, or enter its address."
                }

                if let Some(msg) = error.read().as_ref() {
                    div { class: "form-error", role: "alert", "{msg}" }
                }

                if !discovered.read().is_empty() {
                    section { class: "connect-discovered",
                        h2 { "Found on your network" }
                        ul { class: "connect-discovered-list",
                            for server in discovered.read().iter().cloned() {
                                li { key: "{server.address}", class: "connect-discovered-row",
                                    button {
                                        r#type: "button",
                                        class: "connect-discovered-button",
                                        onclick: {
                                            let server = server.clone();
                                            move |_| connect_to(server.address.clone(), Some(server.name.clone()))
                                        },
                                        span { class: "connect-discovered-name", "{server.name}" }
                                        span { class: "connect-discovered-address", "{server.address}" }
                                    }
                                }
                            }
                        }
                    }
                }

                form {
                    class: "connect-form",
                    onsubmit: move |evt| {
                        evt.prevent_default();
                        connect_to(address.read().clone(), None);
                    },

                    label { r#for: "connect-address", "Server address" }
                    input {
                        id: "connect-address",
                        r#type: "text",
                        placeholder: "https://192.168.1.42:8080",
                        autofocus: true,
                        value: "{address}",
                        oninput: move |evt| address.set(evt.value()),
                    }

                    button { r#type: "submit", "Connect" }
                }
            }
        }
    }
}
