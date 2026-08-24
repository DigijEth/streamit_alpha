# StreamIt — Phase 1 Design (Video Server Backend)

Codename: **StreamIt**.

## Vision

Open-source, self-hosted Plex/Jellyfin alternative that also does game emulation
(starting with PS1/PS2 cores shortly after this phase) and, further out, a
custom live-TV integration (placeholder only — not designed yet). Two apps:
a Rust server (backend) and a Rust frontend (future phase). Everything in
Rust end-to-end, including custom first-party crates for the "grunt work"
that doesn't have a good off-the-shelf answer — but not reinventing things
the ecosystem already does well (axum/tokio stay as-is).

**Emulation architecture (locked, not designed in detail yet):** games are
just another library/media type on the server — ROM files served the same
way video files are (direct download/stream of bytes, a `Game` variant on
`item_type`, per the schema already leaving room for it). The emulator
itself is **not** server-side — no server-rendered/streamed video frames,
no cloud-gaming-style pipeline. It runs client-side in the frontend, almost
certainly as a WASM-compiled libretro-style core, the same way the player
already branches on source type (our HLS stream vs. a YouTube/Twitch
embed) — a game session is a third branch: fetch the ROM bytes from the
server, run the core locally. Avoids the input-latency problems inherent to
server-rendered emulation entirely. Full design deferred to its own phase.

Phase 1 scope: media library management, pluggable metadata agents with a
full correction workflow, a pluggable subtitle downloader, basic serving
(direct play + on-demand transcode), the playback niceties that make it
feel like a streaming service rather than a file browser — skip
intro/credits/recap, autoplay-next, and scrub-bar preview thumbnails — and
core YouTube/Twitch integration (linking a user's account, searching, and
watching their content via the official embeddable players). The
[ChannelNow](CHANNELNOW_DESIGN.md) feature — turning that content plus
local media into a scheduled linear channel — ships as an optional plugin
on top of this core, not as core scope itself. Emulation core hosting, the
frontend app, and live TV are explicitly out of scope but the architecture
must not block them.

## Locked decisions (not open for relitigation)

- **Language:** Rust everywhere — server now, frontend later, custom crates
  for provider plugins, transcode orchestration, and streaming session
  management.
- **FFmpeg/ffprobe:** shelled out to as external subprocesses, never linked
  in-process (`ffmpeg-next`/libav bindings rejected). Avoids GPL-linking
  entanglement, FFI churn against libav* API changes, and native-linking
  pain on Windows.
- **Storage:** must support both SQLite and PostgreSQL, selected by the
  user at install/setup time, not compile time.
- **Metadata/subtitles:** pluggable provider system, not limited to one
  source. Must support correcting a wrong automatic match.
- **Live TV (Xfinity):** inert placeholder module + reserved API namespace
  only. No functional design in Phase 1.

## Decisions resolved for this doc (flagging clearly — redirect anything)

The two design passes disagreed or left gaps in a few places. Rather than
loop another round of questions, here's the call I'm making on each, with
reasoning, so you can override anything that's wrong:

1. **Storage engine: SeaORM** (not hand-rolled sqlx + twin migration trees).
   The twin-migration approach works but is exactly the kind of duplicated
   grunt-work SeaORM eliminates for free — one entity/query model, runtime
   backend dispatch off the connection string, matches "user picks the
   backend at setup" directly. Raw-SQL escape hatches (`Statement::from_string`)
   stay available for the few hot paths where the abstraction gets in the way
   (candidate ranking queries, bulk upserts).
2. **Auth: single server, multi-user front-end (Plex-style profiles).** One
   server install, multiple user accounts on top of it — each family member
   gets their own login, their own watchlist, and their own watched/playback
   state, all against the same shared media library. This is real Phase 1
   scope, not deferred: needs a `users` table with roles (`is_admin` for
   library/provider/server settings vs. a standard viewing account), plus
   per-user watch state and watchlist tables (added to the schema below).
   `metadata_field_values.updated_by` / lock attribution already assumed a
   real `users` table, so this fits cleanly rather than requiring rework.
