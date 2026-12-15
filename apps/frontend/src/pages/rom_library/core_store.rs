//! The **Cores** tab of My Games: a store of every emulator core StreamIt
//! offers, one card per core.
//!
//! # Why a store rather than a list of names
//!
//! The previous installer was a list of buildbot short names per console —
//! `mednafen_psx_hw`, `bsnes_mercury_accuracy` — with an Install button
//! beside each. That answered "how do I get a core" and nothing else: not
//! which of five PlayStation cores to pick, not what licence it carries, not
//! whether it will refuse to start without a BIOS the user has not supplied.
//! A card per core can say all of that before anything is downloaded,
//! because the facts are already on this machine: libretro's core info
//! files are compiled into `streamit_emulation` (`core_info`), and the BIOS
//! check reads only the local system folder (`check_bios`).
//!
//! # What a card shows, and where it comes from
//!
//! * console artwork — libretro's `retroarch-assets` (CC BY 4.0, credited in
//!   the footer); there are no per-core logos upstream, so the console is the
//!   picture and the core's own name is the title;
//! * name, authors, licence, description — the core's info file;
//! * BIOS status — the core's firmware list checked against the system
//!   folder, MD5 included, so "found" means "the right file";
//! * channel — what Install would fetch: a stable bundle, a nightly, or an
//!   archived stable build for a core libretro no longer publishes;
//! * one button — **Install** until the core is on disk, then **Settings**,
//!   which opens `super::core_settings`.
//!
//! The download itself, the stable/nightly choice, the one-time notice and
//! install-from-file are unchanged and live in `super::core_install`; this
//! module is their presentation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use api_types::RomSystem;
use dioxus::prelude::*;
use streamit_emulation::{
    buildbot_core_on, check_bios, core_info, stable_available, BiosSummary, CoreChannel,
    CoreSource, LATEST_STABLE,
};

use super::core_install::{
    acknowledge, download_core, install_from_path, installed_cores, is_acknowledged,
    load_channel, needs_bundle_download, save_channel, CORE_EXTENSION, SYSTEMS,
};
use super::core_settings::CoreSettingsDialog;
use super::plugin_paths::EmulationHome;
use super::systems;

/// One card: a core and every offered console it plays.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct StoreCore {
    pub short_name: &'static str,
    pub systems: Vec<RomSystem>,
}

/// Every core offered, once each, in console order and then in each
/// console's own order of preference (`systems::core_candidates`). A core
/// that plays several consoles (mGBA: Game Boy and Game Boy Advance) is one
/// card listing all of them, not a card per console.
pub(super) fn offered_cores() -> Vec<StoreCore> {
    let mut cores: Vec<StoreCore> = Vec::new();
    for system in SYSTEMS {
        for &name in systems::core_candidates(system) {
            match cores.iter_mut().find(|c| c.short_name == name) {
                Some(existing) => existing.systems.push(system.clone()),
                None => cores.push(StoreCore { short_name: name, systems: vec![system.clone()] }),
            }
        }
    }
    cores
}

/// The text a search box is matched against: the core's name and short
/// name, its consoles and its authors.
fn search_text(core: &StoreCore) -> String {
    let mut text = core.short_name.to_string();
    if let Some(info) = core_info(core.short_name) {
        text.push(' ');
        text.push_str(&info.core_name);
        text.push(' ');
        text.push_str(&info.system_name);
        for author in &info.authors {
            text.push(' ');
            text.push_str(author);
        }
    }
    for system in &core.systems {
        text.push(' ');
        text.push_str(&systems::label(system));
    }
    text.to_lowercase()
}

/// The badge that says what Install would fetch.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ChannelBadge {
    pub label: String,
    /// CSS modifier: `stable`, `nightly`, `archived` or `manual`.
    pub kind: &'static str,
    pub title: String,
}

