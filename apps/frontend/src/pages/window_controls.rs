//! Minimize / windowed / fullscreen controls for the desktop app's own
//! window, shown in the top nav.
//!
//! Desktop-only by construction: a browser tab has no window of its own to
//! resize, and the OS window chrome the browser *does* have is not ours to
//! drive. The wasm32 build renders nothing here rather than showing buttons
//! that can't work.
//!
//! These duplicate what the OS titlebar already offers, which is
//! deliberate: the player goes borderless-fullscreen (see
//! `pages::watch`'s fullscreen button), and once it does, the titlebar is
//! gone — so there has to be an in-app way back. Having the same controls
//! present in the normal shell keeps that consistent rather than making
//! fullscreen a one-way door that behaves differently depending on where
//! you entered it from.

use dioxus::prelude::*;

/// The three window states a user can pick between.
///
/// "Windowed" is the restore target, and is what both Minimize and
/// Fullscreen return to. Note it is *not* the same as "not maximized" —
/// leaving fullscreen restores whatever normal/maximized state the window
/// had before, which is the behaviour people expect from every other app.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    Windowed,
    Maximized,
    Fullscreen,
}

#[cfg(not(target_arch = "wasm32"))]
#[component]
pub fn WindowControls() -> Element {
    // `.window` throughout: `DesktopContext`'s own `set_fullscreen` takes
    // a plain bool, while the tao `Window` underneath takes
    // `Option<Fullscreen>` and is what actually supports borderless
    // fullscreen — the same accessor `pages::watch` uses for its player
    // fullscreen button.
    let desktop = dioxus::desktop::use_window();

    // Seeded from the window's real state rather than assumed, so the
    // buttons reflect reality if the user maximized via the OS titlebar
    // before ever touching these.
    let mut mode = use_signal({
        let desktop = desktop.clone();
        move || {
            if desktop.window.fullscreen().is_some() {
                WindowMode::Fullscreen
            } else if desktop.window.is_maximized() {
                WindowMode::Maximized
            } else {
                WindowMode::Windowed
            }
        }
    });


    rsx! {
        div { class: "window-controls", role: "group", "aria-label": "Window size",

            button {
                r#type: "button",
                class: "window-control-button",
                title: "Minimize",
                "aria-label": "Minimize",
                onclick: {
                    let desktop = desktop.clone();
                    move |_| desktop.window.set_minimized(true)
                },
                "\u{2013}"
            }

            button {
                r#type: "button",
                class: if *mode.read() == WindowMode::Windowed {
                    "window-control-button active"
                } else {
                    "window-control-button"
                },
                title: "Windowed",
                "aria-label": "Windowed",
                "aria-pressed": (*mode.read() == WindowMode::Windowed).to_string(),
                onclick: {
                    let desktop = desktop.clone();
                    move |_| apply_mode(&desktop, &mut mode, WindowMode::Windowed)
                },
                "\u{25AB}"
            }

            button {
                r#type: "button",
                class: if *mode.read() == WindowMode::Maximized {
                    "window-control-button active"
                } else {
                    "window-control-button"
                },
                title: "Maximize",
                "aria-label": "Maximize",
                "aria-pressed": (*mode.read() == WindowMode::Maximized).to_string(),
                onclick: {
                    let desktop = desktop.clone();
                    move |_| apply_mode(&desktop, &mut mode, WindowMode::Maximized)
                },
                "\u{25A1}"
            }

            button {
                r#type: "button",
                class: if *mode.read() == WindowMode::Fullscreen {
                    "window-control-button active"
                } else {
                    "window-control-button"
                },
                title: "Fullscreen",
                "aria-label": "Fullscreen",
                "aria-pressed": (*mode.read() == WindowMode::Fullscreen).to_string(),
                onclick: {
                    let desktop = desktop.clone();
                    move |_| apply_mode(&desktop, &mut mode, WindowMode::Fullscreen)
                },
                "\u{26F6}"
            }
        }
    }
}


/// Puts the window into `next` and records it.
///
/// A free function rather than a closure captured by all four buttons: a
/// closure capturing the window handle can't be moved into more than one
/// `onclick`, and cloning it per handler is the same work with more
/// ceremony.
#[cfg(not(target_arch = "wasm32"))]
fn apply_mode(
    desktop: &dioxus::desktop::DesktopContext,
    mode: &mut Signal<WindowMode>,
    next: WindowMode,
) {
    use dioxus::desktop::tao::window::Fullscreen;

    // Always leave fullscreen first: `set_maximized` while still fullscreen
    // is ignored by the OS on Windows, which would leave the button looking
    // like it did nothing.
    if desktop.window.fullscreen().is_some() && next != WindowMode::Fullscreen {
        desktop.window.set_fullscreen(None);
    }
    match next {
        WindowMode::Windowed => desktop.window.set_maximized(false),
        WindowMode::Maximized => desktop.window.set_maximized(true),
        WindowMode::Fullscreen => desktop.window.set_fullscreen(Some(Fullscreen::Borderless(None))),
    }
    mode.set(next);
}

/// wasm32 stand-in — renders nothing. See this module's doc comment.
#[cfg(target_arch = "wasm32")]
#[component]
pub fn WindowControls() -> Element {
    rsx! { Fragment {} }
}
