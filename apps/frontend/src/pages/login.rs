//! `/login` — "Who's watching?" profile picker. Replaces the plain
//! username+password form this file used to hold (see
//! `crates/server/src/routes/auth.rs`'s `list_profiles`/`select_profile`,
//! the endpoints added specifically to unblock this upgrade).
//!
//! On mount, this still runs the same first-run `GET /setup/status` check
//! the old form did (redirects to `/setup` if no admin account exists yet),
//! then determines whether `auth.multi_user_enabled` is on by calling
//! `GET /admin/auth/multi-user` (`client_api::ApiClient::
//! get_multi_user_setting`). That endpoint is `AdminUser`-gated, but
//! `AdminUser` itself bypasses to the implicit bootstrap-admin identity —
//! no token needed at all, ignoring any `Authorization` header entirely —
//! exactly when multi-user is off (`crates/server/src/auth.rs`'s doc
//! comment). This page leans on that bypass as the live signal for which
//! mode the server is actually in, rather than guessing from
//! `GET /auth/profiles`'s account count (which alone can't distinguish
//! "multi-user off, one bootstrap admin" from "multi-user on, only one
//! account created so far"):
//!
//! - **Success, `enabled: false`** (the bypass fired): multi-user is off.
//!   Establishes the implicit session (`AuthContext::mark_auth_not_required`)
//!   from the single profile `GET /auth/profiles` reports in that mode, and
//!   redirects straight to `/` — no picker UI is ever shown to the caller,
//!   matching the zero-friction default the rest of the app expects.
//! - **`401`/`403`** (no token, and multi-user really does require one — the
//!   overwhelmingly common way this branch is reached) — or, defensively,
//!   a **success with `enabled: true`** (shouldn't happen given the bypass
//!   this endpoint relies on, but handled rather than assumed away): fetches
//!   `GET /auth/profiles` and renders a card per account. Clicking one with
//!   no password calls `POST /auth/select-profile` and proceeds immediately;
//!   clicking one that has a password expands an inline password field that
//!   submits through the existing `POST /auth/login`.
//! - Anything else (server unreachable, etc.): shown as a plain error —
//!   nothing to pick until the server actually answers.
//!
//! # First-run hand-off to the setup wizard
//!
//! `GET /setup/status` reports two independent flags. `needs_setup` (no
//! admin account exists) has always sent the caller to `/setup`. The
//! second, `setup_completed`, is what the multi-step server wizard sets on
//! its last step — so a server with an admin but an unfinished wizard is a
//! real, reachable state (someone created the account and closed the tab),
//! and this page routes into `/setup/wizard` instead of `/` once a session
//! exists in that state. Doing the redirect *after* the session is
//! established rather than before is deliberate: every endpoint the wizard
//! writes through is admin-gated, so sending an anonymous caller there
//! would just show them a locked screen.
//!
//! Web build only. The wizard configures a server, which is not something
//! the desktop client is ever the right place to do — `pages::client_setup`
//! (`/client-setup`) is that install's own first-run flow. On desktop this
//! check is compiled out and the post-login destination is always `/`.

use dioxus::prelude::*;
use uuid::Uuid;

use api_types::{LoginRequest, LoginResponse, PublicProfile, SelectProfileRequest};
use client_api::ApiError;

use crate::auth::{use_auth, AuthContext};
use crate::route::Route;

enum PickerState {
    Checking,
    Profiles(Vec<PublicProfile>),
    Error(String),
}

/// Shared "we have a `LoginResponse`, finish establishing the session" tail
/// — used by both the passwordless `select-profile` path and the password
/// `login` path below. Mirrors the original plain-form `LoginPage`'s own
/// post-login sequence: `LoginResponse` carries no `user_preferences` (see
/// `crates/api-types/src/user.rs`), so it's fetched separately with the
/// freshly issued access token before populating `AuthContext` — every page
/// reads a fully-populated context from the moment it navigates past
/// `/login`. Callers still do their own `nav.replace(Route::Home {})` after
/// awaiting this — kept out of this helper so it doesn't need to name
/// `dioxus_router`'s `Navigator` type explicitly.
async fn finish_login(mut auth: AuthContext, response: LoginResponse) {
    let mut authed_client = auth.client.read().clone();
    authed_client.set_token(Some(response.access_token.clone()));
    let preferences = authed_client.get_preferences().await.unwrap_or_default();
    auth.set_session(response.user, response.access_token, preferences);
}

/// Where a freshly-signed-in caller belongs: the server wizard when this
/// server's first-run setup was never finished, the library otherwise.
/// Web-only — see this module's doc comment for why the desktop client is
/// never sent to the *server's* wizard.
fn post_login_route(wizard_pending: bool) -> Route {
    if wizard_pending && cfg!(target_arch = "wasm32") {
        Route::SetupWizard {}
    } else {
        Route::Home {}
    }
}