3. **Review queue: computed view, not a persisted queue table.**
   `WHERE match_status IN ('unmatched','needs_review')` is cheap and always
   consistent. Dismiss/snooze semantics (a persisted `review_queue_dismissals`
   table) are a cheap additive change later if you want them — not built now.
4. **Multiple file versions per item: schema supports it, Phase 1 UI treats
   the primary file as the only one that matters.** `media_files` is 1:many
   off `media_items` already in the design below, so this needs zero rework
   later — no reason to artificially restrict it now.
5. **Match confidence scoring:** centralized (not per-provider), computed
   from title string similarity (Jaro-Winkler) + year-match bonus + item-type
   match. Thresholds: `>= 0.85` auto-apply, `>= 0.5` queue for review, below
   stays unmatched. Configurable per library later; hardcoded defaults for
   Phase 1.
6. **Manual field edits lock by default.** Typing a correction almost always
   means "stop overwriting this." Explicit unchecked-by-default opt-out if a
   user wants an edit to still be overwritten by future rescans.
7. **Provider priority default:** TMDB first for both movies and TV (single
   API key, broadest coverage), TVDB/OMDb as configurable fallbacks. Per-library
   override via `library_provider_config.priority`.
8. **Transcode/HLS cache:** lives under a configurable data directory
   (`<data_dir>/transcode-cache`), segments evicted on a TTL after last
   access (default 4h), configurable in server settings.
9. **Filename parsing scope:** cover standard Scene/Radarr/Sonarr-style
   conventions (`Title (Year)`, `Title.SxxEyy.*`) for Phase 1. Anime
   absolute-numbering and other exotic conventions deferred — falls back to
   provider search on ambiguous filenames rather than failing closed.
10. **Plugin system: compile-time trait-object registry**, not WASM/dynamic
    loading. Rust has no stable ABI, so `dlopen`-ing Rust plugins is fragile
    across compiler versions; a WASM host/guest ABI is the right answer for a
    mature third-party plugin ecosystem but isn't justified yet for a known,
    small provider set. The trait boundary is designed so a
    `WasmMetadataProvider` adapter can implement the same trait later and
    drop into the same registry without touching call sites.
