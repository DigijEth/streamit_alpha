//! `/setup/wizard` — the multi-step first-run wizard for the **server**:
//! name the instance, point it at the movie/TV/ROM folders, decide whether
//! it should be reachable from outside the house and on what port, enter
//! any metadata API keys, and finally mark `setup.completed`.
//!
//! Distinct from `pages::setup` (`/setup`), which is the single-screen
//! "create the first admin account" form and stays as the minimal path a
//! headless deployment can drive. This wizard picks up where that leaves
//! off and assumes an admin session already exists — every endpoint it
//! touches is `AdminUser`-gated. On a genuinely fresh server that is not a
//! problem in practice: `auth.multi_user_enabled` defaults to off, so the
//! server accepts the implicit bootstrap-admin identity with no token at
//! all (`crates/server/src/auth.rs`), which is exactly the state a
//! first-run operator is in. When it *is* a problem — someone deep-linked
//! here on a multi-user server without signing in — the gate below says so
//! and links to `/login` rather than rendering four steps that will all
//! fail on save.
//!
//! # Why every step writes through an endpoint that already existed
//!
//! There is no `POST /setup/wizard`. Each step commits through the same
//! route the corresponding admin page uses — `PATCH
//! /admin/settings/server`, `POST /libraries`, `PATCH
//! /admin/settings/network`, `PATCH /admin/providers/{key}/settings` — and
//! that is a deliberate choice rather than an omission:
//!
//! * **Resumability falls out of it for free.** A wizard that batched
//!   everything into one final submission would lose all of it if the
//!   operator closed the tab on step 3, and would have nothing to re-read
//!   on the way back in. Because each step persists as it is completed,
//!   leaving and returning simply re-loads what is already stored and puts
//!   the operator back in front of it.
//! * **A library created here is the same row the Libraries page would
//!   have created**, with the same validation and the same scan behaviour,
//!   because it went through the same handler. A parallel wizard-only
//!   creation path is exactly how the two drift.
//! * **Nothing on screen can be a lie.** Every step reads its state back
//!   from the server, so "saved" means the server said so.
//!
//! # Skippability
//!
//! Every step past the first can be skipped, and the first one is
//! pre-filled with a working default, so there is no state in which the
//! operator is stuck. Skipping is not the same as saving an empty value:
//! "Skip" advances without writing anything at all, leaving whatever is
//! already stored intact. This matters most on the API-keys step — several
//! metadata providers work with no key — and on the media step, where an
//! operator with an unusual layout is better served by the full Libraries
//! page than by three fixed slots.
//!
//! Outside `AppShell` on purpose, exactly like `/setup` and `/login`: a
//! caller who has not established a session yet has to be able to reach it,
//! and `AppShell` would bounce them straight back to the login screen.

use std::collections::HashMap;

use dioxus::prelude::*;

use api_types::{
    CreateLibraryRequest, Library, MediaItemType, NetworkSettingsResponse,
    ProviderCredentialStatus, UpdateNetworkSettingsRequest, UpdateProviderSettingsRequest,
    UpdateServerSettingsRequest,
};
use client_api::ApiError;

use crate::auth::use_auth;
use crate::components::FolderBrowser;
use crate::route::Route;

/// Longest server name accepted. mDNS service instance names are capped at
/// 63 bytes by the protocol itself, and this name is what gets advertised —
/// a longer one would be silently truncated in every client's discovery
/// picker, so it is refused here where the operator can see why.
const MAX_SERVER_NAME_LEN: usize = 63;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Name,
    Media,
    RemoteAccess,
    ApiKeys,
    Finish,
}

impl Step {
    const ALL: [Step; 5] = [
        Step::Name,
        Step::Media,
        Step::RemoteAccess,
        Step::ApiKeys,
        Step::Finish,
    ];

    fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    fn label(self) -> &'static str {
        match self {
            Step::Name => "Name",
            Step::Media => "Media",
            Step::RemoteAccess => "Remote access",
            Step::ApiKeys => "Metadata keys",
            Step::Finish => "Finish",
        }
    }

    fn next(self) -> Step {
        Self::ALL
            .get(self.index() + 1)
            .copied()
            .unwrap_or(Step::Finish)
    }

    fn prev(self) -> Step {
        if self.index() == 0 {
            self
        } else {
            Self::ALL[self.index() - 1]
        }
    }
}

/// Which of the three fixed media slots a folder-browser popup is currently
/// filling. One signal rather than three booleans so two pickers can never
/// be open at once.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MediaSlot {
    Movies,
    Shows,
    Roms,
}

