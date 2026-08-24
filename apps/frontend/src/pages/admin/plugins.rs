//! `/admin/plugins` — the installed apps/plugins registry: what this server
//! build ships, whether each one runs, and each one's settings document.
//!
//! Backs onto `GET /api/v1/admin/plugins`,
//! `PATCH /api/v1/admin/plugins/{pluginKey}` and
//! `DELETE /api/v1/admin/plugins/{pluginKey}`
//! (`client_api::ApiClient::list_plugins` / `update_plugin` /
//! `delete_plugin`, wire types `api_types::PluginListResponse` /
//! `UpdatePluginRequest`).
//!
//! # Why there is no "install plugin" button
//!
//! StreamIt plugins are Rust trait objects compiled into the server binary
//! (`crates/plugin-api`, PHASE1_DESIGN.md decision #10, CHANNELNOW_DESIGN.md's
//! "compile-time gating"). There is no loader and no plugin directory, so an
//! install-from-file/URL control could not do anything except lie. The page
//! says so in plain words at the top instead of hiding an empty capability
//! behind a disabled button, and offers the three operations that are real:
//! switch a plugin on or off, edit its settings, and delete the leftover row
//! of a plugin a rebuild dropped.
//!
//! # Settings rendering
//!
//! A plugin may declare some or all of its settings keys
//! (`ServerPlugin::settings_schema`), which this page turns into real
//! controls. It is never the whole story — the document can hold keys the
//! plugin didn't declare, and a plugin may declare nothing at all — so the
//! raw-JSON editor is always one click away and is the default whenever the
//! schema is empty. Saving from the generated form *merges* into the stored
//! document rather than rebuilding it, because `PATCH` replaces the document
//! wholesale and anything undeclared would otherwise be silently dropped.

use std::collections::HashMap;

use dioxus::prelude::*;
use serde_json::{Map as JsonMap, Value as JsonValue};

use api_types::{
    PluginKind, PluginSettingField, PluginSettingKind, PluginSummary, UpdatePluginRequest,
};

use crate::auth::use_auth;

fn kind_label(kind: PluginKind) -> &'static str {
    match kind {
        PluginKind::Metadata => "metadata",
        PluginKind::Subtitle => "subtitles",
        PluginKind::Scrobbler => "scrobbler",
        PluginKind::Notification => "notifications",
        PluginKind::Integration => "integration",
        PluginKind::Other => "other",
    }
}

/// Pretty-prints a settings document for the raw editor. A document that
/// somehow isn't an object (or is JSON `null`, which is what the server
/// reports for a row whose stored blob won't parse) starts the operator off
/// with an empty object rather than the word `null` — overwriting is the only
/// useful thing to do with an unparseable blob, so the editor should make
/// that easy.
fn settings_to_text(settings: &JsonValue) -> String {
    if settings.is_null() {
        return "{}".to_string();
    }
    serde_json::to_string_pretty(settings).unwrap_or_else(|_| "{}".into())
}

/// The stored document as an object, for merging a generated-form save into.
fn settings_object(settings: &JsonValue) -> JsonMap<String, JsonValue> {
    settings.as_object().cloned().unwrap_or_default()
}

/// The string a declared field's control starts out holding: the stored
/// value, else the plugin's declared default, else empty.
///
/// A [`PluginSettingKind::Secret`] deliberately never pre-fills — the stored
/// value is shown as "set"/"not set" and the input stays empty, so a secret
/// can't be shoulder-surfed out of an admin screen and an untouched field
/// can't accidentally rewrite itself.
fn field_initial_text(field: &PluginSettingField, stored: &JsonMap<String, JsonValue>) -> String {
    if field.kind == PluginSettingKind::Secret {
        return String::new();
    }
    let value = stored.get(&field.key).unwrap_or(&field.default);
    match value {
        JsonValue::Null => String::new(),
        JsonValue::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn field_initial_bool(field: &PluginSettingField, stored: &JsonMap<String, JsonValue>) -> bool {
    stored
        .get(&field.key)
        .or(Some(&field.default))
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
}

/// One declared field's typed value, or a message naming what the operator
/// needs to fix. `None` means "leave whatever is stored alone" — an empty
/// secret, or an empty optional field that has nothing stored.
fn field_value(
    field: &PluginSettingField,
    text: &str,
    checked: bool,
    stored: &JsonMap<String, JsonValue>,
) -> Result<Option<JsonValue>, String> {
    match field.kind {
        PluginSettingKind::Boolean => Ok(Some(JsonValue::Bool(checked))),
        PluginSettingKind::Secret => {
            if text.is_empty() {
                // Untouched: keep the stored secret rather than blanking it.
                Ok(None)
            } else {
                Ok(Some(JsonValue::String(text.to_string())))
            }
        }
        PluginSettingKind::Number => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return if stored.contains_key(&field.key) {
                    // Clearing a number that *was* set is a real intent, and
                    // the honest encoding of "no value" is null.
                    Ok(Some(JsonValue::Null))
                } else {
                    Ok(None)
                };
            }
            // Parsed as JSON rather than as an `i64`/`f64` so the page never
            // has to guess whether the plugin wants an integer or a float:
            // whatever JSON accepts as a number round-trips unchanged.
            match serde_json::from_str::<JsonValue>(trimmed) {
                Ok(value @ JsonValue::Number(_)) => Ok(Some(value)),
                _ => Err(format!("\"{}\" must be a number.", field.label)),
            }
        }
        PluginSettingKind::Text | PluginSettingKind::Choice => {
            if text.is_empty() && !stored.contains_key(&field.key) {
                Ok(None)
            } else {
                Ok(Some(JsonValue::String(text.to_string())))
            }
        }
    }
}

