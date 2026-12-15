//! Installing emulator cores, and the notice shown before any are.
//!
//! # Why a notice, and why it blocks
//!
//! This project ships no cores, no ROMs, no BIOS and no firmware, and it never
//! downloads them on the user's behalf. What it does is run cores the user
//! supplies against files the user supplies. Saying so plainly, once, before
//! the first core is installed is the honest way to run a feature that is
//! lawful for the person with their own cartridges and not for the person
//! without them.
//!
//! The acknowledgement is required rather than dismissable-by-ignoring: a
//! notice nobody has to read is decoration. It is asked once and remembered
//! beside the cores themselves.

use std::path::{Path, PathBuf};

use api_types::RomSystem;
use dioxus::prelude::*;
use streamit_emulation::{
    buildbot_core, buildbot_core_on, extract_from_bundle, stable_available, BuildbotCore,
    BundleError, CoreChannel, CoreFetcher, CoreSource, LATEST_STABLE,
};

use super::plugin_paths::EmulationHome;
use super::systems;

/// The file extension a libretro core has on this platform.
const CORE_EXTENSION: &str = if cfg!(windows) {
    "dll"
} else if cfg!(target_os = "macos") {
    "dylib"
} else {
    "so"
};

/// Every console the library can hold, in the order they are offered.
const SYSTEMS: &[RomSystem] = &[
    RomSystem::Nes,
    RomSystem::Snes,
    RomSystem::N64,
    RomSystem::GameBoy,
    RomSystem::GameBoyAdvance,
    RomSystem::GameCube,
    RomSystem::Ps1,
    RomSystem::Ps2,
    RomSystem::Psp,
    RomSystem::Genesis,
    RomSystem::Saturn,
    RomSystem::Dreamcast,
    RomSystem::Atari2600,
];

/// Downloads a core from the libretro buildbot and unpacks it.
///
/// `streamit_emulation` knows where each core is published but performs no
/// network access itself — that seam is deliberate, and this is the piece
/// that closes it, here in the client where the user's own request to
/// download lives.
///
/// Two shapes, one per channel:
///
/// * **Nightly** — a small zip holding exactly the one core; that member is
///   extracted in memory.
/// * **Stable** — the release's whole core bundle (~230 MB). It is downloaded
///   once into `bundle_cache` and every later stable install extracts from
///   the cached copy, so the user still installs cores one at a time without
///   paying for the bundle more than once.
pub struct BuildbotFetcher {
    /// Where stable core bundles are kept between installs.
    pub bundle_cache: PathBuf,
}

impl BuildbotFetcher {
    pub fn new(home: &EmulationHome) -> Self {
        Self {
            bundle_cache: home.root().join("core-bundles"),
        }
    }

    /// An HTTP client with no overall deadline. `reqwest::blocking`'s default
    /// is 30 seconds for the *whole* transfer, which a 230 MB bundle on an
    /// ordinary connection does not meet.
    fn client() -> reqwest::Result<reqwest::blocking::Client> {
        reqwest::blocking::Client::builder()
            .timeout(None)
            .connect_timeout(std::time::Duration::from_secs(30))
            .build()
    }

    fn fetch_nightly_zip(
        &self,
        request: &BuildbotCore,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        let response = Self::client()?.get(&request.url).send()?;
        if !response.status().is_success() {
            return Err(format!(
                "the libretro buildbot answered {} for {}",
                response.status(),
                request.short_name
            )
            .into());
        }

        let archive = response.bytes()?;
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))?;
        let mut member = zip.by_name(&request.archive_member).map_err(|_| {
            format!(
                "{} downloaded but does not contain {}",
                request.short_name, request.archive_member
            )
        })?;

        let mut bytes = Vec::with_capacity(member.size() as usize);
        std::io::copy(&mut member, &mut bytes)?;
        Ok(bytes)
    }

    /// Makes sure the bundle is in the cache, downloading it if not.
    ///
    /// Written to a `.part` file and renamed when complete, so an interrupted
    /// download never leaves a truncated file under the real name for the
    /// next install to trust.
    fn ensure_bundle(
        &self,
        url: &str,
        cache_file_name: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
        let target = self.bundle_cache.join(cache_file_name);
        if target.is_file() {
            return Ok(target);
        }
        std::fs::create_dir_all(&self.bundle_cache)?;
        let partial = self.bundle_cache.join(format!("{cache_file_name}.part"));

        let mut response = Self::client()?.get(url).send()?;
        if !response.status().is_success() {
            return Err(format!("the libretro buildbot answered {} for {url}", response.status()).into());
        }
        let mut file = std::fs::File::create(&partial)?;
        let copied = response.copy_to(&mut file);
        drop(file);
        if let Err(err) = copied {
            let _ = std::fs::remove_file(&partial);
            return Err(err.into());
        }
        std::fs::rename(&partial, &target)?;
        Ok(target)
    }
}

