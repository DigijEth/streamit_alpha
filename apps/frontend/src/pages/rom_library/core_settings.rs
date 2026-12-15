//! The per-core settings window the core store opens from an installed
//! core's **Settings** button.
//!
//! # Two kinds of setting, two files, one window
//!
//! * **The core's own options** — renderer, internal resolution, audio
//!   interpolation, speed hacks. Nobody can list these without asking the
//!   core, so the window does exactly that: `libretro_host::probe_core_options`
//!   loads the installed core, records what it declares, and unloads it. The
//!   values are kept in RetroArch's per-core `.opt` file
//!   (`config/<core>/<core>.opt`, see `streamit_emulation::core_options`), so
//!   a file tuned in RetroArch carries over and the reverse.
//! * **StreamIt's per-core settings** — aspect ratio, integer scaling, vsync,
//!   volume, audio latency, cheats, automatic per-game fixes. These are the
//!   frontend's side of running a core rather than anything the core knows
//!   about, so they live in a small JSON file beside the `.opt`
//!   ([`APP_SETTINGS_FILE`]).
//!
//! Both are written the moment a control changes. Neither changes a running
//! game: they are read when a game is launched with the core, and the window
//! says so rather than implying an effect it does not have.
//!
//! # Which option goes on which tab
//!
//! Cores using libretro's v2 options file each option under a category
//! (`video`, `audio`, `hacks`, `performance`, …). A category whose key or
//! title names exactly one of video, sound or hacks lands on that tab; one
//! that names none, or more than one ("Advanced Audio/Video Settings"), goes
//! to **Advanced**, as do options with no category at all — the honest place
//! for a setting the core did not classify. See [`tab_for_category`].
//!
//! # Probing is cached
//!
//! Loading a core runs its initialisation, which for the large cores
//! (Dolphin, PCSX2) is not instant, so results are cached per core file —
//! path, size and modification time — for the life of the process. A core
//! reinstalled on the other channel is a different file and is probed again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use api_types::RomSystem;
use dioxus::prelude::*;
use libretro_host::{
    probe_core_options, CoreOption, CoreOptions, OptionCategory, OptionsApi, ProbeDirs,
    ProbeReport,
};
use serde::{Deserialize, Serialize};
use streamit_emulation::{
    check_bios, core_config_dir, core_info, core_options_path, native_config_files, BiosReport,
    CoreDirs, FirmwareState, IniEntry, IniFile, NativeConfigFile, OptFile,
};

use super::core_install::CORE_EXTENSION;
use super::plugin_paths::EmulationHome;
use super::systems;

/// The client's own per-core settings file, inside the core's config folder.
pub(super) const APP_SETTINGS_FILE: &str = "streamit-core.json";

/// Shown when a core declared no options at all while being set up. Some
/// builds only declare them once a game is loaded (the RetroArch 1.22.2
/// stable FCEUmm does; its nightly declares them up front), so "this core
/// has no options" would be wrong.
pub(super) const NO_OPTIONS_BEFORE_GAME: &str =
    "This build of the core doesn't list its options until a game is running, so they can't \
     be shown here yet. The nightly build of some cores lists them without a game.";

/// The tabs of the settings window, in the order they are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SettingsTab {
    Video,
    Sound,
    Bios,
    Hacks,
    Cheats,
    /// The core's own config files (Dolphin's `Dolphin.ini`, `GFX.ini`). Only
    /// shown for cores that have them.
    ConfigFiles,
    Advanced,
}

impl SettingsTab {
    const ALL: [SettingsTab; 7] = [
        SettingsTab::Video,
        SettingsTab::Sound,
        SettingsTab::Bios,
        SettingsTab::Hacks,
        SettingsTab::Cheats,
        SettingsTab::ConfigFiles,
        SettingsTab::Advanced,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::Video => "Video",
            SettingsTab::Sound => "Sound",
            SettingsTab::Bios => "BIOS",
            SettingsTab::Hacks => "Hacks & fixes",
            SettingsTab::Cheats => "Cheats",
            SettingsTab::ConfigFiles => "Config files",
            SettingsTab::Advanced => "Advanced",
        }
    }
}

/// Which tab a v2 option category belongs on. See the module docs.
pub(super) fn tab_for_category(category: &OptionCategory) -> SettingsTab {
    const VIDEO: &[&str] = &[
        "video", "display", "graphic", "gpu", "render", "screen", "enhancement", "shader",
        "colour", "color", "palette", "resolution", "upscal", "texture",
    ];
    const SOUND: &[&str] = &["audio", "sound", "spu", "apu", "sfx", "music", "volume"];
    const HACKS: &[&str] = &[
        "hack", "fix", "perf", "speed", "overclock", "timing", "frameskip", "accuracy",
    ];
    let text = format!("{} {}", category.key, category.desc).to_lowercase();
    let names = |words: &[&str]| words.iter().any(|w| text.contains(w));
    let matched: Vec<SettingsTab> = [
        (SettingsTab::Video, names(VIDEO)),
        (SettingsTab::Sound, names(SOUND)),
        (SettingsTab::Hacks, names(HACKS)),
    ]
    .into_iter()
    .filter_map(|(tab, hit)| hit.then_some(tab))
    .collect();
    match matched.as_slice() {
        [only] => *only,
        _ => SettingsTab::Advanced,
    }
}

/// One heading's worth of options on a tab: the category (`None` for the
/// uncategorised ones) and its visible options, in the core's order.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct OptionGroup {
    pub category: Option<OptionCategory>,
    pub options: Vec<CoreOption>,
}

/// The option groups that belong on `tab`. Options the core asked to hide
/// (`SET_CORE_OPTIONS_DISPLAY`) and options with no values are left out.
pub(super) fn groups_for_tab(options: &CoreOptions, tab: SettingsTab) -> Vec<OptionGroup> {
    let shown = |o: &&CoreOption| o.visible && !o.values.is_empty();
    let mut groups = Vec::new();
    if tab == SettingsTab::Advanced {
        let loose: Vec<CoreOption> =
            options.options.iter().filter(shown).filter(|o| o.category.is_none()).cloned().collect();
        if !loose.is_empty() {
            groups.push(OptionGroup { category: None, options: loose });
        }
    }
    for category in &options.categories {
        if tab_for_category(category) != tab {
            continue;
        }
        let members: Vec<CoreOption> = options
            .options
            .iter()
            .filter(shown)
            .filter(|o| o.category.as_deref() == Some(category.key.as_str()))
            .cloned()
            .collect();
        if !members.is_empty() {
            groups.push(OptionGroup { category: Some(category.clone()), options: members });
        }
    }
    groups
}

