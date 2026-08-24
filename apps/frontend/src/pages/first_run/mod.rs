//! The desktop client's first-run wizard: pick a server, trust it, sign in
//! if this server asks you to, set your playback preferences, done.
//!
//! **Not a route, on purpose.** Like `pages::connect` (which this supersedes
//! on desktop), it is gated at the app root by `crate::app::App` *before*
//! the router mounts — so no deep link, back button or bookmarked
//! `/watch/...` can land on a screen that would talk to a server nobody has
//! picked yet. That is also why nothing in here uses `Link`/`use_navigator`:
//! there is no router above it to navigate with.
//!
//! **Not `pages::client_setup` either.** That page (`/client-setup`) is the
//! device-registration flow against an already-configured server; this is
//! the flow that runs before there is a configured server at all. They are
//! separate because the questions are: "which server, and can I trust it?"
//! versus "what should this device be called on a server I already trust".
//!
//! **Ordering is a dependency chain, not a preference.** The server has to
//! be chosen before its certificate can be checked; the certificate has to
//! be pinned before a password is sent over the connection; sign-in has to
//! resolve before `GET /admin/settings/streaming` can show the server's
//! defaults next to the preference controls. Steps are therefore strictly
//! sequential, with Back only ever going one step at a time.
//!
//! Completion is persisted as `ClientPrefs::first_run_completed` — the same
//! file the preferences from the last step go into, written once in a single
//! save at the end (see [`FirstRunWizard`]'s finish handler) so a wizard
//! that is closed halfway leaves nothing half-applied behind.

mod prefs_step;
mod server_step;
mod sign_in_step;
mod trust_step;

use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::client_prefs::{self, StreamingPrefs};
use crate::server_config::{self, StoredServerConfig};
use prefs_step::PrefsStep;
use server_step::ServerStep;
use sign_in_step::SignInStep;
use trust_step::TrustStep;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Server,
    Trust,
    SignIn,
    Prefs,
}

impl Step {
    fn index(self) -> usize {
        match self {
            Step::Server => 0,
            Step::Trust => 1,
            Step::SignIn => 2,
            Step::Prefs => 3,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Step::Server => "Server",
            Step::Trust => "Trust",
            Step::SignIn => "Sign in",
            Step::Prefs => "Playback",
        }
    }

    fn all() -> [Step; 4] {
        [Step::Server, Step::Trust, Step::SignIn, Step::Prefs]
    }
}

#[component]
pub fn FirstRunWizard(on_finished: EventHandler<()>) -> Element {
    let mut auth = use_auth();

    // A resumed wizard (server already stored, wizard never finished) starts
    // on the server step with the stored choice pre-filled rather than
    // skipping ahead: re-confirming one dropdown is cheap, and silently
    // resuming mid-flow against a server the user may have replaced since is
    // not.
    let stored = use_hook(server_config::load);
    let mut chosen = use_signal(|| stored.clone());
    let mut step = use_signal(|| Step::Server);
    let mut save_error = use_signal(|| None::<String>);

    // Held in memory until Finish — see this module's doc comment on why the
    // preferences and the completion flag are written in one save.
    let mut prefs_layer = use_signal(|| client_prefs::load().global);

    let current = *step.read();
    let base_url = chosen.read().as_ref().map(|config| config.base_url.clone());
    let display_name = chosen.read().as_ref().and_then(|config| config.display_name.clone());

    rsx! {
        div { class: "page page-first-run fr-page",
            div { class: "fr-card",
                header { class: "fr-header",
                    h1 { "Set up StreamIt" }
                    ol { class: "fr-steps",
                        for entry in Step::all() {
                            li {
                                key: "{entry.title()}",
                                class: if entry == current {
                                    "fr-step-pip is-current"
                                } else if entry.index() < current.index() {
                                    "fr-step-pip is-done"
                                } else {
                                    "fr-step-pip"
                                },
                                span { class: "fr-step-number", "{entry.index() + 1}" }
                                span { class: "fr-step-title", "{entry.title()}" }
                            }
                        }
                    }
                }

                if let Some(msg) = save_error.read().as_ref() {
                    div { class: "form-error", role: "alert", "{msg}" }
                }

                {match current {
                    Step::Server => rsx! {
                        ServerStep {
                            current: chosen.read().clone(),
                            on_pick: move |config: StoredServerConfig| {
                                // Persisted here, not at the end: the
                                // remaining steps talk to this server
                                // through the shared `ApiClient`, and a
                                // crash mid-wizard should leave the choice
                                // made rather than the user retyping it.
                                match server_config::save(&config) {
                                    Ok(()) => {
                                        save_error.set(None);
                                        auth.client.write().set_base_url(config.base_url.clone());
                                        chosen.set(Some(config));
                                        step.set(Step::Trust);
                                    }
                                    Err(err) => {
                                        save_error.set(Some(format!("Couldn't save server choice: {err}")))
                                    }
                                }
                            },
                        }
                    },

                    Step::Trust => rsx! {
                        if let Some(base_url) = base_url.clone() {
                            TrustStep {
                                base_url,
                                display_name: display_name.clone(),
                                on_trusted: move |_| step.set(Step::SignIn),
                                on_back: move |_| step.set(Step::Server),
                            }
                        }
                    },

                    Step::SignIn => rsx! {
                        SignInStep { on_done: move |_| step.set(Step::Prefs) }
                    },

                    Step::Prefs => rsx! {
                        PrefsStep {
                            layer: prefs_layer.read().clone(),
                            on_change: move |next: StreamingPrefs| prefs_layer.set(next),
                            on_finish: move |_| {
                                // Read-modify-write rather than building a
                                // fresh `ClientPrefs`: a resumed wizard must
                                // not wipe per-title overrides an earlier
                                // run of the app left behind.
                                let mut prefs = client_prefs::load();
                                prefs.global = prefs_layer.read().clone();
                                prefs.first_run_completed = true;
                                match client_prefs::save(&prefs) {
                                    Ok(()) => on_finished.call(()),
                                    Err(err) => save_error.set(Some(
                                        format!("Couldn't save your preferences: {err}"),
                                    )),
                                }
                            },
                        }
                    },
                }}

                // The trust step carries its own (deliberately worded) back
                // action, so it is excluded here. Both remaining steps go
                // back to *Trust* rather than one step at a time: the
                // sign-in step advances by itself on a server with
                // multi-user off, so a Prefs→SignIn back button would bounce
                // straight forward again and read as broken.
                if current == Step::SignIn || current == Step::Prefs {
                    button {
                        r#type: "button",
                        class: "cs-button cs-button-quiet fr-back",
                        onclick: move |_| step.set(Step::Trust),
                        "Back"
                    }
                }
            }
        }
    }
}
