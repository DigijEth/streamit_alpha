//! XBCL's original Xbox core.
//!
//! The original Xbox has an ordinary x86 CPU, so a game's code can run
//! natively; what has to be provided is the Xbox's own operating system
//! interface. This crate holds that:
//!
//! - [`exports`]: every function and data item the Xbox kernel exports, by
//!   ordinal, with its calling convention (generated from public-domain
//!   `nxdk` definitions).
//! - [`memory`]: [`GuestMemory`], how the kernel layer reaches the game's
//!   address space.
//! - [`heap`]: the allocator behind the kernel's memory functions.
//! - [`namespace`]: how names like `\??\D:` resolve to devices and drives.
//! - [`files`]: the file and symbolic-link functions of the kernel.
//! - [`vm`]: virtual memory (`NtAllocateVirtualMemory` and friends).
//! - [`rtl`]: the string and memory helpers (`Rtl*`).
//! - [`threads`], [`waits`], [`shared`]: threads, waiting, critical sections, and
//!   the thread-safe wrapper that does the real blocking.
//! - [`kernel`]: the kernel functions themselves, added a few at a time; the
//!   rest are reported by name when a game calls them.
//!
//! The runner that loads a game and calls into this is not written yet.

pub mod exports;
pub mod combiner;
pub mod crypto;
pub mod dispatch;
pub mod files;
pub mod hardware;
pub mod heap;
pub mod kelvin;
pub mod kernel;
pub mod memory;
pub mod namespace;
pub mod nv2a;
pub mod peripherals;
pub mod ports;
pub mod sync;
pub mod system;
pub mod rtl;
pub mod shared;
pub mod threads;
pub mod vm;
pub mod vsh;
pub mod usb;
pub mod waits;

pub use kernel::{Kernel, Outcome};
pub use memory::{FlatMemory, GuestMemory};