// ---------------------------------------------------------------------------
// StreamIt's own per-core settings
// ---------------------------------------------------------------------------

/// How the picture is fitted to the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AspectChoice {
    /// Whatever the core reports — the right answer for almost every game.
    #[default]
    Core,
    FourThree,
    SixteenNine,
    /// Fill the window, distorting the picture.
    Stretch,
}

impl AspectChoice {
    const ALL: [AspectChoice; 4] =
        [AspectChoice::Core, AspectChoice::FourThree, AspectChoice::SixteenNine, AspectChoice::Stretch];

    fn token(self) -> &'static str {
        match self {
            AspectChoice::Core => "core",
            AspectChoice::FourThree => "4:3",
            AspectChoice::SixteenNine => "16:9",
            AspectChoice::Stretch => "stretch",
        }
    }

    fn label(self) -> &'static str {
        match self {
            AspectChoice::Core => "As the core reports it",
            AspectChoice::FourThree => "4:3",
            AspectChoice::SixteenNine => "16:9",
            AspectChoice::Stretch => "Stretch to fill",
        }
    }

    fn from_token(token: &str) -> AspectChoice {
        AspectChoice::ALL.into_iter().find(|a| a.token() == token).unwrap_or_default()
    }
}

/// The audio buffer sizes offered, in milliseconds. Lower is more responsive
/// and more likely to crackle on a busy machine.
const LATENCY_CHOICES_MS: [u16; 6] = [32, 48, 64, 96, 128, 192];

/// StreamIt's side of running one core. Unknown or missing fields take their
/// defaults, so an older file still loads after a field is added.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct CoreAppSettings {
    pub aspect_ratio: AspectChoice,
    pub integer_scaling: bool,
    pub vsync: bool,
    /// 0–100.
    pub volume_percent: u8,
    pub audio_latency_ms: u16,
    pub cheats_enabled: bool,
    /// `None` means the default, `<emulation home>/cheats/<core>`.
    pub cheat_folder: Option<String>,
    /// Apply the bundled per-game fixes (`emu-gamedb`) when a game launches.
    pub apply_game_fixes: bool,
}

impl Default for CoreAppSettings {
    fn default() -> Self {
        Self {
            aspect_ratio: AspectChoice::Core,
            integer_scaling: false,
            vsync: true,
            volume_percent: 100,
            audio_latency_ms: 64,
            cheats_enabled: false,
            cheat_folder: None,
            apply_game_fixes: true,
        }
    }
}

impl CoreAppSettings {
    /// Reads the file; a missing file is the defaults. A file that exists but
    /// does not parse also yields the defaults, with the reason, so the
    /// window can say why the values it shows are not the saved ones.
    pub(super) fn load(path: &Path) -> (CoreAppSettings, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(settings) => (settings, None),
                Err(err) => (
                    CoreAppSettings::default(),
                    Some(format!("{} could not be read ({err}); showing defaults.", path.display())),
                ),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                (CoreAppSettings::default(), None)
            }
            Err(err) => (
                CoreAppSettings::default(),
                Some(format!("{} could not be read ({err}); showing defaults.", path.display())),
            ),
        }
    }

    /// Writes the file, via a temporary file and a rename so a crash cannot
    /// leave half a file behind.
    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        let partial = path.with_extension("json.tmp");
        std::fs::write(&partial, text).map_err(|err| err.to_string())?;
        std::fs::rename(&partial, path).map_err(|err| err.to_string())
    }
}

// ---------------------------------------------------------------------------
// Probing, cached
// ---------------------------------------------------------------------------

/// A core file's identity for the cache: same path, size and modification
/// time means the same build.
type ProbeKey = (PathBuf, u64, Option<SystemTime>);

fn probe_cache() -> &'static Mutex<HashMap<ProbeKey, Result<ProbeReport, String>>> {
    static CACHE: OnceLock<Mutex<HashMap<ProbeKey, Result<ProbeReport, String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Probes a core's options, or returns the cached result for this exact
/// file. Failures are cached too: a core that cannot be loaded will not load
/// on the next attempt either, and loading it again is not free. Blocking.
pub(super) fn probe_cached(core: &Path, dirs: &ProbeDirs) -> Result<ProbeReport, String> {
    let meta = std::fs::metadata(core)
        .map_err(|err| format!("{} is not readable: {err}", core.display()))?;
    let key: ProbeKey = (core.to_path_buf(), meta.len(), meta.modified().ok());
    if let Some(hit) = probe_cache().lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
        return hit.clone();
    }
    // Directories the core may write into during init must exist.
    let _ = std::fs::create_dir_all(&dirs.system);
    let _ = std::fs::create_dir_all(&dirs.save);
    let result = probe_core_options(core, dirs).map_err(|err| err.to_string());
    probe_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, result.clone());
    result
}

/// The file a core is installed under: `<name>_libretro.<ext>`, the same on
/// every channel (see `streamit_emulation::BuildbotCore::archive_member`).
pub(super) fn core_file_name(short_name: &str) -> String {
    format!("{short_name}_libretro.{CORE_EXTENSION}")
}

