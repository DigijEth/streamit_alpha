//! StreamIt web frontend (Dioxus, WASM). See `docs/FRONTEND_DESIGN.md`.

mod app;
mod auth;
// Desktop-only: this install's own playback preferences. Playback only
// happens in the desktop app, so a per-client playback preference has
// nothing to mean in the browser-hosted admin UI, and there is no browser
// storage backend for it at all. See the module's doc comment.
#[cfg(not(target_arch = "wasm32"))]
mod client_prefs;
mod components;
// Desktop-only: which input backend the emulator opens, what every control
// on a wheel or a flight stick does, and the per-device force-feedback and
// raw-HID settings — plus the live view of this machine's controllers that
// the settings screen binds against. A browser tab has no controller to
// configure and nothing to enumerate. See each module's doc comment.
#[cfg(not(target_arch = "wasm32"))]
mod controller_config;
mod device_identity;
mod discovery;
#[cfg(not(target_arch = "wasm32"))]
mod input_devices;
mod layout;
mod pages;
mod playback;
mod route;
mod server_config;
mod theme;
// Desktop-only: the trust-on-first-use pin store for the server this client
// talks to. A browser tab has neither a socket to pin a certificate on nor a
// filesystem to keep the pins in.
#[cfg(not(target_arch = "wasm32"))]
mod trust;
// Desktop-only: "Sign in with PlayStation", for pairing a PS4/PS5.
#[cfg(not(target_arch = "wasm32"))]
mod psn_signin;

fn main() {
    // `--psn-signin <url>`: this process is the sign-in window the main app
    // started (see `psn_signin`). Run only that, before anything else.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some(psn_signin::SWITCH) {
            if let Some(url) = args.next() {
                psn_signin::run_window(url);
            }
            return;
        }
    }

    // No panic hook was installed on web, so a Rust panic inside the WASM
    // produced zero console output and just silently halted execution
    // wherever it happened — indistinguishable from a hang. Install one so
    // panics are actually visible instead of a mystery freeze.
    #[cfg(target_arch = "wasm32")]
    std::panic::set_hook(Box::new(|info| {
        web_sys::console::error_1(&format!("PANIC: {info}").into());
    }));

    // Point `client-api`'s native transport at this install's pinned-server
    // store *before* the app builds its first `ApiClient`. From here on
    // every ordinary API request to a `https://` StreamIt server is
    // certificate-pinned, not just the first-run wizard's own handshake
    // probe (`trust::probe`) — both read the same file, so the wizard's
    // "already trusted" answer is the same trust decision real traffic
    // gets. Desktop only: a browser tab's TLS belongs to the browser.
    //
    // A `None` path means no per-user config directory could be resolved at
    // all; `client-api` then falls back to the system trust store, which
    // simply refuses a self-signed server. That fails closed, so there is
    // nothing to abort startup over — the connect screen reports it as an
    // unreachable server.
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(path) = trust::pin_store_path() {
        client_api::use_pin_store(path);
    }

    // Servers now always serve HTTPS; move a saved `http://` address over
    // (only once the server actually answers over TLS).
    #[cfg(not(target_arch = "wasm32"))]
    trust::upgrade_saved_server_to_https();

    // Channels: look for the launcher apps (PlayStation Plus) once at
    // startup, so the Channels page only offers what is installed.
    #[cfg(not(target_arch = "wasm32"))]
    pages::channels::detect_at_startup();

    dioxus::launch(app::App);
}
