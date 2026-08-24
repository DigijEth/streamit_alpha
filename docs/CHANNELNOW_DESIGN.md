# ChannelNow — Design

Feature name: **ChannelNow**. Turns a user's media library, linked YouTube
account, and linked Twitch account into linear, always-on TV-style channels
with a real schedule (like a FAST channel — Pluto TV/Tubi-style — but
personal). **ChannelNow itself only creates and schedules channels** — the
YouTube/Twitch account linking, search, and watch functionality it draws
content from is core Phase 1 (see "YouTube & Twitch integration" in
[PHASE1_DESIGN.md](PHASE1_DESIGN.md)), not part of this plugin. ChannelNow
also reuses `users`, `media_items`, and `subtitles` from core.

Scope note: even scoped down to just scheduling, this is a real chunk of
work (an EPG-style resolution engine, a file format, an auto-scheduler). It
ships as a **plugin** (see below) so an install that doesn't want the
linear-channel feature doesn't build/run that layer at all — its account
linking and content browsing stay available either way, since those are
core.

## Plugin architecture

ChannelNow is the first real user of a new, broader plugin boundary. The
existing `MetadataProvider`/`SubtitleProvider` traits (PHASE1_DESIGN.md)
only cover swapping one *content source* for another inside a fixed feature
— they can't add new routes, new DB tables, or background jobs. ChannelNow
needs all three, so it introduces a `ServerPlugin` trait that owns a whole
feature, in `crates/plugin-api` (core, added alongside the YouTube/Twitch
work in PHASE1_DESIGN.md) that core depends on but no specific plugin does:

```rust
#[async_trait::async_trait]
pub trait ServerPlugin: Send + Sync {
    fn key(&self) -> &'static str;                          // "channelnow"
    fn display_name(&self) -> &'static str;
    fn migrations(&self) -> Vec<Box<dyn MigrationTrait>>;    // this plugin's own tables only
    fn routes(&self) -> axum::Router<AppState>;              // mounted into the main router
    async fn on_startup(&self, ctx: &PluginContext) -> anyhow::Result<()>;  // spawn background jobs
}

pub struct PluginContext {
    pub db: DatabaseConnection,
    pub http: reqwest::Client,
    pub jobs: JobScheduler,   // handle for periodic background tasks (Twitch polling, SM runs)
}
```

`server` builds a `PluginRegistry` at startup from whichever plugins were
compiled in (see Cargo feature gating below), filters it against server
config (`plugins.channelnow.enabled`), runs each enabled plugin's
migrations, mounts its routes, and calls `on_startup`. A plugin owns its
tables/routes/jobs end to end — `server` never references
`linked_accounts`/`channels` directly, only the `ServerPlugin` interface.
Routes stay at their natural paths (`/api/v1/channels`, not forced under a
`/plugins/` prefix) — plugin-ness is a build/runtime modularity concern,
not something the API consumer needs to know about.

Same trait design also means the future emulation-core-hosting work has an
obvious home later (`plugins/emulation/`) instead of getting wired into
core — not designing that now, just noting the door is already open.

