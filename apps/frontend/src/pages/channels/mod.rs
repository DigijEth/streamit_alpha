//! The Channels page: apps StreamIt opens for you.
//!
//! Two tabs. **Channels** shows a tile for every channel app found on this
//! PC; an app that was not found is not shown. **Settings** lists every app
//! with where it was found, and lets the user set a custom path for it.
//!
//! Today every channel is a launcher (`launcher`): StreamIt starts the
//! vendor's own app. PlayStation Plus is the first.

mod launcher;
mod remote_play;

pub use launcher::detect_at_startup;

use dioxus::prelude::*;

use launcher::{
    detect, launch, load_settings, save_settings, ChannelSettings, Detected, LauncherApp,
    LAUNCHER_CHANNELS,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChannelsTab {
    Channels,
    Settings,
}

#[component]
pub fn ChannelsPage() -> Element {
    let mut tab = use_signal(|| ChannelsTab::Channels);
    let mut settings = use_signal(load_settings);
    let mut found = use_signal(launcher::detected);
    let mut message = use_signal(|| None::<Result<String, String>>);

    let mut rescan = move || {
        let result = detect(&settings.read());
        found.set(result);
        launcher::detect_at_startup();
    };

    let active = *tab.read();
    let body = match active {
        ChannelsTab::Channels => rsx! {
            ChannelTiles {
                found: found.read().clone(),
                on_launch: move |app: LauncherApp| {
                    let path = found.read().get(app.id).cloned();
                    message.set(Some(match path {
                        Some(exe) => launch(&exe).map(|()| format!("Opening {}…", app.name)),
                        None => Err(format!("{} isn't installed any more. Check the Settings tab.", app.name)),
                    }));
                },
            }
        },
        ChannelsTab::Settings => rsx! {
            ChannelSettingsPanel {
                settings: settings.read().clone(),
                found: found.read().clone(),
                on_set_path: move |(app, path): (LauncherApp, String)| {
                    settings.write().set_custom_path(&app, &path);
                    let saved = save_settings(&settings.read());
                    rescan();
                    message.set(Some(saved.map(|()| "Saved.".to_string())));
                },
                on_rescan: move |_| {
                    rescan();
                    message.set(Some(Ok("Checked again.".to_string())));
                },
            }
            remote_play::RemotePlaySettings {}
        },
    };

    rsx! {
        div { class: "page",
            header { class: "rom-page-header",
                h1 { "Channels" }
                p { class: "rom-page-subtitle",
                    "Apps StreamIt opens for you. Each opens in its own window."
                }
            }
            nav { class: "games-tabs", role: "tablist", "aria-label": "Channels",
                for (which, label) in [(ChannelsTab::Channels, "Channels"), (ChannelsTab::Settings, "Settings")] {
                    button {
                        key: "{label}",
                        r#type: "button",
                        role: "tab",
                        class: if which == active { "games-tab active" } else { "games-tab" },
                        "aria-selected": if which == active { "true" } else { "false" },
                        onclick: move |_| tab.set(which),
                        "{label}"
                    }
                }
            }
            if let Some(result) = message.read().as_ref() {
                match result {
                    Ok(msg) => rsx! { p { class: "core-settings-saved", role: "status", "{msg}" } },
                    Err(msg) => rsx! { p { class: "error", role: "alert", "{msg}" } },
                }
            }
            {body}
        }
    }
}

/// A tile for every app that was found, grouped by channel. Channels with
/// nothing found are left out entirely.
#[component]
fn ChannelTiles(found: Detected, on_launch: EventHandler<LauncherApp>) -> Element {
    let channels: Vec<_> = LAUNCHER_CHANNELS
        .iter()
        .map(|channel| (channel, channel.apps.iter().filter(|app| found.contains_key(app.id)).collect::<Vec<_>>()))
        .filter(|(_, apps)| !apps.is_empty())
        .collect();

    if channels.is_empty() {
        return rsx! {
            div { class: "rom-empty",
                p { class: "empty", "No channel apps were found on this PC." }
                p { class: "rom-empty-hint",
                    "Install PlayStation Plus from playstation.com, or if it's installed somewhere \
                     else, set its location on the Settings tab."
                }
            }
        };
    }

    rsx! {
        for (channel, apps) in channels.into_iter() {
            section { key: "{channel.id}", class: "rom-group",
                h2 { class: "rom-group-heading", "{channel.name}" }
                div { class: "core-store-grid",
                    for app in apps.into_iter().copied() {
                        article { key: "{app.id}", class: "core-card channel-card",
                            div { class: "core-card-body",
                                h3 { class: "core-card-title", "{app.name}" }
                                p { class: "core-card-desc", "{app.description}" }
                            }
                            div { class: "core-card-foot",
                                button {
                                    class: "core-store-button primary",
                                    r#type: "button",
                                    onclick: move |_| on_launch.call(app),
                                    "Launch"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Every app, found or not, with its location and a custom path field.
#[component]
fn ChannelSettingsPanel(
    settings: ChannelSettings,
    found: Detected,
    on_set_path: EventHandler<(LauncherApp, String)>,
    on_rescan: EventHandler<()>,
) -> Element {
    rsx! {
        for channel in LAUNCHER_CHANNELS.iter() {
            section { key: "{channel.id}", class: "core-settings-group",
                h2 { class: "core-settings-group-title", "{channel.name}" }
                for app in channel.apps.iter().copied() {
                    {
                        let custom = settings.custom_path(&app).map(|p| p.display().to_string()).unwrap_or_default();
                        let status = match found.get(app.id) {
                            Some(path) => format!("Found: {}", path.display()),
                            None if custom.is_empty() => format!("Not found at {}", app.default_path),
                            None => format!("Not found in {custom}"),
                        };
                        let is_found = found.contains_key(app.id);
                        rsx! {
                            div { key: "{app.id}", class: "core-option core-option-stacked",
                                div { class: "core-option-text",
                                    span { class: "core-option-label", "{app.name}" }
                                    span { class: if is_found { "core-option-info" } else { "core-option-info warn" }, "{status}" }
                                    span { class: "core-option-info",
                                        "Custom path: the program ({app.exe_name}) or a folder to search. \
                                         When set, only this path is checked. Leave empty to use the default."
                                    }
                                }
                                div { class: "core-folder-row",
                                    input {
                                        r#type: "text",
                                        class: "core-folder-input",
                                        "aria-label": "{app.name} custom path",
                                        placeholder: "{app.default_path}",
                                        value: "{custom}",
                                        onchange: move |evt| on_set_path.call((app, evt.value())),
                                    }
                                    button {
                                        r#type: "button",
                                        class: "core-store-button",
                                        onclick: move |_| on_rescan.call(()),
                                        "Check again"
                                    }
                                }
                            }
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
    use launcher::{find_app, PLAYSTATION_PLUS};
    use std::path::PathBuf;

    fn render_tiles(found: Detected) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct Case {
            found: Detected,
        }
        fn app(case: Case) -> Element {
            rsx! { ChannelTiles { found: case.found, on_launch: |_| {} } }
        }
        let mut dom = VirtualDom::new_with_props(app, Case { found });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn an_app_that_was_not_found_is_not_offered() {
        let html = render_tiles(Detected::new());
        assert!(!html.contains(">Launch<"), "{html}");
        assert!(html.contains("No channel apps were found"), "{html}");
    }

    #[test]
    fn a_found_app_gets_a_launch_tile_under_its_channel() {
        let mut found = Detected::new();
        found.insert(PLAYSTATION_PLUS.id, PathBuf::from(PLAYSTATION_PLUS.default_path));
        let html = render_tiles(found);
        assert!(html.contains(">PlayStation<"), "{html}");
        assert!(html.contains(">PlayStation Plus<"), "{html}");
        assert!(html.contains(">Launch<"), "{html}");
    }

    #[test]
    fn settings_show_every_app_with_its_status_and_custom_path() {
        #[derive(Props, Clone, PartialEq)]
        struct Case {
            settings: ChannelSettings,
        }
        fn app(case: Case) -> Element {
            rsx! {
                ChannelSettingsPanel {
                    settings: case.settings,
                    found: Detected::new(),
                    on_set_path: |_| {},
                    on_rescan: |_| {},
                }
            }
        }
        let render = |settings: ChannelSettings| {
            let mut dom = VirtualDom::new_with_props(app, Case { settings });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };

        let default = render(ChannelSettings::default());
        assert!(default.contains("PlayStation Plus"), "{default}");
        assert!(default.contains(r"Not found at C:\Program Files (x86)\PlayStationPlus\pspluslauncher.exe"), "{default}");

        let mut custom = ChannelSettings::default();
        custom.set_custom_path(&PLAYSTATION_PLUS, r"D:\Games");
        let html = render(custom);
        assert!(html.contains(r"Not found in D:\Games"), "{html}");
        assert!(html.contains(r#"value="D:\Games""#), "{html}");
    }

    /// `find_app` is what both tabs rely on; checked here against the real
    /// default location, whatever this machine has installed.
    #[test]
    fn the_default_location_is_the_one_sony_installs_to() {
        assert_eq!(PLAYSTATION_PLUS.default_path, r"C:\Program Files (x86)\PlayStationPlus\pspluslauncher.exe");
        let found = find_app(&PLAYSTATION_PLUS, None);
        assert_eq!(found.is_some(), PathBuf::from(PLAYSTATION_PLUS.default_path).is_file());
    }
}