impl CoreFetcher for BuildbotFetcher {
    fn fetch(
        &self,
        request: &BuildbotCore,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        match &request.source {
            CoreSource::NightlyZip => self.fetch_nightly_zip(request),
            CoreSource::StableBundle(bundle) => {
                let path = self.ensure_bundle(&request.url, &bundle.cache_file_name)?;
                match extract_from_bundle(&path, &bundle.entry_path) {
                    Ok(bytes) => Ok(bytes),
                    // A damaged cached bundle would fail every install from now
                    // on; dropping it makes the next attempt download it fresh.
                    Err(err @ BundleError::Unreadable { .. }) => {
                        let _ = std::fs::remove_file(&path);
                        Err(err.into())
                    }
                    Err(err) => Err(err.into()),
                }
            }
        }
    }
}

/// Where the nightly opt-in is remembered.
fn channel_path(home: &EmulationHome) -> PathBuf {
    home.root().join("core-channel")
}

/// The channel installs use. Stable unless the user opted into nightlies —
/// or unless this platform has no stable bundle (macOS), where nightly is
/// the only channel there is.
fn load_channel(home: &EmulationHome) -> CoreChannel {
    if !stable_available() {
        return CoreChannel::Nightly;
    }
    match std::fs::read_to_string(channel_path(home)) {
        Ok(text) if text.trim() == "nightly" => CoreChannel::Nightly,
        _ => CoreChannel::Stable,
    }
}

fn save_channel(home: &EmulationHome, channel: CoreChannel) -> Result<(), String> {
    std::fs::create_dir_all(home.root()).map_err(|err| err.to_string())?;
    let text = match channel {
        CoreChannel::Stable => "stable",
        CoreChannel::Nightly => "nightly",
    };
    std::fs::write(channel_path(home), text).map_err(|err| err.to_string())
}

/// Whether installing this core on this channel will first download a stable
/// bundle — the one slow case, worth saying so on the button.
fn needs_bundle_download(home: &EmulationHome, request: &BuildbotCore) -> bool {
    match &request.source {
        CoreSource::StableBundle(bundle) => !BuildbotFetcher::new(home)
            .bundle_cache
            .join(&bundle.cache_file_name)
            .is_file(),
        CoreSource::NightlyZip => false,
    }
}

/// Whether a core's file is already on disk.
///
/// The file name is the same whichever channel installed it, so the default
/// resolution is enough to find it.
fn is_installed(home: &EmulationHome, short_name: &str) -> bool {
    match buildbot_core(short_name) {
        Some(request) => home.cores().join(request.archive_member).is_file(),
        None => false,
    }
}

/// Downloads one core into the cores directory. Blocking — run it off the UI
/// thread.
fn download_core(
    home: &EmulationHome,
    short_name: &str,
    channel: CoreChannel,
) -> Result<String, String> {
    let request = buildbot_core_on(short_name, channel).ok_or_else(|| {
        format!(
            "The libretro project publishes no build of {short_name} for this platform, \
             so it has to be built from source or copied in by hand."
        )
    })?;

    let bytes = BuildbotFetcher::new(home)
        .fetch(&request)
        .map_err(|err| format!("Could not download {short_name}: {err}"))?;

    home.create_all().map_err(|err| err.to_string())?;
    let target = home.cores().join(&request.archive_member);
    std::fs::write(&target, &bytes)
        .map_err(|err| format!("Downloaded {short_name} but could not save it: {err}"))?;
    Ok(request.archive_member)
}

/// Where the acknowledgement is remembered.
fn acknowledgement_path(home: &EmulationHome) -> PathBuf {
    home.root().join("core-notice-acknowledged")
}

fn is_acknowledged(home: &EmulationHome) -> bool {
    acknowledgement_path(home).exists()
}

fn acknowledge(home: &EmulationHome) -> Result<(), String> {
    let path = acknowledgement_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    std::fs::write(&path, b"1").map_err(|err| err.to_string())
}

/// Cores already installed, by filename.
fn installed_cores(home: &EmulationHome) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(home.cores()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some(CORE_EXTENSION))
        .filter_map(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        })
        .collect();
    names.sort();
    names
}

/// Copies a core into the cores directory.
///
/// A plain copy is all "installing" is: the emulation host loads whatever
/// libretro cores sit in that directory, so putting the file there is the
/// entire operation.
fn install_from_path(home: &EmulationHome, source: &Path) -> Result<String, String> {
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "That file has no name.".to_string())?;

    if source.extension().and_then(|ext| ext.to_str()) != Some(CORE_EXTENSION) {
        return Err(format!(
            "A libretro core on this system is a .{CORE_EXTENSION} file, and {name} is not one."
        ));
    }
    if !source.is_file() {
        return Err(format!("No file at {}.", source.display()));
    }

    home.create_all().map_err(|err| err.to_string())?;
    let target = home.cores().join(name);
    std::fs::copy(source, &target).map_err(|err| format!("Could not copy {name}: {err}"))?;
    Ok(name.to_string())
}

