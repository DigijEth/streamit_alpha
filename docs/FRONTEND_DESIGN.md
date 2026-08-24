# StreamIt — Frontend Design

Builds on [PHASE1_DESIGN.md](PHASE1_DESIGN.md) (API surface, `api-types`),
[CHANNELNOW_DESIGN.md](CHANNELNOW_DESIGN.md), and
[WATCHPARTY_DESIGN.md](WATCHPARTY_DESIGN.md). Visual direction reference:
the [browse/player mockup](../docs/PHASE1_DESIGN.md) published earlier
(dark-first palette, sans + monospace type, Netflix-style rows). Product
philosophy driving this doc: user agency over engagement-maximizing
defaults — every default below favors control, transparency, and removal
over persistence and autoplay.

## Framework: Dioxus

Locked-in "everything Rust" (PHASE1_DESIGN.md) means the real choice is
Dioxus vs. Leptos. **Dioxus** — one component model targets web (WASM),
desktop (native webview via `dioxus-desktop`), and mobile (iOS/Android),
which matters here specifically because "one frontend app" was the original
brief and Watch Party's "TV, mobile, and web" ambition means this isn't
staying web-only for long. Leptos has a stronger SSR story but a weaker
native/desktop path — not the deciding factor for an app that's mostly
client-rendered against a JSON API anyway. Phase 1 target is **web (WASM)
first** — fastest to a running app in a browser — with desktop packaging
via the same codebase deferred, not a rewrite.

## Workspace addition

```
crates/
  client-api/     # thin HTTP client wrapping api-types calls (gloo-net/reqwest, wasm-compatible)
apps/
  frontend/         # Dioxus app: routes, components, state
```

`client-api` and `frontend` both depend on the existing `api-types` crate
(already wasm32-clean by design). `frontend` holds no DTOs of its own —
every request/response type comes from `api-types`, so a backend field
rename is a compile error in the frontend, not a runtime surprise.

## State & auth

Dioxus signals for local component state; a top-level `AuthContext`
(current user, session token, `is_admin`) provided at the app root, same
shape as a React context provider. Session token stored the standard way
for a WASM app (memory + refresh flow against `/api/v1/auth/refresh`, not
`localStorage` for the access token itself). `user_preferences`
(PHASE1_DESIGN.md) — row order, hero-previews toggle, hide-watched default
— loads once at login and is held in `AuthContext` alongside the user, so
every page reads the same source of truth instead of re-fetching.

## Routing

```
/login                     profile picker ("Who's watching?" — one card per user account)
/                            home: hero + rows
/browse/movies, /browse/tv     grid browse with filters
/item/:id                        detail page (movie or show)
/watch/:sessionId                   player
/search
/mylist
/watched                              permanent Watched list
/abandoned                              Abandoned category
/stats                                    recap/Wrapped-style page
/channels, /channels/:id                    ChannelNow guide + channel view (if plugin enabled)
/friends, /party/:id                          Watch Party pairing + active session
/admin/*                                        libraries, provider config, users — is_admin only
```

## Home screen

- **Hero is static** — no autoplaying trailer or audio, a visible
  "Previews: off" indicator confirms the default
  (`user_preferences.hero_previews_enabled`, default `false`). If a user
  opts in, the hero can autoplay a muted preview — that's the only case the
  backend's existing media pipeline needs to support, not a new feature.
- **Continue Watching pinned to the top row**, above Recently Added/genre
  rows — reflects that resuming is the most common reason to open the app.
  Every tile gets a one-tap remove (`DELETE /me/watch-state/{itemId}`,
  PHASE1_DESIGN.md) — removes the row entirely, not just a client-side
  hide.
- **Draggable rows.** Row order persisted via `user_preferences.home_row_order`
  (PATCH on drop) — layout adapts to the user, not editorial placement.

## Show detail page

- **Shuffle Play** button — `GET /items/{id}/random-episode` — one click,
  no episode-list scrolling for comfort-rewatch shows.
- **Native watched-state tracking**: green checkmark on completed episodes,
  a manual mark-watched circle per episode, bulk **Mark season watched**
  (`POST /items/{id}/watch-state/bulk`) — progress lives in StreamIt, not a
  companion tracker app.