pub(super) fn channel_badge(short_name: &str, channel: CoreChannel) -> ChannelBadge {
    match buildbot_core_on(short_name, channel) {
        None => ChannelBadge {
            label: "Manual install".into(),
            kind: "manual",
            title: "libretro publishes no build of this core for this platform; install it from a file."
                .into(),
        },
        Some(core) => match &core.source {
            CoreSource::StableBundle(bundle) if bundle.archived => ChannelBadge {
                label: format!("Archived · RetroArch {}", bundle.version),
                kind: "archived",
                title: "No longer published by libretro; installed from an archived stable release."
                    .into(),
            },
            CoreSource::StableBundle(bundle) => ChannelBadge {
                label: "Stable".into(),
                kind: "stable",
                title: format!("From the RetroArch {} stable release.", bundle.version),
            },
            CoreSource::NightlyZip => ChannelBadge {
                label: "Nightly".into(),
                kind: "nightly",
                title: "The latest nightly build: newer fixes, less tested.".into(),
            },
        },
    }
}

/// The one-line BIOS status a card shows, and whether it is a warning.
pub(super) fn bios_line(summary: &BiosSummary) -> (String, bool) {
    if summary.none_needed() {
        return ("No BIOS needed".into(), false);
    }
    let mut line = format!("BIOS: {} of {} found", summary.ok(), summary.total());
    if summary.required_total == 0 {
        line.push_str(" · all optional");
    } else {
        line.push_str(&format!(
            " · {} of {} required",
            summary.required_ok, summary.required_total
        ));
    }
    if summary.wrong_version > 0 {
        line.push_str(&format!(" · {} not the expected dump", summary.wrong_version));
    }
    (line, !summary.required_satisfied() || summary.wrong_version > 0)
}

/// Short names of the cores in the cores folder, from their file names.
fn installed_short_names(files: &[String]) -> HashSet<String> {
    files
        .iter()
        .filter_map(|file| libretro_host::core_short_name(file).map(str::to_string))
        .collect()
}

