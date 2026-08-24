//! `/admin/api-keys` — **API Management**: every credential this server
//! presents *to* a third-party service (TMDB, OMDb, OpenSubtitles, YouTube,
//! Twitch), plus the global on/off switch and the per-library priority that
//! decide which of those services actually get called.
//!
//! This page replaces the former `/admin/providers` page rather than sitting
//! beside it. That page already had the credential editor and the
//! per-library priority table; splitting credentials off into a second
//! "API keys" page would have meant two pages writing the same
//! `app_settings` rows, so the priority table moved here instead and the old
//! route is gone. Nothing about credential storage changed — this is a
//! reorganization plus the missing affordances (enabled state, "clear this
//! key", and an explanation of what each service is for and where its key
//! comes from), not a new mechanism.
//!
//! Backs onto:
//!
//! - `GET /api/v1/admin/providers/settings`
//!   (`client_api::ApiClient::admin_provider_settings`) for every known
//!   provider's credential fields, each resolved down to whether it's set
//!   and where from (`database`/`config`/`unset`), plus whether the provider
//!   is globally enabled. **Never the raw secret value** — that response is
//!   deliberately value-free so it stays safe to hand back even immediately
//!   after a save, and this page never asks for one either: a set field
//!   renders as a status pill, never as a pre-filled input.
//! - `PATCH /api/v1/admin/providers/{providerKey}/settings`
//!   (`update_provider_settings`) to write one credential field. DB-backed
//!   (`app_settings`), hot-reloaded into the running server on every write —
//!   no restart needed. Writing an **empty string** is how "Clear" works:
//!   `plugin_api::providers::resolve_credential` treats a blank DB value as
//!   absent and falls through to the env/config value, so clearing removes
//!   the override this page created without clobbering a deployment's
//!   `TMDB_API_KEY`-style environment configuration.
//! - `PATCH /api/v1/admin/providers/{providerKey}/enabled`
//!   (`update_provider_enabled`) for the global on/off switch. Only offered
//!   for providers whose status carries `enabled: Some(_)`; the others have
//!   no `metadata_sources` row and would 404 (see `ProviderCredentialStatus`'s
//!   doc comment).
//! - `GET/PATCH /api/v1/libraries/{id}` (`list_libraries` / `update_library`)
//!   for **per-library** provider priority/enable — backed by
//!   `library_provider_config` (`Library.provider_config`,
//!   `UpdateLibraryRequest.provider_config`).

use std::collections::HashMap;

use dioxus::prelude::*;
use uuid::Uuid;

use api_types::{
    CredentialSource, Library, LibraryProviderConfig, ProviderCredentialStatus,
    UpdateLibraryRequest, UpdateProviderEnabledRequest, UpdateProviderSettingsRequest,
};
use client_api::ApiClient;

use crate::auth::use_auth;

/// Human-facing copy for one provider: what it is, why StreamIt would call
/// it, and where an admin actually obtains the credential. Kept in the UI
/// rather than served from the API because it's presentation copy that
/// changes with a provider's sign-up flow, not with server state — the
/// server's job is the credential *status*, not the prose about it.
struct ProviderInfo {
    /// Proper name, as the service brands itself.
    name: &'static str,
    /// One line on what this server uses it for.
    purpose: &'static str,
    /// Where to obtain the credential, or the reason there is none.
    how_to_get: &'static str,
    /// Sign-up/console page, when there is one to link to.
    url: Option<&'static str>,
}

