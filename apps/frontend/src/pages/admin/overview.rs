//! `/admin` — admin landing page (health + provider status at a glance).
//! Backs onto `GET /api/v1/admin/health` and `GET /api/v1/admin/providers`
//! (`client_api::ApiClient::admin_health` / `admin_providers`), plus
//! `list_libraries` / `list_users` for the two count tiles — both already
//! have their own full management pages (`admin/libraries.rs`,
//! `admin/users.rs`), so this page only needs the cheap summary numbers,
//! not per-row detail.

use dioxus::prelude::*;

use api_types::UpdateMultiUserSettingRequest;

use crate::auth::use_auth;
use crate::route::Route;

struct OverviewData {
    health_status: Option<String>,
    health_version: Option<String>,
    metadata_provider_keys: Vec<String>,
    subtitle_provider_keys: Vec<String>,
    library_count: Option<usize>,
    user_count: Option<usize>,
}

fn string_array(json: &serde_json::Value, field: &str) -> Vec<String> {
    json.get(field)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.get("key").and_then(|k| k.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[component]
pub fn AdminOverviewPage() -> Element {
    let auth = use_auth();

    // Multi-user toggle: kept as its own signals/effect (rather than folded
    // into `OverviewData`/`data` below) since it's the one piece of this
    // page that's also written to, not just displayed.
    let mut multi_user_enabled = use_signal(|| None::<bool>);
    let mut multi_user_error = use_signal(|| None::<String>);
    let mut multi_user_saving = use_signal(|| false);
    let mut multi_user_reload = use_signal(|| 0u32);

    use_effect(move || {
        let _ = *multi_user_reload.read();
        let client = auth.client.read().clone();
        spawn(async move {
            match client.get_multi_user_setting().await {
                Ok(resp) => {
                    multi_user_enabled.set(Some(resp.enabled));
                    multi_user_error.set(None);
                }
                Err(e) => multi_user_error.set(Some(e.to_string())),
            }
        });
    });

    let mut toggle_multi_user = move |checked: bool| {
        let client = auth.client.read().clone();
        multi_user_saving.set(true);
        multi_user_error.set(None);
        spawn(async move {
            match client
                .update_multi_user_setting(&UpdateMultiUserSettingRequest { enabled: checked })
                .await
            {
                Ok(resp) => multi_user_enabled.set(Some(resp.enabled)),
                Err(e) => {
                    multi_user_error.set(Some(e.to_string()));
                    // Reload the real state — the checkbox must never claim
                    // a value that didn't actually take.
                    let next = *multi_user_reload.read() + 1;
                    multi_user_reload.set(next);
                }
            }
            multi_user_saving.set(false);
        });
    };

    let data = use_resource(move || {
        let client = auth.client.read().clone();
        async move {
            // Four independent reads — none depends on another's result —
            // fired concurrently so this page costs one round-trip's worth
            // of latency instead of the sum of four.
            let (health, providers, libraries, users) = futures::join!(
                client.admin_health(),
                client.admin_providers(),
                client.list_libraries(),
                client.list_users(),
            );
            let health = health.ok();
            let providers = providers.ok();
            let libraries = libraries.ok();
            let users = users.ok();

            OverviewData {
                health_status: health
                    .as_ref()
                    .and_then(|h| h.get("status"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                health_version: health
                    .as_ref()
                    .and_then(|h| h.get("version"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                metadata_provider_keys: providers
                    .as_ref()
                    .map(|p| string_array(p, "metadata_providers"))
                    .unwrap_or_default(),
                subtitle_provider_keys: providers
                    .as_ref()
                    .map(|p| string_array(p, "subtitle_providers"))
                    .unwrap_or_default(),
                library_count: libraries.map(|l| l.len()),
                user_count: users.map(|u| u.len()),
            }
        }
    });

    rsx! {
        div { class: "page page-admin-overview",
            h1 { "Overview" }

            {match &*data.read() {
                None => rsx! { p { class: "page-loading", "Loading…" } },
                Some(data) => rsx! {
                    section { class: "admin-card",
                        h2 { "Server health" }
                        match (&data.health_status, &data.health_version) {
                            (Some(status), Some(version)) => rsx! {
                                p {
                                    span { class: if status == "ok" { "badge badge-ok" } else { "badge badge-warn" }, "{status}" }
                                    " — version {version}"
                                }
                            },
                            _ => rsx! {
                                div { class: "banner banner-error", "Couldn't reach GET /admin/health." }
                            },
                        }
                    }

                    section { class: "admin-card",
                        h2 { "Multi-user login" }
                        p { class: "hint",
                            "When enabled, StreamIt requires a real login (username, plus a "
                            "password for any account that has one set) before use. When "
                            "disabled — the default — the server acts as a single implicit "
                            "account and no login screen is shown."
                        }
                        if let Some(err) = multi_user_error.read().as_ref() {
                            div { class: "banner banner-error", "{err}" }
                        }
                        match *multi_user_enabled.read() {
                            None => rsx! { p { class: "loading", "Loading..." } },
                            Some(enabled) => rsx! {
                                div { class: "form-row",
                                    label {
                                        input {
                                            r#type: "checkbox",
                                            checked: enabled,
                                            disabled: *multi_user_saving.read(),
                                            onchange: move |evt| toggle_multi_user(evt.checked()),
                                        }
                                        " Enable Multi-User (require login)"
                                    }
                                }
                            },
                        }
                    }

                    div { class: "admin-overview-tiles",
                        Link { class: "admin-overview-tile", to: Route::AdminLibraries {},
                            span { class: "admin-overview-tile-value",
                                {data.library_count.map(|n| n.to_string()).unwrap_or_else(|| "—".to_string())}
                            }
                            span { class: "admin-overview-tile-label", "Libraries" }
                        }
                        Link { class: "admin-overview-tile", to: Route::AdminUsers {},
                            span { class: "admin-overview-tile-value",
                                {data.user_count.map(|n| n.to_string()).unwrap_or_else(|| "—".to_string())}
                            }
                            span { class: "admin-overview-tile-label", "Accounts" }
                        }
                        Link { class: "admin-overview-tile", to: Route::AdminApiManagement {},
                            span { class: "admin-overview-tile-value", "{data.metadata_provider_keys.len()}" }
                            span { class: "admin-overview-tile-label", "Metadata providers" }
                        }
                        Link { class: "admin-overview-tile", to: Route::AdminApiManagement {},
                            span { class: "admin-overview-tile-value", "{data.subtitle_provider_keys.len()}" }
                            span { class: "admin-overview-tile-label", "Subtitle providers" }
                        }
                    }

                    section { class: "admin-card",
                        h2 { "First-run setup" }
                        p { class: "hint",
                            "The setup wizard walks through naming this server, pointing it at "
                            "your movie/TV/ROM folders, remote access, and metadata accounts. It "
                            "runs by itself once, on a brand-new server, and then stays out of "
                            "the way — but it is safe to run again whenever you want to revisit "
                            "any of those. Nothing is changed until you save a step, and any step "
                            "you skip is left exactly as it is."
                        }
                        Link { class: "wiz-rerun-link", to: Route::SetupWizard {}, "Run the setup wizard ->" }
                    }

                    section { class: "admin-card",
                        h2 { "Registered providers" }
                        if data.metadata_provider_keys.is_empty() && data.subtitle_provider_keys.is_empty() {
                            p { "None registered — see the API Management page for details." }
                        } else {
                            p {
                                "Metadata: "
                                if data.metadata_provider_keys.is_empty() { "none" } else { "{data.metadata_provider_keys.join(\", \")}" }
                            }
                            p {
                                "Subtitles: "
                                if data.subtitle_provider_keys.is_empty() { "none" } else { "{data.subtitle_provider_keys.join(\", \")}" }
                            }
                        }
                        Link { to: Route::AdminApiManagement {}, "Manage API keys & providers ->" }
                    }
                },
            }}
        }
    }
}