#[component]
pub(super) fn CoreStore() -> Element {
    let home = use_hook(EmulationHome::locate);
    let offered = use_hook(offered_cores);

    let mut acknowledged = use_signal({
        let home = home.clone();
        move || is_acknowledged(&home)
    });
    let mut installed = use_signal({
        let home = home.clone();
        move || installed_cores(&home)
    });
    let mut error = use_signal(|| None::<String>);
    // Which core is downloading. One at a time: the other Install buttons
    // disable rather than queueing several downloads.
    let mut busy = use_signal(|| None::<String>);
    let mut path_input = use_signal(String::new);
    let mut channel = use_signal({
        let home = home.clone();
        move || load_channel(&home)
    });
    let mut search = use_signal(String::new);
    let mut console_filter = use_signal(|| None::<String>);
    let mut settings_for = use_signal(|| None::<StoreCore>);

    // Every card's BIOS line, computed off the UI thread: it hashes whatever
    // BIOS files are present. Restarted after an install and when a settings
    // window closes, since either may follow the user adding files.
    let mut bios = use_resource({
        let home = home.clone();
        let offered = offered.clone();
        move || {
            let system_dir = home.system();
            let offered = offered.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    offered
                        .iter()
                        .filter_map(|core| {
                            core_info(core.short_name)
                                .map(|info| (core.short_name, check_bios(&system_dir, info).summary()))
                        })
                        .collect::<HashMap<&'static str, BiosSummary>>()
                })
                .await
                .unwrap_or_default()
            }
        }
    });

    let can_choose_channel = stable_available();
    let chosen = *channel.read();
    let installed_names = installed_short_names(&installed.read());
    let bios_map = bios.read().clone();

    // The console menu lists the consoles the store offers, by label.
    let consoles: Vec<(String, String)> = {
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for system in SYSTEMS {
            seen.insert(systems::group_key(system), systems::label(system));
        }
        let mut list: Vec<(String, String)> = seen.into_iter().collect();
        list.sort_by(|a, b| a.1.cmp(&b.1));
        list
    };

    let query = search.read().trim().to_lowercase();
    let console = console_filter.read().clone();
    let visible: Vec<StoreCore> = offered
        .iter()
        .filter(|core| query.is_empty() || search_text(core).contains(&query))
        .filter(|core| {
            console
                .as_ref()
                .is_none_or(|key| core.systems.iter().any(|s| &systems::group_key(s) == key))
        })
        .cloned()
        .collect();

    // Cores in the folder that the store does not offer: installed from a
    // file, or a build of something else. Listed so they do not vanish from
    // view just because there is no card for them.
    let offered_names: HashSet<&str> = offered.iter().map(|c| c.short_name).collect();
    let other_installed: Vec<String> = installed
        .read()
        .iter()
        .filter(|file| {
            libretro_host::core_short_name(file).is_none_or(|short| !offered_names.contains(short))
        })
        .cloned()
        .collect();

    let placeholder = format!("Path to a .{CORE_EXTENSION} core");
    let file_hint = format!(
        "For a platform with no published build, or a core you built yourself. Point this at a \
         libretro core (a .{CORE_EXTENSION} file) and it is copied into your cores folder."
    );

    let start_install = {
        let home = home.clone();
        move |name: &'static str| {
            busy.set(Some(name.to_string()));
            error.set(None);
            let chosen = *channel.read();
            let home = home.clone();
            // Off the UI thread: a first stable install is a 230 MB download,
            // and even a nightly zip should not freeze the window.
            spawn(async move {
                let worker_home = home.clone();
                let result = tokio::task::spawn_blocking(move || download_core(&worker_home, name, chosen))
                    .await
                    .unwrap_or_else(|err| Err(format!("The install of {name} stopped unexpectedly: {err}")));
                match result {
                    Ok(_) => {
                        installed.set(installed_cores(&home));
                        bios.restart();
                    }
                    Err(err) => error.set(Some(err)),
                }
                busy.set(None);
            });
        }
    };

    rsx! {
        section { class: "core-store",
            header { class: "core-store-head",
                div { class: "core-store-intro",
                    h2 { class: "core-store-title", "Emulator cores" }
                    p { class: "rom-empty-hint",
                        "Each core is an emulator for one or more consoles. Install the ones you need; \
                         games, BIOS and firmware are never downloaded for you."
                    }
                }
                div { class: "browse-filters core-store-toolbar",
                    input {
                        class: "filter-search",
                        r#type: "search",
                        placeholder: "Search cores, consoles or authors…",
                        value: "{search}",
                        oninput: move |evt| search.set(evt.value()),
                    }
                    select {
                        class: "filter-system",
                        "aria-label": "Console",
                        onchange: move |evt| {
                            let value = evt.value();
                            console_filter.set(if value.is_empty() { None } else { Some(value) });
                        },
                        option { value: "", "All consoles" }
                        for (key, label) in consoles.iter() {
                            option { key: "{key}", value: "{key}", "{label}" }
                        }
                    }
                    if can_choose_channel {
                        label { class: "core-channel",
                            input {
                                r#type: "checkbox",
                                checked: chosen == CoreChannel::Nightly,
                                disabled: busy.read().is_some(),
                                onchange: {
                                    let home = home.clone();
                                    move |evt: FormEvent| {
                                        let next = if evt.checked() { CoreChannel::Nightly } else { CoreChannel::Stable };
                                        channel.set(next);
                                        if let Err(err) = save_channel(&home, next) {
                                            error.set(Some(format!("Could not remember that choice: {err}")));
                                        }
                                    }
                                },
                            }
                            span { "Use nightly builds" }
                        }
                    }
                    details { class: "core-manual",
                        summary { class: "core-store-button", "Install from file" }
                        div { class: "core-manual-panel",
                            p { class: "rom-empty-hint", "{file_hint}" }
                            div { class: "core-folder-row",
                                input {
                                    r#type: "text",
                                    class: "core-path-input",
                                    placeholder: "{placeholder}",
                                    value: "{path_input}",
                                    oninput: move |evt| path_input.set(evt.value()),
                                }
                                button {
                                    class: "core-store-button primary",
                                    r#type: "button",
                                    disabled: !*acknowledged.read(),
                                    onclick: {
                                        let home = home.clone();
                                        move |_| {
                                            let raw = path_input.read().trim().to_string();
                                            if raw.is_empty() {
                                                error.set(Some("Enter the path to a core file.".to_string()));
                                                return;
                                            }
                                            match install_from_path(&home, Path::new(&raw)) {
                                                Ok(_) => {
                                                    error.set(None);
                                                    path_input.set(String::new());
                                                    installed.set(installed_cores(&home));
                                                }
                                                Err(err) => error.set(Some(err)),
                                            }
                                        }
                                    },
                                    "Install"
                                }
                            }
                        }
                    }
                }
                p { class: "rom-empty-hint core-channel-hint",
                    if !can_choose_channel {
                        "libretro publishes no stable core bundle for this platform, so cores install \
                         from the latest nightly builds."
                    } else if chosen == CoreChannel::Stable {
                        "Installing from RetroArch {LATEST_STABLE} stable. libretro publishes stable \
                         cores only as one bundle (about 230 MB), so the first stable install downloads \
                         it once; every install after that is taken from the saved copy."
                    } else {
                        "Installing the latest nightly builds — newer fixes, less tested. Each core is \
                         its own small download."
                    }
                }
            }

            if !*acknowledged.read() {
                div { class: "core-notice", role: "note",
                    h3 { "Before you add a core" }
                    p {
                        "StreamIt includes no emulator cores, games, BIOS or firmware. Cores are "
                        "downloaded from the libretro project when you ask for one; games are "
                        "never downloaded for you."
                    }
                    p {
                        "Use it with games you own and with homebrew. Downloading games you "
                        "do not own is copyright infringement in most countries, whether or "
                        "not you own the original hardware."
                    }
                    button {
                        class: "core-store-button primary",
                        r#type: "button",
                        onclick: {
                            let home = home.clone();
                            move |_| match acknowledge(&home) {
                                Ok(()) => {
                                    acknowledged.set(true);
                                    error.set(None);
                                }
                                Err(err) => error.set(Some(err)),
                            }
                        },
                        "I understand"
                    }
                }
            }

            if let Some(msg) = error.read().as_ref() {
                p { class: "error", role: "alert", "{msg}" }
            }

            if visible.is_empty() {
                p { class: "empty", "No cores match what you're looking for." }
            } else {
                div { class: "core-store-grid",
                    for core in visible.into_iter() {
                        {
                            let name = core.short_name;
                            let resolved = buildbot_core_on(name, chosen);
                            let big_download = resolved
                                .as_ref()
                                .is_some_and(|request| needs_bundle_download(&home, request));
                            let mut start = start_install.clone();
                            let open_settings = core.clone();
                            rsx! {
                                StoreCard {
                                    key: "{name}",
                                    core: core.clone(),
                                    installed: installed_names.contains(name),
                                    working: busy.read().as_deref() == Some(name),
                                    other_busy: busy.read().as_deref().is_some_and(|b| b != name),
                                    acknowledged: *acknowledged.read(),
                                    downloadable: resolved.is_some(),
                                    big_download,
                                    badge: channel_badge(name, chosen),
                                    bios: bios_map.as_ref().and_then(|m| m.get(name).copied()),
                                    on_install: move |_| start(name),
                                    on_settings: move |_| settings_for.set(Some(open_settings.clone())),
                                }
                            }
                        }
                    }
                }
            }

            if !other_installed.is_empty() {
                section { class: "core-store-other",
                    h3 { class: "core-store-other-title", "Also in your cores folder" }
                    ul { class: "core-list",
                        for file in other_installed.iter() {
                            li { key: "{file}", class: "core-list-item rom-mono", "{file}" }
                        }
                    }
                }
            }

            footer { class: "core-store-credits",
                p {
                    "Console artwork: the “systematic” icon set from libretro’s retroarch-assets \
                     (github.com/libretro/retroarch-assets), by the RetroArch assets contributors, \
                     used unmodified under CC BY 4.0 (creativecommons.org/licenses/by/4.0)."
                }
                p {
                    "Core names, descriptions, licences and BIOS lists: libretro-core-info \
                     (github.com/libretro/libretro-core-info), MIT. Cores are downloaded from the \
                     libretro buildbot and each remains under its own licence, shown on its card."
                }
            }
        }

        if let Some(core) = settings_for.read().clone() {
            CoreSettingsDialog {
                short_name: core.short_name.to_string(),
                systems: core.systems.clone(),
                on_close: move |_| {
                    settings_for.set(None);
                    // The user may have added BIOS files while it was open.
                    bios.restart();
                },
            }
        }
    }
}

