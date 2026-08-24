//! Root component: provides `AuthContext` to the whole tree, then either
//! runs this install's first-run setup or mounts the router — never both.
//! On desktop that setup is the full wizard (`pages::first_run`: pick a
//! server, pin its certificate, sign in if the server asks, set playback
//! preferences); on web it is the older single-screen `pages::connect`,
//! which that wizard supersedes on desktop. See either page's doc comment
//! for the full rationale; the short version is that this mirrors
//! `layout::AppShell`'s own
//! "check a signal once, gate what renders" pattern for session state, just
//! one level higher and one gate earlier: a server has to be *configured*
//! before there's anything for a session to even authenticate against, so
//! this check runs before the router — and therefore before `/login` or
//! any deep link — ever mounts at all.

use dioxus::prelude::*;

use crate::auth::use_provide_auth_context;
#[cfg(not(target_arch = "wasm32"))]
use crate::client_prefs;
#[cfg(not(target_arch = "wasm32"))]
use crate::pages::FirstRunWizard;
#[cfg(target_arch = "wasm32")]
use crate::pages::ConnectPage;
use crate::playback::use_provide_playback_handoff;
use crate::route::Route;
#[cfg(not(target_arch = "wasm32"))]
use crate::server_config;

// `with_static_head(true)` makes `dx build` inject a `<link rel="stylesheet">`
// for this asset directly into the built `index.html` at bundle time, so the
// stylesheet is referenced in the server-delivered HTML itself rather than
// only appearing after the WASM app boots and `document::Stylesheet` runs
// (which a plain HTTP GET of `/` — e.g. a health check or this app's own
// integration tests — would never see).
const MAIN_CSS: Asset = asset!("/assets/styles.css", AssetOptions::css().with_static_head(true));
const FAVICON: Asset = asset!("/assets/streamit-mark.svg");

#[component]
pub fn App() -> Element {
    use_provide_auth_context();
    use_provide_playback_handoff();

    rsx! {
        document::Title { "StreamIt" }
        document::Stylesheet { href: MAIN_CSS }
        document::Link { rel: "icon", r#type: "image/svg+xml", href: FAVICON }

        StartupGate {}
    }
}

/// Whether this install still has first-run work to do — and if so, that
/// work instead of the router. Two full implementations picked at compile
/// time (this codebase's established pattern for a target-split screen; see
/// `layout::AdminMenuEntry`) rather than a `#[cfg]` inside one `rsx!` tree.
///
/// **Desktop:** the gate is the first-run wizard's own completion flag *and*
/// a stored server choice — both, not either. A user who deletes
/// `server.json` has nothing to connect to and must go back through server
/// selection even though the wizard "completed" once, and a wizard abandoned
/// halfway must resume even though a server was already saved by its first
/// step. Checked once, on mount (the `use_signal` initialiser only runs on
/// the first render), the same moment `AuthContext`'s `ApiClient` seeds its
/// base URL from that same stored choice.
///
/// **wasm32 (web):** always ready. That build *is* the server, served
/// same-origin — there is no server to pick, no certificate to pin (the
/// browser already did that with a real CA if there is one), and no local
/// player whose preferences a wizard could set.
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn StartupGate() -> Element {
    let mut ready = use_signal(|| {
        client_prefs::first_run_completed() && server_config::load().is_some()
    });

    if *ready.read() {
        rsx! { Router::<Route> {} }
    } else {
        rsx! { FirstRunWizard { on_finished: move |_| ready.set(true) } }
    }
}

#[cfg(target_arch = "wasm32")]
#[component]
fn StartupGate() -> Element {
    // Unchanged from before the desktop wizard existed: the signal starts
    // `true` because this build *is* the server, served same-origin, so
    // `ConnectPage` is unreachable here by construction. Kept rather than
    // collapsed to a bare `Router` so the web build still has a path to a
    // "pick a server" screen the day it is ever served from somewhere other
    // than the server it talks to — that screen is superseded on desktop by
    // the wizard above, not deleted.
    let mut server_configured = use_signal(|| true);

    rsx! {
        if !*server_configured.read() {
            ConnectPage { on_connected: move |_| server_configured.set(true) }
        } else {
            Router::<Route> {}
        }
    }
}
