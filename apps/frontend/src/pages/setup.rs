//! `/setup` — first-run wizard: create the first admin user. See
//! `docs/PHASE1_DESIGN.md`'s `/api/v1/setup` section and
//! `crates/server/src/routes/setup.rs`.
//!
//! Not part of `docs/FRONTEND_DESIGN.md`'s "Routing" list (that doc only
//! enumerates the post-setup app) — reached automatically from `/login`
//! when `GET /setup/status` reports `needs_setup: true`, and guards itself
//! the same way in reverse: if setup already happened, it bounces to
//! `/login` instead of re-running.
//!
//! Per `crates/server/src/routes/setup.rs`'s doc comment, the storage
//! backend is actually selected before the server process starts (config/
//! env, `database.url`) — it cannot be hot-swapped by this wizard. Earlier
//! this page still rendered an editable backend picker + connection-string
//! field that looked functional but silently did nothing server-side. It's
//! now a read-only "Running on: ..." display, sourced from the
//! `storage_backend` field `GET /setup/status` reports (resolved
//! server-side from `config.database.url`), with a short note pointing at
//! how to actually change it. This page's real job, same as the handler's,
//! is creating the first admin account.
//!
//! Also shows a dependency-status panel (`GET /admin/system/dependencies`
//! via `client_api::ApiClient::admin_dependencies`) so an operator can see
//! before creating the admin account whether `ffmpeg`/`ffprobe`/`fpcalc`
//! are actually reachable. That endpoint requires an admin bearer token
//! server-side (`AdminUser`), which by construction doesn't exist yet at
//! this point in a genuine first run (no admin account, so nothing to log
//! in as) — the panel treats the resulting `401`/`403` as "not available
//! yet" rather than an error, and still degrades gracefully for a real
//! failure (server unreachable, etc).

use dioxus::prelude::*;
use serde_json::Value as JsonValue;

use api_types::{SetupRequest, StorageBackend};
use client_api::ApiError;

use crate::auth::use_auth;
use crate::route::Route;

fn default_connection_string(backend: StorageBackend) -> String {
    match backend {
        StorageBackend::Sqlite => "sqlite://streamit.db".to_string(),
        StorageBackend::Postgres => {
            "postgres://user:password@localhost:5432/streamit".to_string()
        }
    }
}

fn backend_label(backend: StorageBackend) -> &'static str {
    match backend {
        StorageBackend::Sqlite => "SQLite",
        StorageBackend::Postgres => "PostgreSQL",
    }
}

/// One row of `GET /admin/system/dependencies`'s `dependencies` array.
/// Parsed by hand from the raw `JsonValue` `client_api::ApiClient::
/// admin_dependencies` hands back (no typed `api-types` DTO for this
/// endpoint — see that method's doc comment), same convention this page
/// already used for `needs_setup`/`storage_backend`.
#[derive(Clone, PartialEq)]
struct DependencyStatus {
    name: String,
    found: bool,
    version: Option<String>,
}

fn parse_dependencies(value: &JsonValue) -> Option<Vec<DependencyStatus>> {
    let items = value.get("dependencies")?.as_array()?;
    Some(
        items
            .iter()
            .map(|item| DependencyStatus {
                name: item
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string(),
                found: item.get("found").and_then(JsonValue::as_bool).unwrap_or(false),
                version: item
                    .get("version")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string),
            })
            .collect(),
    )
}

#[derive(Clone, PartialEq)]
enum DependenciesState {
    Loading,
    Loaded(Vec<DependencyStatus>),
    /// The endpoint requires admin auth and no session exists yet — expected
    /// during a genuine first run, not a real error.
    Unavailable,
    Error(String),
}

