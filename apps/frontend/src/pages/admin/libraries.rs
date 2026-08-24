//! `/admin/libraries` — library CRUD + `POST /{id}/scan`. Backs onto
//! `GET/POST/PATCH/DELETE /api/v1/libraries` (`client_api::ApiClient`'s
//! `*_library` / `list_libraries` / `scan_library` methods).
//!
//! Scan status/history caveat: the design doc calls for showing scan
//! status/history "from `scan_jobs`", but there is no `GET` route anywhere
//! on the server (`crates/server/src/routes/mod.rs`) that lists
//! `scan_jobs`/`scan_job_items` rows — `storage::ScanJobRepository` exists
//! but nothing wires it to `/api/v1`, and `POST /libraries/{id}/scan`
//! (`libraries::scan_library`) runs the whole walk/probe/match pipeline
//! **synchronously** and only ever returns the one `scan_job_id` it
//! produced, per its own doc comment. Since this page is scoped to
//! frontend-only files, it can't add that route — instead it keeps an
//! in-memory (this-session-only) log of every scan it has triggered per
//! library, seeded from that same `ScanTriggerResponse`. A real persisted
//! history view needs a `GET /libraries/{id}/scan-jobs`-shaped endpoint
//! added to the server first.

use std::collections::HashMap;

use dioxus::prelude::*;
use uuid::Uuid;

use api_types::{CreateLibraryRequest, Library, MediaItemType, UpdateLibraryRequest};

use crate::auth::use_auth;
use crate::components::FolderBrowser;

/// One entry in this page's session-local scan log for a library.
#[derive(Clone, PartialEq)]
struct ScanRecord {
    scan_job_id: Option<Uuid>,
    ok: bool,
    message: String,
    /// `scan_jobs.error` off `ScanTriggerResponse`, surfaced verbatim —
    /// present whenever the completed scan found 0 items, explaining why
    /// (missing/unreadable path vs. simply nothing to match) instead of a
    /// zero-item scan looking identical to bare success. Distinct from
    /// `!ok`: `ok` tracks whether the HTTP request itself succeeded: a scan
    /// that ran to completion but found 0 items is still `ok == true`, just
    /// with `scan_error` set.
    scan_error: Option<String>,
}

fn item_type_label(t: MediaItemType) -> &'static str {
    match t {
        MediaItemType::Movie => "Movies",
        MediaItemType::Show => "TV Shows",
        MediaItemType::Season => "Seasons",
        MediaItemType::Episode => "Episodes",
        // Library-creatable as of the `'game'` CHECK-constraint migration;
        // scanning/matching ROMs is a future emulation-focused phase, so a
        // Games library just sits there holding paths for now.
        MediaItemType::Game => "Games (ROMs)",
    }
}

fn fmt_dt(dt: &time::OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute()
    )
}