/// One core's card.
#[component]
fn StoreCard(
    core: StoreCore,
    installed: bool,
    working: bool,
    other_busy: bool,
    acknowledged: bool,
    downloadable: bool,
    big_download: bool,
    badge: ChannelBadge,
    bios: Option<BiosSummary>,
    on_install: EventHandler<()>,
    on_settings: EventHandler<()>,
) -> Element {
    let info = core_info(core.short_name);
    let title = info.map(|i| i.core_name.clone()).unwrap_or_else(|| core.short_name.to_string());
    let consoles = core.systems.iter().map(systems::label).collect::<Vec<_>>().join(" · ");
    let art = core.systems.first().and_then(systems::console_art);
    let description = info.map(|i| i.description.clone()).unwrap_or_default();
    let authors = info.map(|i| i.authors.join(", ")).unwrap_or_default();
    let licence = info.map(|i| i.licenses.join(", ")).unwrap_or_default();
    let (bios_text, bios_warn) = match bios.as_ref() {
        Some(summary) => bios_line(summary),
        None => ("Checking BIOS…".to_string(), false),
    };

    let button = if installed {
        rsx! {
            button {
                class: "core-store-button primary",
                r#type: "button",
                onclick: move |_| on_settings.call(()),
                "Settings"
            }
        }
    } else if !downloadable {
        rsx! {
            button {
                class: "core-store-button",
                r#type: "button",
                disabled: true,
                title: "Not published for this platform — use Install from file.",
                "Not available"
            }
        }
    } else {
        let label = match (working, big_download) {
            (true, true) => "Downloading core bundle…",
            (true, false) => "Downloading…",
            (false, true) => "Install (230 MB bundle)",
            (false, false) => "Install",
        };
        rsx! {
            button {
                class: "core-store-button primary",
                r#type: "button",
                disabled: working || other_busy || !acknowledged,
                title: if !acknowledged { "Read the notice above first." } else { "" },
                onclick: move |_| on_install.call(()),
                "{label}"
            }
        }
    };

    rsx! {
        article { class: if installed { "core-card installed" } else { "core-card" },
            div { class: "core-card-art",
                if let Some(art) = art {
                    img { src: "{art}", alt: "{consoles}" }
                } else {
                    span { class: "core-card-art-fallback", "{consoles}" }
                }
                span { class: "core-badge {badge.kind}", title: "{badge.title}", "{badge.label}" }
                if installed {
                    span { class: "core-badge installed", "Installed" }
                }
            }
            div { class: "core-card-body",
                h3 { class: "core-card-title", "{title}" }
                p { class: "core-card-console", "{consoles}" }
                p { class: "core-card-desc", title: "{description}", "{description}" }
                dl { class: "core-card-facts",
                    if !authors.is_empty() {
                        div {
                            dt { "Authors" }
                            dd { "{authors}" }
                        }
                    }
                    if !licence.is_empty() {
                        div {
                            dt { "Licence" }
                            dd { "{licence}" }
                        }
                    }
                }
                p { class: if bios_warn { "core-card-bios warn" } else { "core-card-bios" }, "{bios_text}" }
            }
            div { class: "core-card-foot",
                if working {
                    div { class: "core-progress", role: "progressbar", "aria-label": "Downloading",
                        div { class: "core-progress-bar" }
                    }
                }
                {button}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every card is described from the bundled core info, so an offered
    /// core without info would be a card with no description or licence.
    #[test]
    fn every_offered_core_has_info_and_artwork() {
        let cores = offered_cores();
        assert!(!cores.is_empty());
        for core in &cores {
            assert!(core_info(core.short_name).is_some(), "{} has no core info", core.short_name);
            assert!(
                core.systems.first().and_then(systems::console_art).is_some(),
                "{} has no console artwork",
                core.short_name
            );
        }
    }

    /// One card per core, even when it plays several offered consoles.
    #[test]
    fn a_core_for_two_consoles_is_one_card() {
        let cores = offered_cores();
        let mgba: Vec<_> = cores.iter().filter(|c| c.short_name == "mgba").collect();
        assert_eq!(mgba.len(), 1);
        assert!(mgba[0].systems.contains(&RomSystem::GameBoy));
        assert!(mgba[0].systems.contains(&RomSystem::GameBoyAdvance));
        let mut names: Vec<_> = cores.iter().map(|c| c.short_name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), cores.len());
    }

    #[test]
    fn search_matches_names_consoles_and_authors() {
        let cores = offered_cores();
        let snes9x = cores.iter().find(|c| c.short_name == "snes9x").unwrap();
        let text = search_text(snes9x);
        assert!(text.contains("snes9x"));
        assert!(text.contains("snes"));
        assert!(text.contains("snes9x team"));
    }

    #[test]
    fn bios_lines_read_as_the_card_shows_them() {
        assert_eq!(bios_line(&BiosSummary::default()), ("No BIOS needed".to_string(), false));
        let some = BiosSummary {
            required_total: 1,
            required_ok: 0,
            optional_total: 3,
            optional_ok: 2,
            wrong_version: 0,
        };
        assert_eq!(bios_line(&some), ("BIOS: 2 of 4 found · 0 of 1 required".to_string(), true));
        let optional = BiosSummary { optional_total: 2, optional_ok: 2, ..Default::default() };
        assert_eq!(bios_line(&optional), ("BIOS: 2 of 2 found · all optional".to_string(), false));
    }

    #[test]
    fn badges_name_the_channel_and_archived_builds() {
        if streamit_emulation::BuildbotPlatform::current()
            != Some(streamit_emulation::BuildbotPlatform::WindowsX86_64)
        {
            return;
        }
        assert_eq!(channel_badge("snes9x", CoreChannel::Stable).kind, "stable");
        assert_eq!(channel_badge("snes9x", CoreChannel::Nightly).kind, "nightly");
        let duck = channel_badge("duckstation", CoreChannel::Nightly);
        assert_eq!(duck.kind, "archived");
        assert_eq!(duck.label, "Archived · RetroArch 1.10.1");
    }

    /// Renders one card, as the store would, to HTML.
    fn render_card(installed: bool, acknowledged: bool, downloadable: bool, working: bool) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct CardCase {
            installed: bool,
            acknowledged: bool,
            downloadable: bool,
            working: bool,
        }
        fn app(case: CardCase) -> Element {
            let core = offered_cores().into_iter().find(|c| c.short_name == "snes9x").unwrap();
            rsx! {
                StoreCard {
                    core,
                    installed: case.installed,
                    working: case.working,
                    other_busy: false,
                    acknowledged: case.acknowledged,
                    downloadable: case.downloadable,
                    big_download: false,
                    badge: ChannelBadge { label: "Stable".into(), kind: "stable", title: String::new() },
                    bios: Some(BiosSummary::default()),
                    on_install: |_| {},
                    on_settings: |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new_with_props(
            app,
            CardCase { installed, acknowledged, downloadable, working },
        );
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn a_card_shows_the_core_from_its_info_file() {
        let html = render_card(false, true, true, false);
        assert!(html.contains("Snes9x"), "{html}");
        assert!(html.contains("core-card-console\">SNES<"), "console label missing: {html}");
        assert!(html.contains("Licence"), "{html}");
        assert!(html.contains("No BIOS needed"), "{html}");
        assert!(html.contains("core-badge stable"), "{html}");
        assert!(html.contains("<img"), "console art missing: {html}");
    }

    #[test]
    fn install_becomes_settings_once_installed() {
        let not_installed = render_card(false, true, true, false);
        assert!(not_installed.contains(">Install<"), "{not_installed}");
        assert!(!not_installed.contains(">Settings<"));

        let installed = render_card(true, true, true, false);
        assert!(installed.contains(">Settings<"), "{installed}");
        assert!(!installed.contains(">Install<"));
        assert!(installed.contains("core-card installed"));
    }

    #[test]
    fn install_is_disabled_until_the_notice_is_accepted() {
        let html = render_card(false, false, true, false);
        assert!(html.contains("disabled"), "{html}");
        assert!(html.contains("Read the notice above first."), "{html}");
    }

    #[test]
    fn a_card_shows_download_progress_and_unavailable_cores() {
        let working = render_card(false, true, true, true);
        assert!(working.contains("Downloading…"), "{working}");
        assert!(working.contains("progressbar"), "{working}");

        let unavailable = render_card(false, true, false, false);
        assert!(unavailable.contains("Not available"), "{unavailable}");
    }

    #[test]
    fn installed_names_come_from_core_file_names_only() {
        let files = vec![
            format!("snes9x_libretro.{CORE_EXTENSION}"),
            format!("SDL2.{CORE_EXTENSION}"),
        ];
        let names = installed_short_names(&files);
        assert!(names.contains("snes9x"));
        assert_eq!(names.len(), 1);
    }
}
