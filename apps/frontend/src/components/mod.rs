//! Small, reusable rendering pieces shared across pages. Currently used
//! only by `pages::home` (poster tiles + horizontally-scrolling,
//! drag-reorderable rows) — pull anything else reusable in here as later
//! pages need the same building blocks, rather than duplicating markup.

mod folder_browser;
mod media_row;
mod media_tile;
// Desktop-only, like `crate::client_prefs` which it edits — see that
// module's doc comment. Shared by the first-run wizard, the Settings page
// and the per-title gear panel, so the inheritance rules (and the wording
// that explains them) exist in exactly one place.
#[cfg(not(target_arch = "wasm32"))]
mod prefs_form;

pub use folder_browser::FolderBrowser;
pub use media_row::MediaRow;
pub use media_tile::MediaTile;
#[cfg(not(target_arch = "wasm32"))]
pub use prefs_form::StreamingPrefsForm;
