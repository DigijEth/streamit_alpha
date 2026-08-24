//! Step 1 — pick the server this install talks to.
//!
//! Reuses the two modules that already do this rather than growing a second
//! implementation: `crate::discovery` (a real mDNS/DNS-SD browse for
//! `_streamit._tcp.local.`, which is why this is desktop-only work) and
//! `crate::server_config` (the persisted choice, same JSON file under
//! `dirs::config_dir()` the app has always used). The manual address field
//! is kept as an equal partner, not a fallback for failure: mDNS doesn't
//! cross subnets or most VPNs, and a server reached over the internet will
//! never show up in the list.
//!
//! Servers are listed by the name the server operator set in the server
//! wizard — `crates/server/src/mdns.rs` publishes it as the `name` TXT
//! record, and `discovery` falls back to the DNS-SD instance name if it is
//! missing.

use dioxus::prelude::*;

use crate::discovery::DiscoveredServer;
use crate::server_config::StoredServerConfig;

#[component]
pub fn ServerStep(
    /// The already-stored choice, when the wizard is being resumed rather
    /// than run on a genuinely fresh install.
    current: Option<StoredServerConfig>,
    on_pick: EventHandler<StoredServerConfig>,
) -> Element {
    let mut address = use_signal(|| {
        current
            .as_ref()
            .map(|config| config.base_url.clone())
            .unwrap_or_default()
    });
    let mut error = use_signal(|| None::<String>);
    let mut discovered = use_signal(Vec::<DiscoveredServer>::new);

    // One background browse for as long as this step is mounted. The
    // spawned task owns the `ServiceDaemon`; both drop when the wizard
    // advances and this component unmounts — the same lifetime
    // `pages::connect` relies on.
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

    let mut pick = move |base_url: String, display_name: Option<String>| {
        let trimmed = base_url.trim().trim_end_matches('/').to_string();
        if trimmed.is_empty() {
            error.set(Some("Enter a server address.".to_string()));
            return;
        }
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            error.set(Some("Server address must start with http:// or https://".to_string()));
            return;
        }
        error.set(None);
        on_pick.call(StoredServerConfig { base_url: trimmed, display_name });
    };

    rsx! {
        div { class: "fr-step",
            h2 { "Choose your server" }
            p { class: "fr-step-lead",
                "StreamIt looks for servers on your network automatically. If yours is \
                 somewhere else, type its address instead."
            }

            if let Some(msg) = error.read().as_ref() {
                div { class: "form-error", role: "alert", "{msg}" }
            }

            section { class: "fr-discovered",
                h3 { "On your network" }
                if discovered.read().is_empty() {
                    p { class: "fr-searching", "Searching…" }
                } else {
                    ul { class: "fr-server-list",
                        for server in discovered.read().iter().cloned() {
                            li { key: "{server.address}",
                                button {
                                    r#type: "button",
                                    class: "fr-server-button",
                                    onclick: {
                                        let server = server.clone();
                                        move |_| pick(server.address.clone(), Some(server.name.clone()))
                                    },
                                    span { class: "fr-server-name", "{server.name}" }
                                    span { class: "fr-server-address", "{server.address}" }
                                }
                            }
                        }
                    }
                }
            }

            form {
                class: "fr-manual-form",
                onsubmit: move |evt| {
                    evt.prevent_default();
                    let typed = address.read().clone();
                    pick(typed, None);
                },
                label { r#for: "fr-address", "Server address" }
                input {
                    id: "fr-address",
                    r#type: "text",
                    placeholder: "https://192.168.1.42:8443",
                    value: "{address}",
                    oninput: move |evt| address.set(evt.value()),
                }
                button { r#type: "submit", class: "cs-button", "Connect" }
            }
        }
    }
}
