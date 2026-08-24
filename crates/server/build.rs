//! Build script: embeds the real StreamIt app icon
//! (`branding/streamit.ico`, repo root) into `streamit_server.exe`'s
//! Windows PE resources via the `embed-resource` crate compiling/linking
//! `streamit_server.rc` (see that file). This is what makes Explorer, the
//! taskbar, and Alt-Tab show the real icon for the compiled binary itself —
//! separate from (and in addition to) the tray icon
//! (`src/tray/icon.rs`) and any web-favicon, which are wired up
//! independently and don't touch the .exe's own PE resources at all.
//!
//! `embed-resource` over the older `winres` crate: `winres` (0.1.x) has had
//! no release in years and is widely considered unmaintained (its own
//! successors — `winresource`, `tauri-winres` — are community forks made
//! for exactly that reason); `embed-resource` (3.x) is actively maintained,
//! auto-detects the right resource compiler for the active toolchain
//! (`windres` on `*-pc-windows-gnu`, `llvm-rc` on `*-pc-windows-msvc`), and
//! is the dependency `cargo info`/crates.io currently show the more recent
//! release cadence for.

fn main() {
    // `CARGO_CFG_WINDOWS` reflects the *target* Cargo is building for (set
    // by Cargo itself), unlike a plain `#[cfg(windows)]` here, which would
    // instead reflect whatever host this build script was compiled for.
    // Skipping cleanly when the target isn't Windows means this crate's
    // non-Windows build/test path (see `main.rs`'s module doc comment —
    // `cargo test` on non-Windows CI, mainly) never depends on a Windows
    // resource compiler (`windres`/`llvm-rc`) being installed at all.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }

    println!("cargo:rerun-if-changed=streamit_server.rc");
    println!("cargo:rerun-if-changed=../../branding/streamit.ico");

    embed_resource::compile("streamit_server.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("compiling/linking streamit_server.rc (app icon) via embed-resource");
}
