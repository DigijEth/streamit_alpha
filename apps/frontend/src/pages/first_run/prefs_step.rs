//! Step 4 — the initial playback preferences for this install.
//!
//! Every control starts on "use server default", pre-filled with the value
//! the server actually reports, so a user who just presses Finish ends up
//! *inheriting* rather than with a frozen copy of today's server settings.
//! That is the whole point of showing this step at all rather than silently
//! writing defaults: it makes the inheritance visible once, at the moment
//! the user is thinking about it, and the same form (and the same wording)
//! is what they'll find later under Settings.

use dioxus::prelude::*;

use crate::auth::use_auth;
use crate::client_prefs::{self, PrefSource, StreamingPrefs};
use crate::components::StreamingPrefsForm;

#[component]
pub fn PrefsStep(
    layer: StreamingPrefs,
    on_change: EventHandler<StreamingPrefs>,
    on_finish: EventHandler<()>,
) -> Element {
    let auth = use_auth();

    // Best-effort: `GET /admin/settings/streaming` is admin-gated, and at
    // this point in the wizard the user may have skipped signing in
    // entirely. A failure costs only the parenthesised preview of each
    // default.
    //
    // That preview is *all* these values currently drive: an inherited
    // (unset) field is announced as "no preference" on
    // `POST /playback/sessions` and the server does not substitute its own
    // default for it — see `client_prefs::capabilities`. So a wrong or
    // missing preview here misinforms the user but changes no playback.
    let server_settings = use_resource(move || {
        let client = auth.client.read().clone();
        async move { client.get_streaming_settings().await.ok() }
    });
    let loading = server_settings.read().is_none();
    let server_defaults = server_settings.read().clone().flatten().unwrap_or_default();
    let below = client_prefs::resolve(&server_defaults, &StreamingPrefs::default(), None);

    rsx! {
        div { class: "fr-step",
            h2 { "How should this device play things?" }
            p { class: "fr-step-lead",
                "Leave anything on " em { "use server default" }
                " and it will follow the server — including when the server's settings change \
                 later. You can change all of this any time under Settings, or for one title \
                 from the gear on its page."
            }
            if loading {
                p { class: "fr-searching", "Reading the server's defaults…" }
            }

            StreamingPrefsForm {
                layer: layer.clone(),
                below: below.clone(),
                layer_source: PrefSource::Client,
                inherit_from: "server default".to_string(),
                id_prefix: "fr-prefs".to_string(),
                on_change: move |next: StreamingPrefs| on_change.call(next),
            }

            button {
                r#type: "button",
                class: "cs-button cs-button-primary",
                onclick: move |_| on_finish.call(()),
                "Finish"
            }
        }
    }
}
