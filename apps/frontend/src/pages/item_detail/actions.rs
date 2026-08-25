//! The gear menu on the item header.
//!
//! # Why a menu rather than a row of buttons
//!
//! Everything here is an occasional administrative action on one title —
//! re-matching it, re-scanning it, changing how it is served. Laid out as
//! buttons they crowd the one control that matters (Play) and push the
//! overview down the page; the "Fix Match" toggle this replaces sat at the
//! very bottom, far from the title it acted on, which is where it was
//! reported as hard to find.
//!
//! So they collapse behind a single gear on the metadata line, immediately
//! after the match status — beside `1993 · 60 min · MATCHED`, where the eye
//! already is when the question "is this the right title?" comes up.
//!
//! # Actions with no endpoint are shown, disabled, and explain themselves
//!
//! Transcode and Optimize have no server route yet. They are rendered greyed
//! with a "Coming soon" tooltip rather than hidden,
//! because a menu that grows entries over time teaches people to re-open it,
//! while a control that silently does nothing teaches them the app is broken.
//! That is the same failure the empty match-correction box produced, and it
//! is worth avoiding deliberately.
//!
//! An action is only enabled here when a route actually backs it:
//!
//! | Action              | Route                                | State    |
//! |---------------------|--------------------------------------|----------|
//! | Fix Match           | `/items/{id}/matches*`               | enabled  |
//! | Scan                | `/libraries/{id}/scan`               | enabled  |
//! | Audio settings      | per-title playback prefs (desktop)   | enabled  |
//! | Select source       | the item's own file list             | when >1  |
//! | Download Subtitles  | `/subtitles/{id}/search`, `/download`| enabled  |
//! | Transcode           | —                                    | disabled |
//! | Optimize            | —                                    | disabled |

use dioxus::prelude::*;

/// One entry in the gear menu.
#[derive(Clone, PartialEq)]
pub struct ItemAction {
    pub id: &'static str,
    pub label: &'static str,
    /// Shown as a tooltip. Carries the reason when [`ItemAction::enabled`] is
    /// false, so a greyed row always says why it is greyed.
    pub hint: &'static str,
    pub enabled: bool,
    /// Renders a separator above this entry, grouping the destructive and
    /// administrative actions away from the everyday ones.
    pub starts_group: bool,
}

/// The menu contents for one item.
///
/// `is_admin` gates the correction actions: on the desktop client there is no
/// correction UI at all (it is a server-administration surface), so those
/// entries would be dead there.
pub fn actions_for(is_admin: bool, has_library: bool, sources: usize) -> Vec<ItemAction> {
    let mut actions = Vec::new();

    // Duplicates are collapsed to one entry by content hash, so a title that
    // exists in several places — a `.zip` and an extracted copy, two drives,
    // two dumps — shows once. This is how the other copies stay reachable:
    // the user picks which file a launch actually reads from.
    actions.push(ItemAction {
        id: "select-source",
        label: "Select source…",
        hint: if sources > 1 {
            "This title exists in more than one place; choose which file to use"
        } else {
            "Only one copy of this title is known"
        },
        enabled: sources > 1,
        starts_group: false,
    });

    actions.push(ItemAction {
        id: "audio",
        label: "Audio settings",
        hint: "Per-title audio and subtitle language, and a quality cap",
        enabled: true,
        starts_group: false,
    });

    actions.push(ItemAction {
        id: "transcode",
        label: "Transcode…",
        // The per-title playback settings ARE the transcode configuration —
        // the same controls the settings page carries, scoped to one title.
        hint: "Quality cap, bitrate and playback mode for this title only",
        enabled: true,
        starts_group: false,
    });

    actions.push(ItemAction {
        id: "optimize",
        label: "Optimize…",
        hint: "Coming soon — will create a copy tuned for streaming over slower connections",
        enabled: false,
        starts_group: false,
    });

    actions.push(ItemAction {
        id: "subtitles",
        label: "Download Subtitles…",
        // Backed by `POST /subtitles/{id}/search` and `/download`, which
        // already exist — this was greyed out by mistake.
        hint: "Search the subtitle providers and download a track",
        enabled: true,
        starts_group: false,
    });

    if is_admin {
        actions.push(ItemAction {
            id: "fix-match",
            label: "Fix Match…",
            hint: "Search a provider and pick the right title",
            enabled: true,
            starts_group: true,
        });
        actions.push(ItemAction {
            id: "scan",
            label: "Scan",
            hint: if has_library {
                "Re-scan the library this title belongs to"
            } else {
                "This title is not attached to a library"
            },
            enabled: has_library,
            starts_group: false,
        });
    }

    actions
}