- **Hide-watched toggle** — client-side filter on `watch_state.watched`,
  collapses long seasons to what's left.
- **Unwatched episode thumbnails stay hidden** until played — the episode
  tile renders a neutral placeholder instead of the real still/trickplay
  frame until a `watch_state` row exists for it. Spoiler guard, not a
  backend concern.
- **Rewatch counter** — `watch_state.completed_count`, shown as "Watched
  3×" on the detail page.

## Library & recap

- **Watched**, **My List**, **Abandoned** as three distinct, permanent
  list views — `watch_state.status IN ('completed')`, `watchlist`, and
  `watch_state.status = 'abandoned'` respectively (PHASE1_DESIGN.md).
  Abandoned can be user-set explicitly or inferred after an idle period —
  UI exposes an explicit "Mark as abandoned" action either way rather than
  silently guessing.
- **Finished titles drop out of discovery rows automatically** — this is a
  query-level default on the backend (genre/"Because you watched" queries
  exclude `watched = true`), the frontend doesn't need extra filtering
  logic, just render what the API returns.
- **Stats/recap page** — `GET /me/stats?period=year`, a simple dashboard:
  hours watched, titles finished, most-rewatched show. Not a new
  visualization system — a handful of stat tiles plus maybe one bar chart
  for hours-by-month, styled per the existing dark palette.
- **Incognito toggle** — sets the incognito flag on the next playback
  session (PHASE1_DESIGN.md); UI shows a persistent, unmissable indicator
  while active (not a subtle icon) so it's obvious nothing is being
  recorded.

## ChannelNow UI (plugin, only rendered if the server reports it enabled)

Guide view: a horizontal EPG-style timeline per channel, sourced from
`GET /channels/{id}/epg`. Tapping "watch now" on the current program uses
`GET /channels/{id}/now` to resolve the currently-playing block and jumps
into the player pre-seeked to the correct elapsed position for local/
YouTube blocks (CHANNELNOW_DESIGN.md's "joining in progress" behavior) — no
seek needed for a `twitch_stream` block, it's just live. Channel creation
UI: either upload a `.ssom` file directly, or a form that produces the same
shape server-side; SM-generated channels show a "Generated by SM" badge and
an "Edit as file" action that round-trips through `GET /channels/{id}/export`.

## Watch Party UI (plugin)

Friend pairing: "Invite a friend" generates a shareable code + QR (for
TV/mobile scanning) from `POST /friends/invite`; accepting a code is a
single text field. Once paired, a friend's active session (if any) shows a
"Join {name}'s Watch Party" card — this is the literal feature request from
the start of this design, now backed by the friend-code/relay pairing
instead of a raw IP. In-session: synced player (host is playback authority,
per WATCHPARTY_DESIGN.md's drift-correction heartbeat) plus a chat overlay
docked to one side, present on web/desktop; the native-TV-app question
(WATCHPARTY_DESIGN.md open item) determines whether TV gets the same chat
UI or a simplified remote-friendly variant — not resolved yet.

## HLS / playback technical note

Local-media direct-play and HLS come from StreamIt's own `streaming` crate
(PHASE1_DESIGN.md). Browser-native HLS support is Safari-only — everywhere
else needs `hls.js` (or an equivalent MSE-based player) driving a plain
`<video>` element via JS interop (`wasm-bindgen` bindings from Dioxus into
the JS player library). YouTube and Twitch content instead renders their
official embeddable players (IFrame Player API / Twitch Embed) — the player
component branches on `source_type` per block/session rather than trying to
unify everything behind one `<video>` element, matching the heterogeneity
already designed into ChannelNow and Watch Party.

## Open items

- Native TV app scope (Android TV / tvOS / Roku) — flagged in
  WATCHPARTY_DESIGN.md, affects whether Dioxus's mobile/desktop targets are
  sufficient or a separate TV app is needed later.
- Whether the year-end stats page needs an actual chart or stat tiles are
  enough for v1 — leaning tiles-only to start.
