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
    // A stored address is only good while the server is still there.
    //
    // Trusting it unconditionally is what turned one bad guess into a
    // permanent break: an address saved when the server was reachable a
    // different way — a virtual adapter, an old port, a machine that has since
    // moved — kept being used forever, and the wizard that would have found
    // the server again was never reached because a config file existed.
    //
    // So the stored address has to answer. If it does not, this falls back to
    // the wizard, which browses for servers and lists what it finds.
    let mut ready = use_signal(|| {
        client_prefs::first_run_completed()
            && server_config::load().is_some_and(|config| server_responds(&config.base_url))
    });

    if *ready.read() {
        rsx! { Router::<Route> {} }
    } else {
        rsx! { FirstRunWizard { on_finished: move |_| ready.set(true) } }
    }
}

/// Whether the server at `base_url` is actually there, in one short connect.
///
/// A TCP connect rather than a request: the question is only "is anything
/// listening", the answer arrives in milliseconds, and it needs no runtime —
/// this runs before the app has one. The budget is deliberately small because
/// it sits between the user and their library on every launch.
#[cfg(not(target_arch = "wasm32"))]
fn server_responds(base_url: &str) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;

    // `http://host:port` — split off the scheme, then the trailing path.
    let without_scheme = base_url
        .split_once("://")
        .map(|(scheme, rest)| (scheme, rest))
        .map(|(_, rest)| rest)
        .unwrap_or(base_url);
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    let default_port = if base_url.starts_with("https") { 443 } else { 80 };
    let with_port = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:{default_port}")
    };

    let Ok(mut addresses) = with_port.to_socket_addrs() else {
        // A name that will not resolve is not a server that will answer.
        return false;
    };
    addresses.any(|address| {
        TcpStream::connect_timeout(&address, Duration::from_millis(600)).is_ok()
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod startup_tests {
    use super::*;

    /// The reported failure: an address saved from a virtual adapter that
    /// nothing answers on. It must be rejected so the wizard runs and lists
    /// the servers actually on the network.
    #[test]
    fn an_address_nothing_listens_on_is_rejected() {
        // Port 9 is discard; nothing serves HTTP there.
        assert!(!server_responds("http://127.0.0.1:9"));
    }

    /// A hostname that cannot resolve is not a reachable server either.
    #[test]
    fn an_unresolvable_host_is_rejected() {
        assert!(!server_responds("http://this-host-does-not-exist.invalid:8080"));
    }

    /// Malformed input must answer "no", never panic — this runs on every
    /// launch, before anything else.
    #[test]
    fn a_malformed_address_is_rejected_without_panicking() {
        for bad in ["", "://", "http://", "not a url"] {
            assert!(!server_responds(bad), "{bad} should be rejected");
        }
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
