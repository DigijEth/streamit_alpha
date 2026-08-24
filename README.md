<div align="center">

# StreamIt

**A self-hosted media server and player, written in Rust.**

Your movies and shows, on your own hardware, with a real native client —
not a browser pretending to be one.

</div>

---

> ### ⚠️ Alpha
>
> This is a very early release. Expect bugs, rough edges, missing pieces,
> and breaking changes between versions. It is published so people can look
> at it, build it, and try it — not because it is finished.
>
> **You must supply your own API keys.** No keys are bundled with this
> project, and none ever will be. Metadata providers (artwork, titles,
> descriptions, episode data) each require an account and a key of your
> own — see [Metadata providers](#metadata-providers) below. StreamIt works
> without them, you just get filenames instead of a real library.

## What it is

StreamIt is two programs:

- **The server** — indexes your media, fetches metadata, decides how to
  deliver each file, and transcodes only when it actually has to. Runs
  headless with a browser-based admin panel.
- **The client** — a native desktop app with its own video engine. This is
  where you watch things.

They are genuinely separate. The client has no server-administration
features, and the server does not play video.

## Why another one

**The player is native, not a web view.** Video is demuxed, decoded, and
synchronised by a real engine built on FFmpeg, then drawn straight into the
window. No `<video>` element, no JavaScript, no browser media stack — which
is what makes hardware decoding, stereoscopic 3D, and headset output
possible at all.

**Direct play actually means direct play.** The server asks the client what
it can decode and takes the answer seriously. A native client that handles
MKV/HEVC/AC3 gets the file byte-for-byte; nothing is re-encoded to satisfy a
limitation the client does not have.

**It works before you configure it.** No forced account, no mandatory
login, no setup checklist standing between a fresh install and playing
something. Multi-user, passwords, and the rest are there when you want them
and absent when you do not.

## Features

**Playback**
- Native engine: FFmpeg-based demux/decode/AV-sync, hardware decode
  (D3D11VA) with automatic software fallback
- Direct play with per-client capability negotiation; HLS transcode only as
  a fallback
- Stereoscopic 3D (SBS/HSBS) with passthrough and 2D modes
- Headset output via OpenXR
- Skip intro/recap/credits, autoplay next episode, scrub-bar thumbnail
  previews
- Multi-track audio and subtitles, chapters, per-title playback overrides

**Library**
- Automatic scanning with metadata and artwork
- Match correction when automatic matching gets something wrong
- Watch state, watchlist, continue-watching, incognito playback

**Server**
- Streaming defaults enforced server-side: quality ceilings, transcode and
  direct-play switches, hardware encoder selection with automatic detection
- API key management, plugin management, connected-device management
- Optional multi-user with a profile picker and per-account passwords

**Security**
- TLS 1.3 between client and server, with the server's identity pinned by
  each client on first connection. No certificate to obtain, no domain to
  own — the only thing to configure is a port.

## Metadata providers

StreamIt does not ship API keys. Register with whichever providers you want
and enter your own keys in the server's **API Management** page, or through
the first-run setup wizard.

Keys are stored in your server's own database and are never sent anywhere
except to the provider they belong to. The admin panel never displays a
stored key back to you.

Without any keys configured, scanning still works — you get titles derived
from filenames, without artwork or episode data.

## Platform support

Windows is the currently supported platform.

Planned: a Linux desktop client, an Android client, and an ARM64 Linux
server build for single-board machines (Raspberry Pi and similar).

## Building from source

Requires a recent stable Rust toolchain.

```
cargo build --release
```

The desktop client additionally needs FFmpeg development libraries and a
matching libclang; see `dev-tools/README.md`, which explains the specific
versions and why they matter.

## Emulation

Game emulation is developed separately, as a libretro frontend with
automatic per-game settings.

StreamIt never ships or downloads emulator cores, ROMs, BIOS, or firmware.
Bring games you own, or homebrew.

## Contributing

Issues and pull requests are welcome. Given the alpha status, opening an
issue before a large change is worthwhile — parts of this are still moving.

## Licence

GNU General Public License v3.0 — see [LICENSE](LICENSE).
