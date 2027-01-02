//! XBCL's runner: puts an original-Xbox game in memory and runs it.
//!
//! The original Xbox has an ordinary x86 CPU, so the game's machine code
//! runs on the PC's CPU as it is. All the runner has to do is give that
//! code the world it expects:
//!
//! 1. Lay the XBE's sections out at the addresses it was built for (its
//!    own base address, usually 0x10000). That only works in a **32-bit**
//!    process, where those low addresses are free; a 64-bit process
//!    can't use them and can't run 32-bit code, so the runner is built for
//!    `i686-pc-windows-msvc` and is its own program (`xbcl-run32`).
//! 2. Point every kernel import at a stub ([`stubs`]) that calls back into
//!    [`xbcl_xbox`]'s kernel layer.
//! 3. Start the entry point on a thread and watch what happens.
//!
//! Anything the game does that XBCL can't handle yet (a kernel function
//! that isn't written, a touch of the GPU's registers) ends the run with a
//! clear message saying what, which is the to-do list for getting it to play.
//!
//! [`stubs`] is plain byte-generation and builds everywhere; the part that
//! actually runs code exists only for 32-bit Windows.

/// The start of the error for "Windows already uses the game's address range", so a caller can retry.
pub const ADDRESS_CLASH: &str = "couldn't reserve the game's own address range";

pub mod library;
pub mod mmio;
pub mod png;
pub mod control;
pub mod settings;
pub mod stubs;

#[cfg(all(windows, target_arch = "x86"))]
mod host;
#[cfg(all(windows, target_arch = "x86"))]
mod run;
#[cfg(all(windows, target_arch = "x86"))]
mod window;

#[cfg(all(windows, target_arch = "x86"))]
pub use run::run_xbe;

/// Not a 32-bit Windows build: say so instead of pretending.
#[cfg(not(all(windows, target_arch = "x86")))]
pub fn run_xbe(_path: &std::path::Path, _seconds: u64, _dump_frame: Option<&std::path::Path>) -> Result<String, String> {
    Err("the runner has to be built for 32-bit Windows: cargo build -p xbcl-runner --target i686-pc-windows-msvc".into())
}
