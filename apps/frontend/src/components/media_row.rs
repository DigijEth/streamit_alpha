//! Horizontally-scrolling row of poster tiles with a title header. Per
//! `docs/FRONTEND_DESIGN.md`'s "Home screen" section — "Continue Watching
//! pinned to the top row" and "Draggable rows... persisted via
//! `user_preferences.home_row_order` (PATCH on drop)" — the pinned row
//! renders without a drag handle or listeners; every other row is a native
//! HTML5 drag source/target. Drag *state* (which row is currently being
//! dragged) and *persistence* (the PATCH call) both live in `pages::home`,
//! the only caller — this component just renders the shell and forwards
//! whatever handlers it's given onto the header.

use dioxus::prelude::*;

#[component]
pub fn MediaRow(
    title: String,
    /// Continue Watching: fixed at the top, not a drag source/target.
    #[props(default)]
    pinned: bool,
    /// True while this row is the one currently being dragged — dims it
    /// for feedback.
    #[props(default)]
    dragging: bool,
    ondragstart: Option<EventHandler<DragEvent>>,
    /// Fired on drop — `pages::home` reorders using whichever row id it
    /// tracked at drag-start, not anything read off this event.
    ondrop: Option<EventHandler<DragEvent>>,
    ondragend: Option<EventHandler<DragEvent>>,
    children: Element,
) -> Element {
    let row_class = if dragging { "home-row home-row-dragging" } else { "home-row" };
    let header_class =
        if pinned { "home-row-header home-row-header-pinned" } else { "home-row-header" };

    rsx! {
        section { class: "{row_class}",
            div {
                class: "{header_class}",
                draggable: if pinned { "false" } else { "true" },
                ondragstart: move |evt: DragEvent| {
                    if let Some(handler) = &ondragstart {
                        handler.call(evt);
                    }
                },
                // A drop target must call `prevent_default` on `dragover`
                // or the browser never fires `drop` at all — always do
                // this regardless of whether the row is pinned, it's a
                // harmless no-op on rows nothing gets dropped onto.
                ondragover: move |evt: DragEvent| evt.prevent_default(),
                ondrop: move |evt: DragEvent| {
                    if let Some(handler) = &ondrop {
                        handler.call(evt);
                    }
                },
                ondragend: move |evt: DragEvent| {
                    if let Some(handler) = &ondragend {
                        handler.call(evt);
                    }
                },
                if !pinned {
                    span { class: "home-row-drag-handle", title: "Drag to reorder", "⠿" }
                }
                h2 { class: "home-row-title", "{title}" }
            }
            div { class: "home-row-scroller", {children} }
        }
    }
}