/// Where the core's save files go: `<emulation home>/saves`.
fn save_dir(home: &EmulationHome) -> PathBuf {
    home.root().join("saves")
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

/// The settings window for one installed core.
#[component]
pub(super) fn CoreSettingsDialog(
    short_name: String,
    systems: Vec<RomSystem>,
    on_close: EventHandler<()>,
) -> Element {
    let home = use_hook(EmulationHome::locate);
    let mut tab = use_signal(|| SettingsTab::Video);

    let probe = use_resource({
        let home = home.clone();
        let short_name = short_name.clone();
        move || {
            let core = home.cores().join(core_file_name(&short_name));
            let dirs = ProbeDirs { system: home.system(), save: save_dir(&home) };
            async move {
                tokio::task::spawn_blocking(move || probe_cached(&core, &dirs))
                    .await
                    .unwrap_or_else(|err| Err(format!("the options probe stopped unexpectedly: {err}")))
            }
        }
    });

    let info = core_info(&short_name);
    let title = info.map(|i| i.core_name.clone()).unwrap_or_else(|| short_name.clone());
    let consoles = systems.iter().map(systems::label).collect::<Vec<_>>().join(" · ");
    let active = *tab.read();
    let has_config_files = !native_config_files(&short_name).is_empty();

    rsx! {
        div {
            class: "modal-overlay core-settings-overlay",
            onclick: move |_| on_close.call(()),
            onkeydown: move |evt: KeyboardEvent| {
                if evt.key() == Key::Escape {
                    on_close.call(());
                }
            },
            div {
                class: "modal core-settings",
                role: "dialog",
                "aria-modal": "true",
                "aria-label": "{title} settings",
                tabindex: "-1",
                onmounted: move |evt| async move {
                    let _ = evt.set_focus(true).await;
                },
                onclick: move |evt| evt.stop_propagation(),

                header { class: "core-settings-head",
                    div {
                        h2 { class: "core-settings-title", "{title}" }
                        p { class: "core-settings-sub", "{consoles}" }
                    }
                    button {
                        class: "core-settings-close",
                        r#type: "button",
                        "aria-label": "Close",
                        onclick: move |_| on_close.call(()),
                        "✕"
                    }
                }

                p { class: "core-settings-note", role: "note",
                    "Changes are saved as you make them and are applied when a game is launched \
                     with this core. This build cannot start games yet, so nothing here affects a \
                     game until it can."
                }

                nav { class: "core-settings-tabs", role: "tablist",
                    for t in SettingsTab::ALL.into_iter().filter(|t| *t != SettingsTab::ConfigFiles || has_config_files) {
                        button {
                            key: "{t.label()}",
                            r#type: "button",
                            role: "tab",
                            class: if t == active { "core-settings-tab active" } else { "core-settings-tab" },
                            "aria-selected": if t == active { "true" } else { "false" },
                            onclick: move |_| tab.set(t),
                            "{t.label()}"
                        }
                    }
                }

                div { class: "core-settings-body", role: "tabpanel",
                    {match &*probe.read() {
                        None => rsx! {
                            p { class: "loading", "Reading this core's options…" }
                        },
                        Some(result) => {
                            let (library_name, options, probe_error) = match result {
                                Ok(report) => (
                                    report.system_info.library_name.clone(),
                                    Some(report.options.clone()),
                                    None,
                                ),
                                Err(err) => (title.clone(), None, Some(err.clone())),
                            };
                            // The core's reported name decides the config
                            // folder; if it could not be loaded, the name
                            // from its info file is the best stand-in.
                            let library_name = if library_name.trim().is_empty() {
                                title.clone()
                            } else {
                                library_name
                            };
                            rsx! {
                                SettingsPanels {
                                    key: "{library_name}",
                                    short_name: short_name.clone(),
                                    library_name,
                                    systems: systems.clone(),
                                    options,
                                    probe_error,
                                    tab: active,
                                }
                            }
                        }
                    }}
                }
            }
        }
    }
}

/// The tab contents, once the probe has answered. A separate component so
/// its state (the loaded files) is created only once the config folder name
/// is known.
#[component]
fn SettingsPanels(
    short_name: String,
    library_name: String,
    systems: Vec<RomSystem>,
    options: Option<CoreOptions>,
    probe_error: Option<String>,
    tab: SettingsTab,
) -> Element {
    let home = use_hook(EmulationHome::locate);
    let config_root = home.config();
    let opt_path = core_options_path(&config_root, &library_name);
    let app_path = core_config_dir(&config_root, &library_name).join(APP_SETTINGS_FILE);

    // Both files are read once, together, and any problem reading them is
    // collected here rather than written into a signal while rendering.
    let (initial_opt, initial_app, initial_problems) = use_hook({
        let opt_path = opt_path.clone();
        let app_path = app_path.clone();
        move || load_settings_files(&opt_path, &app_path)
    });
    let load_problems = use_signal(move || initial_problems);
    let mut opt = use_signal(move || initial_opt);
    let mut app = use_signal(move || initial_app);
    let mut save_status = use_signal(|| None::<Result<String, String>>);
    // Declared here, not in the Cheats arm below: hooks must run on every
    // render in the same order, whichever tab is showing.
    let mut folder_error = use_signal(|| None::<String>);

    let set_option = {
        let opt_path = opt_path.clone();
        move |key: String, value: String| {
            opt.write().set(&key, &value);
            let result = opt.read().save(&opt_path);
            save_status.set(Some(match result {
                Ok(()) => Ok(format!("Saved to {}", opt_path.display())),
                Err(err) => Err(format!("Could not save {}: {err}", opt_path.display())),
            }));
        }
    };
    let update_app = {
        let app_path = app_path.clone();
        move |change: Box<dyn FnOnce(&mut CoreAppSettings)>| {
            change(&mut app.write());
            let result = app.read().save(&app_path);
            save_status.set(Some(match result {
                Ok(()) => Ok(format!("Saved to {}", app_path.display())),
                Err(err) => Err(format!("Could not save {}: {err}", app_path.display())),
            }));
        }
    };

    let core_section = |tab: SettingsTab, empty: &'static str| -> Element {
        match (&options, &probe_error) {
            (Some(options), _) if options.api == OptionsApi::None => rsx! {
                p { class: "core-settings-empty", "{NO_OPTIONS_BEFORE_GAME}" }
            },
            (Some(options), _) => {
                let groups = groups_for_tab(options, tab);
                if groups.is_empty() {
                    rsx! { p { class: "core-settings-empty", "{empty}" } }
                } else {
                    let set_option = set_option.clone();
                    rsx! {
                        OptionGroups {
                            groups,
                            values: opt.read().clone(),
                            on_change: move |(key, value): (String, String)| set_option.clone()(key, value),
                        }
                    }
                }
            }
            (None, Some(err)) => rsx! {
                p { class: "error core-settings-empty",
                    "Couldn't read this core's options: {err}"
                }
            },
            (None, None) => rsx! {},
        }
    };

    let settings = app.read().clone();

    let body = match tab {
        SettingsTab::Video => {
            let update = update_app.clone();
            let update2 = update_app.clone();
            let update3 = update_app.clone();
            rsx! {
                section { class: "core-settings-group",
                    h3 { class: "core-settings-group-title", "Picture" }
                    div { class: "core-option",
                        div { class: "core-option-text",
                            span { class: "core-option-label", "Aspect ratio" }
                            span { class: "core-option-info",
                                "How the picture is fitted to the window. The core's own ratio is \
                                 right for almost every game."
                            }
                        }
                        select {
                            class: "core-option-select",
                            onchange: move |evt| {
                                let choice = AspectChoice::from_token(&evt.value());
                                update.clone()(Box::new(move |s| s.aspect_ratio = choice));
                            },
                            for choice in AspectChoice::ALL {
                                option {
                                    key: "{choice.token()}",
                                    value: "{choice.token()}",
                                    selected: choice == settings.aspect_ratio,
                                    "{choice.label()}"
                                }
                            }
                        }
                    }
                    ToggleRow {
                        label: "Integer scaling",
                        info: "Scale only by whole multiples, so every source pixel is the same size. \
                               Leaves a border when the window is not an exact multiple.",
                        checked: settings.integer_scaling,
                        on_change: move |on: bool| update2.clone()(Box::new(move |s| s.integer_scaling = on)),
                    }
                    ToggleRow {
                        label: "Vertical sync",
                        info: "Wait for the display before showing each frame. Prevents tearing; \
                               turning it off can lower input latency on some displays.",
                        checked: settings.vsync,
                        on_change: move |on: bool| update3.clone()(Box::new(move |s| s.vsync = on)),
                    }
                }
                {core_section(SettingsTab::Video, "This core declares no video options of its own.")}
            }
        }
        SettingsTab::Sound => {
            let update = update_app.clone();
            let update2 = update_app.clone();
            rsx! {
                section { class: "core-settings-group",
                    h3 { class: "core-settings-group-title", "Output" }
                    div { class: "core-option",
                        div { class: "core-option-text",
                            span { class: "core-option-label", "Volume" }
                            span { class: "core-option-info", "This core's games, relative to the system volume." }
                        }
                        div { class: "core-option-range",
                            input {
                                r#type: "range",
                                min: "0",
                                max: "100",
                                step: "5",
                                value: "{settings.volume_percent}",
                                "aria-label": "Volume",
                                onchange: move |evt| {
                                    if let Ok(v) = evt.value().parse::<u8>() {
                                        update.clone()(Box::new(move |s| s.volume_percent = v.min(100)));
                                    }
                                },
                            }
                            span { class: "core-option-range-value", "{settings.volume_percent}%" }
                        }
                    }
                    div { class: "core-option",
                        div { class: "core-option-text",
                            span { class: "core-option-label", "Audio latency" }
                            span { class: "core-option-info",
                                "Size of the audio buffer. Lower responds faster; raise it if sound crackles."
                            }
                        }
                        select {
                            class: "core-option-select",
                            onchange: move |evt| {
                                if let Ok(ms) = evt.value().parse::<u16>() {
                                    update2.clone()(Box::new(move |s| s.audio_latency_ms = ms));
                                }
                            },
                            for ms in LATENCY_CHOICES_MS {
                                option {
                                    key: "{ms}",
                                    value: "{ms}",
                                    selected: ms == settings.audio_latency_ms,
                                    "{ms} ms"
                                }
                            }
                        }
                    }
                }
                {core_section(SettingsTab::Sound, "This core declares no sound options of its own.")}
            }
        }
        SettingsTab::Bios => rsx! {
            BiosPanel { short_name: short_name.clone() }
        },
        SettingsTab::ConfigFiles => rsx! {
            ConfigFilesPanel { short_name: short_name.clone() }
        },
        SettingsTab::Hacks => {
            let update = update_app.clone();
            let fixes = fixes_coverage(&systems);
            rsx! {
                section { class: "core-settings-group",
                    h3 { class: "core-settings-group-title", "Per-game fixes" }
                    ToggleRow {
                        label: "Apply per-game fixes automatically",
                        info: "Some games only run correctly with settings an emulator would never pick \
                               by default. StreamIt carries the fixes the emulator projects themselves \
                               recorded, and applies the ones for a game when it launches.",
                        checked: settings.apply_game_fixes,
                        on_change: move |on: bool| update.clone()(Box::new(move |s| s.apply_game_fixes = on)),
                    }
                    ul { class: "core-fixes-coverage",
                        for (console, count) in fixes.iter() {
                            li { key: "{console}",
                                if *count > 0 {
                                    "{console}: fixes for {count} games in the bundled database."
                                } else {
                                    "{console}: no fixes database covers this console, so its games run \
                                     on the core's own settings — which is what they need."
                                }
                            }
                        }
                    }
                }
                {core_section(SettingsTab::Hacks, "This core declares no hack or speed options.")}
            }
        }
        SettingsTab::Cheats => {
            let update = update_app.clone();
            let update2 = update_app.clone();
            let default_folder = home.cheats().join(&library_name);
            let folder = settings
                .cheat_folder
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(|| default_folder.clone());
            let supports = core_info(&short_name).is_some_and(|i| i.supports_cheats);
            let placeholder = default_folder.display().to_string();
            rsx! {
                section { class: "core-settings-group",
                    h3 { class: "core-settings-group-title", "Cheats" }
                    p { class: "core-option-info",
                        if supports {
                            "libretro lists this core as supporting cheat codes."
                        } else {
                            "libretro's information for this core does not list cheat support, so cheat \
                             files may have no effect with it."
                        }
                    }
                    ToggleRow {
                        label: "Enable cheats",
                        info: "Apply the cheat file for a game, if there is one, when it launches.",
                        checked: settings.cheats_enabled,
                        on_change: move |on: bool| update.clone()(Box::new(move |s| s.cheats_enabled = on)),
                    }
                    div { class: "core-option core-option-stacked",
                        div { class: "core-option-text",
                            span { class: "core-option-label", "Cheat folder" }
                            span { class: "core-option-info",
                                "Where this core's cheat files (.cht) are kept. Leave empty for the default."
                            }
                        }
                        div { class: "core-folder-row",
                            input {
                                r#type: "text",
                                class: "core-folder-input",
                                placeholder: "{placeholder}",
                                value: "{settings.cheat_folder.clone().unwrap_or_default()}",
                                onchange: move |evt| {
                                    let text = evt.value().trim().to_string();
                                    update2.clone()(Box::new(move |s| {
                                        s.cheat_folder = (!text.is_empty()).then_some(text);
                                    }));
                                },
                            }
                            button {
                                r#type: "button",
                                class: "core-store-button",
                                onclick: move |_| folder_error.set(open_folder(&folder).err()),
                                "Open folder"
                            }
                        }
                        if let Some(err) = folder_error.read().as_ref() {
                            p { class: "error", "{err}" }
                        }
                    }
                }
            }
        }
        SettingsTab::Advanced => {
            let api = options.as_ref().map(|o| (o.api, o.options.len()));
            let opt_path_text = opt_path.display().to_string();
            let reset_keys: Vec<String> = options
                .as_ref()
                .map(|o| o.options.iter().map(|opt| opt.key.clone()).collect())
                .unwrap_or_default();
            let reset_path = opt_path.clone();
            rsx! {
                {core_section(SettingsTab::Advanced, "Every option this core declares is on the other tabs.")}
                section { class: "core-settings-group core-settings-meta",
                    if let Some((api, count)) = api {
                        p { class: "core-option-info",
                            {format!("This core declares {count} options ({}).", api_label(api))}
                        }
                    }
                    p { class: "core-option-info",
                        "Stored in RetroArch's format at "
                        code { "{opt_path_text}" }
                    }
                    if !reset_keys.is_empty() {
                        button {
                            r#type: "button",
                            class: "core-store-button",
                            onclick: move |_| {
                                for key in &reset_keys {
                                    opt.write().remove(key);
                                }
                                let result = opt.read().save(&reset_path);
                                save_status.set(Some(match result {
                                    Ok(()) => Ok("Every option is back to the core's default.".to_string()),
                                    Err(err) => Err(format!("Could not save {}: {err}", reset_path.display())),
                                }));
                            },
                            "Reset core options to defaults"
                        }
                    }
                }
            }
        }
    };

    rsx! {
        for problem in load_problems.read().iter() {
            p { key: "{problem}", class: "error", "{problem}" }
        }
        {body}
        if let Some(status) = save_status.read().as_ref() {
            match status {
                Ok(msg) => rsx! { p { class: "core-settings-saved", role: "status", "{msg}" } },
                Err(msg) => rsx! { p { class: "error", role: "alert", "{msg}" } },
            }
        }
    }
}