11. **Intro/credits/recap detection via audio fingerprinting, shelled out to
    `fpcalc` (Chromaprint's CLI tool)**, not a Rust-native fingerprinting
    implementation. Same reasoning as the ffmpeg decision: fingerprinting is
    a solved, external, well-tested problem — don't reimplement it. Detection
    is a best-effort background job with a manual-correction fallback,
    exactly like metadata matching.
12. **Trickplay scrub thumbnails generated via ffmpeg** (a sprite sheet or
    interval JPEGs per file, generated once during/after scan, cached
    alongside transcode output) — this is my addition to satisfy "other
    streaming-service features"; drop it if it's not what you had in mind.

## Cargo workspace layout

```
streamit/
  Cargo.toml
  migrations/
    sqlite/       (kept even though SeaORM abstracts most of this — SeaORM's
                   migrator still emits backend-aware DDL per connection)
  crates/
    api-types/     # wire DTOs shared by server + future frontend; wasm32-clean, no tokio/sqlx/reqwest
    storage/       # SeaORM entities + repository traits (LibraryRepo, MediaItemRepo, MetadataRepo, ScanJobRepo, SubtitleRepo)
    media-scanner/ # filesystem walk, filename parsing, file<->item matching, calls transcode::probe
    metadata/      # MetadataProvider trait + registry + TMDB/TVDB/OMDb impls + confidence scoring
    subtitles/     # SubtitleProvider trait + registry + OpenSubtitles impl
    transcode/      # ffmpeg/ffprobe subprocess wrapper, profiles, progress parsing, direct-play decision
    streaming/       # HLS playlist/segment lifecycle, range-request direct play, playback session tracking
    media-analysis/   # intro/credits/recap detection (fpcalc fingerprinting) + trickplay thumbnail generation
    linked-accounts/   # OAuth account linking (YouTube/Twitch), token storage/refresh, encryption at rest
    youtube/             # StreamingAccountService impl: search, subscriptions, watch
    twitch/                # StreamingAccountService impl: search, follows, watch
    plugin-api/              # ServerPlugin trait + registry — see CHANNELNOW_DESIGN.md for the first real plugin
    livetv/                   # inert stub crate, reserves the API namespace only
    config/                    # layered config (file/env), setup-wizard state
    server/                     # axum bin: wires everything, owns main.rs, runs migrations
```

Dependency direction: `server` depends on everything; `media-scanner` depends
on `storage`, `metadata`, `transcode` (for `ffprobe`); `metadata` and
`subtitles` depend on `storage` + `api-types` + `reqwest`; `streaming` depends
on `transcode` + `storage`; `media-analysis` depends on `transcode` (for
audio-track extraction and thumbnail generation via ffmpeg) + `storage`;
`youtube` and `twitch` depend on `linked-accounts` (for token access) +
`api-types` + `reqwest`; everything depends on `api-types`; `api-types`
depends on nothing heavier than `serde`/`uuid`/`time` and must stay
wasm32-buildable (enforced in CI from the first commit) since it's the one
crate the future frontend imports directly.

## Data model (SeaORM entities, key tables)

- `libraries`, `library_paths`, `library_provider_config`
- `media_items` — polymorphic base row for movie/show/season/episode
  (`item_type` enum, `parent_id` self-FK), denormalized display fields kept
  in sync from `metadata_field_values`, plus `match_status`,
  `match_confidence`, `locked`, `is_missing`
- `media_files` — 1:many off `media_items`, technical probe data
  (codec/resolution/bitrate/duration), supports multiple quality versions
- `metadata_sources` — registry of provider keys (`tmdb`, `tvdb`, `omdb`,
  `user`, `filename_parser`, ...)
- `provider_matches` — every candidate a provider returned, confidence,
  raw + normalized payload snapshot, `is_selected` flag (the full candidate
  list the correction UI browses)
- `metadata_field_values` — **one row per (item, field)**: value, source,
  which `provider_match_id` it came from, `locked` flag. This is what makes
  per-field mix-and-match-across-providers and per-field locking possible —
  e.g. poster locked from TMDB match A, overview locked from a manual edit,
  cast still auto-updating from whatever match is currently selected.
- `metadata_field_history` — audit trail of every field change, including
  `'rescan_skipped_locked'` entries so it's visible *why* something didn't
  update
- `artwork` — parallel structure to field values but image-specific (local
  cache path, dimensions, per-image-type selection + lock)
- `subtitles` — embedded/sidecar/downloaded, language, sync offset,
  provider + external id for downloaded ones
- `scan_jobs` / `scan_job_items` — job history and per-item scan outcomes
- `users` — id, username, password_hash, `is_admin` (server/library/provider
  settings vs. standard viewing account)
- `watch_state` — one row per (user, media_item): `playback_position_ms`,
  `watched: bool`, `watched_at`, `last_played_at`, `completed_count`
  (incremented each time playback crosses the completion threshold from a
  fresh/rewatch state — powers the rewatch counter), `status`
  (`in_progress`|`completed`|`abandoned` — user-settable, or inferred
  `abandoned` after a configurable idle period below completion) — powers
  Continue Watching, per-user watched/unwatched status, the permanent
  Watched list, and the Abandoned category, all against the same shared
  library. Writes are skipped entirely while a session is in incognito mode
  (see below) — no row, no signal, not just a hidden one.
- `watchlist` — (user_id, media_item_id, added_at) — per-user "want to
  watch" list, independent of watch state
- `user_preferences` — (user_id, key, value jsonb) — small generic
  per-user settings store: home-row display order (drag-to-reorder),
  hero-previews-on/off (defaults off), hide-watched toggle default, etc.
  Generic key/value rather than a dedicated column per setting so adding a
  new frontend preference later never needs a migration.
- `skip_segments` — (media_item_id, segment_type: `intro`|`credits`|`recap`,
  start_ms, end_ms, source: `auto_detected`|`user`, confidence) — powers the
  Skip Intro / Skip Recap / Next-Episode-at-credits buttons
- `trickplay_sprites` — (media_file_id, interval_ms, sprite_sheet_path,
  tile_width, tile_height, tile_count) — scrub-bar preview thumbnails
- `linked_accounts` — (user_id, service: `youtube`|`twitch`,
  external_account_id, display_name, access_token_enc, refresh_token_enc,
  token_expires_at, scopes, linked_at) — one per (user, service); tokens
  encrypted at rest, never exposed to the frontend

## Metadata plugin contract

Every provider maps its response into one shared `NormalizedMediaMetadata`
struct (title, overview, year, runtime, cast/crew, genres, artwork URLs,
external ID cross-refs, raw payload) — storage, the correction API, and the
matching/confidence logic only ever see this normalized shape, never
provider-specific fields. Applying a match to storage is one generic
function: walk the populated fields, upsert into `metadata_field_values`,
skip anything `locked = true`, write history. No per-provider branches in
that path.

```rust
#[async_trait::async_trait]
pub trait MetadataProvider: Send + Sync {
    fn key(&self) -> &'static str;
    fn supports(&self, item_type: MediaItemType) -> bool;
    async fn search(&self, query: &SearchQuery) -> Result<Vec<NormalizedMediaMetadata>>;
    async fn fetch(&self, external_id: &str, item_type: MediaItemType) -> Result<NormalizedMediaMetadata>;
}

#[async_trait::async_trait]
pub trait SubtitleProvider: Send + Sync {
    fn key(&self) -> &'static str;
    async fn search(&self, query: SubtitleQuery) -> Result<Vec<SubtitleCandidate>>;
    async fn download(&self, candidate: &SubtitleCandidate) -> Result<SubtitleFile>;
}
```

## YouTube & Twitch integration

Both are user-authenticated **linked accounts**, not app-level API-key
providers like TMDB — different shape from `MetadataProvider`/
`SubtitleProvider`, so they get their own trait rather than reusing that
one:

```rust
#[async_trait::async_trait]
pub trait StreamingAccountService: Send + Sync {
    fn service(&self) -> &'static str;              // "youtube" | "twitch"
    fn oauth_authorize_url(&self, state: &str) -> String;
    async fn oauth_exchange(&self, code: &str) -> Result<LinkedAccountTokens>;
    async fn refresh(&self, refresh_token: &str) -> Result<LinkedAccountTokens>;
    async fn search(&self, account: &LinkedAccount, query: &str) -> Result<Vec<SearchResult>>;
}
```

- **YouTube**: Google OAuth2 + YouTube Data API v3 (read scopes covering
  search and the user's subscriptions). Actual playback is client-side via
  the YouTube IFrame Player API — the server never touches video bytes,
  same reasoning as the ffmpeg-subprocess decision: don't re-host what a
  platform already serves well, and don't risk ToS violations trying to.
- **Twitch**: Twitch OAuth2 + Helix API (search, followed channels).
  Playback is the Twitch embeddable player, client-side, same pattern.
- OAuth tokens live in `linked_accounts`, encrypted at rest, refreshed
  server-side via `refresh()` — the frontend calls our API, never talks to
  YouTube/Twitch directly or sees a raw token.
- This core integration (link, search, watch) is what
  [ChannelNow](CHANNELNOW_DESIGN.md) builds on to schedule that content
  into a linear channel — scheduling itself is the plugin, not this.

## Correction workflow (end to end)

1. Scanner finds a file → creates `media_items` (`unmatched`) → seeds
   `filename_parser`-sourced title/year (unlocked) so it's browsable
   immediately.
2. Auto-match calls every enabled provider's `search()`, persists **every**
   candidate to `provider_matches`, ranks by centralized confidence. `>=0.85`
   auto-applies (writes fields, respecting locks); `>=0.5` queues for review
   without touching fields; below stays unmatched.
3. User fixes a wrong match three ways, all converging on the same two
   primitives:
   - **Pick a different candidate** from the stored list (`POST
     /items/{id}/matches/{matchId}/select`) — re-applies that candidate's
     fields, respecting existing per-field locks.
   - **Manual provider search** (`POST /items/{id}/matches/search`) — live
     query against a specific provider when auto-search picked the wrong
     title entirely (e.g. a remake); result gets persisted as a
     `user`-created `provider_matches` row, then follows the same select
     flow.
   - **Direct field edit** (`PATCH /items/{id}/fields/{field}`) — types a
     value straight in; locks by default.
4. Rescans (`POST /libraries/{id}/scan`) re-run step 2 for changed/new/
   unmatched items, but the field-write step always checks `locked` first
   and logs `'skipped_locked'` in `scan_job_items` for auditability.

## Streaming-service playback features

**Skip intro / skip recap / next-episode-at-credits.** A background job
(`media-analysis`, runs after an episode's audio is available — post-scan or
on-demand) extracts each episode's audio track via ffmpeg, fingerprints it
with `fpcalc`, and cross-correlates fingerprints across episodes of the same
season to find a segment that repeats near the start of most episodes (the
intro) and, separately, near the end (credits — end-of-episode repetition
is a weaker signal than intro since credits length varies more, so it's
lower-confidence and more likely to fall back to manual). Recap detection
("Previously on...") uses the same mechanism but looks for a repeated
segment against the *previous* episode rather than across the whole season.
Results write to `skip_segments` with `source='auto_detected'` and a
confidence score; low-confidence or failed detections leave the item with no
segments rather than a wrong guess, and the player just doesn't show a Skip
button. Manual fallback: `PATCH /items/{id}/skip-segments` lets a user
set/adjust segment times directly (`source='user'`), same "corrections
always win over auto" pattern used for metadata — auto-detection never
overwrites a user-set segment on re-analysis.

**Autoplay / Up Next.** Server-side this is just data, not player logic:
`GET /items/{id}/next` resolves the next episode in sequence (falling back
to next-unwatched within the season, then next season) using the existing
`parent_id`/`index_number`/`parent_index_number` ordering — no new tables
needed beyond what `media_items` already has. Combined with `skip_segments`
credits markers, the client can trigger an autoplay/"up next" prompt when
playback crosses into the credits segment, or at end-of-file if no credits
segment was detected. `watch_state` marks the episode watched when playback
crosses a completion threshold (e.g. 90%), independent of whether the user
actually let it autoplay or closed the player.

**Trickplay scrub thumbnails.** Generated by `media-analysis` via ffmpeg
(`-vf fps=1/10,scale=...` style interval extraction into a tiled sprite
sheet, or per-interval JPEGs — sprite sheet preferred for fewer files), one
job per `media_files` row, cached under the same data directory as the
transcode cache. `trickplay_sprites` records the sprite layout so the player
can map a seek-bar position to the right tile without the server doing
per-request image work. Generation is best-effort background work queued
after scan/match, same job-history pattern as everything else
(`scan_job_items`-style logging, not a new job-tracking mechanism).

**User-agency features.** A set of behaviors that reverse
engagement-maximizing defaults in favor of user control — no new
subsystems, mostly small additions on top of `watch_state`/
`user_preferences`:

- **Previews off by default.** The home hero is static — no autoplaying
  trailer/audio. This is a *frontend* default (`user_preferences` key
  `hero_previews_enabled`, defaults `false`) — the backend doesn't need
  video-preview infrastructure at all unless a user opts in.
- **One-tap remove from Continue Watching.** `DELETE /me/watch-state/{itemId}`
  clears the row entirely (distinct from marking watched) rather than only
  hiding it client-side.
- **Draggable row order.** `user_preferences` key `home_row_order`, an
  array of row identifiers — the frontend just persists whatever order the
  user drags rows into.
- **Shuffle Play (random episode).** `GET /items/{id}/random-episode`
  (show-level), returns one unwatched episode at random if any exist, else
  any episode — small convenience endpoint rather than making the frontend
  fetch the whole episode list to pick one client-side.
- **Bulk mark-season-watched.** `POST /items/{id}/watch-state/bulk` marks
  every episode under a season (or show) watched in one call.
- **Hide-watched toggle / unwatched-thumbnail spoiler guard.** Both purely
  client-side, filtering on existing `watch_state.watched` and only
  rendering an episode's artwork once a `watch_state` row exists for it —
  no backend change.
- **Auto-hide finished titles from discovery rows.** Genre/"Because you
  watched" row queries exclude `watch_state.watched = true` items by
  default — a query-level filter, not a new mechanism.
- **Stats / recap.** `GET /me/stats?period=year` computed on demand from
  existing tables (`SUM` watch time from `watch_state`, `COUNT` completed
  titles, top `completed_count` for most-rewatched) — no new tables.
- **Incognito session.** A flag on `POST /playback/sessions` — while active,
  the playback-heartbeat path skips writing `watch_state` entirely for that
  session. No signal is recorded, not merely hidden, so it can't leak into
  future recommendation/discovery filtering either.

## HTTP API surface (axum, high level)

```
/api/v1/setup          first-run wizard: pick SQLite/Postgres, migrate, create first admin
/api/v1/auth           login/logout/refresh (per user account)
/api/v1/users           admin: create/list/delete viewing accounts
/api/v1/libraries       CRUD, POST /{id}/scan
/api/v1/items            browse/search/detail
  /items/{id}/matches                 list candidates
  /items/{id}/matches/search          manual provider search (ephemeral)
  /items/{id}/matches/{id}/select     apply a candidate
  /items/{id}/fields/{field}          PATCH value/lock
  /items/{id}/history                 audit trail
  /items/{id}/lock, /unlock           item-level convenience lock
/api/v1/review-queue    computed view of unmatched/needs_review items
/api/v1/subtitles        search/download/upload/delete per item
/api/v1/me/watchlist       current user's watchlist (GET/POST/DELETE)
/api/v1/me/watch-state       per-item watched/unwatched + playback position (current user)
  /me/watch-state/{itemId}                DELETE removes from Continue Watching entirely
  /me/watch-state/bulk (via /items/{id}/watch-state/bulk)   bulk mark-season/show watched
/api/v1/me/preferences      row order, hero-previews toggle, other small per-user settings (GET/PATCH)
/api/v1/me/stats               GET recap stats (watch time, titles finished, most-rewatched)
  /items/{id}/skip-segments             GET auto/manual intro/credits/recap markers, PATCH to correct
  /items/{id}/next                        GET next-episode resolution for autoplay/up-next
  /items/{id}/random-episode                GET a random (unwatched-first) episode for Shuffle Play
  /items/{id}/trickplay                    GET sprite sheet metadata for scrub-bar thumbnails
/api/v1/playback          POST /sessions (direct-play-vs-transcode decision, incognito flag), stream endpoints
/api/v1/linked-accounts    list current user's linked services
  /linked-accounts/{service}/authorize        start OAuth flow (youtube|twitch)
  /linked-accounts/{service}/callback         OAuth redirect target
  /linked-accounts/{service}                    DELETE to unlink
/api/v1/youtube/search       proxy search (keeps API credentials server-side)
/api/v1/twitch/search           proxy search for streamers
/api/v1/livetv             mounted but inert (501 on every route) — namespace reservation only
/api/v1/admin              provider config/API keys, server settings, health
/api/v1/events               SSE/WS for scan + transcode progress
```

## Key third-party crates

`axum`, `tokio` — HTTP/async runtime. `sea-orm` + `sea-orm-migration` —
runtime-selected SQLite/Postgres. `serde`/`serde_json` — DTOs. `reqwest` —
provider HTTP calls. `async-trait` — object-safe provider traits.
`uuid` — wasm-safe IDs. `thiserror`/`anyhow` — errors. `tracing` —
structured logs. `walkdir` — library scanning. `figment` — layered config.
`argon2` — password hashing. `jsonwebtoken` — session tokens. `utoipa` —
OpenAPI generation from the axum routes, useful contract doc for the future
frontend and later third-party plugin authors. `fpcalc` (Chromaprint CLI,
external binary, shelled out to like ffmpeg) — audio fingerprinting for
intro/credits/recap detection. `oauth2` — OAuth2 client flows for the
YouTube/Twitch account linking. `aes-gcm` (or similar) — encrypting linked
account tokens at rest.

## Implementation via ultracode (agent/workflow breakdown)

The crate boundaries above are the natural fan-out for a Workflow-based
build once we're ready to implement. Rough shape (not run yet — this is the
plan for when we invoke it):

**Phase A — barrier (must land first, everything else depends on it):**
one agent scaffolds the Cargo workspace skeleton, `api-types` (all DTOs +
enums), and `storage` entities/migrations from the schema above. Nothing
else can start until this crate compiles, since every other crate imports
from it.

**Phase B — pipeline, parallel per crate (each independent once Phase A
lands):**
- `metadata` crate: provider trait + TMDB/TVDB/OMDb implementations +
  confidence scoring
- `subtitles` crate: provider trait + OpenSubtitles implementation
- `transcode` crate: ffmpeg/ffprobe subprocess wrapper + profiles
- `streaming` crate: HLS/direct-play serving (depends on `transcode`
  landing first within this stage, so pipeline these two rather than
  running fully parallel)
- `media-analysis` crate: intro/credits/recap detection (`fpcalc`) +
  trickplay sprite generation (also pipelines after `transcode`)
- `media-scanner` crate: filesystem walk + filename parsing + matching
  pipeline (depends on `metadata` + `transcode::probe`)
- `linked-accounts`, then `youtube` + `twitch` in parallel (both depend on
  `linked-accounts` for token access)
- `plugin-api` crate: small, can run alongside any of the above

Each of these gets its own agent, with a review/verification pass
(adversarial code review agent) before merging into `server`.

**Phase C — barrier:** one agent wires everything into the `server` binary
(axum router assembly, config loading, migration runner, setup wizard),
since this step needs every crate from Phase B to exist.

**Phase D — verification:** integration-test pass — spin up the server
against both SQLite and Postgres, exercise the correction-workflow API
end-to-end (auto-match → wrong match → manual correction → lock →
rescan-doesn't-clobber), adversarially reviewed.

## Open items still worth a real decision from you (not blocking design)

- Confirm SeaORM is acceptable given it trades some raw-SQL control for
  eliminating the twin-migration/dual-repo-impl burden.
- Anything in the "resolved for this doc" list above you want overridden.

## Verification plan (once implementation starts)

- `cargo check --target wasm32-unknown-unknown -p api-types` in CI, from
  the first commit, to keep the frontend-shared crate clean.
- Integration tests running the full correction workflow against both a
  SQLite and a Postgres instance (docker-compose for Postgres in CI).
- Manual smoke test: point a library at a folder of real media files,
  confirm scan → auto-match → deliberately wrong match → correct it via
  each of the three correction paths → rescan → confirm the correction
  survives.