/// Short, platform-labeled, copy-pasteable install commands for a missing
/// tool. Deliberately just text — this UI never attempts to run any of
/// these itself. Not exhaustive; picks the package manager most likely to
/// already be on hand for each platform.
fn install_guidance(tool_name: &str) -> &'static [(&'static str, &'static str)] {
    match tool_name {
        "ffmpeg" | "ffprobe" => &[
            ("macOS (Homebrew)", "brew install ffmpeg"),
            ("Debian/Ubuntu (APT)", "sudo apt install ffmpeg"),
            ("Windows (winget)", "winget install ffmpeg"),
        ],
        "fpcalc" => &[
            ("macOS (Homebrew)", "brew install chromaprint"),
            ("Debian/Ubuntu (APT)", "sudo apt install libchromaprint-tools"),
            (
                "Windows",
                "Download a build from https://acoustid.org/chromaprint and put fpcalc.exe on PATH",
            ),
        ],
        _ => &[],
    }
}

#[component]
pub fn SetupPage() -> Element {
    let auth = use_auth();
    let nav = use_navigator();

    // The backend actually in effect, per `GET /setup/status`'s
    // `storage_backend` field — `None` until that request resolves.
    // Read-only: nothing in this page can change it (see module doc
    // comment).
    let mut current_backend = use_signal(|| None::<StorageBackend>);

    let mut admin_username = use_signal(String::new);
    let mut admin_password = use_signal(String::new);
    let mut confirm_password = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut submitting = use_signal(|| false);
    let mut done = use_signal(|| false);

    let mut deps_state = use_signal(|| DependenciesState::Loading);

    // Already configured (an admin exists) — nothing for this wizard to
    // do, send the caller to the login form instead. Also picks up the
    // real storage backend for the read-only display above.
    use_effect(move || {
        let client = auth.client.read().clone();
        spawn(async move {
            if let Ok(status) = client.setup_status().await {
                if !status.needs_setup {
                    nav.replace(Route::Login {});
                    return;
                }
                current_backend.set(Some(status.storage_backend));
            }
        });
    });

    // Dependency status is independent of the account-creation form and of
    // `setup_status` above — fetched once, on mount.
    use_effect(move || {
        let client = auth.client.read().clone();
        spawn(async move {
            match client.admin_dependencies().await {
                Ok(value) => match parse_dependencies(&value) {
                    Some(rows) => deps_state.set(DependenciesState::Loaded(rows)),
                    None => deps_state.set(DependenciesState::Error(
                        "unexpected response shape".to_string(),
                    )),
                },
                Err(ApiError::Status { status: 401, .. }) | Err(ApiError::Status { status: 403, .. }) => {
                    deps_state.set(DependenciesState::Unavailable);
                }
                Err(err) => deps_state.set(DependenciesState::Error(err.to_string())),
            }
        });
    });

    let mut submit = move || {
        let entered_username = admin_username.read().trim().to_string();
        let entered_password = admin_password.read().clone();
        let entered_confirm = confirm_password.read().clone();

        // Mirrors the server's own validation
        // (`crates/server/src/routes/setup.rs`) so a bad entry fails fast
        // client-side instead of round-tripping to find out.
        if entered_username.is_empty() {
            error.set(Some("Choose an admin username.".to_string()));
            return;
        }
        if entered_password.len() < 8 {
            error.set(Some("Password must be at least 8 characters.".to_string()));
            return;
        }
        if entered_password != entered_confirm {
            error.set(Some("Passwords don't match.".to_string()));
            return;
        }

        error.set(None);
        submitting.set(true);
        // `SetupRequest` still carries `storage_backend`/`connection_string`
        // for wire compatibility with the server's request shape, but
        // neither is user-editable here (see module doc comment) — send the
        // real detected backend and its matching default connection string
        // rather than anything the wizard invented, so the server's own
        // mismatch check has nothing to warn about.
        let selected_backend = current_backend.read().unwrap_or(StorageBackend::Sqlite);
        let connection_string = default_connection_string(selected_backend);
        spawn(async move {
            let client = auth.client.read().clone();
            let request = SetupRequest {
                storage_backend: selected_backend,
                connection_string,
                admin_username: entered_username,
                admin_password: entered_password,
            };

            match client.setup(&request).await {
                Ok(_response) => {
                    // `SetupResponse` only carries the new admin's `User`,
                    // no session token — the server issues tokens from
                    // `/auth/login`, not `/setup`. Send the caller there to
                    // sign in with the account they just created.
                    submitting.set(false);
                    done.set(true);
                    nav.replace(Route::Login {});
                }
                Err(err) => {
                    submitting.set(false);
                    error.set(Some(err.to_string()));
                }
            }
        });
    };

    rsx! {
        div { class: "page page-setup",
            div { class: "setup-card",
                h1 { "Set up StreamIt" }
                p { class: "setup-subtitle",
                    "One-time first-run setup. Create the first admin account."
                }

                if *done.read() {
                    div { class: "form-success", role: "status",
                        "Admin account created. Redirecting to sign in..."
                    }
                }

                if let Some(msg) = error.read().as_ref() {
                    div { class: "form-error", role: "alert", "{msg}" }
                }

                section { class: "setup-backend-info",
                    h2 { "Database" }
                    p {
                        "Running on: "
                        strong {
                            {match *current_backend.read() {
                                Some(backend) => backend_label(backend),
                                None => "checking...",
                            }}
                        }
                    }
                    p { class: "hint",
                        "The storage backend is chosen via server configuration (the "
                        code { "database.url" }
                        " setting, or the "
                        code { "STREAMIT_DATABASE__URL" }
                        " environment variable) before the server starts listening — not "
                        "through this wizard. To use a different backend, reconfigure the "
                        "server and restart it."
                    }
                }

                section { class: "setup-dependencies",
                    h2 { "Dependency status" }
                    p { class: "hint",
                        "ffmpeg, ffprobe, and fpcalc are used for transcoding and audio "
                        "fingerprinting. This is a read-only check — nothing here installs "
                        "anything."
                    }
                    {match &*deps_state.read() {
                        DependenciesState::Loading => rsx! {
                            p { "Checking..." }
                        },
                        DependenciesState::Unavailable => rsx! {
                            p { class: "hint",
                                "Dependency status requires an admin sign-in, which isn't "
                                "available yet during first-run setup. Check again from the "
                                "server's admin area once you've created the account below "
                                "and signed in."
                            }
                        },
                        DependenciesState::Error(msg) => rsx! {
                            p { class: "form-error", role: "alert",
                                "Couldn't check dependency status: {msg}"
                            }
                        },
                        DependenciesState::Loaded(rows) => rsx! {
                            ul { class: "setup-deps-list",
                                for dep in rows.iter().cloned() {
                                    li { key: "{dep.name}", class: "setup-dep-row",
                                        span { class: "setup-dep-name", "{dep.name}" }
                                        " — "
                                        span {
                                            class: if dep.found { "setup-dep-status ok" } else { "setup-dep-status missing" },
                                            {if dep.found { "found" } else { "not found" }}
                                        }
                                        if let Some(version) = dep.version.as_ref() {
                                            " ("
                                            span { class: "setup-dep-version", "{version}" }
                                            ")"
                                        }
                                        if !dep.found {
                                            div { class: "setup-dep-guidance",
                                                for (platform , cmd) in install_guidance(&dep.name) {
                                                    div { class: "setup-dep-guidance-row",
                                                        span { class: "hint", "{platform}: " }
                                                        code { "{cmd}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                    }}
                }

                form {
                    class: "setup-form",
                    onsubmit: move |evt| {
                        evt.prevent_default();
                        submit();
                    },

                    label { r#for: "setup-username", "Admin username" }
                    input {
                        id: "setup-username",
                        r#type: "text",
                        autocomplete: "username",
                        value: "{admin_username}",
                        oninput: move |evt| admin_username.set(evt.value()),
                    }

                    label { r#for: "setup-password", "Admin password" }
                    input {
                        id: "setup-password",
                        r#type: "password",
                        autocomplete: "new-password",
                        value: "{admin_password}",
                        oninput: move |evt| admin_password.set(evt.value()),
                    }

                    label { r#for: "setup-confirm", "Confirm password" }
                    input {
                        id: "setup-confirm",
                        r#type: "password",
                        autocomplete: "new-password",
                        value: "{confirm_password}",
                        oninput: move |evt| confirm_password.set(evt.value()),
                    }

                    button {
                        r#type: "submit",
                        disabled: *submitting.read(),
                        {if *submitting.read() { "Creating admin account..." } else { "Finish setup" }}
                    }
                }
            }
        }
    }
}
