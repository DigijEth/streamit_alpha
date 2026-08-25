//! Light/dark theme selection and persistence.
//!
//! The stylesheet already carries a complete token set for both palettes
//! and already follows the OS automatically via
//! `@media (prefers-color-scheme: dark)`, so "dark mode" works with no code
//! at all. What this module adds is the *override*: letting someone pin
//! Light or Dark regardless of what the system says, and remembering it.
//!
//! **Why the theme attribute goes on our own wrapper `<div>` rather than
//! `<html>`:** the conventional place for `data-theme` is the root element,
//! but that element isn't part of the component tree — reaching it means
//! `document::eval`, i.e. JavaScript, which this project deliberately has
//! none of. CSS custom properties inherit, so declaring the palette on a
//! wrapper `<div>` that contains the whole app is equivalent for every
//! descendant. The one thing a wrapper can't inherit *to* is `<body>`
//! itself, which is why `.theme-root` paints its own background and fills
//! the viewport (see `styles.css`) — otherwise picking Light on a
//! system-dark machine would leave a dark seam behind the app.

use serde::{Deserialize, Serialize};

/// Which palette to render with. [`Theme::System`] is the default and means
/// "whatever the OS is set to", which the stylesheet resolves on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    /// The `data-theme` attribute value for this choice. `System` yields
    /// `None` — the attribute is omitted entirely so the stylesheet's
    /// `prefers-color-scheme` rules apply untouched. Emitting something
    /// like `data-theme="system"` instead would be worse than useless: the
    /// explicit-override selectors would stop matching *and* the media
    /// query's `:not([data-theme="light"])` guard would still pass, which
    /// only invites confusion later.
    pub fn attribute(self) -> Option<&'static str> {
        match self {
            Theme::System => None,
            Theme::Light => Some("light"),
            Theme::Dark => Some("dark"),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "System",
            Theme::Light => "Light",
            Theme::Dark => "Dark",
        }
    }

    /// Icon for the cycle button. Deliberately shows what you'd *get*, not
    /// what you're on, for Light/Dark; `System` shows a half-filled circle
    /// meaning "follows the OS".
    pub fn icon(self) -> &'static str {
        match self {
            Theme::System => "◐",
            Theme::Light => "☀",
            Theme::Dark => "☾",
        }
    }

    /// System → Light → Dark → System. A three-state cycle rather than a
    /// two-state toggle specifically so "follow the system" stays
    /// reachable after someone has pinned a palette once.
    pub fn next(self) -> Self {
        match self {
            Theme::System => Theme::Light,
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::System,
        }
    }
}

/// Storage backend split mirrors `server_config`'s exactly: a JSON file
/// under the per-user config directory on desktop, `localStorage` in the
/// browser (a tab has no filesystem to write to).
#[cfg(not(target_arch = "wasm32"))]
mod backend {
    use std::path::PathBuf;

    use super::Theme;

    fn path() -> Option<PathBuf> {
        let mut dir = dirs::config_dir()?;
        dir.push("StreamIt");
        Some(dir.join("theme.json"))
    }

    pub fn load() -> Theme {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(theme: Theme) {
        let Some(path) = path() else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string(&theme) {
            let _ = std::fs::write(path, text);
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod backend {
    use gloo_storage::{LocalStorage, Storage};

    use super::Theme;

    const STORAGE_KEY: &str = "streamit.theme";

    pub fn load() -> Theme {
        LocalStorage::get(STORAGE_KEY).unwrap_or_default()
    }

    pub fn save(theme: Theme) {
        let _ = LocalStorage::set(STORAGE_KEY, theme);
    }
}

/// The persisted choice, or [`Theme::System`] on a first run (or if the
/// stored value is missing/corrupt — both mean "no deliberate choice on
/// record", which is exactly what `System` represents).
pub fn load() -> Theme {
    backend::load()
}

pub fn save(theme: Theme) {
    backend::save(theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_emits_no_attribute_so_the_media_query_still_applies() {
        assert_eq!(Theme::System.attribute(), None);
        assert_eq!(Theme::Light.attribute(), Some("light"));
        assert_eq!(Theme::Dark.attribute(), Some("dark"));
    }

    #[test]
    fn cycling_returns_to_system() {
        let mut theme = Theme::System;
        for _ in 0..3 {
            theme = theme.next();
        }
        assert_eq!(theme, Theme::System, "the cycle must make System reachable again");
    }
}