/// Reads a core's `.opt` file and StreamIt's settings file. A file that
/// can't be read falls back to defaults, and the reason is returned so the
/// window can say why the values shown are not the saved ones.
pub(super) fn load_settings_files(
    opt_path: &Path,
    app_path: &Path,
) -> (OptFile, CoreAppSettings, Vec<String>) {
    let mut problems = Vec::new();
    let opt = match OptFile::load(opt_path) {
        Ok(file) => file,
        Err(err) => {
            problems.push(format!(
                "{} could not be read ({err}); the core's defaults are shown.",
                opt_path.display()
            ));
            OptFile::new()
        }
    };
    let (app, problem) = CoreAppSettings::load(app_path);
    problems.extend(problem);
    (opt, app, problems)
}

fn api_label(api: OptionsApi) -> &'static str {
    match api {
        OptionsApi::None => "none",
        OptionsApi::Variables => "libretro options v0",
        OptionsApi::V1 => "libretro options v1",
        OptionsApi::V2 => "libretro options v2, with categories",
    }
}

/// For each console a core plays, how many games the bundled fixes database
/// covers. Consoles mapping to no fixes source report zero.
pub(super) fn fixes_coverage(systems: &[RomSystem]) -> Vec<(String, usize)> {
    let db = emu_gamedb::FixesDatabase::bundled();
    systems
        .iter()
        .map(|system| (systems::label(system), db.game_count(&systems::fixes_system(system))))
        .collect()
}