#[component]
pub fn AdminPluginsPage() -> Element {
    let auth = use_auth();

    let mut plugins = use_signal(Vec::<PluginSummary>::new);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut reload = use_signal(|| 0u32);

    // Per-plugin editor state, all keyed by `plugin_key`. Seeded on every
    // (re)load from the server's copy so a save always starts from what is
    // actually stored, never from a stale draft.
    let mut text_inputs = use_signal(HashMap::<String, HashMap<String, String>>::new);
    let mut bool_inputs = use_signal(HashMap::<String, HashMap<String, bool>>::new);
    let mut json_drafts = use_signal(HashMap::<String, String>::new);
    // Which editor a row is showing. Defaults to the raw editor exactly when
    // the plugin declares no fields — there would be nothing else to show.
    let mut raw_mode = use_signal(HashMap::<String, bool>::new);

    let mut row_busy = use_signal(|| None::<String>);
    let mut row_error = use_signal(HashMap::<String, String>::new);
    let mut row_ok = use_signal(HashMap::<String, bool>::new);
    let mut confirm_remove = use_signal(|| None::<String>);

    use_effect(move || {
        let _ = *reload.read();
        let client = auth.client.read().clone();
        spawn(async move {
            loading.set(true);
            match client.list_plugins().await {
                Ok(resp) => {
                    let mut texts = HashMap::new();
                    let mut bools = HashMap::new();
                    let mut drafts = HashMap::new();
                    let mut raw = HashMap::new();
                    for plugin in &resp.plugins {
                        let stored = settings_object(&plugin.settings);
                        let mut field_texts = HashMap::new();
                        let mut field_bools = HashMap::new();
                        for field in &plugin.settings_schema {
                            field_texts
                                .insert(field.key.clone(), field_initial_text(field, &stored));
                            field_bools
                                .insert(field.key.clone(), field_initial_bool(field, &stored));
                        }
                        texts.insert(plugin.plugin_key.clone(), field_texts);
                        bools.insert(plugin.plugin_key.clone(), field_bools);
                        drafts.insert(
                            plugin.plugin_key.clone(),
                            settings_to_text(&plugin.settings),
                        );
                        raw.insert(
                            plugin.plugin_key.clone(),
                            plugin.settings_schema.is_empty(),
                        );
                    }
                    text_inputs.set(texts);
                    bool_inputs.set(bools);
                    json_drafts.set(drafts);
                    raw_mode.set(raw);
                    plugins.set(resp.plugins);
                    load_error.set(None);
                }
                Err(e) => load_error.set(Some(e.to_string())),
            }
            loading.set(false);
        });
    });

    // Shared by the toggle and both save paths: one PATCH, then a full
    // reload so the row can never drift from what the server stored.
    let patch = move |key: String, req: UpdatePluginRequest| {
        let client = auth.client.read().clone();
        row_busy.set(Some(key.clone()));
        row_error.write().remove(&key);
        row_ok.write().remove(&key);
        spawn(async move {
            match client.update_plugin(&key, &req).await {
                Ok(_) => {
                    row_ok.write().insert(key.clone(), true);
                    let next = *reload.read() + 1;
                    reload.set(next);
                }
                Err(e) => {
                    row_error.write().insert(key.clone(), e.to_string());
                }
            }
            row_busy.set(None);
        });
    };

    let plugin_rows = plugins.read().clone();
    let busy_key = row_busy.read().clone();

    rsx! {
        div { class: "page page-admin-plugins",
            h1 { "Apps & Plugins" }

            // The honest framing, stated before the list rather than after a
            // failed hunt for an "Install" button.
            section { class: "admin-card plugins-explainer",
                h2 { "How plugins work in StreamIt" }
                p {
                    "Plugins are Rust components compiled into the server itself. "
                    "There is no plugin folder to drop a file into and no install-from-URL "
                    "step — a plugin exists on this server because it was built into "
                    "streamit_server.exe, and adding a new one means enabling its feature and "
                    "rebuilding the server."
                }
                p {
                    "What this page controls is everything else about the plugins that are "
                    "already here: whether each one runs, how it is configured, and cleaning up "
                    "entries left behind by plugins a later build no longer includes."
                }
                p { class: "plugins-explainer-note",
                    "Turning a plugin on or off takes effect the next time the server starts — "
                    "a plugin claims its database migrations, routes and background jobs during "
                    "startup, so it cannot be un-claimed mid-run."
                }
                p { class: "plugins-explainer-note",
                    "Metadata and subtitle providers are not listed here. They are a separate "
                    "compiled-in registry with their own credentials screen."
                }
            }

            if let Some(err) = load_error.read().as_ref() {
                div { class: "banner banner-error", "Failed to load plugins: {err}" }
            }

            if *loading.read() {
                p { class: "plugins-empty", "Loading…" }
            } else if plugin_rows.is_empty() {
                section { class: "admin-card plugins-empty-card",
                    h2 { "No plugins in this build" }
                    p {
                        "This server was built without any plugin features enabled, so there is "
                        "nothing to configure yet. Plugins register themselves here the first "
                        "time a server that includes them starts up."
                    }
                    p {
                        "Designed plugins that have not been built yet — ChannelNow and Watch "
                        "Party — are specified in the project's docs directory. They will appear "
                        "in this list once they ship and their Cargo feature is enabled."
                    }
                }
            }

            for plugin in plugin_rows.iter().cloned() {
                {
                    let key = plugin.plugin_key.clone();
                    let stored = settings_object(&plugin.settings);
                    let busy = busy_key.as_deref() == Some(key.as_str());
                    let is_raw = raw_mode.read().get(&key).copied().unwrap_or(true);
                    let has_schema = !plugin.settings_schema.is_empty();

                    // --- toggle -------------------------------------------
                    let toggle_key = key.clone();
                    let toggle_to = !plugin.enabled;
                    let mut patch_toggle = patch;
                    let on_toggle = move |_| {
                        patch_toggle(
                            toggle_key.clone(),
                            UpdatePluginRequest { enabled: Some(toggle_to), settings: None },
                        );
                    };

                    // --- save the generated form --------------------------
                    let form_key = key.clone();
                    let form_schema = plugin.settings_schema.clone();
                    let form_stored = stored.clone();
                    let mut patch_form = patch;
                    let on_save_form = move |_| {
                        let texts = text_inputs.read().get(&form_key).cloned().unwrap_or_default();
                        let bools = bool_inputs.read().get(&form_key).cloned().unwrap_or_default();
                        // Merge, don't rebuild: PATCH replaces the whole
                        // document, and the schema only covers the keys the
                        // plugin chose to declare.
                        let mut doc = form_stored.clone();
                        for field in &form_schema {
                            let text = texts.get(&field.key).cloned().unwrap_or_default();
                            let checked = bools.get(&field.key).copied().unwrap_or(false);
                            match field_value(field, &text, checked, &form_stored) {
                                Ok(Some(value)) => {
                                    doc.insert(field.key.clone(), value);
                                }
                                Ok(None) => {}
                                Err(msg) => {
                                    row_error.write().insert(form_key.clone(), msg);
                                    return;
                                }
                            }
                        }
                        patch_form(
                            form_key.clone(),
                            UpdatePluginRequest {
                                enabled: None,
                                settings: Some(JsonValue::Object(doc)),
                            },
                        );
                    };

                    // --- save the raw document ----------------------------
                    let raw_key = key.clone();
                    let mut patch_raw = patch;
                    let on_save_raw = move |_| {
                        let text = json_drafts.read().get(&raw_key).cloned().unwrap_or_default();
                        match serde_json::from_str::<JsonValue>(&text) {
                            Ok(value @ JsonValue::Object(_)) => patch_raw(
                                raw_key.clone(),
                                UpdatePluginRequest { enabled: None, settings: Some(value) },
                            ),
                            Ok(_) => {
                                row_error.write().insert(
                                    raw_key.clone(),
                                    "Settings must be a JSON object, e.g. {\"key\": \"value\"}."
                                        .to_string(),
                                );
                            }
                            Err(e) => {
                                row_error
                                    .write()
                                    .insert(raw_key.clone(), format!("Invalid JSON: {e}"));
                            }
                        }
                    };

                    // --- remove a leftover row ----------------------------
                    let remove_key = key.clone();
                    let client_for_remove = auth.client.read().clone();
                    let on_remove = move |_| {
                        let key = remove_key.clone();
                        let client = client_for_remove.clone();
                        row_busy.set(Some(key.clone()));
                        row_error.write().remove(&key);
                        spawn(async move {
                            match client.delete_plugin(&key).await {
                                Ok(_) => {
                                    confirm_remove.set(None);
                                    let next = *reload.read() + 1;
                                    reload.set(next);
                                }
                                Err(e) => {
                                    row_error.write().insert(key.clone(), e.to_string());
                                }
                            }
                            row_busy.set(None);
                        });
                    };

                    let mode_key = key.clone();
                    let on_switch_mode = move |_| {
                        let next = !raw_mode.read().get(&mode_key).copied().unwrap_or(true);
                        raw_mode.write().insert(mode_key.clone(), next);
                    };

                    rsx! {
                        section {
                            key: "{key}",
                            class: "admin-card plugin-card",
                            class: if !plugin.compiled_in { "plugin-card-orphaned" },

                            header { class: "plugin-card-head",
                                div { class: "plugin-card-title",
                                    h2 { "{plugin.display_name}" }
                                    code { class: "plugin-key", "{plugin.plugin_key}" }
                                }
                                div { class: "plugin-badges",
                                    span { class: "badge plugin-kind", "{kind_label(plugin.kind)}" }
                                    if !plugin.compiled_in {
                                        span { class: "badge badge-warn", "not in this build" }
                                    } else if plugin.enabled {
                                        span { class: "badge badge-ok", "enabled" }
                                    } else {
                                        span { class: "badge", "disabled" }
                                    }
                                }
                            }

                            if let Some(description) = plugin.description.as_ref() {
                                p { class: "plugin-description", "{description}" }
                            }

                            if !plugin.compiled_in {
                                p { class: "plugin-orphan-note",
                                    "This server no longer includes the code for this plugin, so "
                                    "it does nothing regardless of the switch below. Only its "
                                    "saved settings remain. Removing it clears them; they cannot "
                                    "be recovered afterwards."
                                }
                            }

                            if let Some(err) = row_error.read().get(&key) {
                                div { class: "banner banner-error", "{err}" }
                            } else if row_ok.read().get(&key).copied().unwrap_or(false) {
                                div { class: "banner banner-ok", "Saved." }
                            }

                            div { class: "plugin-actions",
                                button {
                                    r#type: "button",
                                    class: "plugin-toggle",
                                    disabled: busy,
                                    onclick: on_toggle,
                                    if plugin.enabled { "Disable" } else { "Enable" }
                                }
                                if has_schema {
                                    button {
                                        r#type: "button",
                                        class: "plugin-mode-switch",
                                        onclick: on_switch_mode,
                                        if is_raw { "Use the settings form" } else { "Edit raw JSON" }
                                    }
                                }
                                if !plugin.compiled_in {
                                    if confirm_remove.read().as_deref() == Some(key.as_str()) {
                                        button {
                                            r#type: "button",
                                            class: "plugin-remove-confirm",
                                            disabled: busy,
                                            onclick: on_remove,
                                            "Confirm removal"
                                        }
                                        button {
                                            r#type: "button",
                                            onclick: move |_| confirm_remove.set(None),
                                            "Cancel"
                                        }
                                    } else {
                                        button {
                                            r#type: "button",
                                            class: "plugin-remove",
                                            onclick: {
                                                let key = key.clone();
                                                move |_| confirm_remove.set(Some(key.clone()))
                                            },
                                            "Remove"
                                        }
                                    }
                                }
                            }

                            div { class: "plugin-settings",
                                h3 { "Settings" }

                                if is_raw {
                                    p { class: "plugin-settings-hint",
                                        if has_schema {
                                            "The whole settings document, including keys this plugin does not describe."
                                        } else {
                                            "This plugin does not describe its settings keys, so they are edited directly as JSON. Its own documentation is the reference for what belongs here."
                                        }
                                    }
                                    textarea {
                                        class: "plugin-json",
                                        rows: 8,
                                        spellcheck: false,
                                        value: "{json_drafts.read().get(&key).cloned().unwrap_or_default()}",
                                        oninput: {
                                            let key = key.clone();
                                            move |evt: FormEvent| {
                                                json_drafts.write().insert(key.clone(), evt.value());
                                            }
                                        },
                                    }
                                    button {
                                        r#type: "button",
                                        class: "plugin-save",
                                        disabled: busy,
                                        onclick: on_save_raw,
                                        "Save settings"
                                    }
                                } else {
                                    for field in plugin.settings_schema.iter().cloned() {
                                        {
                                            let field_key = field.key.clone();
                                            let stored_here = stored.clone();
                                            let input_id = format!("plugin-{key}-{field_key}");
                                            let current_text = text_inputs
                                                .read()
                                                .get(&key)
                                                .and_then(|m| m.get(&field_key))
                                                .cloned()
                                                .unwrap_or_default();
                                            let current_bool = bool_inputs
                                                .read()
                                                .get(&key)
                                                .and_then(|m| m.get(&field_key))
                                                .copied()
                                                .unwrap_or(false);
                                            let row_key = key.clone();
                                            let text_field_key = field_key.clone();
                                            let on_text = move |evt: FormEvent| {
                                                text_inputs
                                                    .write()
                                                    .entry(row_key.clone())
                                                    .or_default()
                                                    .insert(text_field_key.clone(), evt.value());
                                            };
                                            let bool_row_key = key.clone();
                                            let bool_field_key = field_key.clone();
                                            let on_bool = move |evt: FormEvent| {
                                                bool_inputs
                                                    .write()
                                                    .entry(bool_row_key.clone())
                                                    .or_default()
                                                    .insert(bool_field_key.clone(), evt.checked());
                                            };

                                            rsx! {
                                                div {
                                                    key: "{field_key}",
                                                    class: "form-row plugin-field",
                                                    match field.kind {
                                                        PluginSettingKind::Boolean => rsx! {
                                                            label {
                                                                input {
                                                                    r#type: "checkbox",
                                                                    checked: current_bool,
                                                                    onchange: on_bool,
                                                                }
                                                                "{field.label}"
                                                            }
                                                        },
                                                        PluginSettingKind::Choice => rsx! {
                                                            label { r#for: "{input_id}", "{field.label}" }
                                                            select {
                                                                id: "{input_id}",
                                                                value: "{current_text}",
                                                                onchange: on_text,
                                                                for choice in field.choices.iter().cloned() {
                                                                    option {
                                                                        key: "{choice.value}",
                                                                        value: "{choice.value}",
                                                                        "{choice.label}"
                                                                    }
                                                                }
                                                            }
                                                        },
                                                        PluginSettingKind::Secret => rsx! {
                                                            label { r#for: "{input_id}", "{field.label}" }
                                                            input {
                                                                id: "{input_id}",
                                                                r#type: "password",
                                                                placeholder: if stored_here.contains_key(&field_key) {
                                                                    "Stored — leave blank to keep"
                                                                } else {
                                                                    "Not set"
                                                                },
                                                                value: "{current_text}",
                                                                oninput: on_text,
                                                            }
                                                        },
                                                        PluginSettingKind::Number => rsx! {
                                                            label { r#for: "{input_id}", "{field.label}" }
                                                            input {
                                                                id: "{input_id}",
                                                                r#type: "number",
                                                                value: "{current_text}",
                                                                oninput: on_text,
                                                            }
                                                        },
                                                        PluginSettingKind::Text => rsx! {
                                                            label { r#for: "{input_id}", "{field.label}" }
                                                            input {
                                                                id: "{input_id}",
                                                                r#type: "text",
                                                                value: "{current_text}",
                                                                oninput: on_text,
                                                            }
                                                        },
                                                    }
                                                    if let Some(help) = field.description.as_ref() {
                                                        span { class: "plugin-field-help", "{help}" }
                                                    }
                                                    if field.required {
                                                        span { class: "plugin-field-help", "Required by this plugin." }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "plugin-save",
                                        disabled: busy,
                                        onclick: on_save_form,
                                        "Save settings"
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