impl MediaSlot {
    const ALL: [MediaSlot; 3] = [MediaSlot::Movies, MediaSlot::Shows, MediaSlot::Roms];

    /// The library name this slot creates. Matches what an operator would
    /// have typed on the Libraries page, and is what the "you already have
    /// one of these" check below matches against.
    fn library_name(self) -> &'static str {
        match self {
            MediaSlot::Movies => "Movies",
            MediaSlot::Shows => "TV Shows",
            MediaSlot::Roms => "ROMs",
        }
    }

    fn item_type(self) -> MediaItemType {
        match self {
            MediaSlot::Movies => MediaItemType::Movie,
            MediaSlot::Shows => MediaItemType::Show,
            MediaSlot::Roms => MediaItemType::Game,
        }
    }

    fn heading(self) -> &'static str {
        match self {
            MediaSlot::Movies => "Movies",
            MediaSlot::Shows => "TV Shows",
            MediaSlot::Roms => "ROMs",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            MediaSlot::Movies => {
                "The folder that holds your movie files. Sub-folders are scanned too."
            }
            MediaSlot::Shows => {
                "The folder that holds your show folders — one folder per show, seasons inside."
            }
            MediaSlot::Roms => {
                "The folder that holds your ROM files. StreamIt stores these as a library now; \
                 matching and launching them is a later phase, so nothing will scan them yet."
            }
        }
    }
}

/// Whether the wizard can run at all, decided once on mount. Rendering four
/// steps that are all going to fail their saves would be worse than saying
/// why up front.
#[derive(Clone, PartialEq)]
enum Gate {
    Checking,
    /// Good to go. `already_completed` is `setup.completed` as it stood on
    /// entry — true means this is a deliberate re-run, not a first run.
    Ready { already_completed: bool },
    /// No admin account exists yet, so there is nothing to authenticate as
    /// and nothing to own the settings this wizard writes.
    NeedsAdminAccount,
    /// An admin account exists and logins are enforced, but this caller
    /// hasn't signed in.
    NeedsSignIn,
    Error(String),
}

fn field_label(field: &str) -> &str {
    match field {
        "api_key" => "API key",
        "client_id" => "Client ID",
        "client_secret" => "Client secret",
        other => other,
    }
}

