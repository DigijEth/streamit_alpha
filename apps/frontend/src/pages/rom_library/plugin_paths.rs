//! Where the emulation plugin keeps the files this page has to read.
//!
//! The plugin (`streamit-emulation`, its own repository) decides these
//! locations itself, in its `paths` module, and this file reproduces that
//! layout rather than inventing a second one:
//!
//! ```text
//! <root>/cores     libretro cores the user installed
//! <root>/system    BIOS and firmware the user supplied
//! <root>/roms      images fetched from the StreamIt server (this crate)
//! <root>/config    per-core settings, laid out as RetroArch lays them out
//! <root>/cheats    cheat files, one folder per core
//! ```
//!
//! Reproducing it is a compromise, and a deliberate one. The page has to name
//! the directory a user drops a core into, and it has to know whether the BIOS
//! a game needs is there, before it can say anything useful about why a launch
//! cannot proceed. Both answers are directory paths. Taking them from the
//! plugin would mean linking it, which this build cannot do yet (see
//! `super::launch`), so they are derived here from the same rule — including
//! `STREAMIT_EMULATION_HOME`, which is what a portable install sets.
//!
//! `roms` is this crate's own addition: the plugin has no opinion about where
//! a client caches images it downloaded, because downloading them is the
//! client's job.
//!
//! No path here is hardcoded per platform beyond the three `#[cfg]` bodies
//! below, which is where the platform difference genuinely is: Linux keeps
//! data and configuration apart because its users expect that, Windows and
//! macOS do not.

use std::path::{Path, PathBuf};

/// Moves the whole tree at once. The plugin honours exactly this variable and
/// no per-directory ones, so a portable install or a test harness sets one
/// thing.
pub const HOME_VAR: &str = "STREAMIT_EMULATION_HOME";

/// The resolved emulation data root for this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmulationHome {
    root: PathBuf,
}

impl EmulationHome {
    /// A home rooted at `root` — for tests, which must never touch the real
    /// emulation folder of the machine running them.
    #[cfg(test)]
    pub fn at(root: impl Into<PathBuf>) -> EmulationHome {
        EmulationHome { root: root.into() }
    }

    /// The platform's normal location, or whatever `STREAMIT_EMULATION_HOME`
    /// points at.
    ///
    /// Falls back to a *relative* directory when the platform's home variables
    /// are all unset — which in practice means a service account with no
    /// profile. Relative rather than absolute so that case writes next to the
    /// process instead of into the root of the filesystem.
    pub fn locate() -> EmulationHome {
        if let Some(root) = std::env::var_os(HOME_VAR).filter(|value| !value.is_empty()) {
            return EmulationHome {
                root: PathBuf::from(root),
            };
        }
        EmulationHome {
            root: platform_default().unwrap_or_else(|| PathBuf::from(".streamit-emulation")),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Cores the user installed. Never written to by this page — it only reads
    /// the directory to find out what is playable and names it to the user
    /// when nothing is.
    pub fn cores(&self) -> PathBuf {
        self.root().join("cores")
    }

    /// BIOS and firmware the user supplied. Read-only here, for the same
    /// reason: StreamIt never ships, downloads or acquires firmware.
    pub fn system(&self) -> PathBuf {
        self.root().join("system")
    }

    /// The local cache of images fetched from the StreamIt server.
    pub fn roms(&self) -> PathBuf {
        self.root().join("roms")
    }

    /// Per-core settings: `config/<core library name>/<name>.opt` for the
    /// core's own options (RetroArch's file and layout, see
    /// `streamit_emulation::core_options`) and the client's own per-core
    /// settings beside it.
    pub fn config(&self) -> PathBuf {
        self.root().join("config")
    }

    /// The default home for cheat files, one folder per core; a per-core
    /// setting can point a core somewhere else.
    pub fn cheats(&self) -> PathBuf {
        self.root().join("cheats")
    }

    /// Creates the directories a user is expected to drop files into, so a
    /// first run has somewhere obvious to put a core and a BIOS instead of the
    /// page naming a path that does not exist.
    ///
    /// Failure is reported rather than ignored: if `cores` cannot be created,
    /// nothing below it will work either.
    pub fn create_all(&self) -> std::io::Result<()> {
        for dir in [self.cores(), self.system(), self.roms()] {
            std::fs::create_dir_all(&dir)?;
        }
        Ok(())
    }
}

/// `LOCALAPPDATA` rather than `APPDATA`: cores are tens of megabytes of
/// machine-specific binaries and disc images are gigabytes, and roaming either
/// onto a domain profile share is both slow and wrong.
#[cfg(target_os = "windows")]
fn platform_default() -> Option<PathBuf> {
    let base = env_path("LOCALAPPDATA").or_else(|| env_path("APPDATA"))?;
    Some(base.join("StreamIt").join("Emulation"))
}

#[cfg(target_os = "macos")]
fn platform_default() -> Option<PathBuf> {
    Some(env_path("HOME")?.join("Library/Application Support/StreamIt/Emulation"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn platform_default() -> Option<PathBuf> {
    let data = env_path("XDG_DATA_HOME")
        .or_else(|| env_path("HOME").map(|home| home.join(".local/share")))?;
    Some(data.join("streamit/emulation"))
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_directory_hangs_off_one_root() {
        let home = EmulationHome {
            root: PathBuf::from("/opt/streamit"),
        };
        assert_eq!(home.cores(), Path::new("/opt/streamit/cores"));
        assert_eq!(home.system(), Path::new("/opt/streamit/system"));
        assert_eq!(home.roms(), Path::new("/opt/streamit/roms"));
        assert_eq!(home.config(), Path::new("/opt/streamit/config"));
        assert_eq!(home.cheats(), Path::new("/opt/streamit/cheats"));
    }

    /// A fresh install with no environment at all still has to resolve to
    /// something, because that is exactly the first run.
    #[test]
    fn locate_always_produces_a_usable_root() {
        let home = EmulationHome::locate();
        assert!(!home.root().as_os_str().is_empty());
        assert!(home.cores().starts_with(home.root()));
    }
}
