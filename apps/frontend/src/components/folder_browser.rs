//! In-app folder picker, backing every "Browse…" button in the app.
//!
//! A browser can't hand back a real OS path from a native file dialog
//! (deliberately sandboxed), and even on the desktop build the path that
//! matters is one on the *server's* filesystem, not this machine's — so
//! this walks the server's own filesystem via
//! `GET /admin/system/browse-directory` instead, the same pattern
//! Sonarr/Radarr/similar self-hosted apps use.
//!
//! Lives here rather than inside `pages::admin::libraries` (where it was
//! originally written) because the first-run setup wizard needs exactly the
//! same picker for its media-directories step. Two copies would have been
//! two behaviours to keep in sync — and the wizard's whole promise for that
//! step is that the user never types a path by hand, which only holds if
//! it's this same component.

use dioxus::prelude::*;

use crate::auth::use_auth;

/// One entry in a `GET /admin/system/browse-directory` response's
/// `directories` array.
#[derive(Clone, PartialEq)]
struct BrowseEntry {
    name: String,
    path: String,
}

/// `on_select` fires with the chosen absolute path; `on_close` fires on
/// Cancel. After a successful select the caller's own `on_select` handler
/// is expected to close it.
#[component]
pub fn FolderBrowser(on_select: EventHandler<String>, on_close: EventHandler<()>) -> Element {
    let auth = use_auth();

    let mut current_path = use_signal(String::new);
    let mut parent_path = use_signal(|| None::<String>);
    let mut entries = use_signal(Vec::<BrowseEntry>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);

    let mut navigate_to = move |path: String| {
        let client = auth.client.read().clone();
        loading.set(true);
        error.set(None);
        spawn(async move {
            match client.browse_directory(&path).await {
                Ok(body) => {
                    current_path.set(
                        body.get("current_path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    );
                    parent_path.set(
                        body.get("parent_path").and_then(|v| v.as_str()).map(str::to_string),
                    );
                    let dirs = body
                        .get("directories")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    entries.set(
                        dirs.into_iter()
                            .filter_map(|entry| {
                                let name = entry.get("name")?.as_str()?.to_string();
                                let path = entry.get("path")?.as_str()?.to_string();
                                Some(BrowseEntry { name, path })
                            })
                            .collect(),
                    );
                }
                Err(err) => error.set(Some(err.to_string())),
            }
            loading.set(false);
        });
    };

    use_effect(move || navigate_to(String::new()));

    rsx! {
        div { class: "modal-overlay",
            div { class: "modal folder-browser-modal",
                h2 { "Select a folder" }
                div { class: "folder-browser-path",
                    if current_path.read().is_empty() { "This computer" } else { "{current_path.read()}" }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "banner banner-error", "{err}" }
                }
                if *loading.read() {
                    p { class: "loading", "Loading…" }
                } else {
                    div { class: "folder-browser-list",
                        if let Some(parent) = parent_path.read().clone() {
                            button {
                                r#type: "button",
                                class: "folder-browser-entry folder-browser-up",
                                onclick: move |_| navigate_to(parent.clone()),
                                "⬆ Up"
                            }
                        }
                        for entry in entries.read().iter().cloned() {
                            button {
                                r#type: "button",
                                key: "{entry.path}",
                                class: "folder-browser-entry",
                                onclick: {
                                    let path = entry.path.clone();
                                    move |_| navigate_to(path.clone())
                                },
                                "📁 {entry.name}"
                            }
                        }
                    }
                }
                div { class: "folder-browser-actions",
                    button { r#type: "button", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        r#type: "button",
                        disabled: current_path.read().is_empty(),
                        onclick: move |_| on_select.call(current_path.read().clone()),
                        "Select this folder"
                    }
                }
            }
        }
    }
}