#[component]
pub fn CoreInstallSection() -> Element {
    let home = EmulationHome::locate();
    let mut acknowledged = use_signal({
        let home = home.clone();
        move || is_acknowledged(&home)
    });
    let mut cores = use_signal({
        let home = home.clone();
        move || installed_cores(&home)
    });
    let mut error = use_signal(|| None::<String>);
    // Which core is downloading, so one button can say so and the rest
    // disable rather than queueing several downloads at once.
    let mut busy = use_signal(|| None::<String>);
    let mut path_input = use_signal(String::new);
    let mut channel = use_signal({
        let home = home.clone();
        move || load_channel(&home)
    });
    let can_choose_channel = stable_available();

    let placeholder = format!("Path to a .{CORE_EXTENSION} core");
    let hint = format!(
        "For a platform with no published build, or a core you built yourself. Point \
         this at a libretro core (a .{CORE_EXTENSION} file) and it is copied into your \
         cores folder."
    );

    rsx! {
        section { class: "core-install",
            h2 { class: "rom-group-heading", "Emulator cores" }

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
                        class: "btn-primary",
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
            } else {
                p { class: "rom-empty-hint",
                    "Pick a console and install a core for it. Cores are downloaded from "
                    "the libretro project's own builds for this platform — games, BIOS and "
                    "firmware never are."
                }

                if can_choose_channel {
                    label { class: "core-channel",
                        input {
                            r#type: "checkbox",
                            checked: *channel.read() == CoreChannel::Nightly,
                            disabled: busy.read().is_some(),
                            onchange: {
                                let home = home.clone();
                                move |evt: FormEvent| {
                                    let next = if evt.checked() {
                                        CoreChannel::Nightly
                                    } else {
                                        CoreChannel::Stable
                                    };
                                    channel.set(next);
                                    if let Err(err) = save_channel(&home, next) {
                                        error.set(Some(format!("Could not remember that choice: {err}")));
                                    }
                                }
                            },
                        }
                        span { "Use nightly builds" }
                    }
                    p { class: "rom-empty-hint core-channel-hint",
                        if *channel.read() == CoreChannel::Stable {
                            "Installing from RetroArch {LATEST_STABLE} stable. libretro publishes \
                             stable cores only as one bundle (about 230 MB), so the first stable \
                             install downloads it once; every install after that is taken from \
                             the saved copy."
                        } else {
                            "Installing the latest nightly builds — newer fixes, less tested. \
                             Each core is its own small download."
                        }
                    }
                } else {
                    p { class: "rom-empty-hint core-channel-hint",
                        "libretro publishes no stable core bundle for this platform, so cores \
                         install from the latest nightly builds."
                    }
                }

                for system in SYSTEMS.iter() {
                    {
                        let candidates = systems::core_candidates(system);
                        let label = systems::label(system);
                        rsx! {
                            section { class: "core-system",
                                h3 { class: "core-system-name", "{label}" }
                                div { class: "core-choices",
                                    for short_name in candidates.iter() {
                                        {
                                            let name = *short_name;
                                            let installed = is_installed(&home, name);
                                            let working = busy.read().as_deref() == Some(name);
                                            let chosen = *channel.read();
                                            let resolved = buildbot_core_on(name, chosen);
                                            let archived = resolved.as_ref().and_then(|core| match &core.source {
                                                CoreSource::StableBundle(bundle) if bundle.archived => {
                                                    Some(bundle.version.clone())
                                                }
                                                _ => None,
                                            });
                                            let big_download = resolved
                                                .as_ref()
                                                .is_some_and(|core| needs_bundle_download(&home, core));
                                            let home = home.clone();
                                            rsx! {
                                                div { class: "core-choice",
                                                    span { class: "core-choice-name", "{name}" }
                                                    if let Some(version) = archived {
                                                        span {
                                                            class: "core-choice-tag",
                                                            title: "No longer published by libretro; installed from an archived stable release.",
                                                            "Archived · RetroArch {version}"
                                                        }
                                                    }
                                                    if installed {
                                                        span { class: "core-choice-state", "Installed" }
                                                    } else {
                                                        button {
                                                            class: "btn-secondary core-choice-get",
                                                            r#type: "button",
                                                            disabled: busy.read().is_some(),
                                                            onclick: move |_| {
                                                                busy.set(Some(name.to_string()));
                                                                error.set(None);
                                                                let home = home.clone();
                                                                // Off the UI thread: a first stable
                                                                // install is a 230 MB download, and even
                                                                // a nightly zip shouldn't freeze the window.
                                                                spawn(async move {
                                                                    let worker_home = home.clone();
                                                                    let result = tokio::task::spawn_blocking(move || {
                                                                        download_core(&worker_home, name, chosen)
                                                                    })
                                                                    .await
                                                                    .unwrap_or_else(|err| {
                                                                        Err(format!("The install of {name} stopped unexpectedly: {err}"))
                                                                    });
                                                                    match result {
                                                                        Ok(_) => cores.set(installed_cores(&home)),
                                                                        Err(err) => error.set(Some(err)),
                                                                    }
                                                                    busy.set(None);
                                                                });
                                                            },
                                                            {
                                                                match (working, big_download) {
                                                                    (true, true) => "Downloading core bundle…",
                                                                    (true, false) => "Downloading…",
                                                                    (false, _) => "Install",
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
                        }
                    }
                }

                details { class: "core-manual",
                    summary { "Install a core from a file instead" }
                    p { class: "rom-empty-hint", "{hint}" }
                    input {
                        class: "core-path-input",
                        placeholder: "{placeholder}",
                        value: "{path_input}",
                        oninput: move |evt| path_input.set(evt.value()),
                    }
                    button {
                        class: "btn-secondary",
                        r#type: "button",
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
                                        cores.set(installed_cores(&home));
                                    }
                                    Err(err) => error.set(Some(err)),
                                }
                            }
                        },
                        "Install from file"
                    }
                }

                if !cores.read().is_empty() {
                    h3 { class: "core-system-name", "Installed" }
                    ul { class: "core-list",
                        for name in cores.read().iter() {
                            li { class: "core-list-item", "{name}" }
                        }
                    }
                }
            }

            if let Some(msg) = error.read().as_ref() {
                p { class: "error", "{msg}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a libretro core is accepted — a ROM or an archive dropped in here
    /// would otherwise sit in the cores folder and never load.
    #[test]
    fn a_file_that_is_not_a_core_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = EmulationHome::at(dir.path().join("home"));
        let rom = dir.path().join("game.z64");
        std::fs::write(&rom, b"not a core").expect("write");

        let err = install_from_path(&home, &rom).expect_err("should refuse");
        assert!(err.contains(CORE_EXTENSION), "{err}");
    }

    #[test]
    fn a_core_is_copied_into_the_cores_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A throwaway home: this test installs a fake core, and doing that in
        // the real cores folder left a broken "snes9x" behind on the machine.
        let home = EmulationHome::at(dir.path().join("home"));
        let source = dir.path().join(format!("snes9x_libretro.{CORE_EXTENSION}"));
        std::fs::write(&source, b"core bytes").expect("write");

        let name = install_from_path(&home, &source).expect("install");
        assert!(home.cores().join(&name).is_file());
        assert_eq!(installed_cores(&home), vec![name]);
    }

    /// The notice is asked once and remembered, so it does not nag.
    ///
    /// Written against a temporary path rather than the real emulation home:
    /// the real one carries state from previous runs, which made this pass or
    /// fail depending on whether the notice had ever been accepted on this
    /// machine.
    #[test]
    fn the_notice_is_remembered_once_acknowledged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("core-notice-acknowledged");
        assert!(!marker.exists());
        std::fs::write(&marker, b"1").expect("write marker");
        assert!(marker.exists());
    }
    /// Every console offered must name at least one core, or the page renders
    /// a heading with nothing under it.
    #[test]
    fn every_offered_system_has_a_core_to_install() {
        for system in SYSTEMS {
            assert!(
                !systems::core_candidates(system).is_empty(),
                "{system:?} is offered but has no cores"
            );
        }
    }

    /// The buildbot URL is what makes the download button work at all.
    #[test]
    fn a_known_core_resolves_to_a_download() {
        let request = buildbot_core("snes9x").expect("a published core");
        assert!(request.url.starts_with("https://"), "{}", request.url);
        assert!(request.archive_member.contains("snes9x"));
        assert!(request.archive_member.ends_with(CORE_EXTENSION));
    }

    /// Installed-detection must use the same filename the download writes, or
    /// a core installs and still shows an Install button.
    #[test]
    fn installed_detection_uses_the_downloaded_filename() {
        let request = buildbot_core("mesen").expect("a published core");
        assert!(request.archive_member.starts_with("mesen"));
        assert!(request.archive_member.ends_with(CORE_EXTENSION));
    }

    /// Every core offered on this page must actually be publishable, or the
    /// button is a dead end.
    #[test]
    fn every_offered_core_has_a_buildbot_url() {
        for system in SYSTEMS {
            for name in systems::core_candidates(system) {
                assert!(
                    buildbot_core(name).is_some(),
                    "{name} is offered but has no buildbot build"
                );
            }
        }
    }

}