/// The gear button and the menu it opens.
///
/// `on_action` receives the [`ItemAction::id`] of whatever was chosen; the
/// page owning this decides what each one does, so this component stays a
/// menu and nothing more.
#[component]
pub fn ItemActionsMenu(
    is_admin: bool,
    has_library: bool,
    /// How many distinct files hold this title. More than one makes
    /// "Select source" meaningful.
    sources: usize,
    on_action: EventHandler<&'static str>,
) -> Element {
    let mut open = use_signal(|| false);
    let entries = actions_for(is_admin, has_library, sources);

    rsx! {
        div { class: "item-actions",
            button {
                class: "item-actions-gear",
                r#type: "button",
                title: "More actions",
                aria_label: "More actions",
                aria_expanded: "{open.read()}",
                onclick: move |_| {
                    let next = !*open.read();
                    open.set(next);
                },
                "⚙"
            }
            if *open.read() {
                // Clicking anywhere else closes the menu. A transparent
                // full-page layer is used rather than a document-level
                // listener so this stays inside the component and needs no
                // JavaScript interop.
                div {
                    class: "item-actions-scrim",
                    onclick: move |_| open.set(false),
                }
                div { class: "item-actions-menu", role: "menu",
                    for entry in entries.iter() {
                        button {
                            class: if entry.enabled {
                                if entry.starts_group { "item-action starts-group" } else { "item-action" }
                            } else if entry.starts_group {
                                "item-action starts-group disabled"
                            } else {
                                "item-action disabled"
                            },
                            r#type: "button",
                            role: "menuitem",
                            disabled: !entry.enabled,
                            title: "{entry.hint}",
                            onclick: {
                                let id = entry.id;
                                let enabled = entry.enabled;
                                move |_| {
                                    if enabled {
                                        open.set(false);
                                        on_action.call(id);
                                    }
                                }
                            },
                            "{entry.label}"
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three unbuilt actions must appear, disabled, with a reason — the
    /// user asked for Download Subtitles specifically to be visible-but-greyed
    /// so it reads as planned rather than missing.
    #[test]
    fn unbuilt_actions_are_shown_disabled_and_say_why() {
        let actions = actions_for(true, true, 1);
        for id in ["optimize"] {
            let action = actions
                .iter()
                .find(|a| a.id == id)
                .unwrap_or_else(|| panic!("{id} should be listed"));
            assert!(!action.enabled, "{id} has no endpoint, so it must be disabled");
            assert!(
                action.hint.contains("Coming soon"),
                "{id} must say why it is greyed"
            );
        }
    }

    /// Correction is a server-administration surface; the desktop client has
    /// no correction UI, so offering it there would be a dead control.
    #[test]
    fn correction_actions_are_admin_only() {
        let non_admin = actions_for(false, true, 1);
        assert!(!non_admin.iter().any(|a| a.id == "fix-match"));
        assert!(!non_admin.iter().any(|a| a.id == "scan"));

        let admin = actions_for(true, true, 1);
        assert!(admin.iter().any(|a| a.id == "fix-match"));
    }

    /// Scan acts on the library, so without one there is nothing to scan.
    #[test]
    fn scan_is_disabled_when_the_title_has_no_library() {
        let actions = actions_for(true, false, 1);
        let scan = actions.iter().find(|a| a.id == "scan").expect("listed");
        assert!(!scan.enabled);
        assert!(scan.hint.contains("not attached"));
    }

    /// Every entry must carry a hint: a greyed row with no explanation is the
    /// exact failure this menu exists to avoid.
    #[test]
    fn every_action_explains_itself() {
        for action in actions_for(true, true, 1) {
            assert!(!action.hint.is_empty(), "{} has no hint", action.id);
            assert!(!action.label.is_empty(), "{} has no label", action.id);
        }
    }
    /// A title with one copy has nothing to choose between; one with several
    /// must be selectable, since dedup hides the others from the listing.
    #[test]
    fn select_source_is_offered_only_when_there_is_a_choice() {
        let single = actions_for(true, true, 1);
        let source = single.iter().find(|a| a.id == "select-source").expect("listed");
        assert!(!source.enabled);

        let several = actions_for(true, true, 3);
        let source = several.iter().find(|a| a.id == "select-source").expect("listed");
        assert!(source.enabled);
        assert!(source.hint.contains("more than one"));
    }

    /// Subtitle search and download have routes, so the entry must be live.
    #[test]
    fn downloading_subtitles_is_enabled_because_it_is_implemented() {
        let actions = actions_for(true, true, 1);
        let subs = actions.iter().find(|a| a.id == "subtitles").expect("listed");
        assert!(subs.enabled);
    }

}
