//! Step 3 — sign in, but only when this server actually requires it.
//!
//! StreamIt's default is multi-user **off**: the server accepts every
//! request as the implicit bootstrap admin with no token at all (see
//! `crates/server/src/auth.rs`), and `pages::login` skips its picker
//! entirely in that mode. This step keeps that promise — on such a server it
//! establishes the implicit session and advances without ever rendering,
//! rather than showing a "nothing to do here, click Next" screen, which is
//! still friction even if it is only one click.
//!
//! When multi-user *is* on, this is the same Netflix-style profile picker
//! `pages::login` shows, with the same rules: a profile with no password is
//! one click, a profile with one expands an inline password field. The
//! detection logic is deliberately identical to that page's (see its doc
//! comment for why `GET /admin/auth/multi-user` is the signal rather than
//! the profile count) — this is the same question asked at a different
//! moment, and two different answers to it would be a bug.
//!
//! Signing in is skippable. The wizard's job is to get this install
//! configured; a server that is mid-setup, or a user who doesn't have their
//! password to hand, should still be able to finish and land on the normal
//! `/login` screen afterwards rather than being trapped.

use dioxus::prelude::*;
use uuid::Uuid;

use api_types::{LoginRequest, LoginResponse, PublicProfile, SelectProfileRequest};
use client_api::ApiError;

use crate::auth::{use_auth, AuthContext};

enum SignInState {
    Checking,
    /// The server has no admin account yet — this client cannot create one
    /// (that is the *server* wizard's job, run from the server's own web
    /// admin UI), so the honest thing is to say so and move on.
    ServerNeedsSetup,
    Profiles(Vec<PublicProfile>),
    Error(String),
}

/// Shared post-login tail, same as `pages::login`'s: `LoginResponse` carries
/// no preferences, so they're fetched with the fresh token before the
/// context is populated.
async fn finish_login(mut auth: AuthContext, response: LoginResponse) {
    let mut authed_client = auth.client.read().clone();
    authed_client.set_token(Some(response.access_token.clone()));
    let preferences = authed_client.get_preferences().await.unwrap_or_default();
    auth.set_session(response.user, response.access_token, preferences);
}

