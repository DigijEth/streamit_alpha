//! `/admin/users` — admin: create/list/delete viewing accounts. Backs onto
//! `GET/POST/DELETE /api/v1/users` (`client_api::ApiClient::list_users` /
//! `create_user` / `delete_user`).

use std::collections::HashMap;

use dioxus::prelude::*;
use uuid::Uuid;

use api_types::{CreateUserRequest, User};

use crate::auth::use_auth;

fn fmt_dt(dt: &time::OffsetDateTime) -> String {
    format!("{:04}-{:02}-{:02}", dt.year(), dt.month() as u8, dt.day())
}

#[component]
pub fn AdminUsersPage() -> Element {
    let auth = use_auth();

    let mut users = use_signal(Vec::<User>::new);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut reload = use_signal(|| 0u32);

    // Read-only "has a password" indicator per account, sourced from
    // `GET /auth/profiles` (the only endpoint that reports
    // `requires_password`) rather than duplicated here — password
    // management itself is self-service via `/account`, not admin-side.
    // Absent from this map (e.g. multi-user is off, so `/auth/profiles`
    // only reports the bootstrap admin) renders as "unknown" rather than
    // guessing.
    let mut password_status = use_signal(HashMap::<Uuid, bool>::new);

    let mut new_username = use_signal(String::new);
    let mut new_password = use_signal(String::new);
    let mut new_is_admin = use_signal(|| false);
    let mut create_error = use_signal(|| None::<String>);
    let mut creating = use_signal(|| false);

    let mut confirm_delete = use_signal(|| None::<Uuid>);
    let mut row_busy = use_signal(|| None::<Uuid>);
    let mut row_error = use_signal(|| None::<String>);

    use_effect(move || {
        let _ = *reload.read();
        let client = auth.client.read().clone();
        spawn(async move {
            loading.set(true);
            match client.list_users().await {
                Ok(list) => {
                    users.set(list);
                    load_error.set(None);
                }
                Err(e) => load_error.set(Some(e.to_string())),
            }
            // Best-effort: this is a supplementary read-only indicator, so a
            // failure here shouldn't blank out or error the main accounts
            // table above.
            if let Ok(profiles) = client.list_profiles().await {
                password_status.set(
                    profiles
                        .into_iter()
                        .map(|p| (p.id, p.requires_password))
                        .collect(),
                );
            }
            loading.set(false);
        });
    });

    let submit_create = move |_| {
        let username = new_username.read().trim().to_string();
        let password = new_password.read().clone();
        if username.is_empty() {
            create_error.set(Some("Username is required.".into()));
            return;
        }
        if password.len() < 8 {
            create_error.set(Some("Password must be at least 8 characters.".into()));
            return;
        }
        let req = CreateUserRequest { username, password, is_admin: *new_is_admin.read() };
        let client = auth.client.read().clone();
        creating.set(true);
        create_error.set(None);
        spawn(async move {
            match client.create_user(&req).await {
                Ok(_) => {
                    new_username.set(String::new());
                    new_password.set(String::new());
                    new_is_admin.set(false);
                    { let next = *reload.read() + 1; reload.set(next); }
                }
                Err(e) => create_error.set(Some(e.to_string())),
            }
            creating.set(false);
        });
    };

    let current_user_id = auth.current_user.read().as_ref().map(|u| u.id);

    rsx! {
        div { class: "page page-admin-users",
            h1 { "Users" }

            if let Some(err) = load_error.read().as_ref() {
                div { class: "banner banner-error", "Failed to load users: {err}" }
            }

            section { class: "admin-card",
                h2 { "New viewing account" }
                if let Some(err) = create_error.read().as_ref() {
                    div { class: "banner banner-error", "{err}" }
                }
                div { class: "form-row",
                    label { r#for: "user-name", "Username" }
                    input {
                        id: "user-name",
                        r#type: "text",
                        value: "{new_username.read()}",
                        oninput: move |evt| new_username.set(evt.value()),
                    }
                }
                div { class: "form-row",
                    label { r#for: "user-pass", "Password" }
                    input {
                        id: "user-pass",
                        r#type: "password",
                        value: "{new_password.read()}",
                        oninput: move |evt| new_password.set(evt.value()),
                    }
                }
                div { class: "form-row",
                    label {
                        input {
                            r#type: "checkbox",
                            checked: *new_is_admin.read(),
                            onchange: move |evt| new_is_admin.set(evt.checked()),
                        }
                        " Admin (can manage libraries, providers, and users)"
                    }
                }
                button {
                    r#type: "button",
                    disabled: *creating.read(),
                    onclick: submit_create,
                    if *creating.read() { "Creating..." } else { "Create user" }
                }
            }

            section { class: "admin-card",
                h2 { "Accounts" }
                if let Some(err) = row_error.read().as_ref() {
                    div { class: "banner banner-error", "{err}" }
                }
                if *loading.read() && users.read().is_empty() {
                    p { class: "loading", "Loading..." }
                } else if users.read().is_empty() {
                    p { "No accounts yet." }
                } else {
                    table { class: "admin-table",
                        thead {
                            tr {
                                th { "Username" }
                                th { "Role" }
                                th { "Password" }
                                th { "Created" }
                                th { "Actions" }
                            }
                        }
                        tbody {
                            for user in users.read().iter().cloned() {
                                tr { key: "{user.id}",
                                    td { "{user.username}" }
                                    td { if user.is_admin { "Admin" } else { "Standard" } }
                                    td {
                                        match password_status.read().get(&user.id) {
                                            Some(true) => rsx! { span { class: "badge badge-ok", "set" } },
                                            Some(false) => rsx! { span { class: "badge", "none" } },
                                            None => rsx! { span { class: "hint", "unknown" } },
                                        }
                                    }
                                    td { "{fmt_dt(&user.created_at)}" }
                                    td {
                                        if Some(user.id) == current_user_id {
                                            span { class: "hint", "(you)" }
                                        } else if confirm_delete.read().as_ref() == Some(&user.id) {
                                            span { "Delete \"{user.username}\"?" }
                                            button {
                                                r#type: "button",
                                                disabled: row_busy.read().as_ref() == Some(&user.id),
                                                onclick: move |_| {
                                                    let id = user.id;
                                                    let client = auth.client.read().clone();
                                                    row_busy.set(Some(id));
                                                    row_error.set(None);
                                                    spawn(async move {
                                                        match client.delete_user(id).await {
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
                                                onclick: move |_| confirm_delete.set(Some(user.id)),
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
