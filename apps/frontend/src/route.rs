//! Every route from `docs/FRONTEND_DESIGN.md`'s "Routing" section, minus
//! `/channels`, `/channels/:id`, `/friends`, and `/party/:id` — ChannelNow
//! and Watch Party aren't implemented on the backend yet (per this
//! workflow's explicit scope cut), so there's nothing for those routes to
//! call.
//!
//! Each variant renders a dedicated component from its own file under
//! `src/pages/` (see that module's doc comment for the full file list) —
//! later agents fill in real page content by editing exactly one file each,
//! with no shared file to conflict over.
//!
//! `#[layout(AppShell)]` (`crate::layout`) wraps every authenticated,
//! non-player route — Home, Movies, Shows, My List, Watched, Abandoned,
//! Stats, Search, item detail, and (wasm32/web builds only) `/admin/*`
//! (nested inside `AppShell`, outside `AdminLayout`'s own sub-nav) — with
//! the persistent top nav bar and the "must have a session" gate.
//! `Login`/`Setup` sit outside it deliberately (a logged-out caller needs to
//! be able to reach them, and `AppShell` would otherwise just bounce right
//! back). `Watch` also sits outside it — the player wants an unobstructed,
//! chrome-free viewport — and gates its own auth check inline instead (see
//! `pages::watch`'s doc comment).
//!
//! **`/admin/*` is wasm32 (web) only.** Server-administration is not a
//! desktop-client-app concern at all — same reasoning and the same
//! `#[cfg(target_arch = "wasm32")]` mechanism already established by
//! `pages::watch`'s web-only player (see that module's doc comment). The
//! eight `Admin*` variants below, and the `#[nest("/admin")]`/
//! `#[layout(AdminLayout)]` markers riding on `AdminOverview`'s attribute
//! stack, don't exist at all when compiling for desktop — not merely
//! unreachable — because `#[cfg]` on an enum variant is resolved by rustc
//! before the `Routable` derive macro ever sees the token stream, same as
//! for any other derive. The matching `#[end_layout]`/`#[end_nest]` closing
//! markers ride on `BrowseMovies` (the next variant that exists on *both*
//! targets) and are `cfg_attr`'d the same way, so the open/close pair only
//! ever exists together.

use dioxus::prelude::*;

