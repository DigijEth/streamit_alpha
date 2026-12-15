//! One file per route (see `crate::route::Route`), each a placeholder
//! `"TODO: <page name>"` component for now. Later agents implement real
//! page content — each agent edits exactly one file here (or one file
//! under `pages/admin/`) and never needs to touch this `mod.rs` or anyone
//! else's page file:
//!
//! - `connect.rs`         -> not a route at all; gated at the app root
//!                            (`crate::app::App`) before the router ever
//!                            mounts, shown whenever no server has been
//!                            configured yet. **wasm32 only** — superseded
//!                            on desktop by `first_run/` below.
//! - `first_run/`         -> not a route either, same app-root gate.
//!                            **Desktop only:** the first-run wizard (pick a
//!                            server, pin its certificate, sign in if the
//!                            server asks, set playback preferences).
//! - `client_settings.rs` -> `/settings` (**desktop only**: this install's
//!                            own playback preferences)
//! - `controller_settings.rs` -> `/settings/controllers` (**desktop only**:
//!                            input backend, per-device bindings, force
//!                            feedback and raw-HID extras)
//! - `rom_library/`       -> `/games` (**desktop only**: browse the ROM
//!                            library and play a game — fetch, per-game fixes,
//!                            core selection, progress)
//! - `login.rs`           -> `/login`
//! - `setup.rs`             -> `/setup` (create the first admin; not in
//!                            `FRONTEND_DESIGN.md`'s routing list, reached
//!                            automatically from `/login`)
//! - `setup_wizard.rs`      -> `/setup/wizard` (the multi-step *server*
//!                            first-run wizard — superset of `setup.rs`)
//! (There is no client-side setup *page*: the desktop client's own first run
//! is `first_run/`, mounted by `app::StartupGate` ahead of the router — see
//! `route.rs`'s note where the `/client-setup` route used to be.)
//! - `account.rs`          -> `/account` (self-service password; any
//!                            authenticated account, not admin-gated)
//! - `home.rs`             -> `/`
//! - `browse_movies.rs`      -> `/browse/movies`
//! - `browse_tv.rs`           -> `/browse/tv`
//! - `item_detail.rs`          -> `/item/:id`
//! - `watch.rs`                  -> `/watch/:sessionId`
//! - `search.rs`                   -> `/search`
//! - `my_list.rs`                    -> `/mylist`
//! - `watched.rs`                     -> `/watched`
//! - `abandoned.rs`                    -> `/abandoned`
//! - `stats.rs`                         -> `/stats`
//! - `admin/layout.rs`                    -> shared `/admin/*` chrome (nav + is_admin gate)
//! - `admin/overview.rs`                    -> `/admin`
//! - `admin/libraries.rs`                     -> `/admin/libraries`
//! - `admin/users.rs`                              -> `/admin/users`
//! - `admin/streaming.rs`                            -> `/admin/streaming`
//! - `admin/devices.rs`                               -> `/admin/devices`
//! - `admin/plugins.rs`                                -> `/admin/plugins`
//! - `admin/api_management.rs`                          -> `/admin/api-keys`

#[cfg(target_arch = "wasm32")]
mod games_browse;
mod abandoned;
mod account;
// wasm32 (web) only — server-administration is not a desktop-client
// concern at all (same reasoning/mechanism as `pages::watch`'s web-only
// player); gating the whole module tree here keeps it out of the desktop
// build's compilation entirely, not just unreachable through `route.rs`.
#[cfg(target_arch = "wasm32")]
pub mod admin;
mod browse_movies;
mod browse_tv;
// Desktop-only: launches apps installed on this PC.
#[cfg(not(target_arch = "wasm32"))]
pub mod channels;
// Desktop-only (see each module's own doc comment): `client_settings` is
// this install's playback preferences — a browser tab has no player to
// prefer anything for — and `first_run` is the wizard that runs before the
// router mounts on a fresh desktop install. `first_run` supersedes
// `connect` on that target; `connect` stays for the web build.
#[cfg(not(target_arch = "wasm32"))]
mod client_settings;
// Desktop-only, same reasoning: controllers are read by the emulator, which
// runs in the desktop app. See the module's own doc comment.
#[cfg(not(target_arch = "wasm32"))]
mod controller_settings;
// Web-only now: on desktop `first_run` below is the screen that picks a
// server, and this one would be a second, divergent implementation of the
// same step. Left in place (rather than deleted) for the web build, where
// it is still the only "point this app at a server" screen there is — see
// `app::StartupGate`.
#[cfg(target_arch = "wasm32")]
mod connect;
#[cfg(not(target_arch = "wasm32"))]
mod first_run;
mod home;
mod item_detail;
mod login;
mod my_list;
// Desktop-only, same reasoning as `client_settings` above and as
// `pages::watch`'s player: emulation runs in the desktop app, so a browser tab
// has no cores directory, no ROM cache and nothing to run a game in.
#[cfg(not(target_arch = "wasm32"))]
mod rom_library;
mod search;
mod setup;
mod setup_wizard;
mod stats;
mod watch;
mod watched;
mod window_controls;

pub use abandoned::AbandonedPage;
pub use account::AccountPage;
pub use browse_movies::BrowseMoviesPage;
pub use browse_tv::BrowseTvPage;
#[cfg(not(target_arch = "wasm32"))]
pub use channels::ChannelsPage;
#[cfg(not(target_arch = "wasm32"))]
pub use client_settings::ClientSettingsPage;
#[cfg(not(target_arch = "wasm32"))]
pub use controller_settings::ControllerSettingsPage;
#[cfg(target_arch = "wasm32")]
pub use connect::ConnectPage;
#[cfg(not(target_arch = "wasm32"))]
pub use first_run::FirstRunWizard;
pub use home::HomePage;
pub use item_detail::ItemDetailPage;
pub use login::LoginPage;
pub use my_list::MyListPage;
#[cfg(not(target_arch = "wasm32"))]
pub use rom_library::RomLibraryPage;
pub use search::SearchPage;
pub use setup::SetupPage;
pub use setup_wizard::SetupWizardPage;
pub use stats::StatsPage;
pub use watch::WatchPage;
pub use watched::WatchedPage;

pub use window_controls::WindowControls;
#[cfg(target_arch = "wasm32")]
pub use games_browse::GamesBrowsePage;
