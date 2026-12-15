# Changelog

All notable changes to StreamIt are recorded here. Every change gets an
entry under **Unreleased** as it is made; when a release is cut, that section
is renamed to the release's version and date.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Sections: **Added**, **Changed**, **Fixed**, **Removed**, **Build**.

This repository builds two apps, and each entry says which one it affects:
**Server** (`crates/server`, `streamit_server.exe`, plus its tray app) and
**Client** (`apps/frontend`, `streamit_client.exe`).

## [Unreleased]

### Added
- **Client:** Emulator cores now install from **RetroArch stable** by default (currently
  1.22.2), one core at a time. libretro only publishes stable cores as a single
  ~230 MB bundle, so the first stable install downloads that bundle once and
  keeps it in the emulation folder (`core-bundles/`); every later stable
  install is extracted from the saved copy.
- **Client:** **"Use nightly builds"** checkbox in the core installer, for the latest
  per-core nightly downloads instead. The choice is remembered.
- **Client:** **DuckStation** can be installed again on Windows, from the archived
  RetroArch 1.10.1 stable bundle (libretro no longer publishes it). It is
  labelled "Archived" in the installer.
- This changelog.

### Changed
- **Client:** Core downloads run in the background, so the window no longer freezes while
  a core installs. The button reads "Downloading core bundle…" when a stable
  install needs the one-time bundle download.
- **Client:** macOS installs cores from nightly builds only, since libretro publishes no
  stable core bundle for macOS; the installer says so instead of offering a
  choice that cannot work.

### Fixed
- **Client:** The profile menu (Account, Playback settings, Controllers, Log out) was
  clipped by the top bar and could not be clicked. The bar now clips only
  sideways, so the menu drops down fully.
- **Client:** The gear menu on a title's detail page was cut off at the bottom of the
  header. The header's backdrop is clipped instead of the whole header.
- **Client:** Core downloads no longer fail after 30 seconds on slower connections (the
  HTTP client's default whole-transfer timeout is removed for downloads).
- **Client:** The "no published build" message for a core had a long run of stray spaces
  in the middle of the sentence.
- **Client:** "Install a core from a file" now shows its full help text and a
  placeholder naming this platform's core file type (`.dll`, `.so`, `.dylib`).
  Both had been written but never displayed, and the help text wrongly said
  the app never downloads cores.

### Build
- **Client:** Depends on the rebuilt `streamit-emulation` workspace (sibling checkout at
  `../streamit-emulation`); see that repository's changelog.
- **Client:** FFmpeg moved from 9.0 to **9.1** (`ffmpeg-next` 9.1.0,
  `ffmpeg-sys-next` 9.1.1, BtbN `n9.1` LGPL shared build). The 9.0 build is no
  longer published. No player code changed, and the DLL names the installer
  ships are the same. `dev-tools/README.md` and `.cargo/config.toml` updated,
  including what to do the next time the FFmpeg build moves on.
- **Both:** Build scripts and proc-macros are now compiled with optimisations
  (`[profile.*.build-override] opt-level = 3`). Unoptimised, FFmpeg's binding
  generator overflowed Windows' 1 MB stack and the client would not build.
  The apps themselves are compiled exactly as before.
- **Server:** no code changes in this release so far.

## [0.7.0-alpha] - 2026-08-24

### Added
- Emulator cores install from the libretro buildbot with one click, behind a
  notice covering what is and is not downloaded.
- Local game library: lists games the PC storefronts already installed and
  launches them through their own launcher.
- Genre grouping, per-console game grouping, a gear menu on the item header,
  ratings from OMDb and TMDB, and fuzzy title matching for every provider.

### Fixed
- Discovery no longer strands a client on an unreachable address: the server
  advertises only routable interfaces, the client verifies a candidate before
  storing it, and a saved address that stops answering sends the user back to
  the server list.
- Scanning no longer produces duplicate rows for one file (a
  check-then-insert race with no unique index underneath).

## [0.6.0] - 2026-08-24

### Added
- First alpha: self-hosted media server and native Rust player.

[Unreleased]: https://github.com/streamitalpha/streamit_alpha/compare/v0.7.0-alpha...HEAD
[0.7.0-alpha]: https://github.com/streamitalpha/streamit_alpha/releases/tag/v0.7.0-alpha
