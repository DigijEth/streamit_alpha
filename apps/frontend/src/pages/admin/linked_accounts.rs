//! `/admin/linked-accounts` — start the YouTube/Twitch OAuth authorize
//! flow and manage the currently-authenticated account's linked services.
//! Backs onto `GET /api/v1/linked-accounts` (list),
//! `GET /api/v1/linked-accounts/{service}/authorize` (start OAuth), and
//! `DELETE /api/v1/linked-accounts/{service}` (unlink) —
//! `client_api::ApiClient::list_linked_accounts` /
//! `authorize_linked_account` / `unlink_account`.
//!
//! Per `PHASE1_DESIGN.md`, linked accounts are a **per-user** thing (one
//! row per `(user_id, service)`), not a global server setting — this page
//! lives under `/admin` per this workflow's page-group assignment, but it
//! always operates on whichever account is currently logged in (there's no
//! "manage another user's linked accounts" endpoint).
//!
//! The authorize step is a real OAuth redirect: `GET .../authorize`
//! returns a provider `authorize_url`, and completing the flow requires an
//! actual full-page browser navigation to it (the provider's redirect back
//! to `/linked-accounts/{service}/callback` per the design doc). So this
//! renders a plain `<a href>` to that URL rather than trying to fake an
//! in-app popup/redirect.

use dioxus::prelude::*;

use api_types::{LinkedAccount, LinkedAccountService};

use crate::auth::use_auth;

const SERVICES: [(&str, &str); 2] = [("youtube", "YouTube"), ("twitch", "Twitch")];

fn service_key(s: LinkedAccountService) -> &'static str {
    match s {
        LinkedAccountService::Youtube => "youtube",
        LinkedAccountService::Twitch => "twitch",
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
pub fn AdminLinkedAccountsPage() -> Element {
    let auth = use_auth();

    let mut accounts = use_signal(Vec::<LinkedAccount>::new);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut reload = use_signal(|| 0u32);

    let mut authorizing = use_signal(|| None::<&'static str>);
    let mut authorize_url = use_signal(|| None::<(&'static str, String)>);
    let mut authorize_error = use_signal(|| None::<String>);

    let mut unlinking = use_signal(|| None::<&'static str>);
    let mut unlink_error = use_signal(|| None::<String>);

    use_effect(move || {
        let _ = *reload.read();
        let client = auth.client.read().clone();
        spawn(async move {
            loading.set(true);
            match client.list_linked_accounts().await {
                Ok(list) => {
                    accounts.set(list);
                    load_error.set(None);
                }
                Err(e) => load_error.set(Some(e.to_string())),
            }
            loading.set(false);
        });
    });

    rsx! {
        div { class: "page page-admin-linked-accounts",
            h1 { "Linked Accounts" }
            p { class: "hint",
                "Link your account to YouTube or Twitch to search and watch that platform's "
                "content through their official embeddable players."
            }

            if let Some(err) = load_error.read().as_ref() {
                div { class: "banner banner-error", "Failed to load linked accounts: {err}" }
            }
            if let Some(err) = authorize_error.read().as_ref() {
                div { class: "banner banner-error", "{err}" }
            }
            if let Some(err) = unlink_error.read().as_ref() {
                div { class: "banner banner-error", "{err}" }
            }

            if *loading.read() && accounts.read().is_empty() {
                p { "Loading..." }
            } else {
                section { class: "admin-card",
                    for (key, label) in SERVICES {
                        {
                            let existing = accounts.read().iter().find(|a| service_key(a.service) == key).cloned();
                            rsx! {
                                div { class: "linked-account-row", key: "{key}",
                                    h3 { "{label}" }
                                    if let Some(acc) = existing {
                                        div {
                                            p { "Linked as " strong { "{acc.display_name}" } }
                                            p { class: "hint", "Linked {fmt_dt(&acc.linked_at)}" }
                                            p {
                                                if acc.token_valid {
                                                    span { class: "badge badge-ok", "Connected" }
                                                } else {
                                                    span { class: "badge badge-warn", "Token expired — reconnect" }
                                                }
                                            }
                                            if !acc.scopes.is_empty() {
                                                p { class: "hint", "Scopes: {acc.scopes.join(\", \")}" }
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: unlinking.read().as_ref() == Some(&key),
                                                onclick: move |_| {
                                                    let client = auth.client.read().clone();
                                                    unlinking.set(Some(key));
                                                    unlink_error.set(None);
                                                    spawn(async move {
                                                        match client.unlink_account(key).await {
                                                            Ok(_) => {
                                                                let next = *reload.read() + 1;
                                                                reload.set(next);
                                                            }
                                                            Err(e) => unlink_error.set(Some(e.to_string())),
                                                        }
                                                        unlinking.set(None);
                                                    });
                                                },
                                                if unlinking.read().as_ref() == Some(&key) { "Unlinking..." } else { "Unlink" }
                                            }
                                        }
                                    } else if authorize_url.read().as_ref().map(|(k, _)| *k) == Some(key) {
                                        div {
                                            p { "Continue in a new step: " }
                                            a {
                                                href: "{authorize_url.read().as_ref().unwrap().1}",
                                                "Continue to {label} authorization ->"
                                            }
                                        }
                                    } else {
                                        div {
                                            p { class: "hint", "Not linked." }
                                            button {
                                                r#type: "button",
                                                disabled: authorizing.read().as_ref() == Some(&key),
                                                onclick: move |_| {
                                                    let client = auth.client.read().clone();
                                                    authorizing.set(Some(key));
                                                    authorize_error.set(None);
                                                    spawn(async move {
                                                        match client.authorize_linked_account(key).await {
                                                            Ok(resp) => authorize_url.set(Some((key, resp.authorize_url))),
                                                            Err(e) => authorize_error.set(Some(e.to_string())),
                                                        }
                                                        authorizing.set(None);
                                                    });
                                                },
                                                if authorizing.read().as_ref() == Some(&key) { "Starting..." } else { "Connect {label}" }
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