use crate::layout::AppShell;
#[cfg(target_arch = "wasm32")]
use crate::pages::admin::{
    AdminApiManagementPage, AdminDevicesPage, AdminLayout, AdminLibrariesPage,
    AdminLinkedAccountsPage, AdminOverviewPage, AdminPluginsPage, AdminStreamingPage,
    AdminUsersPage,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::pages::{ChannelsPage, ClientSettingsPage, ControllerSettingsPage, RomLibraryPage};
#[cfg(target_arch = "wasm32")]
use crate::pages::GamesBrowsePage;
use crate::pages::{
    AbandonedPage, AccountPage, BrowseMoviesPage, BrowseTvPage, HomePage,
    ItemDetailPage, LoginPage, MyListPage, SearchPage, SetupPage, SetupWizardPage, StatsPage,
    WatchPage, WatchedPage,
};

#[derive(Clone, Debug, PartialEq, Routable)]
pub enum Route {
    /// "Who's watching?" profile picker (per `FRONTEND_DESIGN.md`) — only
    /// ever reached when `auth.multi_user_enabled` is on; see
    /// `pages::login`'s doc comment for the bootstrap check that decides
    /// that and, when it's off, skips this page entirely.
    #[route("/login", LoginPage)]
    Login {},

    /// First-run setup wizard — not in `FRONTEND_DESIGN.md`'s routing
    /// list, reached automatically from `/login` when `GET /setup/status`
    /// reports `needs_setup: true`. See `pages::setup`'s doc comment.
    #[route("/setup", SetupPage)]
    Setup {},

    /// The multi-step *server* first-run wizard — a superset of `/setup`
    /// (which stays the minimal "just create the admin" screen a headless
    /// deployment can drive). Outside `AppShell` for the same reason
    /// `/setup` and `/login` are: a caller with no session has to be able to
    /// reach it. See `pages::setup_wizard`'s doc comment.
    #[route("/setup/wizard", SetupWizardPage)]
    SetupWizard {},

    // There is deliberately no `/client-setup` route. The *client* install's
    // own first run is `pages::first_run`, which `app::StartupGate` mounts
    // ahead of this router entirely — it has to run before a server has even
    // been chosen, so there is no base URL for a routed page to talk to and
    // no back button that should be able to escape it. Device registration,
    // the other half of what a client-setup page would have done, needs no
    // screen at all: `ApiClient` announces this install on every request via
    // the `X-StreamIt-Device-*` headers (`device_identity`), which is what
    // makes an admin revocation enforceable.

    // Everything below requires a session — `AppShell` redirects to
    // `/login` up front (see its doc comment) rather than each page
    // re-checking `AuthContext` itself.
    //
    // `#[layout(AppShell)]` is deliberately stacked onto `Home` (a variant
    // that exists — and is first in this block — on *both* targets) rather
    // than onto `AdminOverview` as earlier drafts of this file had it:
    // `#[cfg]` strips a variant's *entire* attribute stack, not just the
    // attributes that mention `#[cfg]` themselves, so putting `AppShell`'s
    // own opening marker on a variant that vanishes on desktop would have
    // silently dropped the whole nav-bar/auth-gate layout from the desktop
    // build along with it (verified: that's exactly what happened when this
    // was tried the other way — `AppShell` came back an "unused import" and
    // every route rendered unwrapped). `/admin/*` is declared right after
    // `Home` instead, still inside this same `#[layout(AppShell)]` scope.
    #[layout(AppShell)]
        /// Home: hero + rows.
        #[route("/", HomePage)]
        Home {},

        // `/admin/*` — libraries, provider config, users. `is_admin`-only;
        // enforcement happens in `AdminLayout` (redirects a non-admin
        // caller rather than each sub-page re-checking).
        //
        // wasm32 (web) only — server-administration is not a client-app
        // (desktop) concern at all, same reasoning and same mechanism as
        // `pages::watch`'s web-only player (see that module's doc
        // comment). `#[cfg]` on each variant here is resolved by rustc
        // before the `Routable` derive ever sees the token stream (same
        // as any other derive), so on desktop these variants — and the
        // `#[nest]`/`#[layout(AdminLayout)]` markers riding along on
        // `AdminOverview`'s attribute stack — vanish entirely rather than
        // just going unreachable. `BrowseMovies`'s matching
        // `#[end_layout]`/`#[end_nest]` closing markers (the next variant
        // that exists on both targets, per the same "closing markers must
        // stack onto a following variant" constraint as `AppShell` above)
        // are `cfg_attr`'d the same way so the open/close pair only exists
        // together, on wasm32.
        #[cfg(target_arch = "wasm32")]
        #[nest("/admin")]
            #[layout(AdminLayout)]
                #[route("/", AdminOverviewPage)]
                AdminOverview {},

                #[cfg(target_arch = "wasm32")]
                #[route("/libraries", AdminLibrariesPage)]
                AdminLibraries {},

                #[cfg(target_arch = "wasm32")]
                #[route("/users", AdminUsersPage)]
                AdminUsers {},

                #[cfg(target_arch = "wasm32")]
                #[route("/linked-accounts", AdminLinkedAccountsPage)]
                AdminLinkedAccounts {},

                #[cfg(target_arch = "wasm32")]
                #[route("/streaming", AdminStreamingPage)]
                AdminStreaming {},

                // Path kept as `/api-keys` (not `/api-management`) because
                // that is what an admin searches for; the page covers every
                // outbound credential, not only bare API keys. It absorbed
                // the former `/admin/providers` route, which is gone rather
                // than redirected — nothing in-app linked to it by URL.
                #[cfg(target_arch = "wasm32")]
                #[route("/api-keys", AdminApiManagementPage)]
                AdminApiManagement {},

                #[cfg(target_arch = "wasm32")]
                #[route("/plugins", AdminPluginsPage)]
                AdminPlugins {},

                #[cfg(target_arch = "wasm32")]
                #[route("/devices", AdminDevicesPage)]
                AdminDevices {},

        #[cfg_attr(target_arch = "wasm32", end_layout)]
        #[cfg_attr(target_arch = "wasm32", end_nest)]
        #[route("/browse/movies", BrowseMoviesPage)]
        BrowseMovies {},

        #[route("/browse/tv", BrowseTvPage)]
        BrowseTv {},

        /// Detail page (movie or show).
        #[route("/item/:id", ItemDetailPage)]
        ItemDetail { id: String },

        /// Title search. `q` is a query param (`/search?q=...`) rather than
        /// page-local-only state, so the nav bar's search box (`crate::layout`)
        /// can navigate straight here and a search is bookmarkable/shareable.
        #[route("/search?:q", SearchPage)]
        Search { q: String },

        #[route("/mylist", MyListPage)]
        MyList {},

        /// Permanent Watched list.
        #[route("/watched", WatchedPage)]
        Watched {},

        #[route("/abandoned", AbandonedPage)]
        Abandoned {},

        /// Recap/Wrapped-style page.
        #[route("/stats", StatsPage)]
        Stats {},

        /// Self-service account settings (currently: set/change/remove your
        /// own password). Any authenticated account, not admin-gated — see
        /// `pages::account`'s doc comment.
        #[route("/account", AccountPage)]
        Account {},

        /// This install's own playback preferences (`pages::client_settings`).
        /// Desktop-only: playback happens in the desktop app, so there is
        /// nothing for a browser tab to prefer.
        ///
        /// Safe to `#[cfg]` unlike the `/admin/*` block above, and for a
        /// concrete reason: this variant carries **no** `#[nest]`/`#[layout]`
        /// marker of its own, and no other variant's closing marker rides on
        /// it. `#[cfg]` strips a variant's entire attribute stack, which is
        /// only dangerous when that stack holds one half of a marker pair —
        /// here it holds a single `#[route]`, so the enclosing
        /// `#[layout(AppShell)]` block (opened on `Home`, closed by the
        /// `#[end_layout]` riding on `Watch` below) is unaffected on either
        /// target.
        #[cfg(not(target_arch = "wasm32"))]
        #[route("/settings", ClientSettingsPage)]
        ClientSettings {},

        /// Controllers (`pages::controller_settings`): which input backend
        /// the emulator opens, what every control on a wheel or a flight
        /// stick does, per-device force feedback, and the raw-HID extras a
        /// pad's own profile can drive. Desktop-only for the same reason
        /// `ClientSettings` above is — a browser tab has no controller to
        /// configure and no emulator to configure it for.
        ///
        /// Safe to `#[cfg]` for the same concrete reason spelled out on
        /// `ClientSettings`: this variant carries **no** `#[nest]`/`#[layout]`
        /// marker of its own and no other variant's closing marker rides on
        /// it, so stripping its whole attribute stack on wasm32 removes a
        /// single `#[route]` and leaves the enclosing `#[layout(AppShell)]`
        /// block (opened on `Home`, closed by the `#[end_layout]` below)
        /// untouched on both targets.
        ///
        /// A distinct path segment from `/settings` rather than a query or a
        /// tab: this screen is deep-linkable from the ROM library when a
        /// game is launched with a wheel that has nothing bound.
        #[cfg(not(target_arch = "wasm32"))]
        #[route("/settings/controllers", ControllerSettingsPage)]
        ControllerSettings {},

        /// The ROM library (`pages::rom_library`): browse the games on the
        /// server and play one. Desktop-only for the same reason
        /// `ClientSettings` above is — emulation runs in the desktop app, and
        /// a browser tab has no cores directory, no local ROM cache and
        /// nothing to run a game in.
        ///
        /// Safe to `#[cfg]` for the same concrete reason spelled out on
        /// `ClientSettings`: this variant carries **no** `#[nest]`/`#[layout]`
        /// marker of its own and no other variant's closing marker rides on
        /// it, so stripping its whole attribute stack on wasm32 removes a
        /// single `#[route]` and leaves the enclosing `#[layout(AppShell)]`
        /// block (opened on `Home`, closed by the `#[end_layout]` below)
        /// untouched on both targets.
        ///
        /// `tab` picks the page's tab: `/games?tab=cores` opens the core
        /// store directly, anything else (including no query) the library.
        #[cfg(not(target_arch = "wasm32"))]
        #[route("/games?:tab", RomLibraryPage)]
        RomLibrary { tab: String },
        /// The same path on the web build, serving the browse-only view: the
        /// library lives on the server, so the admin UI can show what is in
        /// it even though a browser cannot run any of it.
        #[cfg(target_arch = "wasm32")]
        #[route("/games", GamesBrowsePage)]
        RomLibrary {},
        /// Channels (`pages::channels`): apps StreamIt opens for you, such as
        /// PlayStation Plus. Desktop-only, like `RomLibrary`: it starts
        /// programs installed on this PC. Safe to `#[cfg]` for the same
        /// reason: a single `#[route]` with no layout markers of its own.
        #[cfg(not(target_arch = "wasm32"))]
        #[route("/channels", ChannelsPage)]
        Channels {},
    #[end_layout]

    /// Player. Path param spelled `session_id` (Rust identifier
    /// convention) — same `/watch/:sessionId` URL shape from the design
    /// doc, just snake_case in code. Outside `AppShell` on purpose (see
    /// this module's doc comment); `pages::watch` runs its own auth check.
    #[route("/watch/:session_id", WatchPage)]
    Watch { session_id: String },
}