#[component]
pub fn AdminLibrariesPage() -> Element {
    let auth = use_auth();

    let mut libraries = use_signal(Vec::<Library>::new);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut reload = use_signal(|| 0u32);

    // --- create form state --------------------------------------------
    let mut new_name = use_signal(String::new);
    let mut new_item_type = use_signal(|| MediaItemType::Movie);
    let mut new_paths = use_signal(Vec::<String>::new);
    let mut new_path_input = use_signal(String::new);
    let mut create_error = use_signal(|| None::<String>);
    let mut creating = use_signal(|| false);
    let mut browsing_for_new = use_signal(|| false);

    // --- per-row transient state ---------------------------------------
    let mut rename_target = use_signal(|| None::<Uuid>);
    let mut rename_value = use_signal(String::new);
    let mut add_path_target = use_signal(|| None::<Uuid>);
    let mut add_path_value = use_signal(String::new);
    let mut browsing_for_existing = use_signal(|| None::<Uuid>);
    let mut confirm_delete = use_signal(|| None::<Uuid>);
    let mut row_busy = use_signal(|| None::<Uuid>);
    let mut row_error = use_signal(|| None::<String>);

    let mut scan_history = use_signal(HashMap::<Uuid, Vec<ScanRecord>>::new);
    let mut scanning = use_signal(|| None::<Uuid>);

    use_effect(move || {
        let _ = *reload.read();
        let client = auth.client.read().clone();
        spawn(async move {
            loading.set(true);
            match client.list_libraries().await {
                Ok(libs) => {
                    libraries.set(libs);
                    load_error.set(None);
                }
                Err(e) => load_error.set(Some(e.to_string())),
            }
            loading.set(false);
        });
    });

    let submit_create = move |_| {
        let name = new_name.read().trim().to_string();
        let paths = new_paths.read().clone();
        if name.is_empty() {
            create_error.set(Some("Name is required.".into()));
            return;
        }
        if paths.is_empty() {
            create_error.set(Some("At least one root path is required.".into()));
            return;
        }
        let item_type = *new_item_type.read();
        let req = CreateLibraryRequest { name, item_type, paths };
        let client = auth.client.read().clone();
        creating.set(true);
        create_error.set(None);
        spawn(async move {
            match client.create_library(&req).await {
                Ok(_) => {
                    new_name.set(String::new());
                    new_item_type.set(MediaItemType::Movie);
                    new_paths.set(Vec::new());
                    new_path_input.set(String::new());
                    { let next = *reload.read() + 1; reload.set(next); }
                }
                Err(e) => create_error.set(Some(e.to_string())),
            }
            creating.set(false);
        });
    };

    let add_new_path = move |_| {
        let val = new_path_input.read().trim().to_string();
        if val.is_empty() {
            return;
        }
        if !new_paths.read().iter().any(|p| p == &val) {
            new_paths.write().push(val);
        }
        new_path_input.set(String::new());
    };

    rsx! {
        div { class: "page page-admin-libraries",
            h1 { "Libraries" }

            if let Some(err) = load_error.read().as_ref() {
                div { class: "banner banner-error", "Failed to load libraries: {err}" }
            }

            section { class: "admin-card",
                h2 { "New library" }
                if let Some(err) = create_error.read().as_ref() {
                    div { class: "banner banner-error", "{err}" }
                }
                div { class: "form-row",
                    label { r#for: "lib-name", "Name" }
                    input {
                        id: "lib-name",
                        r#type: "text",
                        value: "{new_name.read()}",
                        oninput: move |evt| new_name.set(evt.value()),
                        placeholder: "e.g. Movies",
                    }
                }
                div { class: "form-row",
                    label { "Type" }
                    label {
                        input {
                            r#type: "radio",
                            name: "lib-type",
                            checked: *new_item_type.read() == MediaItemType::Movie,
                            onclick: move |_| new_item_type.set(MediaItemType::Movie),
                        }
                        " Movies"
                    }
                    label {
                        input {
                            r#type: "radio",
                            name: "lib-type",
                            checked: *new_item_type.read() == MediaItemType::Show,
                            onclick: move |_| new_item_type.set(MediaItemType::Show),
                        }
                        " TV Shows"
                    }
                    label {
                        input {
                            r#type: "radio",
                            name: "lib-type",
                            checked: *new_item_type.read() == MediaItemType::Game,
                            onclick: move |_| new_item_type.set(MediaItemType::Game),
                        }
                        " Games (ROMs)"
                    }
                }
                div { class: "form-row",
                    label { "Root paths" }
                    div { class: "path-list",
                        for p in new_paths.read().iter().cloned() {
                            div { class: "path-item", key: "{p}",
                                span { "{p}" }
                                button {
                                    r#type: "button",
                                    "aria-label": "Remove path",
                                    title: "Remove path",
                                    onclick: move |_| {
                                        let p = p.clone();
                                        new_paths.write().retain(|x| x != &p);
                                    },
                                    "×"
                                }
                            }
                        }
                    }
                    div { class: "path-input-row",
                        input {
                            r#type: "text",
                            value: "{new_path_input.read()}",
                            oninput: move |evt| new_path_input.set(evt.value()),
                            placeholder: "e.g. D:\\Media\\Movies",
                        }
                        button { r#type: "button", onclick: add_new_path, "Add path" }
                        button {
                            r#type: "button",
                            onclick: move |_| browsing_for_new.set(true),
                            "Browse…"
                        }
                    }
                    if *browsing_for_new.read() {
                        FolderBrowser {
                            on_select: move |path: String| {
                                if !new_paths.read().iter().any(|p| p == &path) {
                                    new_paths.write().push(path);
                                }
                                browsing_for_new.set(false);
                            },
                            on_close: move |_| browsing_for_new.set(false),
                        }
                    }
                }
                button {
                    r#type: "button",
                    disabled: *creating.read(),
                    onclick: submit_create,
                    if *creating.read() { "Creating..." } else { "Create library" }
                }
            }

            section { class: "admin-card",
                h2 { "Existing libraries" }
                if *loading.read() && libraries.read().is_empty() {
                    p { class: "loading", "Loading..." }
                } else if libraries.read().is_empty() {
                    p { "No libraries yet — create one above to get started." }
                } else {
                    if let Some(err) = row_error.read().as_ref() {
                        div { class: "banner banner-error", "{err}" }
                    }
                    table { class: "admin-table",
                        thead {
                            tr {
                                th { "Name" }
                                th { "Type" }
                                th { "Root paths" }
                                th { "Created" }
                                th { "Scan" }
                                th { "Actions" }
                            }
                        }
                        tbody {
                            for lib in libraries.read().iter().cloned() {
                                tr { key: "{lib.id}",
                                    td {
                                        if rename_target.read().as_ref() == Some(&lib.id) {
                                            input {
                                                r#type: "text",
                                                value: "{rename_value.read()}",
                                                oninput: move |evt| rename_value.set(evt.value()),
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: row_busy.read().as_ref() == Some(&lib.id),
                                                onclick: move |_| {
                                                    let id = lib.id;
                                                    let name = rename_value.read().trim().to_string();
                                                    if name.is_empty() { return; }
                                                    let client = auth.client.read().clone();
                                                    row_busy.set(Some(id));
                                                    row_error.set(None);
                                                    spawn(async move {
                                                        let req = UpdateLibraryRequest { name: Some(name), paths: None, provider_config: None };
                                                        match client.update_library(id, &req).await {
                                                            Ok(_) => {
                                                                rename_target.set(None);
                                                                { let next = *reload.read() + 1; reload.set(next); }
                                                            }
                                                            Err(e) => row_error.set(Some(e.to_string())),
                                                        }
                                                        row_busy.set(None);
                                                    });
                                                },
                                                "Save"
                                            }
                                            button { r#type: "button", onclick: move |_| rename_target.set(None), "Cancel" }
                                        } else {
                                            span { "{lib.name}" }
                                            button {
                                                r#type: "button",
                                                onclick: {
                                                    let name_value = lib.name.clone();
                                                    move |_| {
                                                        rename_target.set(Some(lib.id));
                                                        rename_value.set(name_value.clone());
                                                    }
                                                },
                                                "Rename"
                                            }
                                        }
                                    }
                                    td { "{item_type_label(lib.item_type)}" }
                                    td {
                                        div { class: "path-list",
                                            for p in lib.paths.iter() {
                                                div { class: "path-item", key: "{p.id}",
                                                    span { "{p.path}" }
                                                    button {
                                                        r#type: "button",
                                                        "aria-label": "Remove path",
                                                        title: "Remove path",
                                                        disabled: row_busy.read().as_ref() == Some(&lib.id),
                                                        onclick: {
                                                            let lib_id = lib.id;
                                                            let path_id = p.id;
                                                            move |_| {
                                                                let client = auth.client.read().clone();
                                                                row_busy.set(Some(lib_id));
                                                                row_error.set(None);
                                                                spawn(async move {
                                                                    match client.remove_library_path(lib_id, path_id).await {
                                                                        Ok(_) => {
                                                                            let next = *reload.read() + 1;
                                                                            reload.set(next);
                                                                        }
                                                                        Err(e) => row_error.set(Some(e.to_string())),
                                                                    }
                                                                    row_busy.set(None);
                                                                });
                                                            }
                                                        },
                                                        "×"
                                                    }
                                                }
                                            }
                                        }
                                        if add_path_target.read().as_ref() == Some(&lib.id) {
                                            div {
                                                input {
                                                    r#type: "text",
                                                    value: "{add_path_value.read()}",
                                                    oninput: move |evt| add_path_value.set(evt.value()),
                                                    placeholder: "New root path",
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: row_busy.read().as_ref() == Some(&lib.id),
                                                    onclick: move |_| {
                                                        let id = lib.id;
                                                        let path = add_path_value.read().trim().to_string();
                                                        if path.is_empty() { return; }
                                                        let client = auth.client.read().clone();
                                                        row_busy.set(Some(id));
                                                        row_error.set(None);
                                                        spawn(async move {
                                                            let req = UpdateLibraryRequest { name: None, paths: Some(vec![path]), provider_config: None };
                                                            match client.update_library(id, &req).await {
                                                                Ok(_) => {
                                                                    add_path_target.set(None);
                                                                    add_path_value.set(String::new());
                                                                    { let next = *reload.read() + 1; reload.set(next); }
                                                                }
                                                                Err(e) => row_error.set(Some(e.to_string())),
                                                            }
                                                            row_busy.set(None);
                                                        });
                                                    },
                                                    "Add"
                                                }
                                                button {
                                                    r#type: "button",
                                                    onclick: move |_| browsing_for_existing.set(Some(lib.id)),
                                                    "Browse…"
                                                }
                                                button { r#type: "button", onclick: move |_| add_path_target.set(None), "Cancel" }
                                            }
                                        } else {
                                            button {
                                                r#type: "button",
                                                onclick: move |_| {
                                                    add_path_target.set(Some(lib.id));
                                                    add_path_value.set(String::new());
                                                },
                                                "Add root path"
                                            }
                                        }
                                        if browsing_for_existing.read().as_ref() == Some(&lib.id) {
                                            FolderBrowser {
                                                on_select: {
                                                    let lib_id = lib.id;
                                                    move |path: String| {
                                                        browsing_for_existing.set(None);
                                                        let client = auth.client.read().clone();
                                                        row_busy.set(Some(lib_id));
                                                        row_error.set(None);
                                                        spawn(async move {
                                                            let req = UpdateLibraryRequest { name: None, paths: Some(vec![path]), provider_config: None };
                                                            match client.update_library(lib_id, &req).await {
                                                                Ok(_) => {
                                                                    add_path_target.set(None);
                                                                    let next = *reload.read() + 1;
                                                                    reload.set(next);
                                                                }
                                                                Err(e) => row_error.set(Some(e.to_string())),
                                                            }
                                                            row_busy.set(None);
                                                        });
                                                    }
                                                },
                                                on_close: move |_| browsing_for_existing.set(None),
                                            }
                                        }
                                    }
                                    td { "{fmt_dt(&lib.created_at)}" }
                                    td {
                                        button {
                                            r#type: "button",
                                            disabled: scanning.read().as_ref() == Some(&lib.id),
                                            onclick: move |_| {
                                                let id = lib.id;
                                                let client = auth.client.read().clone();
                                                scanning.set(Some(id));
                                                spawn(async move {
                                                    let record = match client.scan_library(id).await {
                                                        Ok(resp) => ScanRecord {
                                                            scan_job_id: Some(resp.scan_job_id),
                                                            ok: true,
                                                            message: format!("Scan completed: {} item(s) found.", resp.items_found),
                                                            scan_error: resp.error,
                                                        },
                                                        Err(e) => ScanRecord {
                                                            scan_job_id: None,
                                                            ok: false,
                                                            message: e.to_string(),
                                                            scan_error: None,
                                                        },
                                                    };
                                                    scan_history.write().entry(id).or_default().insert(0, record);
                                                    scanning.set(None);
                                                });
                                            },
                                            if scanning.read().as_ref() == Some(&lib.id) { "Scanning..." } else { "Scan now" }
                                        }
                                        div { class: "scan-history",
                                            for rec in scan_history.read().get(&lib.id).cloned().unwrap_or_default().iter().take(5).cloned() {
                                                div {
                                                    // A completed scan that found 0 items (`scan_error` set) is
                                                    // still `ok == true` at the HTTP layer, but it's exactly the
                                                    // "nothing showed up, and no indication of why" case this is
                                                    // meant to surface — style and word it distinctly from both
                                                    // a normal success and a request-level failure.
                                                    class: if !rec.ok { "scan-fail" } else if rec.scan_error.is_some() { "scan-warn" } else { "scan-ok" },
                                                    if rec.ok {
                                                        if let Some(job_id) = rec.scan_job_id {
                                                            "{rec.message} (job {job_id})"
                                                        } else {
                                                            "{rec.message}"
                                                        }
                                                    } else {
                                                        "Failed: {rec.message}"
                                                    }
                                                    if let Some(err) = rec.scan_error.as_ref() {
                                                        div { class: "scan-history-error", "{err}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    td {
                                        if confirm_delete.read().as_ref() == Some(&lib.id) {
                                            span { "Delete \"{lib.name}\"?" }
                                            button {
                                                r#type: "button",
                                                disabled: row_busy.read().as_ref() == Some(&lib.id),
                                                onclick: move |_| {
                                                    let id = lib.id;
                                                    let client = auth.client.read().clone();
                                                    row_busy.set(Some(id));
                                                    row_error.set(None);
                                                    spawn(async move {
                                                        match client.delete_library(id).await {
                                                            Ok(_) => {
                                                                confirm_delete.set(None);
                                                                { let next = *reload.read() + 1; reload.set(next); }
                                                            }
                                                            Err(e) => row_error.set(Some(e.to_string())),
                                                        }
                                                        row_busy.set(None);
                                                    });
                                                },
                                                "Confirm"
                                            }
                                            button { r#type: "button", onclick: move |_| confirm_delete.set(None), "Cancel" }
                                        } else {
                                            button {
                                                r#type: "button",
                                                onclick: move |_| confirm_delete.set(Some(lib.id)),
                                                "Delete"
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
