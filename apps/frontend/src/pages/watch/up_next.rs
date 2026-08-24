//! The autoplay "Up Next" toast — `GET /items/{id}/next`
//! (`docs/PHASE1_DESIGN.md`'s "Autoplay / Up Next" section). Purely
//! presentational; `mod.rs` owns deciding *when* to show it (credits
//! segment reached, or end-of-file with no credits segment detected) and
//! the countdown/cancel state.

use dioxus::prelude::*;

#[component]
pub fn UpNextToast(
    title: String,
    seconds_left: i32,
    on_play_now: EventHandler<()>,
    on_cancel: EventHandler<()>,
) -> Element {
    rsx! {
        div {
            class: "up-next-toast",

            div { class: "up-next-toast-label", "Up next" }
            div { class: "up-next-toast-title", "{title}" }
            div { class: "up-next-toast-actions",
                button {
                    class: "up-next-toast-play",
                    onclick: move |_| on_play_now.call(()),
                    "Play now ({seconds_left})"
                }
                button {
                    class: "up-next-toast-cancel",
                    onclick: move |_| on_cancel.call(()),
                    "Cancel"
                }
            }
        }
    }
}