fn initial(username: &str) -> String {
    username
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

#[component]
pub fn SignInStep(on_done: EventHandler<()>) -> Element {
    let mut auth = use_auth();

    let mut state = use_signal(|| SignInState::Checking);
    let mut selected_id = use_signal(|| None::<Uuid>);
    let mut password = use_signal(String::new);
    let mut password_error = use_signal(|| None::<String>);
    let mut password_submitting = use_signal(|| false);
    let mut select_busy = use_signal(|| None::<Uuid>);
    let mut select_error = use_signal(|| None::<String>);

    use_effect(move || {
        let client = auth.client.read().clone();
        spawn(async move {
            match client.setup_status().await {
                Ok(status) if status.needs_setup => {
                    state.set(SignInState::ServerNeedsSetup);
                    return;
                }
                Ok(_) => {}
                Err(err) => {
                    state.set(SignInState::Error(err.to_string()));
                    return;
                }
            }

            match client.get_multi_user_setting().await {
                Ok(resp) if !resp.enabled => {
                    let (profiles, preferences) =
                        futures::join!(client.list_profiles(), client.get_preferences());
                    match profiles {
                        Ok(profiles) if !profiles.is_empty() => {
                            let profile = profiles.into_iter().next().expect("checked non-empty");
                            auth.mark_auth_not_required(profile, preferences.unwrap_or_default());
                            // Nothing to ask, so nothing to show.
                            on_done.call(());
                        }
                        Ok(_) => state.set(SignInState::Error(
                            "This server reports that sign-in is off but has no account yet."
                                .to_string(),
                        )),
                        Err(err) => state.set(SignInState::Error(err.to_string())),
                    }
                }
                Ok(_)
                | Err(ApiError::Status { status: 401, .. })
                | Err(ApiError::Status { status: 403, .. }) => {
                    auth.mark_auth_required();
                    match client.list_profiles().await {
                        Ok(profiles) => state.set(SignInState::Profiles(profiles)),
                        Err(err) => state.set(SignInState::Error(err.to_string())),
                    }
                }
                Err(err) => state.set(SignInState::Error(err.to_string())),
            }
        });
    });

    let mut pick_passwordless = move |profile_id: Uuid| {
        select_error.set(None);
        select_busy.set(Some(profile_id));
        spawn(async move {
            let client = auth.client.read().clone();
            match client
                .select_profile(&SelectProfileRequest { user_id: profile_id })
                .await
            {
                Ok(response) => {
                    finish_login(auth, response).await;
                    on_done.call(());
                }
                Err(err) => {
                    select_busy.set(None);
                    select_error.set(Some(err.to_string()));
                }
            }
        });
    };

    let mut submit_password = move || {
        let Some(profile_id) = *selected_id.read() else {
            return;
        };
        let username = match &*state.read() {
            SignInState::Profiles(profiles) => {
                profiles.iter().find(|p| p.id == profile_id).map(|p| p.username.clone())
            }
            _ => None,
        };
        let Some(username) = username else {
            return;
        };
        let entered = password.read().clone();
        if entered.is_empty() {
            password_error.set(Some("Enter a password.".to_string()));
            return;
        }
        password_error.set(None);
        password_submitting.set(true);
        spawn(async move {
            let client = auth.client.read().clone();
            match client.login(&LoginRequest { username, password: entered }).await {
                Ok(response) => {
                    finish_login(auth, response).await;
                    on_done.call(());
                }
                Err(err) => {
                    password_submitting.set(false);
                    password_error.set(Some(err.to_string()));
                }
            }
        });
    };

    rsx! {
        div { class: "fr-step",
            {match &*state.read() {
                SignInState::Checking => rsx! {
                    p { class: "fr-searching", "Checking how this server handles sign-in…" }
                },

                SignInState::ServerNeedsSetup => rsx! {
                    h2 { "This server hasn't been set up yet" }
                    p { class: "fr-step-lead",
                        "Nobody has created an account on it. Finish setting the server up from \
                         its own web page first — then sign in here."
                    }
                    button {
                        r#type: "button",
                        class: "cs-button cs-button-primary",
                        onclick: move |_| on_done.call(()),
                        "Continue anyway"
                    }
                },

                SignInState::Error(msg) => rsx! {
                    h2 { "Sign in" }
                    div { class: "form-error", role: "alert", "{msg}" }
                    button {
                        r#type: "button",
                        class: "cs-button",
                        onclick: move |_| on_done.call(()),
                        "Skip for now"
                    }
                },

                SignInState::Profiles(profiles) => rsx! {
                    h2 { "Who's watching?" }
                    p { class: "fr-step-lead", "This server asks everyone to pick an account." }

                    if let Some(msg) = select_error.read().as_ref() {
                        div { class: "form-error", role: "alert", "{msg}" }
                    }

                    div { class: "profile-grid",
                        for profile in profiles.iter().cloned() {
                            button {
                                key: "{profile.id}",
                                r#type: "button",
                                class: if Some(profile.id) == *selected_id.read() { "profile-tile is-selected" } else { "profile-tile" },
                                disabled: *select_busy.read() == Some(profile.id),
                                onclick: {
                                    let profile = profile.clone();
                                    move |_| {
                                        if profile.requires_password {
                                            selected_id.set(Some(profile.id));
                                            password.set(String::new());
                                            password_error.set(None);
                                        } else {
                                            selected_id.set(None);
                                            pick_passwordless(profile.id);
                                        }
                                    }
                                },
                                span { class: "profile-avatar", "{initial(&profile.username)}" }
                                span { class: "profile-name", "{profile.username}" }
                                if profile.requires_password {
                                    span { class: "hint", "Password required" }
                                }
                            }
                        }
                    }

                    if let Some(profile_id) = *selected_id.read() {
                        if let Some(profile) = profiles.iter().find(|p| p.id == profile_id) {
                            form {
                                class: "login-form profile-password-form",
                                onsubmit: move |evt| {
                                    evt.prevent_default();
                                    submit_password();
                                },
                                label { r#for: "fr-password", "Password for {profile.username}" }
                                if let Some(msg) = password_error.read().as_ref() {
                                    div { class: "form-error", role: "alert", "{msg}" }
                                }
                                input {
                                    id: "fr-password",
                                    r#type: "password",
                                    autocomplete: "current-password",
                                    value: "{password}",
                                    oninput: move |evt| password.set(evt.value()),
                                }
                                button {
                                    r#type: "submit",
                                    class: "cs-button cs-button-primary",
                                    disabled: *password_submitting.read(),
                                    {if *password_submitting.read() { "Signing in…" } else { "Sign in" }}
                                }
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "cs-button cs-button-quiet fr-skip",
                        onclick: move |_| on_done.call(()),
                        "Skip for now"
                    }
                },
            }}
        }
    }
}
