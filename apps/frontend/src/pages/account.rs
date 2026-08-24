//! `/account` — self-service account settings: the currently logged-in
//! user can set, change, or remove the password on *their own* account.
//! Backs onto `PATCH /api/v1/me/password`
//! (`client_api::ApiClient::patch_password`), which only ever touches the
//! caller's own account (there is no target-user-id parameter on that
//! endpoint at all — see `crates/server/src/routes/me.rs`'s doc comment).
//!
//! Reachable by any authenticated account, not just admins — linked from
//! the profile menu in `crate::layout::AppShell`, available to every signed-
//! in caller. This is deliberately separate from `pages::admin::users`
//! (admin-only account management): that page shows a read-only "has a
//! password" indicator per account, but setting/changing/removing a
//! password is this page's job, one account at a time, self-service.

use dioxus::prelude::*;

use api_types::PatchPasswordRequest;

use crate::auth::use_auth;

#[component]
pub fn AccountPage() -> Element {
    let auth = use_auth();

    let username = auth
        .current_user
        .read()
        .as_ref()
        .map(|u| u.username.clone())
        .unwrap_or_default();

    let mut new_password = use_signal(String::new);
    let mut confirm_password = use_signal(String::new);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| None::<String>);

    let mut confirm_remove = use_signal(|| false);
    let mut removing = use_signal(|| false);

    let submit_set_password = move |_| {
        let password = new_password.read().clone();
        let confirm = confirm_password.read().clone();
        error.set(None);
        success.set(None);
        if password.len() < 8 {
            error.set(Some("Password must be at least 8 characters.".to_string()));
            return;
        }
        if password != confirm {
            error.set(Some("Passwords do not match.".to_string()));
            return;
        }
        let client = auth.client.read().clone();
        saving.set(true);
        spawn(async move {
            match client
                .patch_password(&PatchPasswordRequest { new_password: Some(password) })
                .await
            {
                Ok(_) => {
                    new_password.set(String::new());
                    confirm_password.set(String::new());
                    success.set(Some("Password updated.".to_string()));
                }
                Err(e) => error.set(Some(e.to_string())),
            }
            saving.set(false);
        });
    };

    let submit_remove_password = move |_| {
        let client = auth.client.read().clone();
        removing.set(true);
        error.set(None);
        success.set(None);
        spawn(async move {
            match client.patch_password(&PatchPasswordRequest { new_password: None }).await {
                Ok(_) => {
                    confirm_remove.set(false);
                    success.set(Some(
                        "Password removed. This account can now be selected without one.".to_string(),
                    ));
                }
                Err(e) => error.set(Some(e.to_string())),
            }
            removing.set(false);
        });
    };

    rsx! {
        div { class: "page page-account",
            h1 { "Account" }

            section { class: "admin-card",
                h2 { "{username}" }
                p { class: "hint",
                    "Set, change, or remove the password on your own account. This "
                    "only affects \"{username}\" — no other account is touched."
                }

                if let Some(err) = error.read().as_ref() {
                    div { class: "banner banner-error", "{err}" }
                }
                if let Some(msg) = success.read().as_ref() {
                    div { class: "banner banner-ok", "{msg}" }
                }

                div { class: "form-row",
                    label { r#for: "account-new-password", "New password" }
                    input {
                        id: "account-new-password",
                        r#type: "password",
                        placeholder: "At least 8 characters",
                        value: "{new_password}",
                        oninput: move |evt| new_password.set(evt.value()),
                    }
                }
                div { class: "form-row",
                    label { r#for: "account-confirm-password", "Confirm password" }
                    input {
                        id: "account-confirm-password",
                        r#type: "password",
                        value: "{confirm_password}",
                        oninput: move |evt| confirm_password.set(evt.value()),
                    }
                }
                button {
                    r#type: "button",
                    disabled: *saving.read(),
                    onclick: submit_set_password,
                    if *saving.read() { "Saving..." } else { "Set / change password" }
                }

                div { class: "form-row",
                    if *confirm_remove.read() {
                        span { "Remove your password? Your account will then be selectable without one." }
                        button {
                            r#type: "button",
                            disabled: *removing.read(),
                            onclick: submit_remove_password,
                            if *removing.read() { "Removing..." } else { "Confirm remove" }
                        }
                        button {
                            r#type: "button",
                            onclick: move |_| confirm_remove.set(false),
                            "Cancel"
                        }
                    } else {
                        button {
                            r#type: "button",
                            onclick: move |_| confirm_remove.set(true),
                            "Remove password"
                        }
                    }
                }
            }
        }
    }
}