#[component]
pub fn SetupWizardPage() -> Element {
    let auth = use_auth();
    let nav = use_navigator();

    let mut gate = use_signal(|| Gate::Checking);
    let mut step = use_signal(|| Step::Name);

    // --- step 1: name -------------------------------------------------
    let mut server_name = use_signal(String::new);
    let mut name_error = use_signal(|| None::<String>);

    // --- step 2: media directories ------------------------------------
    let mut media_paths = use_signal(HashMap::<usize, String>::new);
    let mut browsing = use_signal(|| None::<MediaSlot>);
    let mut libraries = use_signal(Vec::<Library>::new);
    let mut media_error = use_signal(|| None::<String>);
    let mut media_note = use_signal(|| None::<String>);

    // --- step 3: remote access ----------------------------------------
    let mut network = use_signal(|| None::<NetworkSettingsResponse>);
    let mut remote_enabled = use_signal(|| false);
    let mut port_input = use_signal(String::new);
    let mut hostname_input = use_signal(String::new);
    let mut network_error = use_signal(|| None::<String>);

    // --- step 4: metadata keys ----------------------------------------
    let mut providers = use_signal(Vec::<ProviderCredentialStatus>::new);
    let mut key_inputs = use_signal(HashMap::<String, HashMap<String, String>>::new);
    let mut keys_error = use_signal(|| None::<String>);
    let mut keys_note = use_signal(|| None::<String>);

    // --- shared ---------------------------------------------------------
    let mut busy = use_signal(|| false);
    let mut finish_error = use_signal(|| None::<String>);

    // One load on mount for everything the wizard needs. Fired concurrently
    // — none of these four reads depends on another's result — so entering
    // the wizard costs one round-trip's latency rather than four.
    // Re-entering later re-runs exactly this, which is the whole of the
    // "resumable" story: the wizard has no state of its own to restore.
    use_effect(move || {
        let client = auth.client.read().clone();
        spawn(async move {
            let status = match client.setup_status().await {
                Ok(status) => status,
                Err(err) => {
                    gate.set(Gate::Error(err.to_string()));
                    return;
                }
            };
            if status.needs_setup {
                gate.set(Gate::NeedsAdminAccount);
                return;
            }

            let (server, libs, net, provs) = futures::join!(
                client.get_server_settings(),
                client.list_libraries(),
                client.get_network_settings(),
                client.admin_provider_settings(),
            );

            // `get_server_settings` is the canonical admin-gated probe here:
            // if it comes back 401/403 every other step's save would too, so
            // that is decided once, now, rather than four times later.
            match server {
                Ok(settings) => server_name.set(settings.server_name),
                Err(ApiError::Status { status: 401, .. })
                | Err(ApiError::Status { status: 403, .. }) => {
                    gate.set(Gate::NeedsSignIn);
                    return;
                }
                Err(err) => {
                    gate.set(Gate::Error(err.to_string()));
                    return;
                }
            }

            // The remaining three are each optional context for one step,
            // never a reason to refuse to show the wizard — a provider list
            // that failed to load costs the operator the API-keys step, not
            // the ability to name their server.
            if let Ok(libs) = libs {
                libraries.set(libs);
            }
            if let Ok(net) = net {
                remote_enabled.set(net.settings.remote_access_enabled);
                port_input.set(net.settings.port.to_string());
                hostname_input.set(net.settings.public_hostname.clone());
                network.set(Some(net));
            }
            if let Ok(provs) = provs {
                providers.set(provs.providers);
            }

            gate.set(Gate::Ready {
                already_completed: status.setup_completed,
            });
        });
    });

    // --- step commits ---------------------------------------------------
    // Each of these is "Next" for one step: validate, write, advance. A
    // failed write never advances — the operator would otherwise walk off a
    // step believing it saved.

    let save_name = move |_| {
        let name = server_name.read().trim().to_string();
        if name.is_empty() {
            name_error.set(Some("Give the server a name.".into()));
            return;
        }
        if name.chars().count() > MAX_SERVER_NAME_LEN {
            name_error.set(Some(format!(
                "Keep the name to {MAX_SERVER_NAME_LEN} characters or fewer — longer names get \
                 truncated when they're broadcast."
            )));
            return;
        }
        let client = auth.client.read().clone();
        name_error.set(None);
        busy.set(true);
        spawn(async move {
            let req = UpdateServerSettingsRequest {
                server_name: Some(name),
                setup_completed: None,
            };
            match client.update_server_settings(&req).await {
                Ok(settings) => {
                    server_name.set(settings.server_name);
                    step.set(Step::Media);
                }
                Err(err) => name_error.set(Some(err.to_string())),
            }
            busy.set(false);
        });
    };

    let save_media = move |_| {
        // One `CreateLibraryRequest` per filled slot, through the same
        // `POST /libraries` the Libraries page uses.
        let filled: Vec<(MediaSlot, String)> = MediaSlot::ALL
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let path = media_paths.read().get(&idx).cloned().unwrap_or_default();
                let path = path.trim().to_string();
                if path.is_empty() {
                    None
                } else {
                    Some((*slot, path))
                }
            })
            .collect();

        if filled.is_empty() {
            media_error.set(None);
            media_note.set(None);
            step.set(Step::RemoteAccess);
            return;
        }

        let client = auth.client.read().clone();
        media_error.set(None);
        media_note.set(None);
        busy.set(true);
        spawn(async move {
            let mut created = Vec::<String>::new();
            let mut failures = Vec::<String>::new();

            for (slot, path) in filled {
                let req = CreateLibraryRequest {
                    name: slot.library_name().to_string(),
                    item_type: slot.item_type(),
                    paths: vec![path],
                };
                match client.create_library(&req).await {
                    Ok(_) => created.push(slot.library_name().to_string()),
                    Err(err) => failures.push(format!("{}: {err}", slot.heading())),
                }
            }

            // Re-read rather than trusting the local tally — the list the
            // operator sees is the server's, not this page's guess at it.
            if let Ok(libs) = client.list_libraries().await {
                libraries.set(libs);
            }
            // Clear only what actually landed, so a retry doesn't
            // re-submit a library that already exists.
            if !created.is_empty() {
                let mut paths = media_paths.write();
                for (idx, slot) in MediaSlot::ALL.iter().enumerate() {
                    if created.iter().any(|name| name == slot.library_name()) {
                        paths.remove(&idx);
                    }
                }
            }

            busy.set(false);

            if failures.is_empty() {
                media_note.set(Some(format!("Created: {}.", created.join(", "))));
                step.set(Step::RemoteAccess);
            } else {
                // Partial success is reported as partial, never as success:
                // silently dropping one of three folders is precisely the
                // failure an operator would not notice until a library
                // turned up empty weeks later.
                if !created.is_empty() {
                    media_note.set(Some(format!("Created: {}.", created.join(", "))));
                }
                media_error.set(Some(format!(
                    "Couldn't create {} of the folders you chose — {}",
                    failures.len(),
                    failures.join("; ")
                )));
            }
        });
    };

    let save_network = move |_| {
        let raw_port = port_input.read().trim().to_string();
        let Ok(port) = raw_port.parse::<u16>() else {
            network_error.set(Some(
                "Enter a port number between 1024 and 65535.".to_string(),
            ));
            return;
        };
        // Mirrors the server's own check so an obviously bad value fails
        // here instead of round-tripping to find out.
        if port < 1024 {
            network_error.set(Some(format!(
                "Port {port} is reserved for system services. Pick something from 1024 to 65535 — \
                 8080 is a good default."
            )));
            return;
        }

        let req = UpdateNetworkSettingsRequest {
            remote_access_enabled: Some(*remote_enabled.read()),
            port: Some(port),
            public_hostname: Some(hostname_input.read().trim().to_string()),
        };
        let client = auth.client.read().clone();
        network_error.set(None);
        busy.set(true);
        spawn(async move {
            match client.update_network_settings(&req).await {
                Ok(updated) => {
                    remote_enabled.set(updated.settings.remote_access_enabled);
                    port_input.set(updated.settings.port.to_string());
                    hostname_input.set(updated.settings.public_hostname.clone());
                    network.set(Some(updated));
                    step.set(Step::ApiKeys);
                }
                Err(err) => network_error.set(Some(err.to_string())),
            }
            busy.set(false);
        });
    };

    let save_keys = move |_| {
        // Only providers the operator actually typed something into are
        // sent. A blank field means "leave whatever is stored alone", never
        // "clear it" — this is the one screen where an accidental clear
        // would be invisible until a metadata refresh started failing.
        let entered: Vec<(String, UpdateProviderSettingsRequest)> = key_inputs
            .read()
            .iter()
            .filter_map(|(provider_key, fields)| {
                let non_empty = |name: &str| {
                    fields
                        .get(name)
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty())
                };
                let req = UpdateProviderSettingsRequest {
                    api_key: non_empty("api_key"),
                    client_id: non_empty("client_id"),
                    client_secret: non_empty("client_secret"),
                };
                if req.api_key.is_none() && req.client_id.is_none() && req.client_secret.is_none() {
                    None
                } else {
                    Some((provider_key.clone(), req))
                }
            })
            .collect();

        if entered.is_empty() {
            keys_error.set(None);
            keys_note.set(None);
            step.set(Step::Finish);
            return;
        }

        let client = auth.client.read().clone();
        keys_error.set(None);
        keys_note.set(None);
        busy.set(true);
        spawn(async move {
            let mut saved = Vec::<String>::new();
            let mut failures = Vec::<String>::new();
            for (provider_key, req) in entered {
                match client.update_provider_settings(&provider_key, &req).await {
                    Ok(updated) => {
                        if let Some(existing) = providers
                            .write()
                            .iter_mut()
                            .find(|p| p.provider_key == provider_key)
                        {
                            *existing = updated;
                        }
                        key_inputs.write().remove(&provider_key);
                        saved.push(provider_key);
                    }
                    Err(err) => failures.push(format!("{provider_key}: {err}")),
                }
            }
            busy.set(false);

            if !saved.is_empty() {
                keys_note.set(Some(format!("Saved keys for: {}.", saved.join(", "))));
            }
            if failures.is_empty() {
                step.set(Step::Finish);
            } else {
                keys_error.set(Some(format!(
                    "Couldn't save {}: {}",
                    failures.len(),
                    failures.join("; ")
                )));
            }
        });
    };

    let finish = move |_| {
        let client = auth.client.read().clone();
        finish_error.set(None);
        busy.set(true);
        spawn(async move {
            let req = UpdateServerSettingsRequest {
                server_name: None,
                setup_completed: Some(true),
            };
            match client.update_server_settings(&req).await {
                Ok(_) => {
                    busy.set(false);
                    // The admin area is where the operator continues from
                    // here — and it only exists in the web build, so the
                    // desktop client (which can reach this route, even
                    // though it is not the surface this wizard is designed
                    // for) lands on the library instead of a route that
                    // doesn't exist for it.
                    #[cfg(target_arch = "wasm32")]
                    nav.replace(Route::AdminOverview {});
                    #[cfg(not(target_arch = "wasm32"))]
                    nav.replace(Route::Home {});
                }
                Err(err) => {
                    busy.set(false);
                    finish_error.set(Some(err.to_string()));
                }
            }
        });
    };

    // --- render ---------------------------------------------------------

    let current = *step.read();

    rsx! {
        div { class: "page page-setup-wizard",
            div { class: "wiz-card",
                {match &*gate.read() {
                    Gate::Checking => rsx! {
                        p { class: "loading", "Checking this server…" }
                    },
                    Gate::NeedsAdminAccount => rsx! {
                        h1 { "Set up StreamIt" }
                        p { class: "wiz-lede",
                            "This server doesn't have an administrator account yet. Create one "
                            "first — everything this wizard configures belongs to it."
                        }
                        Link { class: "wiz-primary", to: Route::Setup {}, "Create the admin account" }
                    },
                    Gate::NeedsSignIn => rsx! {
                        h1 { "Set up StreamIt" }
                        p { class: "wiz-lede",
                            "This server requires a login, and you're not signed in as an "
                            "administrator. Sign in first, then come back to this page."
                        }
                        Link { class: "wiz-primary", to: Route::Login {}, "Go to sign in" }
                    },
                    Gate::Error(msg) => rsx! {
                        h1 { "Set up StreamIt" }
                        div { class: "banner banner-error", role: "alert",
                            "Couldn't reach the server: {msg}"
                        }
                    },
                    Gate::Ready { already_completed } => rsx! {
                        h1 { "Set up StreamIt" }

                        if *already_completed {
                            div { class: "banner wiz-rerun-banner", role: "status",
                                "Setup is already finished on this server — you're re-running the "
                                "wizard. Nothing changes until you save a step, and skipping a step "
                                "leaves its current settings exactly as they are."
                            }
                        }

                        ol { class: "wiz-steps",
                            for s in Step::ALL {
                                li {
                                    key: "{s.label()}",
                                    class: if s == current {
                                        "wiz-step is-current"
                                    } else if s.index() < current.index() {
                                        "wiz-step is-done"
                                    } else {
                                        "wiz-step"
                                    },
                                    span { class: "wiz-step-num", "{s.index() + 1}" }
                                    span { class: "wiz-step-label", "{s.label()}" }
                                }
                            }
                        }

                        {match current {
                            // ---------------------------------------------------------- 1
                            Step::Name => rsx! {
                                section { class: "wiz-panel",
                                    h2 { "What should this server be called?" }
                                    p { class: "wiz-lede",
                                        "This name is broadcast over your local network. It's what "
                                        "people see in the StreamIt app when they pick which server "
                                        "to connect to, so make it something recognisable — "
                                        "\"Living Room Server\", not \"streamit-1\"."
                                    }
                                    if let Some(err) = name_error.read().as_ref() {
                                        div { class: "banner banner-error", role: "alert", "{err}" }
                                    }
                                    div { class: "wiz-field",
                                        label { r#for: "wiz-server-name", "Server name" }
                                        input {
                                            id: "wiz-server-name",
                                            r#type: "text",
                                            maxlength: "{MAX_SERVER_NAME_LEN}",
                                            value: "{server_name.read()}",
                                            oninput: move |evt| server_name.set(evt.value()),
                                            placeholder: "Living Room Server",
                                        }
                                        span { class: "hint",
                                            "You can rename it later from Settings; every client "
                                            "picks the new name up the next time it looks."
                                        }
                                    }
                                    div { class: "wiz-actions",
                                        button {
                                            r#type: "button",
                                            class: "wiz-primary",
                                            disabled: *busy.read(),
                                            onclick: save_name,
                                            if *busy.read() { "Saving…" } else { "Save and continue" }
                                        }
                                    }
                                }
                            },

                            // ---------------------------------------------------------- 2
                            Step::Media => rsx! {
                                section { class: "wiz-panel",
                                    h2 { "Where's your media?" }
                                    p { class: "wiz-lede",
                                        "Pick a folder for each kind of media you have. Browsing "
                                        "shows this server's own drives, not the ones on the "
                                        "computer you're reading this on — so pick the path as the "
                                        "server sees it."
                                    }

                                    if let Some(err) = media_error.read().as_ref() {
                                        div { class: "banner banner-error", role: "alert", "{err}" }
                                    }
                                    if let Some(note) = media_note.read().as_ref() {
                                        div { class: "banner banner-ok", role: "status", "{note}" }
                                    }

                                    for (idx , slot) in MediaSlot::ALL.iter().enumerate() {
                                        {
                                            let slot = *slot;
                                            let existing: Vec<String> = libraries
                                                .read()
                                                .iter()
                                                .filter(|lib| lib.item_type == slot.item_type())
                                                .map(|lib| lib.name.clone())
                                                .collect();
                                            let chosen = media_paths.read().get(&idx).cloned().unwrap_or_default();
                                            rsx! {
                                                div { class: "wiz-media-slot", key: "{slot.heading()}",
                                                    h3 { "{slot.heading()}" }
                                                    p { class: "hint", "{slot.hint()}" }
                                                    if !existing.is_empty() {
                                                        p { class: "wiz-existing",
                                                            "Already set up: {existing.join(\", \")}. "
                                                            "Choosing another folder here adds a second library "
                                                            "rather than replacing it."
                                                        }
                                                    }
                                                    div { class: "wiz-media-pick",
                                                        if chosen.is_empty() {
                                                            span { class: "wiz-media-empty", "No folder chosen" }
                                                        } else {
                                                            code { class: "wiz-media-path", "{chosen}" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            onclick: move |_| browsing.set(Some(slot)),
                                                            if chosen.is_empty() { "Browse…" } else { "Change…" }
                                                        }
                                                        if !chosen.is_empty() {
                                                            button {
                                                                r#type: "button",
                                                                onclick: move |_| { media_paths.write().remove(&idx); },
                                                                "Clear"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let Some(slot) = *browsing.read() {
                                        {
                                            let idx = MediaSlot::ALL.iter().position(|s| *s == slot).unwrap_or(0);
                                            rsx! {
                                                FolderBrowser {
                                                    on_select: move |path: String| {
                                                        media_paths.write().insert(idx, path);
                                                        browsing.set(None);
                                                    },
                                                    on_close: move |_| browsing.set(None),
                                                }
                                            }
                                        }
                                    }

                                    p { class: "hint",
                                        "Only need one of these, or have a layout that doesn't fit "
                                        "three slots? Skip this step — the Libraries page handles "
                                        "any number of libraries and multiple folders per library."
                                    }

                                    div { class: "wiz-actions",
                                        button {
                                            r#type: "button",
                                            class: "wiz-secondary",
                                            onclick: move |_| step.set(current.prev()),
                                            "Back"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wiz-skip",
                                            onclick: move |_| step.set(current.next()),
                                            "Skip for now"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wiz-primary",
                                            disabled: *busy.read(),
                                            onclick: save_media,
                                            if *busy.read() { "Creating libraries…" } else { "Create and continue" }
                                        }
                                    }
                                }
                            },

                            // ---------------------------------------------------------- 3
                            Step::RemoteAccess => rsx! {
                                section { class: "wiz-panel",
                                    h2 { "Remote access" }
                                    p { class: "wiz-lede",
                                        "On your own network there's nothing to do — the app finds "
                                        "this server by itself. This step is only about reaching it "
                                        "from somewhere else, and the only thing you have to decide "
                                        "is the port."
                                    }

                                    if let Some(err) = network_error.read().as_ref() {
                                        div { class: "banner banner-error", role: "alert", "{err}" }
                                    }

                                    div { class: "wiz-field",
                                        label { r#for: "wiz-port", "Port" }
                                        input {
                                            id: "wiz-port",
                                            r#type: "number",
                                            min: "1024",
                                            max: "65535",
                                            value: "{port_input.read()}",
                                            oninput: move |evt| port_input.set(evt.value()),
                                        }
                                        span { class: "hint",
                                            "8080 is the default and is fine unless something else "
                                            "on this machine already uses it."
                                        }
                                    }

                                    div { class: "wiz-field",
                                        label {
                                            input {
                                                r#type: "checkbox",
                                                checked: *remote_enabled.read(),
                                                onchange: move |evt| remote_enabled.set(evt.checked()),
                                            }
                                            " Allow connections from outside my home network"
                                        }
                                    }

                                    if *remote_enabled.read() {
                                        div { class: "wiz-field",
                                            label { r#for: "wiz-hostname", "Public hostname (optional)" }
                                            input {
                                                id: "wiz-hostname",
                                                r#type: "text",
                                                value: "{hostname_input.read()}",
                                                oninput: move |evt| hostname_input.set(evt.value()),
                                                placeholder: "myhouse.duckdns.org",
                                            }
                                            span { class: "hint",
                                                "If you use a dynamic-DNS name, put the bare host name "
                                                "here — no https://, no port, no trailing slash. Leave "
                                                "it empty to connect by IP address."
                                            }
                                        }

                                        // The honest part. StreamIt asks the router
                                        // nicely and that is the whole of its NAT
                                        // story; anything more would be a promise
                                        // this software cannot keep.
                                        div { class: "wiz-callout wiz-callout-warn",
                                            h3 { "About your router" }
                                            p {
                                                "StreamIt does not punch a hole through your router by "
                                                "itself. When it starts up with this turned on, it asks "
                                                "your router to forward this port automatically (UPnP / "
                                                "NAT-PMP). Plenty of routers ship with that switched off, "
                                                "and some ISP-supplied ones don't support it at all — when "
                                                "that happens the request just fails."
                                            }
                                            p {
                                                "So: if you can't reach this server from outside after "
                                                "restarting it, open your router's admin page and add a "
                                                "port-forwarding rule for port "
                                                strong { "{port_input.read()}" }
                                                " pointing at this machine. Nothing on this screen can do "
                                                "that part for you."
                                            }
                                            p {
                                                "Remote access also stays off until at least one admin "
                                                "account has a password set — otherwise turning it on "
                                                "would put an unlocked server on the internet."
                                            }
                                        }
                                    }

                                    div { class: "wiz-callout",
                                        h3 { "Your connection is encrypted either way" }
                                        p {
                                            "The link between the app and this server is TLS-encrypted "
                                            "end to end. There's no certificate to buy and no domain to "
                                            "register: the server generates its own identity, and the "
                                            "first time a client connects it remembers that identity and "
                                            "refuses to connect again if it ever changes — the same "
                                            "trust-on-first-use approach SSH uses."
                                        }
                                        {match network.read().as_ref().and_then(|n| n.certificate_fingerprint.clone()) {
                                            Some(fingerprint) => rsx! {
                                                p { class: "hint",
                                                    "This server's fingerprint is below. It's optional, but if you "
                                                    "want to be certain no one is impersonating your server, compare "
                                                    "it with what a client shows the first time it connects:"
                                                }
                                                code { class: "wiz-fingerprint", "{fingerprint}" }
                                            },
                                            None => rsx! {
                                                p { class: "hint",
                                                    "The server's certificate fingerprint isn't available right now, "
                                                    "so the optional out-of-band check isn't possible from here. "
                                                    "Encryption and pinning still work exactly as described — you can "
                                                    "read the fingerprint later from Settings."
                                                }
                                            },
                                        }}
                                    }

                                    // Reported per-difference rather than as one
                                    // generic "restart required": a pending port
                                    // change and a remote-access request that the
                                    // server refused to honour need different
                                    // actions from the operator, and rolling them
                                    // into one sentence would hide the second.
                                    {match network.read().as_ref() {
                                        Some(net) if net.restart_required => rsx! {
                                            div { class: "banner wiz-restart-banner", role: "status",
                                                if net.settings.port != net.active_port {
                                                    p {
                                                        "Saved. This server is still listening on port "
                                                        "{net.active_port} and moves to {net.settings.port} the next "
                                                        "time it starts — switching the listener right now would cut "
                                                        "off everything currently playing, including this page."
                                                    }
                                                }
                                                if net.settings.remote_access_enabled && !net.remote_access_active {
                                                    p {
                                                        "Remote access is saved but not active yet. It starts working "
                                                        "after a restart — and only once an admin account has a "
                                                        "password, since the server refuses to bind to the internet "
                                                        "while every account is passwordless."
                                                    }
                                                }
                                                if !net.settings.remote_access_enabled && net.remote_access_active {
                                                    p {
                                                        "Saved. This server is still reachable from outside until it "
                                                        "restarts."
                                                    }
                                                }
                                            }
                                        },
                                        _ => rsx! { Fragment {} },
                                    }}

                                    div { class: "wiz-actions",
                                        button {
                                            r#type: "button",
                                            class: "wiz-secondary",
                                            onclick: move |_| step.set(current.prev()),
                                            "Back"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wiz-skip",
                                            onclick: move |_| step.set(current.next()),
                                            "Skip for now"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wiz-primary",
                                            disabled: *busy.read(),
                                            onclick: save_network,
                                            if *busy.read() { "Saving…" } else { "Save and continue" }
                                        }
                                    }
                                }
                            },

                            // ---------------------------------------------------------- 4
                            Step::ApiKeys => rsx! {
                                section { class: "wiz-panel",
                                    h2 { "Metadata accounts" }
                                    p { class: "wiz-lede",
                                        "StreamIt fetches posters, descriptions and subtitles from "
                                        "outside services. Several of them work with no account at "
                                        "all, so "
                                        strong { "you can leave every one of these blank" }
                                        " and still finish setup — add them later, any time, from "
                                        "the Providers page."
                                    }

                                    if let Some(err) = keys_error.read().as_ref() {
                                        div { class: "banner banner-error", role: "alert", "{err}" }
                                    }
                                    if let Some(note) = keys_note.read().as_ref() {
                                        div { class: "banner banner-ok", role: "status", "{note}" }
                                    }

                                    if providers.read().is_empty() {
                                        p { class: "hint",
                                            "No providers reported any configurable credentials — "
                                            "nothing to enter here."
                                        }
                                    }

                                    for status in providers.read().iter().cloned() {
                                        if !status.fields.is_empty() {
                                            {
                                                let provider_key = status.provider_key.clone();
                                                rsx! {
                                                    div { class: "wiz-provider", key: "{provider_key}",
                                                        h3 { "{provider_key}" }
                                                        for field in status.fields.iter().cloned() {
                                                            {
                                                                let provider_key = provider_key.clone();
                                                                let field_name = field.field.clone();
                                                                let input_id = format!("wiz-cred-{provider_key}-{field_name}");
                                                                let already_set = field.set;
                                                                let current_value = key_inputs
                                                                    .read()
                                                                    .get(&provider_key)
                                                                    .and_then(|m| m.get(&field_name))
                                                                    .cloned()
                                                                    .unwrap_or_default();
                                                                rsx! {
                                                                    div { class: "wiz-field", key: "{field_name}",
                                                                        label { r#for: "{input_id}",
                                                                            "{field_label(&field_name)}"
                                                                            if already_set {
                                                                                span { class: "hint", " — already set; leave blank to keep it" }
                                                                            } else {
                                                                                span { class: "hint", " — optional" }
                                                                            }
                                                                        }
                                                                        input {
                                                                            id: "{input_id}",
                                                                            r#type: "password",
                                                                            autocomplete: "off",
                                                                            value: "{current_value}",
                                                                            placeholder: if already_set { "••••••••" } else { "Not set" },
                                                                            oninput: move |evt| {
                                                                                key_inputs
                                                                                    .write()
                                                                                    .entry(provider_key.clone())
                                                                                    .or_default()
                                                                                    .insert(field_name.clone(), evt.value());
                                                                            },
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

                                    div { class: "wiz-actions",
                                        button {
                                            r#type: "button",
                                            class: "wiz-secondary",
                                            onclick: move |_| step.set(current.prev()),
                                            "Back"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wiz-skip",
                                            onclick: move |_| step.set(current.next()),
                                            "Skip for now"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wiz-primary",
                                            disabled: *busy.read(),
                                            onclick: save_keys,
                                            if *busy.read() { "Saving…" } else { "Save and continue" }
                                        }
                                    }
                                }
                            },

                            // ---------------------------------------------------------- 5
                            Step::Finish => rsx! {
                                section { class: "wiz-panel",
                                    h2 { "That's everything" }
                                    p { class: "wiz-lede",
                                        "Here's what this server is set up with. Anything you skipped "
                                        "is still available from Settings whenever you want it."
                                    }

                                    if let Some(err) = finish_error.read().as_ref() {
                                        div { class: "banner banner-error", role: "alert", "{err}" }
                                    }

                                    dl { class: "wiz-summary",
                                        dt { "Name" }
                                        dd { "{server_name.read()}" }

                                        dt { "Libraries" }
                                        dd {
                                            if libraries.read().is_empty() {
                                                "None yet — add them from the Libraries page."
                                            } else {
                                                {libraries.read().iter().map(|l| l.name.clone()).collect::<Vec<_>>().join(", ")}
                                            }
                                        }

                                        dt { "Port" }
                                        dd { "{port_input.read()}" }

                                        dt { "Remote access" }
                                        dd {
                                            if *remote_enabled.read() {
                                                "On — check your router forwards this port if you can't connect from outside."
                                            } else {
                                                "Off — this server is reachable on your local network only."
                                            }
                                        }
                                    }

                                    div { class: "wiz-actions",
                                        button {
                                            r#type: "button",
                                            class: "wiz-secondary",
                                            onclick: move |_| step.set(current.prev()),
                                            "Back"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "wiz-primary",
                                            disabled: *busy.read(),
                                            onclick: finish,
                                            if *busy.read() { "Finishing…" } else { "Finish setup" }
                                        }
                                    }
                                }
                            },
                        }}
                    },
                }}
            }
        }
    }
}
