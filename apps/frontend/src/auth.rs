//! Top-level `AuthContext` — current user, session token, `is_admin`, and
//! the loaded `user_preferences` — provided at the app root via Dioxus
//! context/signals, per `docs/FRONTEND_DESIGN.md`'s "State & auth" section.
//! Every page reads this instead of holding its own copy or re-fetching.
//!
//! Token storage note (per the design doc): the access token lives only in
//! this in-memory signal (never `localStorage`) — a page refresh loses it
//! and the app is expected to re-establish a session via
//! `POST /api/v1/auth/refresh` using a refresh token, once that flow is
//! wired up by a later agent. This crate only provides the signal the
//! refresh flow would write into.

use api_types::{PublicProfile, User, UserPreferences};
use client_api::ApiClient;
use dioxus::prelude::*;
use time::OffsetDateTime;

use crate::{device_identity, server_config};

/// Fallback base URL when no server has been configured yet
/// (`server_config::load()` returns `None`). Empty means "the page's own
/// origin" — a same-origin `fetch`/`XMLHttpRequest` needs no host at all,
/// which is exactly right for the (web-only) case of the frontend being
/// served by the same `server` binary that hosts `/api/v1`. In practice
/// this constant is only ever the *starting* value for a signal `app::App`
/// immediately overwrites once the first-launch "connect to server" screen
/// (`pages::connect`) runs — real deployments (and every desktop build,
/// which has no "own origin" to fall back to at all) go through that flow
/// and end up on a `server_config`-persisted URL instead.
pub const API_BASE_URL: &str = "";

#[derive(Clone, Copy)]
pub struct AuthContext {
    pub client: Signal<ApiClient>,
    pub current_user: Signal<Option<User>>,
    pub session_token: Signal<Option<String>>,
    pub is_admin: Signal<bool>,
    pub user_preferences: Signal<UserPreferences>,
    /// Whether `auth.multi_user_enabled` is on, as determined once by
    /// `pages::login`'s bootstrap check (`GET /admin/auth/multi-user`,
    /// which itself bypasses to the implicit bootstrap-admin identity —
    /// succeeding with no token at all — exactly when multi-user is off;
    /// see `crates/server/src/auth.rs`'s doc comment). `None` until that
    /// check resolves.
    pub auth_required: Signal<Option<bool>>,
}

impl AuthContext {
    /// A session is usable either the normal way (a real bearer token from
    /// `login`/`select-profile`/`refresh`) or — the zero-friction default —
    /// once [`Self::mark_auth_not_required`] has established that
    /// `auth.multi_user_enabled` is off, in which case the server accepts
    /// every request as the implicit bootstrap admin with no token
    /// required at all, so there is nothing to wait on.
    pub fn is_authenticated(&self) -> bool {
        self.session_token.read().is_some() || matches!(*self.auth_required.read(), Some(false))
    }

    /// Called once login/refresh succeeds: stores the token on both the
    /// signal (so components can read it) and the `ApiClient` (so every
    /// subsequent request carries it automatically).
    pub fn set_session(
        &mut self,
        user: User,
        access_token: String,
        preferences: UserPreferences,
    ) {
        self.is_admin.set(user.is_admin);
        self.client.write().set_token(Some(access_token.clone()));
        self.session_token.set(Some(access_token));
        self.current_user.set(Some(user));
        self.user_preferences.set(preferences);
    }

    /// Logout / expired-session cleanup. Also resets `auth_required` to
    /// `None` (unknown) rather than leaving it at its last-known value — the
    /// caller lands back on `/login`, which re-runs the bootstrap check from
    /// scratch, so it should re-establish the implicit session (multi-user
    /// off) or show the profile picker (multi-user on) as if freshly
    /// loaded, never trust a stale answer.
    pub fn clear_session(&mut self) {
        self.client.write().clear_token();
        self.session_token.set(None);
        self.current_user.set(None);
        self.is_admin.set(false);
        self.user_preferences.set(UserPreferences::default());
        self.auth_required.set(None);
    }

    /// Called once `pages::login`'s bootstrap check confirms
    /// `auth.multi_user_enabled` is **off**: establishes the implicit
    /// bootstrap-admin session — no token involved, per this module's and
    /// `crates/server/src/auth.rs`'s doc comments — from the single
    /// [`PublicProfile`] `GET /auth/profiles` reports in that mode.
    ///
    /// `PublicProfile` carries no `is_admin`/`created_at` (deliberately
    /// minimal — see its own doc comment), so `User::is_admin` is hardcoded
    /// `true` here rather than guessed: the implicit identity this profile
    /// stands in for is *always* the bootstrap admin, by construction
    /// (`crates/server/src/auth.rs`'s `implicit_admin_auth_user`). Likewise
    /// `created_at` is a harmless placeholder — nothing in this app
    /// displays it for the current user, only for the `/admin/users`
    /// listing's real `User` rows. Deliberately `OffsetDateTime::UNIX_EPOCH`
    /// rather than `now_utc()`: `std::time` (which the `time` crate's "now"
    /// functions read) is unimplemented on `wasm32-unknown-unknown` and
    /// panics outright ("time not implemented on this platform") —
    /// silently, since nothing installs a panic hook by default, which is
    /// exactly what made this look like a mystery hang rather than a
    /// crash. A fixed constant needs no clock at all and is just as
    /// harmless as a fake "now" would have been for a value nothing reads.
    pub fn mark_auth_not_required(&mut self, profile: PublicProfile, preferences: UserPreferences) {
        self.auth_required.set(Some(false));
        self.is_admin.set(true);
        self.current_user.set(Some(User {
            id: profile.id,
            username: profile.username,
            is_admin: true,
            created_at: OffsetDateTime::UNIX_EPOCH,
        }));
        self.user_preferences.set(preferences);
    }

    /// Called once `pages::login`'s bootstrap check confirms
    /// `auth.multi_user_enabled` is **on** — a real profile pick/login is
    /// required before anything else in `AuthContext` is populated.
    pub fn mark_auth_required(&mut self) {
        self.auth_required.set(Some(true));
    }
}

/// Builds the `AuthContext` and provides it to the whole component tree.
/// Call once, from the root `App` component. The `ApiClient` seeds its base
/// URL from `server_config::load()` when this install has already been
/// through the first-launch "connect to server" screen (`pages::connect`)
/// — falling back to [`API_BASE_URL`] (same-origin) otherwise, which
/// `app::App` immediately overwrites via `ApiClient::set_base_url` once
/// that screen runs, same as a fresh login overwrites the token.
pub fn use_provide_auth_context() -> AuthContext {
    use_context_provider(|| {
        let base_url = server_config::load()
            .map(|config| config.base_url)
            .unwrap_or_else(|| API_BASE_URL.to_string());
        // The one place this install's device identity is attached to the
        // client, so every subsequent request carries it — which is what
        // registers this device in the server's admin Devices list and what
        // lets an administrator's revocation actually reach it. `None` on
        // the web build (a browser tab is not a device); see
        // `device_identity`'s doc comment.
        let mut client = ApiClient::new(base_url.clone());
        client.set_device(device_identity::for_server(&base_url));
        AuthContext {
            client: Signal::new(client),
            current_user: Signal::new(None),
            session_token: Signal::new(None),
            is_admin: Signal::new(false),
            user_preferences: Signal::new(UserPreferences::default()),
            auth_required: Signal::new(None),
        }
    })
}

/// Reads the `AuthContext` provided by an ancestor. Panics (via Dioxus's
/// usual context-missing message) if called outside the `Router` tree.
pub fn use_auth() -> AuthContext {
    use_context::<AuthContext>()
}