/// Falls back to the raw provider key for anything not listed, so a provider
/// added server-side still renders (unexplained, but functional) instead of
/// disappearing from this page.
fn provider_info(key: &str) -> ProviderInfo {
    match key {
        "tmdb" => ProviderInfo {
            name: "The Movie Database (TMDB)",
            purpose: "Primary source of movie and TV titles, descriptions, cast and artwork.",
            how_to_get: "Create a free TMDB account, open Settings -> API, request a developer key, \
                         and paste the \"API Key (v3 auth)\" value.",
            url: Some("https://www.themoviedb.org/settings/api"),
        },
        "tvdb" => ProviderInfo {
            name: "TheTVDB",
            purpose: "Episode-level TV metadata.",
            how_to_get: "Nothing to configure yet — the HTTP integration has not landed, so this \
                         provider has no credential fields. It is listed so it can be enabled the \
                         moment it does.",
            url: None,
        },
        "omdb" => ProviderInfo {
            name: "OMDb API",
            purpose: "Supplementary ratings (IMDb, Rotten Tomatoes) and plot text.",
            how_to_get: "Request a free key on the OMDb site; it arrives by email and must be \
                         activated from the link in that email before it works.",
            url: Some("https://www.omdbapi.com/apikey.aspx"),
        },
        "tvmaze" => ProviderInfo {
            name: "TVmaze",
            purpose: "TV schedules and episode listings.",
            how_to_get: "No key required — TVmaze's public API is genuinely keyless. Use the \
                         enable switch to control whether it is queried.",
            url: Some("https://www.tvmaze.com/api"),
        },
        "tuimdb" => ProviderInfo {
            name: "TUIMDB",
            purpose: "Community-run movie and TV database.",
            how_to_get: "No key required, but it is off by default: TUIMDB publishes no terms of \
                         service, so this server never queries it until you deliberately switch it on.",
            url: None,
        },
        "opensubtitles" => ProviderInfo {
            name: "OpenSubtitles",
            purpose: "Searching for and downloading subtitle files.",
            how_to_get: "Register a consumer on the OpenSubtitles site; the consumer's API key is \
                         the value to paste here.",
            url: Some("https://www.opensubtitles.com/en/consumers"),
        },
        "youtube" => ProviderInfo {
            name: "YouTube (Google)",
            purpose: "YouTube content and the per-user YouTube account link on the Linked \
                      Accounts page.",
            how_to_get: "In the Google Cloud console, enable \"YouTube Data API v3\", then create \
                         an OAuth 2.0 client ID (client ID + client secret, for account linking) \
                         and an API key (for keyless lookups).",
            url: Some("https://console.cloud.google.com/apis/credentials"),
        },
        "twitch" => ProviderInfo {
            name: "Twitch",
            purpose: "Twitch content and the per-user Twitch account link on the Linked Accounts \
                      page.",
            how_to_get: "Register an application in the Twitch developer console; it issues a \
                         client ID and lets you generate a client secret.",
            url: Some("https://dev.twitch.tv/console/apps"),
        },
        _ => ProviderInfo {
            name: "",
            purpose: "",
            how_to_get: "",
            url: None,
        },
    }
}

fn field_label(field: &str) -> &str {
    match field {
        "api_key" => "API key",
        "client_id" => "Client ID",
        "client_secret" => "Client secret",
        other => other,
    }
}

/// Wording the admin can act on: "config" means the value came from the
/// environment or config file this server was started with, which is why
/// clearing a database value can leave the field still set.
fn source_label(source: CredentialSource) -> &'static str {
    match source {
        CredentialSource::Database => "Saved here",
        CredentialSource::Config => "From environment",
        CredentialSource::Unset => "Not set",
    }
}

fn source_class(source: CredentialSource) -> &'static str {
    match source {
        CredentialSource::Database => "apimgmt-pill apimgmt-pill-db",
        CredentialSource::Config => "apimgmt-pill apimgmt-pill-env",
        CredentialSource::Unset => "apimgmt-pill apimgmt-pill-unset",
    }
}

/// `UpdateProviderSettingsRequest` carries all three possible fields as
/// `Option`s and the server rejects any field the provider doesn't accept,
/// so a per-field write has to set exactly one of them. Returns `None` for a
/// field name outside that trio, which can only happen if the server grows a
/// new credential field before this page does — better to refuse the write
/// than to silently send an empty request the server would reject anyway.
fn single_field_request(field: &str, value: String) -> Option<UpdateProviderSettingsRequest> {
    let mut req = UpdateProviderSettingsRequest::default();
    match field {
        "api_key" => req.api_key = Some(value),
        "client_id" => req.client_id = Some(value),
        "client_secret" => req.client_secret = Some(value),
        _ => return None,
    }
    Some(req)
}

/// Per-field UI state is keyed by `"<provider>.<field>"` rather than nested
/// maps, so a single `Option<String>` identifies which row is mid-request.
fn row_key(provider_key: &str, field: &str) -> String {
    format!("{provider_key}.{field}")
}

