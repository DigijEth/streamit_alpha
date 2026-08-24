# Watch Party — Design

Synced playback + chat across TV, mobile, and web, no browser extension.
Builds on [PHASE1_DESIGN.md](PHASE1_DESIGN.md) (`users`, `media_items`) and
the core YouTube/Twitch integration there. Ships as a **plugin**
(`plugins/watchparty/`) using the same `ServerPlugin` boundary introduced
for [ChannelNow](CHANNELNOW_DESIGN.md) — it's an optional, self-contained
feature with its own tables, routes, and a background connection to the
relay, the same shape ChannelNow already fits.

## Why not raw IP (see chat for the full reasoning)

Residential IPs rotate, CGNAT makes a large fraction of users unreachable
by IP at all regardless of configuration, and exposing a raw IP:port to
friends is a real attack surface. Instead: a one-time **friend-code
pairing** between two servers, plus a small stateless relay for connectivity
— no central user database, no stored accounts anywhere but each person's
own server.

## Identity & pairing

Each server generates a random `server_id` (UUID) once at first setup,
stored in server config alongside an optional admin-configured
`public_hint_host` (a DDNS hostname:port, for anyone willing/able to
port-forward — fully P2P, no relay needed, if this is set and reachable).

```sql
CREATE TABLE friends (
    id                  TEXT PRIMARY KEY,
    owner_user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    display_name        TEXT NOT NULL,
    remote_server_id    TEXT NOT NULL,
    remote_hint_host    TEXT NULL,          -- their DDNS host:port, if they have one
    shared_secret_enc   TEXT NOT NULL,      -- pairing secret, encrypted at rest
    paired_at           TEXT NOT NULL,
    UNIQUE (owner_user_id, remote_server_id)
);
```

**Pairing flow:** host calls `POST /friends/invite`, gets back a short
shareable code (and a QR code for TV/mobile) encoding their `server_id` +
a one-time pairing token, sent out of band (text, Discord, whatever). The
friend enters it via `POST /friends/accept {code}` on their own server —
both sides persist a `friends` row keyed by the pairing token as the shared
secret. No handshake protocol beyond that for v1; a stronger key-exchange
(rotating session keys off the shared secret rather than reusing it
directly) is a reasonable v2 hardening item, not designed now.

## Relay

A small, separate, **self-hostable** binary (`relay-server`, its own
lightweight axum/WebSocket service — not part of the main `server` binary,
since it needs to run somewhere actually reachable and shouldn't require
every StreamIt install to expose itself). Both peers open *outbound*
WebSocket connections to it — outbound works even behind CGNAT — authenticate
with `server_id` + a nonce signed by their shared `friends` secret, and the
relay either:

1. Brokers a direct WebRTC connection (SDP offer/answer + ICE candidate
   exchange, STUN for NAT traversal) so sync/chat traffic — and, if both
   sides negotiate successfully, local-media video bytes — flow peer-to-peer
   with no ongoing relay cost, or
2. Falls back to relaying the WebSocket messages itself if P2P negotiation
   fails (both peers behind symmetric NAT/CGNAT is the realistic failure
   case). Fine for sync/chat control messages (tiny JSON payloads); **not**
   a realistic path for relaying actual local-media video at any scale.

The relay never stores accounts, watch history, or media — it only ever
sees ephemeral connection-brokering traffic between two `server_id`s that
already mutually paired. StreamIt can run a small default public instance
for convenience; anyone can point their install at a self-hosted one
instead, keeping this consistent with not mandating central infrastructure.

**Practical limitation, stated plainly:** YouTube/Twitch watch parties work
well regardless of NAT situation, since only tiny control messages cross
the relay and each participant streams independently from the platform's
own CDN. **Local-media watch parties need the host to be actually
reachable** (their own `public_hint_host` or a successful P2P negotiation)
— guests can't get the host's private library content through the
control-plane-only relay fallback.

## Session & sync protocol

```sql
CREATE TABLE watch_party_sessions (
    id                     TEXT PRIMARY KEY,
    host_user_id           TEXT NOT NULL REFERENCES users(id),
    source_type            TEXT NOT NULL CHECK (source_type IN ('local_media','youtube_video','twitch_stream')),
    media_item_id          TEXT NULL REFERENCES media_items(id),
    youtube_video_id       TEXT NULL,
    twitch_channel_login   TEXT NULL,
    status                 TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','ended')),
    started_at             TEXT NOT NULL,
    ended_at               TEXT NULL
);
```

Host's client is playback authority. Control messages (`Play`, `Pause`,
`Seek`, `SourceChange`, each carrying `position_ms` + host server
timestamp) broadcast over the P2P/relay channel to all joined participants;
each client reconciles its own local playback against the host's position
on a periodic heartbeat (every 2–5s) to correct drift — same general shape
as Syncplay, not reinventing that problem. Chat is a parallel message type
on the same channel (`from_display_name`, `message`, `sent_at`), ephemeral
by default for v1 — not persisted to a table, simplest option and sidesteps
chat-history/privacy questions until there's a real reason to add them.

## Workspace additions

```
crates/
  server-identity/    # server_id + public_hint_host, core (tiny, not plugin-specific)

plugins/watchparty/
  friends/              # pairing storage/logic
  relay-client/           # WebRTC/relay protocol client, used by the server during a party
  watchparty/               # ServerPlugin impl: session state, sync broadcast, chat, wires friends + relay-client

relay-server/           # separate standalone binary, deployed independently of the main server
```

## API surface

```
/api/v1/friends                 list paired friends
  /friends/invite                     POST, generates a shareable pairing code
  /friends/accept                       POST {code}, completes pairing
  /friends/{id}                            DELETE to unpair

/api/v1/watch-party
  /watch-party/host                    POST, starts a session for a media item/YouTube video/Twitch stream
  /watch-party/join/{friendId}            POST, join a friend's active session ("Join JohnDoe's Watch Party")
  /watch-party/{id}/ws                       WebSocket: sync control + chat
  /watch-party/{id}/end                         POST, host ends the session
```

## Open items worth confirming

- What "TV" means here: a smart TV's built-in browser (already covered by
  the web frontend) vs. a dedicated native app (Android TV / tvOS / Roku).
  The Dioxus-based frontend plan covers web/desktop/mobile but not native
  TV platforms directly — worth deciding before frontend architecture
  commits to a specific TV story.
- Default public relay: whether StreamIt should run one at all (ongoing
  hosting cost/responsibility) or ship purely as "bring your own relay or
  self-host one," with clear setup docs.
- Chat persistence: confirmed ephemeral-only for v1 above: flag if you want
  session chat history kept instead.

## Related, smaller frontend items (noted, not designed here)

Two frontend requests folded in for later: a **Hide Watched** toggle
(client-side filter against existing `watch_state.watched`, no backend
change) and a **Shuffle Playlist** option (client-side reorder of a
row/queue — no backend change for browsing; autoplay's "shuffle the
up-next queue" mode is a small addition to the `GET /items/{id}/next`
consumer logic, not a new endpoint). Both fold into the frontend
architecture doc when that's written, no dedicated design needed.