/// Creates a folder if needed and opens it in the platform's file manager.
pub(super) fn open_folder(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|err| format!("Could not create {}: {err}", path.display()))?;
    open::that(path).map_err(|err| format!("Could not open {}: {err}", path.display()))
}

/// A labelled on/off switch.
#[component]
fn ToggleRow(label: String, info: String, checked: bool, on_change: EventHandler<bool>) -> Element {
    rsx! {
        label { class: "core-option core-option-toggle",
            div { class: "core-option-text",
                span { class: "core-option-label", "{label}" }
                if !info.is_empty() {
                    span { class: "core-option-info", "{info}" }
                }
            }
            input {
                r#type: "checkbox",
                class: "core-switch",
                role: "switch",
                checked,
                onchange: move |evt: FormEvent| on_change.call(evt.checked()),
            }
        }
    }
}

/// The core's own options for one tab, under their category headings.
#[component]
fn OptionGroups(groups: Vec<OptionGroup>, values: OptFile, on_change: EventHandler<(String, String)>) -> Element {
    rsx! {
        for group in groups.into_iter() {
            {
                let heading = group
                    .category
                    .as_ref()
                    .map(|c| c.desc.clone())
                    .unwrap_or_else(|| "General".to_string());
                let blurb = group.category.as_ref().map(|c| c.info.clone()).unwrap_or_default();
                let categorised = group.category.is_some();
                let key = group.category.as_ref().map(|c| c.key.clone()).unwrap_or_default();
                rsx! {
                    section { key: "{key}", class: "core-settings-group",
                        h3 { class: "core-settings-group-title", "{heading}" }
                        if !blurb.is_empty() {
                            p { class: "core-settings-group-blurb", "{blurb}" }
                        }
                        for option in group.options.into_iter() {
                            {
                                let current = values.get(&option.key).unwrap_or(&option.default).to_string();
                                rsx! {
                                    OptionRow {
                                        key: "{option.key}",
                                        option,
                                        current,
                                        categorised,
                                        on_change: move |pair| on_change.call(pair),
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

/// One core option: a switch when it is an on/off pair, a dropdown
/// otherwise, with the core's own description and default beside it.
#[component]
fn OptionRow(
    option: CoreOption,
    current: String,
    categorised: bool,
    on_change: EventHandler<(String, String)>,
) -> Element {
    let label = if categorised { option.short_label().to_string() } else { option.desc.clone() };
    let info = if categorised { option.short_info().to_string() } else { option.info.clone() };
    let default_label = option.label_of(&option.default).to_string();
    let changed = current != option.default;
    let key = option.key.clone();

    let control = match option.toggle_on_value() {
        Some(on_value) => {
            let on_value = on_value.to_string();
            let off_value = option
                .values
                .iter()
                .find(|v| v.value != on_value)
                .map(|v| v.value.clone())
                .unwrap_or_default();
            let checked = current == on_value;
            rsx! {
                input {
                    r#type: "checkbox",
                    class: "core-switch",
                    role: "switch",
                    "aria-label": "{label}",
                    checked,
                    onchange: move |evt: FormEvent| {
                        let value = if evt.checked() { on_value.clone() } else { off_value.clone() };
                        on_change.call((key.clone(), value));
                    },
                }
            }
        }
        None => rsx! {
            select {
                class: "core-option-select",
                "aria-label": "{label}",
                onchange: move |evt| on_change.call((key.clone(), evt.value())),
                for value in option.values.iter() {
                    option {
                        key: "{value.value}",
                        value: "{value.value}",
                        selected: value.value == current,
                        "{value.label}"
                    }
                }
            }
        },
    };

    rsx! {
        div { class: if changed { "core-option changed" } else { "core-option" },
            div { class: "core-option-text",
                span { class: "core-option-label", "{label}" }
                if !info.is_empty() {
                    span { class: "core-option-info", "{info}" }
                }
                span { class: "core-option-default", "Default: {default_label}" }
            }
            {control}
        }
    }
}

/// The BIOS tab: every firmware file the core looks for, checked against the
/// system folder, with a way to open that folder.
#[component]
fn BiosPanel(short_name: String) -> Element {
    let home = use_hook(EmulationHome::locate);
    let system_dir = home.system();
    let mut open_error = use_signal(|| None::<String>);

    let mut report = use_resource({
        let short_name = short_name.clone();
        let system_dir = system_dir.clone();
        move || {
            let short_name = short_name.clone();
            let system_dir = system_dir.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    core_info(&short_name).map(|info| check_bios(&system_dir, info))
                })
                .await
                .ok()
                .flatten()
            }
        }
    });

    let folder_text = system_dir.display().to_string();
    let open_dir = system_dir.clone();

    let table = match &*report.read() {
        None => rsx! { p { class: "loading", "Checking the BIOS folder…" } },
        Some(None) => rsx! { p { class: "core-settings-empty", "No BIOS information is known for this core." } },
        Some(Some(report)) if report.checks.is_empty() => rsx! {
            p { class: "core-settings-empty", "This core needs no BIOS or firmware files." }
        },
        Some(Some(report)) => bios_table(report),
    };

    rsx! {
        section { class: "core-settings-group",
            h3 { class: "core-settings-group-title", "BIOS and firmware" }
            p { class: "core-option-info",
                "StreamIt never downloads BIOS files. Copy dumps from hardware you own into the \
                 folder below, using exactly the file names listed; each file is checked against \
                 the known-good dump."
            }
            div { class: "core-folder-row",
                code { class: "core-folder-path", "{folder_text}" }
                button {
                    r#type: "button",
                    class: "core-store-button",
                    onclick: move |_| open_error.set(open_folder(&open_dir).err()),
                    "Open folder"
                }
                button {
                    r#type: "button",
                    class: "core-store-button",
                    onclick: move |_| report.restart(),
                    "Check again"
                }
            }
            if let Some(err) = open_error.read().as_ref() {
                p { class: "error", "{err}" }
            }
            {table}
        }
    }
}

/// The directories a core is run with: the BIOS folder and the save folder.
/// The probe and, later, the game runner use the same pair, so a core's own
/// config files are found where it actually writes them.
fn core_dirs(home: &EmulationHome) -> CoreDirs {
    CoreDirs { system: home.system(), save: save_dir(home) }
}

/// Whether an ini value is a Dolphin-style boolean.
fn ini_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The Config files tab: each of the core's own config files, every key in
/// it editable, and the keys the core overwrites at launch marked and locked.
#[component]
fn ConfigFilesPanel(short_name: String) -> Element {
    let home = use_hook(EmulationHome::locate);
    let dirs = core_dirs(&home);
    rsx! {
        p { class: "core-option-info",
            "These are the core's own settings files, edited in place. Keys marked \"Set by the \
             core's options\" are overwritten from the other tabs every time a game starts, so \
             change them there."
        }
        for file in native_config_files(&short_name).iter() {
            ConfigFileSection { key: "{file.file_name}", file: *file, dirs: dirs.clone() }
        }
    }
}

#[component]
fn ConfigFileSection(file: NativeConfigFile, dirs: CoreDirs) -> Element {
    let (path, exists) = file.resolve(&dirs);
    let mut ini = use_signal({
        let path = path.clone();
        move || IniFile::load(&path).map_err(|err| err.to_string())
    });
    let mut status = use_signal(|| None::<Result<String, String>>);
    let path_text = path.display().to_string();

    let content = match &*ini.read() {
        Err(err) => rsx! { p { class: "error", "{path_text} could not be read: {err}" } },
        Ok(_) if !exists => rsx! {
            p { class: "core-settings-empty",
                "This file doesn't exist yet. The core creates it the first time a game runs, \
                 and its settings appear here after that."
            }
        },
        Ok(loaded) => {
            let mut by_section: Vec<(String, Vec<IniEntry>)> = Vec::new();
            for entry in loaded.entries() {
                match by_section.iter_mut().find(|(name, _)| *name == entry.section) {
                    Some((_, entries)) => entries.push(entry),
                    None => by_section.push((entry.section.clone(), vec![entry])),
                }
            }
            if by_section.is_empty() {
                rsx! { p { class: "core-settings-empty", "This file has no settings in it." } }
            } else {
                rsx! {
                    for (section, entries) in by_section.into_iter() {
                        section { key: "{section}", class: "core-settings-group",
                            h4 { class: "core-settings-group-title", "[{section}]" }
                            for entry in entries.into_iter() {
                                {
                                    let forced = file.is_forced(&entry.section, &entry.key);
                                    let save_path = path.clone();
                                    let (section_name, key_name) = (entry.section.clone(), entry.key.clone());
                                    let mut write = move |value: String| {
                                        let result = match ini.write().as_mut() {
                                            Ok(file) => {
                                                file.set(&section_name, &key_name, &value);
                                                file.save(&save_path).map_err(|err| err.to_string())
                                            }
                                            Err(err) => Err(err.clone()),
                                        };
                                        status.set(Some(match result {
                                            Ok(()) => Ok(format!("Saved to {}", save_path.display())),
                                            Err(err) => Err(format!("Could not save {}: {err}", save_path.display())),
                                        }));
                                    };
                                    let control = match ini_bool(&entry.value) {
                                        Some(on) => rsx! {
                                            input {
                                                r#type: "checkbox",
                                                class: "core-switch",
                                                role: "switch",
                                                "aria-label": "{entry.key}",
                                                checked: on,
                                                disabled: forced,
                                                onchange: move |evt: FormEvent| {
                                                    write(if evt.checked() { "True".into() } else { "False".into() })
                                                },
                                            }
                                        },
                                        None => rsx! {
                                            input {
                                                r#type: "text",
                                                class: "core-folder-input",
                                                "aria-label": "{entry.key}",
                                                value: "{entry.value}",
                                                disabled: forced,
                                                onchange: move |evt| write(evt.value().trim().to_string()),
                                            }
                                        },
                                    };
                                    rsx! {
                                        div { key: "{entry.key}", class: if forced { "core-option forced" } else { "core-option" },
                                            div { class: "core-option-text",
                                                span { class: "core-option-label rom-mono", "{entry.key}" }
                                                if forced {
                                                    span { class: "core-option-info", "Set by the core's options at every launch." }
                                                }
                                            }
                                            {control}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        section { class: "core-settings-group",
            h3 { class: "core-settings-group-title", "{file.label}" }
            div { class: "core-folder-row",
                code { class: "core-folder-path", "{path_text}" }
            }
            {content}
            if let Some(result) = status.read().as_ref() {
                match result {
                    Ok(msg) => rsx! { p { class: "core-settings-saved", role: "status", "{msg}" } },
                    Err(msg) => rsx! { p { class: "error", role: "alert", "{msg}" } },
                }
            }
        }
    }
}

fn bios_table(report: &BiosReport) -> Element {
    rsx! {
        div { class: "core-bios-scroll",
            table { class: "core-bios-table",
                thead {
                    tr {
                        th { "File" }
                        th { "What it is" }
                        th { "Needed" }
                        th { "Status" }
                    }
                }
                tbody {
                    for check in report.checks.iter() {
                        {
                            let (class, status) = match &check.state {
                                FirmwareState::Present => ("ok", "Found".to_string()),
                                FirmwareState::Missing => ("missing", "Missing".to_string()),
                                FirmwareState::WrongVersion { found_md5 } => (
                                    "wrong",
                                    format!("Not the expected dump (MD5 {found_md5})"),
                                ),
                                FirmwareState::Unreadable { reason } => ("wrong", format!("Unreadable: {reason}")),
                            };
                            rsx! {
                                tr { key: "{check.firmware.path}",
                                    td { code { "{check.firmware.path}" } }
                                    td { "{check.firmware.label()}" }
                                    td { if check.firmware.optional { "Optional" } else { "Required" } }
                                    td { span { class: "core-bios-state {class}", "{status}" } }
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
    use libretro_host::OptionValue;

    fn cat(key: &str, desc: &str) -> OptionCategory {
        OptionCategory { key: key.into(), desc: desc.into(), info: String::new() }
    }

    /// The categories real cores declare (mGBA, SwanStation, Snes9x) must
    /// land where a person would look for them.
    #[test]
    fn real_categories_map_to_the_expected_tabs() {
        assert_eq!(tab_for_category(&cat("video", "Video")), SettingsTab::Video);
        assert_eq!(tab_for_category(&cat("display", "Display Settings")), SettingsTab::Video);
        assert_eq!(tab_for_category(&cat("enhancement", "Enhancement Settings")), SettingsTab::Video);
        assert_eq!(tab_for_category(&cat("audio", "Audio")), SettingsTab::Sound);
        assert_eq!(tab_for_category(&cat("hacks", "Emulation Hacks")), SettingsTab::Hacks);
        assert_eq!(tab_for_category(&cat("performance", "Performance")), SettingsTab::Hacks);
        assert_eq!(tab_for_category(&cat("system", "System")), SettingsTab::Advanced);
        assert_eq!(tab_for_category(&cat("console", "Console Settings")), SettingsTab::Advanced);
        // Names two tabs at once, so neither is the right home for it.
        assert_eq!(
            tab_for_category(&cat("advanced_av", "Advanced Audio/Video Settings")),
            SettingsTab::Advanced
        );
    }

    fn option(key: &str, category: Option<&str>, visible: bool) -> CoreOption {
        CoreOption {
            key: key.into(),
            desc: key.into(),
            desc_categorized: None,
            info: String::new(),
            info_categorized: None,
            category: category.map(str::to_string),
            values: vec![
                OptionValue { value: "disabled".into(), label: "disabled".into() },
                OptionValue { value: "enabled".into(), label: "enabled".into() },
            ],
            default: "disabled".into(),
            visible,
        }
    }

    #[test]
    fn uncategorised_and_unmatched_options_go_to_advanced_and_hidden_ones_nowhere() {
        let options = CoreOptions {
            api: OptionsApi::V2,
            categories: vec![cat("video", "Video"), cat("system", "System")],
            options: vec![
                option("loose", None, true),
                option("scale", Some("video"), true),
                option("model", Some("system"), true),
                option("hidden", Some("video"), false),
            ],
        };
        let video = groups_for_tab(&options, SettingsTab::Video);
        assert_eq!(video.len(), 1);
        assert_eq!(video[0].options.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(), ["scale"]);

        let advanced = groups_for_tab(&options, SettingsTab::Advanced);
        assert_eq!(advanced.len(), 2);
        assert!(advanced[0].category.is_none(), "uncategorised come first");
        assert_eq!(advanced[0].options[0].key, "loose");
        assert_eq!(advanced[1].category.as_ref().unwrap().key, "system");

        assert!(groups_for_tab(&options, SettingsTab::Sound).is_empty());
        assert!(groups_for_tab(&options, SettingsTab::Bios).is_empty());
    }

    #[test]
    fn app_settings_round_trip_and_fall_back_to_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("Snes9x").join(APP_SETTINGS_FILE);

        let (missing, problem) = CoreAppSettings::load(&path);
        assert_eq!(missing, CoreAppSettings::default());
        assert!(problem.is_none(), "a missing file is not a problem");

        let settings = CoreAppSettings {
            aspect_ratio: AspectChoice::SixteenNine,
            integer_scaling: true,
            vsync: false,
            volume_percent: 70,
            audio_latency_ms: 96,
            cheats_enabled: true,
            cheat_folder: Some("D:/cheats".into()),
            apply_game_fixes: false,
        };
        settings.save(&path).expect("save");
        assert_eq!(CoreAppSettings::load(&path).0, settings);

        // An older file without newer fields still loads.
        std::fs::write(&path, r#"{"vsync": false}"#).unwrap();
        let (partial, problem) = CoreAppSettings::load(&path);
        assert!(problem.is_none());
        assert!(!partial.vsync);
        assert_eq!(partial.volume_percent, 100);

        std::fs::write(&path, "not json").unwrap();
        let (garbled, problem) = CoreAppSettings::load(&path);
        assert_eq!(garbled, CoreAppSettings::default());
        assert!(problem.is_some());
    }

    #[test]
    fn aspect_tokens_round_trip() {
        for choice in AspectChoice::ALL {
            assert_eq!(AspectChoice::from_token(choice.token()), choice);
        }
        assert_eq!(AspectChoice::from_token("nonsense"), AspectChoice::Core);
    }

    /// The console mapping is what decides whether the Hacks tab reports
    /// PlayStation's thousands of fixes or none.
    #[test]
    fn fixes_coverage_counts_only_systems_with_a_database() {
        let coverage = fixes_coverage(&[RomSystem::Ps2, RomSystem::Snes]);
        assert!(coverage[0].1 > 1000, "{coverage:?}");
        assert_eq!(coverage[1].1, 0);
    }

    /// Renders every tab's option groups for `options` to HTML.
    fn render_groups(options: &CoreOptions) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct Case {
            groups: Vec<OptionGroup>,
        }
        fn app(case: Case) -> Element {
            rsx! {
                OptionGroups { groups: case.groups, values: OptFile::new(), on_change: |_| {} }
            }
        }
        let groups: Vec<OptionGroup> =
            SettingsTab::ALL.into_iter().flat_map(|tab| groups_for_tab(options, tab)).collect();
        let mut dom = VirtualDom::new_with_props(app, Case { groups });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn options_render_as_switches_and_dropdowns_with_their_defaults() {
        let mut scale = option("c_scale", Some("video"), true);
        scale.desc = "Internal Resolution".into();
        scale.values = vec![
            OptionValue { value: "1x".into(), label: "Native".into() },
            OptionValue { value: "2x".into(), label: "2× native".into() },
        ];
        scale.default = "1x".into();
        let mut flag = option("c_flag", None, true);
        flag.desc = "Fast boot".into();
        let options = CoreOptions {
            api: OptionsApi::V2,
            categories: vec![cat("video", "Video")],
            options: vec![scale, flag],
        };
        let html = render_groups(&options);
        assert!(html.contains("Internal Resolution"), "{html}");
        assert!(html.contains("<select"), "a multi-value option is a dropdown: {html}");
        assert!(html.contains("2× native"), "{html}");
        assert!(html.contains("Default: Native"), "{html}");
        assert!(html.contains("Fast boot"), "{html}");
        assert!(html.contains("role=\"switch\""), "an on/off option is a switch: {html}");
    }

    /// Undoes the renderer's escaping: named entities and numeric ones like
    /// `&#62;`.
    fn decode_html(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find('&') {
            out.push_str(&rest[..start]);
            let after = &rest[start..];
            let Some(end) = after.find(';') else {
                out.push_str(after);
                return out;
            };
            let entity = &after[1..end];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => entity
                    .strip_prefix('#')
                    .and_then(|n| match n.strip_prefix('x') {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => n.parse().ok(),
                    })
                    .and_then(char::from_u32),
            };
            match decoded {
                Some(c) => out.push(c),
                None => out.push_str(&after[..=end]),
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        out
    }

    /// Renders Dolphin's GFX.ini section from a real-shaped file: every key is
    /// shown, booleans are switches, and a key the core overwrites at launch
    /// is locked and says why.
    #[test]
    fn dolphin_config_file_keys_render_and_forced_ones_are_locked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dirs = CoreDirs { system: dir.path().join("system"), save: dir.path().join("saves") };
        let gfx = *native_config_files("dolphin").iter().find(|f| f.file_name == "GFX.ini").unwrap();

        #[derive(Props, Clone, PartialEq)]
        struct Case {
            file: NativeConfigFile,
            dirs: CoreDirs,
        }
        fn app(case: Case) -> Element {
            rsx! { ConfigFileSection { file: case.file, dirs: case.dirs } }
        }
        let render = |dirs: &CoreDirs| {
            let mut dom = VirtualDom::new_with_props(app, Case { file: gfx, dirs: dirs.clone() });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };

        let missing = render(&dirs);
        assert!(missing.contains("doesn&#39;t exist yet") || missing.contains("doesn't exist yet"), "{missing}");

        let path = dirs.save.join("User/Config/GFX.ini");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[Settings]\nInternalResolution = 3\nShowFPS = False\n[Hacks]\nBBoxEnable = False\n")
            .unwrap();
        let html = decode_html(&render(&dirs));
        assert!(html.contains("[Settings]") && html.contains("[Hacks]"), "{html}");
        assert!(html.contains("ShowFPS"), "{html}");
        assert_eq!(html.matches("Set by the core's options at every launch.").count(), 2, "{html}");
        // InternalResolution is forced: locked text box with its value.
        assert!(html.contains("core-option forced"), "{html}");
        assert!(html.contains("value=\"3\""), "{html}");
        // ShowFPS is free: an enabled switch.
        assert!(html.contains("aria-label=\"ShowFPS\""), "{html}");
    }

    #[test]
    fn html_decoding_handles_named_and_numeric_entities() {
        assert_eq!(decode_html("HD-&#62;SD &amp; &lt;x&gt; &#x27;q&#39;"), "HD->SD & <x> 'q'");
        assert_eq!(decode_html("plain"), "plain");
    }

    /// Probes every core in `STREAMIT_TEST_CORES_DIR` and renders all its
    /// settings tabs, checking every option the core lets a user see ends up
    /// on some tab, under some label. Run against the real buildbot cores:
    /// `STREAMIT_TEST_CORES_DIR=<dir of *_libretro.dll> cargo test -- --ignored every_real_core`
    #[test]
    #[ignore = "needs a folder of real cores in STREAMIT_TEST_CORES_DIR"]
    fn every_real_core_renders_all_its_options() {
        let dir = PathBuf::from(std::env::var_os("STREAMIT_TEST_CORES_DIR").expect("STREAMIT_TEST_CORES_DIR"));
        let scratch = tempfile::tempdir().expect("tempdir");
        let dirs = ProbeDirs { system: scratch.path().join("system"), save: scratch.path().join("saves") };
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).expect("cores dir") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some(CORE_EXTENSION) {
                continue;
            }
            let report = probe_cached(&path, &dirs).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
            let html = render_groups(&report.options);
            let shown: Vec<&CoreOption> =
                report.options.options.iter().filter(|o| o.visible && !o.values.is_empty()).collect();
            // The label of every rendered row, as a person reads it.
            let rows: Vec<String> = html
                .split("core-option-label\">")
                .skip(1)
                .filter_map(|s| s.split('<').next())
                .map(decode_html)
                .collect();
            for option in &shown {
                let label = option.short_label();
                assert!(
                    rows.iter().any(|row| row == label || row == &option.desc),
                    "{}: option {} ({label}) is not on any tab",
                    path.display(),
                    option.key,
                );
            }
            assert_eq!(rows.len(), shown.len(), "{}: one row per visible option", path.display());
            eprintln!("{}: {} options rendered", path.display(), shown.len());
            checked += 1;
        }
        assert!(checked > 0, "no cores in {}", dir.display());
    }

    #[test]
    fn a_core_that_is_not_installed_fails_to_probe_without_panicking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dirs = ProbeDirs { system: dir.path().join("system"), save: dir.path().join("saves") };
        let err = probe_cached(&dir.path().join(core_file_name("snes9x")), &dirs).unwrap_err();
        assert!(err.contains("not readable"), "{err}");
    }

    /// A file named like a core that is not a library (a truncated download)
    /// must come back as an error, and the error must be cached.
    #[test]
    fn a_file_that_is_not_a_library_is_an_error_and_is_cached() {
        let dir = tempfile::tempdir().expect("tempdir");
        let core = dir.path().join(core_file_name("snes9x"));
        std::fs::write(&core, b"core bytes").unwrap();
        let dirs = ProbeDirs { system: dir.path().join("system"), save: dir.path().join("saves") };
        let first = probe_cached(&core, &dirs).unwrap_err();
        let second = probe_cached(&core, &dirs).unwrap_err();
        assert_eq!(first, second);
    }
}