/// Shared body of both "Save" and "Clear" — they differ only in the value
/// sent (typed text vs. the empty string that clears the database override)
/// and the confirmation shown.
#[allow(clippy::too_many_arguments)]
fn write_credential(
    client: ApiClient,
    provider_key: String,
    field_name: String,
    value: String,
    ok_message: &'static str,
    mut provider_status: Signal<Vec<ProviderCredentialStatus>>,
    mut inputs: Signal<HashMap<String, String>>,
    mut busy: Signal<Option<String>>,
    mut errors: Signal<HashMap<String, String>>,
    mut oks: Signal<HashMap<String, String>>,
) {
    let key = row_key(&provider_key, &field_name);
    let Some(req) = single_field_request(&field_name, value) else {
        errors
            .write()
            .insert(key, format!("This build cannot write the {field_name:?} field."));
        return;
    };

    busy.set(Some(key.clone()));
    errors.write().remove(&key);
    oks.write().remove(&key);

    spawn(async move {
        match client.update_provider_settings(&provider_key, &req).await {
            Ok(updated) => {
                // The response is the provider's *whole* refreshed status
                // (still value-free), so swapping it in reflects the write
                // without a second round trip.
                if let Some(existing) = provider_status
                    .write()
                    .iter_mut()
                    .find(|p| p.provider_key == provider_key)
                {
                    *existing = updated;
                }
                inputs.write().remove(&key);
                oks.write().insert(key.clone(), ok_message.to_string());
            }
            Err(e) => {
                errors.write().insert(key.clone(), e.to_string());
            }
        }
        busy.set(None);
    });
}