Queued future plugins, same pattern, none designed yet: **Watch Party**
(WATCHPARTY_DESIGN.md, already specced), **emulation** (`plugins/emulation/`,
noted above), **DVD/Blu-Ray player support** (`plugins/optical-media/` or
similar), and **user-authored Python plugins** — a `ServerPlugin` that
embeds a Python runtime (via `pyo3`, the standard Rust↔Python interop
crate) and exposes a Python-side SDK mirroring the Rust provider traits, so
third parties can write plugins without touching Rust. This is the concrete
realization of the `WasmMetadataProvider`-adapter door already left open in
the core plugin trait design (PHASE1_DESIGN.md decision #10) — same idea,
Python instead of WASM. Worth flagging now rather than glossing over later:
PyO3-embedded Python plugins run with full-trust access to the host process
(file/network/etc.) unless deliberately sandboxed — an accepted tradeoff in
self-hosted plugin ecosystems (Kodi, Home Assistant), but a real one to
design explicitly, not silently assume away. All four of these are
requested but explicitly deferred — build alongside each other, not now.

**Compile-time gating, not just runtime toggle.** ChannelNow sits behind a
Cargo feature, not just a config flag — a build without it still has full
YouTube/Twitch account linking, search, and watch (that's core), it just
doesn't have the linear-channel scheduling layer on top:

```toml
# server/Cargo.toml
[features]
channelnow = ["dep:channelnow"]

[dependencies]
channelnow = { path = "../../plugins/channelnow/channelnow", optional = true }
```

```rust
// server/src/main.rs
let mut registry = PluginRegistry::new();
#[cfg(feature = "channelnow")]
registry.register(channelnow::plugin());
```

A default build excludes `channels`/`sm-scheduler` — no `.ssom` handling, no
EPG resolution, no auto-scheduler — but YouTube/Twitch linking and search
still work normally. `cargo build --features channelnow` (or a release
build variant that always includes it) turns the scheduling layer on; the
`plugins.channelnow.enabled` config flag then lets an install that *did*
compile it in still switch it off at runtime.

## Constraint: local media vs. YouTube/Twitch playback

Local media plays through StreamIt's own ffmpeg/HLS pipeline (from
PHASE1_DESIGN.md). **YouTube and Twitch content plays through their
official embeddable players** (YouTube IFrame Player API, Twitch Embed) —
not re-streamed or re-transcoded through our own pipeline. Re-hosting their
video ourselves would violate both platforms' ToS and isn't technically
viable for protected/live streams anyway. The channel player has to switch
between "our stream" and "an embedded iframe" depending on what's currently
scheduled — that heterogeneity is the main wrinkle in the design below.

## `.ssom` schedule format

Plain JSON, one file per channel. Human-writable, and it's also what the
auto-scheduler (SM, below) produces — same format either way, so an
AI-generated channel's schedule is just a file a user can open and hand-edit.

```json
{
  "ssom_version": 1,
  "channel": {
    "name": "Family Movie Night",
    "timezone": "America/New_York"
  },
  "schedule": [
    {
      "start": "18:00",
      "repeat": "daily",
      "type": "local_media",
      "media_path": "/media/movies/ember-court/s2e4.mkv",
      "subtitle_path": "/media/movies/ember-court/s2e4.en.srt"
    },
    {
      "start": "18:47",
      "type": "youtube_video",
      "youtube_video_id": "dQw4w9WgXcQ"
    },
    {
      "start": "19:00",
      "type": "twitch_stream",
      "twitch_channel": "somestreamer"
    },
    {
      "start": "20:00",
      "type": "youtube_channel_latest",
      "youtube_channel_id": "UC_x5XG1OV2P6uZZ5FSM9Ttw"
    }
  ]
}
```

Fields: `start` (`HH:MM` local to the channel's timezone, or a full ISO
timestamp for a one-off non-repeating entry), `repeat` (`daily`|`weekly`|
omitted for one-off), `type` (`local_media`|`youtube_video`|
`youtube_channel_latest`|`twitch_stream`), plus type-specific fields.
`duration` is intentionally absent for most entries — the server resolves
actual length from `media_items`/`media_files` for local media, from the
YouTube API for videos, and treats Twitch as open-ended until the next
scheduled entry.

On import (`POST /channels/import`), the server resolves `media_path`/
`subtitle_path` to `media_item_id`/`subtitle_id`, resolves `repeat` rules
into concrete schedule rows, and reports any unresolvable paths back to the
user the same way scan errors are reported — no silent partial imports.
`GET /channels/{id}/export` produces a `.ssom` back from the persisted
schedule, so SM-generated channels are editable the same way.

## Data model

`linked_accounts` (OAuth-linked YouTube/Twitch per user) is core — see
PHASE1_DESIGN.md. Everything below is ChannelNow's own:

```sql
CREATE TABLE channels (
    id              TEXT PRIMARY KEY,
    owner_user_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    timezone        TEXT NOT NULL DEFAULT 'UTC',
    source          TEXT NOT NULL CHECK (source IN ('user_authored','sm_generated')),
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE TABLE channel_schedule_entries (
    id                    TEXT PRIMARY KEY,
    channel_id            TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    start_time            TEXT NOT NULL,  -- resolved absolute ISO8601 (repeat rules expanded on import)
    duration_ms           INTEGER NULL,   -- null = runs until the next entry's start_time
    source_type           TEXT NOT NULL CHECK (source_type IN
                              ('local_media','youtube_video','youtube_channel_latest','twitch_stream')),
    media_item_id         TEXT NULL REFERENCES media_items(id),
    subtitle_id           TEXT NULL REFERENCES subtitles(id),
    youtube_video_id      TEXT NULL,
    youtube_channel_id    TEXT NULL,   -- for youtube_channel_latest, re-resolved on each recurrence
    twitch_channel_login  TEXT NULL,
    created_by            TEXT NOT NULL CHECK (created_by IN ('user','sm')),
    UNIQUE (channel_id, start_time)
);
```

**"On now" resolution (EPG):** for a channel, the current program is the
entry with the latest `start_time <= now`, running until its `duration_ms`
elapses or the next entry's `start_time` — whichever comes first. Computed
at read time, not a background job: `GET /channels/{id}/now` and
`GET /channels/{id}/epg?from=&to=` for the guide view.

**Joining in progress:** for `local_media`/`youtube_video` blocks, the
player seeks to (now − block start_time) so tuning in mid-program feels
like real linear TV rather than restarting from zero. `twitch_stream` needs
no seek handling — it's just live. `youtube_channel_latest` is resolved to
a concrete `youtube_video_id` at the point each recurrence starts (cached
so a "daily 8pm latest upload" slot doesn't go stale).

## What ChannelNow adds on top of core YouTube/Twitch

Account linking, search, subscriptions/follows, and watching are all core
(PHASE1_DESIGN.md's `StreamingAccountService`). ChannelNow adds two things
specific to *scheduling* that content:

- Resolving `youtube_channel_latest` (a channel's newest upload — used to
  fill a recurring schedule slot) — done in the `channels` crate using the
  core `youtube` crate's client.
- Twitch streamer schedules: the Helix "Get Channel Stream Schedule"
  endpoint (a streamer's published schedule) and a periodic poll of "Get
  Streams" for followed channels to catch unscheduled/surprise live streams
  — both live in ChannelNow's `channels` crate, since core Twitch
  integration only needs follows/search/watch, not schedule-driven
  auto-insertion. A Twitch EventSub webhook (`stream.online`) would be a
  real upgrade over polling later, but is more infrastructure (public
  webhook endpoint, subscription lifecycle) than v1 needs.

## SM — the auto-scheduler

Keeping this honest and simple rather than overbuilt: **SM v1 is a
rules/heuristic scheduler, not a trained ML model.** It looks at three
signals — watchlist + `watch_state` (what the user watches and how far
they got), followed YouTube channels' recent uploads, and linked Twitch
streamers' published schedules — and produces ordinary `channel_schedule_entries`
rows (`created_by='sm'`), the exact same shape a hand-written `.ssom` would
produce. A rough v1 policy: rotate unwatched/in-progress watchlist items
into evening slots, fill daytime slots with recent uploads from followed
YouTube channels, and drop in Twitch streamers' scheduled windows directly
from their published schedule wherever they land. Because SM's output is
just schedule rows exportable to `.ssom`, a user can always take an
SM-generated channel and hand-edit it — there's no special "AI channel"
data path, just a `source` flag and a `created_by` tag per entry for
provenance.

A future SM v2 (not designed now, just noting the door is open) could swap
the heuristic policy for an LLM-assisted ranking pass — the trait boundary
below is what makes that a policy swap instead of a rewrite:

```rust
#[async_trait::async_trait]
pub trait SchedulingPolicy: Send + Sync {
    async fn generate(&self, ctx: &SchedulingContext) -> Result<Vec<ScheduleEntryDraft>>;
}
```

## Workspace additions

```
plugins/channelnow/
  channels/       # .ssom parser/serializer, schedule persistence, EPG "on now" resolution,
                   # youtube_channel_latest + Twitch schedule resolution (uses core youtube/twitch crates)
  sm-scheduler/     # SchedulingPolicy trait + heuristic v1 impl, depends on channels + storage
  channelnow/         # implements ServerPlugin, wires the two crates above together
```

Depends on core `youtube`, `twitch`, `linked-accounts`, `storage`, and
`api-types` crates from PHASE1_DESIGN.md — doesn't duplicate any of that.

## API surface

```
/api/v1/channels                    CRUD
  /channels/import                       POST a .ssom file
  /channels/{id}/export                    GET current schedule as .ssom
  /channels/{id}/now                          current program (EPG "on now")
  /channels/{id}/epg?from=&to=                  guide window
  /channels/generate                              trigger SM to build/refresh a channel
```

## Open items worth confirming

- Twitch live-status polling interval for v1 (proposing every 2–5 min per
  linked/followed streamer — Helix rate limits should be checked against
  however many streamers a typical user follows).
- Whether `ChannelNow` ships as part of Phase 1 or as its own phase, given
  the OAuth/external-API surface area is unlike anything else in Phase 1.