/// One-letter avatar glyph for a username — first character, uppercased.
/// Falls back to "?" for the (invalid, shouldn't happen) empty-username
/// case.
fn initial(username: &str) -> String {
    username
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

#[component]
pub fn LoginPage() -> Element {
    let mut auth = use_auth();
    let nav = use_navigator();

    let mut state = use_signal(|| PickerState::Checking);

    // `setup.completed` is false on this server — every successful sign-in
    // below lands on the wizard rather than the library. Set by the
    // `setup_status` probe in the effect just below.
    let mut wizard_pending = use_signal(|| false);

    // Inline password sub-form state — which profile (if any) currently has
    // its password field expanded, plus that form's own fields/error/busy
    // flag.
    let mut selected_id = use_signal(|| None::<Uuid>);
    let mut password = use_signal(String::new);
    let mut password_error = use_signal(|| None::<String>);
    let mut password_submitting = use_signal(|| false);

    // Passwordless picks go straight to `select-profile` with no form of
    // their own — this pair covers that path instead.
    let mut select_busy = use_signal(|| None::<Uuid>);
    let mut select_error = use_signal(|| None::<String>);

    // First-run detection, then the multi-user bootstrap check — see this
    // module's doc comment. Runs once on mount, same pattern the original
    // form used for its own `setup_status` check.
    use_effect(move || {
        let client = auth.client.read().clone();
        spawn(async move {
            if let Ok(status) = client.setup_status().await {
                if status.needs_setup {
                    nav.replace(Route::Setup {});
                    return;
                }
                // Admin exists but the wizard never finished — remembered
                // here and acted on after the session is established, since
                // the wizard needs one. See this module's doc comment.
                wizard_pending.set(!status.setup_completed);
            }

            match client.get_multi_user_setting().await {
                Ok(resp) if !resp.enabled => {
                    // Multi-user off: bootstrap the implicit session from the
                    // single profile this mode reports, and skip the picker
                    // entirely.
                    // Independent reads — fired concurrently rather than one
                    // after the other. `get_preferences` ends up called even
                    // on the (rare) empty-profiles/error branches below, but
                    // it already degrades to `unwrap_or_default`, so that's
                    // a harmless extra request in an edge case in exchange
                    // for one round-trip instead of two on the common path.
                    let (profiles, preferences) =
                        futures::join!(client.list_profiles(), client.get_preferences());
                    match profiles {
                        Ok(profiles) if !profiles.is_empty() => {
                            let profile = profiles.into_iter().next().expect("checked non-empty");
                            auth.mark_auth_not_required(profile, preferences.unwrap_or_default());
                            nav.replace(post_login_route(*wizard_pending.read()));
                        }
                        Ok(_) => {
                            state.set(PickerState::Error(
                                "Server reports multi-user is off but has no account yet — \
                                 complete setup first."
                                    .to_string(),
                            ));
                        }
                        Err(err) => state.set(PickerState::Error(err.to_string())),
                    }
                }
                // Reported `enabled: true` directly, or the expected
                // `401`/`403` from the bypass requiring a real token —
                // either way, a real profile pick/login is required.
                Ok(_)
                | Err(ApiError::Status { status: 401, .. })
                | Err(ApiError::Status { status: 403, .. }) => {
                    auth.mark_auth_required();
                    match client.list_profiles().await {
                        Ok(profiles) => state.set(PickerState::Profiles(profiles)),
                        Err(err) => state.set(PickerState::Error(err.to_string())),
                    }
                }
                Err(err) => state.set(PickerState::Error(err.to_string())),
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
                    nav.replace(post_login_route(*wizard_pending.read()));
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
            PickerState::Profiles(profiles) => {
                profiles.iter().find(|p| p.id == profile_id).map(|p| p.username.clone())
            }
            _ => None,
        };
        let Some(username) = username else {
            return;
        };
        let entered_password = password.read().clone();
        if entered_password.is_empty() {
            password_error.set(Some("Enter a password.".to_string()));
            return;
        }
        password_error.set(None);
        password_submitting.set(true);
        spawn(async move {
            let client = auth.client.read().clone();
            let result = client
                .login(&LoginRequest { username, password: entered_password })
                .await;
            match result {
                Ok(response) => {
                    finish_login(auth, response).await;
                    nav.replace(post_login_route(*wizard_pending.read()));
                }
                Err(err) => {
                    password_submitting.set(false);
                    password_error.set(Some(err.to_string()));
                }
            }
        });
    };

    rsx! {
        div { class: "page page-login",
            {match &*state.read() {
                PickerState::Checking => rsx! {
                    div { class: "login-card",
                        p { class: "loading", "Loading…" }
                    }
                },
                PickerState::Error(msg) => rsx! {
                    div { class: "login-card",
                        h1 { "Sign in" }
                        div { class: "form-error", role: "alert", "{msg}" }
                    }
                },
                PickerState::Profiles(profiles) => rsx! {
                    div { class: "login-card profile-picker-card",
                        h1 { "Who's watching?" }
                        p { class: "login-subtitle", "Choose an account to continue." }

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
                                    } else if *select_busy.read() == Some(profile.id) {
                                        span { class: "hint", "Signing in…" }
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

                                    div { class: "profile-password-form-header",
                                        label { r#for: "profile-password", "Password for {profile.username}" }
                                        button {
                                            r#type: "button",
                                            onclick: move |_| {
                                                selected_id.set(None);
                                                password.set(String::new());
                                                password_error.set(None);
                                            },
                                            "Choose another profile"
                                        }
                                    }

                                    if let Some(msg) = password_error.read().as_ref() {
                                        div { class: "form-error", role: "alert", "{msg}" }
                                    }

                                    input {
                                        id: "profile-password",
                                        r#type: "password",
                                        autocomplete: "current-password",
                                        autofocus: true,
                                        value: "{password}",
                                        oninput: move |evt| password.set(evt.value()),
                                    }

                                    button {
                                        r#type: "submit",
                                        disabled: *password_submitting.read(),
                                        {if *password_submitting.read() { "Signing in..." } else { "Sign in" }}
                                    }
                                }
                            }
                        }
                    }
                },
            }}
        }
    }
}