#[component]
pub fn AdminApiManagementPage() -> Element {
    let auth = use_auth();

    let mut provider_status = use_signal(Vec::<ProviderCredentialStatus>::new);
    let mut libraries = use_signal(Vec::<Library>::new);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut reload = use_signal(|| 0u32);

    // What the admin has typed, keyed by `row_key`. Only ever holds
    // in-flight input: blank until edited, dropped again on a successful
    // save. The stored credential is never read back into it — the server
    // does not expose values and this page must not invent a place to hold
    // one.
    let mut credential_inputs = use_signal(HashMap::<String, String>::new);
    let credential_busy = use_signal(|| None::<String>);
    let credential_error = use_signal(HashMap::<String, String>::new);
    let credential_ok = use_signal(HashMap::<String, String>::new);

    // Global enable switch, keyed by provider key (not `row_key` — it isn't
    // a credential field).
    let mut enabled_busy = use_signal(|| None::<String>);
    let mut enabled_error = use_signal(HashMap::<String, String>::new);

    // Per-library editable copy of `provider_config`, keyed by library id:
    // seeded from the loaded `Library.provider_config` on every (re)load,
    // edited in place, sent back whole on "Save".
    let mut edits = use_signal(HashMap::<Uuid, Vec<LibraryProviderConfig>>::new);
    let mut saving = use_signal(|| None::<Uuid>);
    let mut save_error = use_signal(HashMap::<Uuid, String>::new);
    let mut save_ok = use_signal(HashMap::<Uuid, bool>::new);
    let mut add_choice = use_signal(HashMap::<Uuid, String>::new);

    use_effect(move || {
        let _ = *reload.read();
        let client = auth.client.read().clone();
        spawn(async move {
            loading.set(true);
            // Independent reads — neither depends on the other's result —
            // fired concurrently rather than one after another.
            let (settings_res, libraries_res) =
                futures::join!(client.admin_provider_settings(), client.list_libraries());

            match settings_res {
                Ok(resp) => provider_status.set(resp.providers),
                Err(e) => load_error.set(Some(e.to_string())),
            }

            match libraries_res {
                Ok(libs) => {
                    let mut map = HashMap::new();
                    for lib in &libs {
                        map.insert(lib.id, lib.provider_config.clone());
                    }
                    edits.set(map);
                    libraries.set(libs);
                }
                Err(e) => load_error.set(Some(e.to_string())),
            }

            loading.set(false);
        });
    });

    // The "add a provider" dropdown offers exactly the providers that have a
    // global enable switch, i.e. the metadata providers. Deriving it from
    // `provider_status` rather than from `GET /admin/providers` is what lets
    // a *currently disabled* provider still be given a priority here (that
    // endpoint omits disabled providers entirely), and drops this page's last
    // untyped-JSON read.
    let metadata_provider_keys = use_memo(move || {
        provider_status
            .read()
            .iter()
            .filter(|p| p.enabled.is_some())
            .map(|p| p.provider_key.clone())
            .collect::<Vec<_>>()
    });

    rsx! {
        div { class: "page page-admin-api-management",
            h1 { "API Management" }
            p { class: "apimgmt-intro",
                "Credentials this server presents to outside services, and which of those "
                "services it is allowed to call. Keys are stored server-side and take effect "
                "immediately — no restart. A saved key is never shown back to you, here or "
                "anywhere else in the API."
            }

            if let Some(err) = load_error.read().as_ref() {
                div { class: "banner banner-error", "Failed to load: {err}" }
            }

            section { class: "admin-card",
                h2 { "Service credentials" }
                if *loading.read() && provider_status.read().is_empty() {
                    p { class: "loading", "Loading..." }
                } else if provider_status.read().is_empty() {
                    p { "No providers registered." }
                } else {
                    div { class: "apimgmt-providers",
                        for status in provider_status.read().iter().cloned() {
                            {
                                // `String` isn't `Copy`, so the provider key is
                                // pulled into a plain local once and re-cloned by
                                // each closure below; that keeps `status` from
                                // being partially moved-from across the several
                                // closures and interpolations that reference it.
                                let provider_key = status.provider_key.clone();
                                let info = provider_info(&provider_key);
                                let display_name = if info.name.is_empty() {
                                    provider_key.clone()
                                } else {
                                    info.name.to_string()
                                };
                                let enabled = status.enabled;
                                let toggling = enabled_busy.read().as_ref() == Some(&provider_key);
                                rsx! {
                                    article { class: "apimgmt-provider", key: "{provider_key}",
                                        header { class: "apimgmt-provider-head",
                                            div { class: "apimgmt-provider-title",
                                                h3 { "{display_name}" }
                                                code { class: "apimgmt-provider-key", "{provider_key}" }
                                            }
                                            match enabled {
                                                Some(is_on) => {
                                                    let provider_key = provider_key.clone();
                                                    rsx! {
                                                        label { class: "apimgmt-toggle",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked: is_on,
                                                                disabled: toggling,
                                                                onchange: move |evt| {
                                                                    let provider_key = provider_key.clone();
                                                                    let next = evt.checked();
                                                                    let client = auth.client.read().clone();
                                                                    enabled_busy.set(Some(provider_key.clone()));
                                                                    enabled_error.write().remove(&provider_key);
                                                                    spawn(async move {
                                                                        let req = UpdateProviderEnabledRequest { enabled: next };
                                                                        match client.update_provider_enabled(&provider_key, &req).await {
                                                                            Ok(resp) => {
                                                                                if let Some(existing) = provider_status
                                                                                    .write()
                                                                                    .iter_mut()
                                                                                    .find(|p| p.provider_key == provider_key)
                                                                                {
                                                                                    existing.enabled = Some(resp.enabled);
                                                                                }
                                                                            }
                                                                            Err(e) => {
                                                                                enabled_error.write().insert(provider_key.clone(), e.to_string());
                                                                            }
                                                                        }
                                                                        enabled_busy.set(None);
                                                                    });
                                                                },
                                                            }
                                                            span { if is_on { "Enabled" } else { "Disabled" } }
                                                        }
                                                    }
                                                }
                                                // No `metadata_sources` row, so no switch to
                                                // draw — say why rather than leaving a gap.
                                                None => rsx! {
                                                    span { class: "apimgmt-pill apimgmt-pill-always",
                                                        "Always available"
                                                    }
                                                },
                                            }
                                        }

                                        if !info.purpose.is_empty() {
                                            p { class: "apimgmt-purpose", "{info.purpose}" }
                                        }
                                        if !info.how_to_get.is_empty() {
                                            p { class: "apimgmt-howto",
                                                "{info.how_to_get}"
                                                if let Some(url) = info.url {
                                                    " "
                                                    a {
                                                        class: "apimgmt-link",
                                                        href: "{url}",
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        "Open {url}"
                                                    }
                                                }
                                            }
                                        }

                                        if let Some(err) = enabled_error.read().get(&provider_key) {
                                            div { class: "banner banner-error", "{err}" }
                                        }

                                        if status.fields.is_empty() {
                                            p { class: "apimgmt-nofields", "No credential to configure." }
                                        } else {
                                            div { class: "apimgmt-fields",
                                                for field in status.fields.iter().cloned() {
                                                    {
                                                        let provider_key = provider_key.clone();
                                                        let field_name = field.field.clone();
                                                        let key = row_key(&provider_key, &field_name);
                                                        let input_id = format!("cred-{key}");
                                                        let field_source = field.source;
                                                        let typed = credential_inputs
                                                            .read()
                                                            .get(&key)
                                                            .cloned()
                                                            .unwrap_or_default();
                                                        let busy = credential_busy.read().as_ref() == Some(&key);
                                                        let can_save = !typed.trim().is_empty() && !busy;
                                                        // Clearing only makes sense for a value this
                                                        // page actually wrote; an environment value
                                                        // lives outside the database and would survive
                                                        // the write, so offering "Clear" for it would
                                                        // be a button that visibly does nothing.
                                                        let can_clear =
                                                            field_source == CredentialSource::Database && !busy;
                                                        let input_key = key.clone();
                                                        let save_ctx = (provider_key.clone(), field_name.clone(), key.clone());
                                                        let clear_ctx = (provider_key.clone(), field_name.clone());
                                                        rsx! {
                                                            div { class: "apimgmt-field", key: "{field_name}",
                                                                div { class: "apimgmt-field-head",
                                                                    label { r#for: "{input_id}", "{field_label(&field_name)}" }
                                                                    span { class: "{source_class(field_source)}",
                                                                        "{source_label(field_source)}"
                                                                    }
                                                                }
                                                                div { class: "apimgmt-field-controls",
                                                                    input {
                                                                        id: "{input_id}",
                                                                        r#type: "password",
                                                                        autocomplete: "off",
                                                                        placeholder: if field.set {
                                                                            "Stored — type a new value to replace it"
                                                                        } else {
                                                                            "Paste the key to store it"
                                                                        },
                                                                        value: "{typed}",
                                                                        oninput: move |evt| {
                                                                            credential_inputs
                                                                                .write()
                                                                                .insert(input_key.clone(), evt.value());
                                                                        },
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "apimgmt-save",
                                                                        disabled: !can_save,
                                                                        onclick: move |_| {
                                                                            let (provider_key, field_name, key) = save_ctx.clone();
                                                                            let value = credential_inputs
                                                                                .read()
                                                                                .get(&key)
                                                                                .cloned()
                                                                                .unwrap_or_default();
                                                                            if value.trim().is_empty() {
                                                                                return;
                                                                            }
                                                                            write_credential(
                                                                                auth.client.read().clone(),
                                                                                provider_key,
                                                                                field_name,
                                                                                value,
                                                                                "Saved.",
                                                                                provider_status,
                                                                                credential_inputs,
                                                                                credential_busy,
                                                                                credential_error,
                                                                                credential_ok,
                                                                            );
                                                                        },
                                                                        if busy { "Working..." } else { "Save" }
                                                                    }
                                                                    if can_clear {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "apimgmt-clear",
                                                                            onclick: move |_| {
                                                                                let (provider_key, field_name) = clear_ctx.clone();
                                                                                write_credential(
                                                                                    auth.client.read().clone(),
                                                                                    provider_key,
                                                                                    field_name,
                                                                                    // Empty string, not a delete: a blank
                                                                                    // stored value reads as absent and
                                                                                    // hands the field back to whatever
                                                                                    // the environment supplies.
                                                                                    String::new(),
                                                                                    "Cleared.",
                                                                                    provider_status,
                                                                                    credential_inputs,
                                                                                    credential_busy,
                                                                                    credential_error,
                                                                                    credential_ok,
                                                                                );
                                                                            },
                                                                            "Clear"
                                                                        }
                                                                    }
                                                                }
                                                                if let Some(err) = credential_error.read().get(&key) {
                                                                    p { class: "apimgmt-field-error", "{err}" }
                                                                }
                                                                if let Some(msg) = credential_ok.read().get(&key) {
                                                                    p { class: "apimgmt-field-ok", "{msg}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            section { class: "admin-card",
                h2 { "Per-library source priority" }
                p { class: "apimgmt-intro",
                    "Which metadata services each library asks, and in what order. Lower priority "
                    "number is tried first; unchecking \"enabled\" excludes that service from "
                    "matching for that one library, without affecting the global switch above."
                }
                if *loading.read() && libraries.read().is_empty() {
                    p { class: "loading", "Loading..." }
                } else if libraries.read().is_empty() {
                    p { "No libraries yet — create one on the Libraries page first." }
                } else {
                    for lib in libraries.read().iter().cloned() {
                        div { class: "apimgmt-lib", key: "{lib.id}",
                            h3 { "{lib.name}" }
                            if let Some(err) = save_error.read().get(&lib.id) {
                                div { class: "banner banner-error", "{err}" }
                            }
                            if save_ok.read().get(&lib.id).copied().unwrap_or(false) {
                                div { class: "banner banner-ok", "Saved." }
                            }
                            table { class: "admin-table",
                                thead {
                                    tr {
                                        th { "Service" }
                                        th { "Priority" }
                                        th { "Enabled" }
                                        th { "" }
                                    }
                                }
                                tbody {
                                    for (idx, cfg) in edits.read().get(&lib.id).cloned().unwrap_or_default().into_iter().enumerate() {
                                        tr { key: "{cfg.source_key}",
                                            td { "{cfg.source_key}" }
                                            td {
                                                input {
                                                    r#type: "number",
                                                    value: "{cfg.priority}",
                                                    oninput: move |evt| {
                                                        if let Ok(n) = evt.value().parse::<i32>() {
                                                            if let Some(list) = edits.write().get_mut(&lib.id) {
                                                                if let Some(row) = list.get_mut(idx) {
                                                                    row.priority = n;
                                                                }
                                                            }
                                                        }
                                                    },
                                                }
                                            }
                                            td {
                                                input {
                                                    r#type: "checkbox",
                                                    checked: cfg.enabled,
                                                    onchange: move |evt| {
                                                        let checked = evt.checked();
                                                        if let Some(list) = edits.write().get_mut(&lib.id) {
                                                            if let Some(row) = list.get_mut(idx) {
                                                                row.enabled = checked;
                                                            }
                                                        }
                                                    },
                                                }
                                            }
                                            td {
                                                button {
                                                    r#type: "button",
                                                    onclick: move |_| {
                                                        if let Some(list) = edits.write().get_mut(&lib.id) {
                                                            if idx < list.len() {
                                                                list.remove(idx);
                                                            }
                                                        }
                                                    },
                                                    "Remove"
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "apimgmt-lib-add",
                                select {
                                    onchange: move |evt| {
                                        add_choice.write().insert(lib.id, evt.value());
                                    },
                                    option { value: "", "Add service..." }
                                    for key in metadata_provider_keys.read().iter().cloned() {
                                        if !edits.read().get(&lib.id).map(|l| l.iter().any(|c| c.source_key == key)).unwrap_or(false) {
                                            option { key: "{key}", value: "{key}", "{key}" }
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    onclick: move |_| {
                                        let choice = add_choice.read().get(&lib.id).cloned().unwrap_or_default();
                                        if choice.is_empty() {
                                            return;
                                        }
                                        edits.write().entry(lib.id).or_default().push(LibraryProviderConfig {
                                            id: Uuid::nil(),
                                            library_id: lib.id,
                                            source_key: choice,
                                            priority: 100,
                                            enabled: true,
                                        });
                                        add_choice.write().insert(lib.id, String::new());
                                    },
                                    "Add"
                                }
                            }

                            button {
                                r#type: "button",
                                disabled: saving.read().as_ref() == Some(&lib.id),
                                onclick: move |_| {
                                    let id = lib.id;
                                    let provider_config = edits.read().get(&id).cloned().unwrap_or_default();
                                    let client = auth.client.read().clone();
                                    saving.set(Some(id));
                                    save_error.write().remove(&id);
                                    save_ok.write().remove(&id);
                                    spawn(async move {
                                        let req = UpdateLibraryRequest {
                                            name: None,
                                            paths: None,
                                            provider_config: Some(provider_config),
                                        };
                                        match client.update_library(id, &req).await {
                                            Ok(_) => {
                                                save_ok.write().insert(id, true);
                                                { let next = *reload.read() + 1; reload.set(next); }
                                            }
                                            Err(e) => {
                                                save_error.write().insert(id, e.to_string());
                                            }
                                        }
                                        saving.set(None);
                                    });
                                },
                                if saving.read().as_ref() == Some(&lib.id) { "Saving..." } else { "Save priorities" }
                            }
                        }
                    }
                }
            }
        }
    }
}
