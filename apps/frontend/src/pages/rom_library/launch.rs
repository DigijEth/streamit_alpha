//! Everything that happens between clicking a game and having it ready to
//! run, on a worker thread, reporting to the page as it goes.
//!
//! The order is fixed and each step can fail in a way the user can act on:
//!
//! 1. Resolve the per-game fixes from the id the *server* supplied. The client
//!    never identifies a game — `RomSummary::game_id` is the publisher's own
//!    serial or disc id, which is exactly the key PCSX2, DuckStation and
//!    Dolphin index their fixes by, so there is nothing to derive.
//! 2. Choose a core: the one the fixes name, else the first installed core
//!    known to play this system. Nothing is downloaded — StreamIt never ships
//!    or fetches cores — so "none installed" is a real outcome with a real
//!    remedy, and it is named as one.
//! 3. Check the firmware those fixes say the game needs is in the system
//!    directory, and name what is missing. A core that boots to a black screen
//!    for want of a BIOS is the most confusing failure in emulation.
//! 4. Fetch the image into the local cache, whole for a cartridge and
//!    progressively for a disc, verified against the server's `content_hash`
//!    before anything is allowed to open it.
//!
//! # Why this runs on a thread rather than a task
//!
//! `emu_romfetch`'s API is blocking by design: a core reading an unfetched
//! region has to *park* until those bytes arrive, and a promise cannot park a
//! C caller. So the pipeline gets a real thread, and talks to the page over a
//! channel. Nothing here touches a Dioxus signal — signals belong to the UI
//! thread, and [`LaunchEvent`] is what crosses over.
//!
//! # The one step this does not do
//!
//! Starting the core is the emulation plugin's job (`streamit-emulation`, its
//! own repository), and this build does not link that crate. The API it would
//! be called through now exists and takes the server's identity rather than
//! deriving one: `Emulator::plan_with(&path, &GameId, &options)` and
//! `launch_on`, where `GameId::from_server` is built from exactly the fields
//! this module already carries on [`RomLaunch`]. Nothing about the split is
//! outstanding.
//!
//! What is outstanding is the wiring, and it is not a one-line dependency
//! addition. The facade pulls in the renderer, an audio device and both input
//! backends, and `launch_on` wants a window handle whose lifetime outlives the
//! session — which on this target means the same child-HWND path
//! `pages::watch::native_player` already walks, and an equivalent for every
//! other platform this client is meant to run on.
//!
//! So the pipeline runs to [`LaunchEvent::Playable`] and stops there, and the
//! page says so plainly rather than showing a spinner that will never resolve.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use api_types::RomSystem;
use client_api::ApiError;
use emu_gamedb::{FixesDatabase, GameKey, Resolver};
use emu_romfetch::{CacheConfig, FetchProgress, Loaded, ProgressiveRom, RomCache, RomRequest};
use futures::channel::mpsc as channel;

use super::plugin_paths::EmulationHome;
use super::systems;
use super::transport::{ApiRomTransport, TransportClosed};

/// What the page asked for. Assembled on the UI thread from the server's own
/// listing and detail responses — every field is carried, none is derived.
#[derive(Debug, Clone)]
pub struct LaunchJob {
    pub rom_id: String,
    pub system: RomSystem,
    /// The publisher's identifier, when the server could place the file.
    pub game_id: Option<String>,
    pub content_hash: String,
    pub size_bytes: u64,
    /// The server's own name for the file, from `RomDetail::path_hint`. The
    /// extension decides what format a core assumes it is opening, so the
    /// server's name is kept rather than the hash being used as one.
    pub file_name: String,
    /// Save-state slots the server is holding for this game. Displayed, not
    /// acted on — see [`Preparation::cloud_states`].
    pub cloud_states: usize,
}

/// Why a particular core was chosen, so a disagreement is answerable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreChoice {
    /// A fixes database says this game runs best under it, and it is installed.
    Recommended,
    /// The only installed core known to play this system.
    OnlyOne,
    /// Several are installed; this one is the most commonly used of them.
    BestInstalled,
}

impl CoreChoice {
    pub fn label(self) -> &'static str {
        match self {
            CoreChoice::Recommended => "recommended for this game",
            CoreChoice::OnlyOne => "the only core installed for this system",
            CoreChoice::BestInstalled => "chosen from the cores you have installed",
        }
    }
}

/// Everything decided before a byte moved.
#[derive(Debug, Clone, PartialEq)]
pub struct Preparation {
    pub core: String,
    pub core_choice: CoreChoice,
    /// One line per setting the fixes databases contributed, already merged
    /// and in application order. Empty is the ordinary case for a cartridge.
    pub fixes: Vec<String>,
    /// Attribution for the databases those settings came from. Their licences
    /// require it to travel with the data.
    pub credits: Vec<String>,
    /// Problems upstream recorded about this game, shown before launch rather
    /// than discovered during it.
    pub known_issues: Vec<String>,
    pub compatibility: Option<String>,
    /// How many save states the server is holding.
    ///
    /// Reported and not restored. Saves are owned locally by the plugin's own
    /// store, which files them under a key this page cannot compute without
    /// linking that crate; writing them to a guessed path would put the
    /// player's progress somewhere nothing reads. Restoring is part of the
    /// same handoff as starting the core — see this module's doc comment.
    pub cloud_states: usize,
}

/// A failure with something the user can do about it.
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchFailure {
    /// Nothing installed can play this system.
    NoCore {
        system: String,
        cores_dir: PathBuf,
        suggestions: Vec<&'static str>,
    },
    /// Firmware the game needs is not in the system directory.
    MissingBios {
        system_dir: PathBuf,
        files: Vec<String>,
    },
    /// The server could not be reached at all.
    ServerUnreachable { detail: String },
    /// The server answered, and said no.
    ServerRefused { status: u16, message: String },
    /// The bytes that arrived are not the bytes the server catalogued.
    HashMismatch { file: String },
    /// The transfer stopped producing bytes without ever failing outright.
    Stalled { file: String },
    /// The listing itself is wrong: a `content_hash` that is not a hash, or a
    /// filename no filesystem accepts. Neither is recoverable on this side.
    BadCatalogue { detail: String },
    /// The image is larger than the whole cache is allowed to be, so no amount
    /// of eviction would make room.
    NotEnoughRoom { needed: u64, capacity: u64 },
    /// A local filesystem failure — a full disk, a permission, a path.
    Storage { detail: String },
    /// The page stopped the download.
    Cancelled,
}

impl LaunchFailure {
    /// The headline. States what happened, never what it "should" have done.
    pub fn title(&self) -> String {
        match self {
            LaunchFailure::NoCore { system, .. } => {
                format!("No emulator core installed for {system}")
            }
            LaunchFailure::MissingBios { files, .. } => {
                if files.len() == 1 {
                    "This game needs a BIOS file you don't have yet".to_string()
                } else {
                    "This game needs BIOS files you don't have yet".to_string()
                }
            }
            LaunchFailure::ServerUnreachable { .. } => "Couldn't reach your server".to_string(),
            LaunchFailure::ServerRefused { status, .. } => {
                format!("Your server refused the download ({status})")
            }
            LaunchFailure::HashMismatch { .. } => "The download didn't arrive intact".to_string(),
            LaunchFailure::Stalled { .. } => "The download stopped responding".to_string(),
            LaunchFailure::BadCatalogue { .. } => {
                "Your server's entry for this game is unusable".to_string()
            }
            LaunchFailure::NotEnoughRoom { .. } => {
                "This game is too big for the ROM cache".to_string()
            }
            LaunchFailure::Storage { .. } => "Couldn't write to the ROM cache".to_string(),
            LaunchFailure::Cancelled => "Download stopped".to_string(),
        }
    }

    /// What to do next, in the user's own terms, naming real paths and real
    /// filenames rather than restating the error.
    pub fn advice(&self) -> String {
        match self {
            LaunchFailure::NoCore {
                system,
                cores_dir,
                suggestions,
            } => {
                let mut advice = format!(
                    "StreamIt never downloads emulator cores, so this one is yours to supply. \
                     Put a libretro core for {system} in {} and press Play again.",
                    cores_dir.display()
                );
                if !suggestions.is_empty() {
                    advice.push_str(&format!(
                        " Cores that play {system}: {}.",
                        suggestions.join(", ")
                    ));
                }
                advice
            }
            LaunchFailure::MissingBios { system_dir, files } => format!(
                "Put {} in {} and press Play again. StreamIt never ships or downloads firmware.",
                files.join(", "),
                system_dir.display()
            ),
            LaunchFailure::ServerUnreachable { detail } => format!(
                "The game's files live on your StreamIt server, so nothing can start until it \
                 answers. Check it is running and that this machine can still see it on the \
                 network. ({detail})"
            ),
            LaunchFailure::ServerRefused { status, message } => {
                if *status == 401 || *status == 403 {
                    format!(
                        "Your session may have expired, or this profile isn't allowed to read \
                         that library. Signing out and back in is the usual fix. ({message})"
                    )
                } else {
                    format!(
                        "The server has the library but wouldn't serve this file. Its own log \
                         will say why. ({message})"
                    )
                }
            }
            LaunchFailure::HashMismatch { file } => format!(
                "{file} doesn't match what your server has catalogued for it, so it was thrown \
                 away rather than handed to an emulator — a corrupt image produces glitches that \
                 get blamed on the emulator. Press Play to download it again; if it keeps \
                 happening, re-scan the ROM library on the server."
            ),
            LaunchFailure::Stalled { file } => format!(
                "Part of {file} never arrived, though the connection stayed open. That is usually \
                 a server still reading the file from a slow or sleeping drive, or a network that \
                 dropped quietly. Whatever did arrive is kept, so pressing Play again picks up \
                 from there."
            ),
            LaunchFailure::BadCatalogue { detail } => format!(
                "The client refused it rather than writing it to disk under a name it could not \
                 read back. Re-scan the ROM library on the server, which rebuilds the entry. \
                 ({detail})"
            ),
            LaunchFailure::NotEnoughRoom { needed, capacity } => format!(
                "It needs {} and the cache is capped at {}. Raise the cap or free space — \
                 clearing other games wouldn't be enough.",
                human_bytes(*needed),
                human_bytes(*capacity)
            ),
            LaunchFailure::Storage { detail } => format!(
                "Check there is free space on the drive holding your emulation folder, and that \
                 StreamIt may write to it. ({detail})"
            ),
            LaunchFailure::Cancelled => {
                "Whatever arrived is kept, so pressing Play again resumes rather than starting \
                 over."
                    .to_string()
            }
        }
    }
}

/// What the worker tells the page. Every variant is terminal or repeatable;
/// the page needs no state of its own beyond the last one it saw.
#[derive(Debug, Clone)]
pub enum LaunchEvent {
    /// Core, fixes and firmware settled. Arrives before any bytes move.
    Prepared(Box<Preparation>),
    /// A transfer observation. Arrives repeatedly, including after
    /// [`LaunchEvent::Playable`] — a disc image keeps downloading while the
    /// game is up, and hiding that would leave the player wondering why the
    /// disk keeps filling.
    Progress(FetchProgress),
    /// Enough of the image is present locally to start. `complete` is false
    /// when the rest is still arriving.
    Playable {
        path: PathBuf,
        complete: bool,
    },
    /// The whole image is present and its hash checked.
    Complete,
    Failed(LaunchFailure),
}

/// The page's handle on a running launch. Dropping it does not stop anything;
/// [`LaunchHandle::cancel`] does.
pub struct LaunchHandle {
    cancelled: Arc<AtomicBool>,
    /// Set once the transfer turns out to be progressive. Cancelling before
    /// that point is caught by the flag alone.
    rom: Arc<Mutex<Option<Arc<ProgressiveRom>>>>,
}

impl LaunchHandle {
    /// Stops the transfer. Bytes already written stay on disk and a later
    /// launch resumes from them.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(rom) = self.rom.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            rom.cancel();
        }
    }
}

/// Starts the pipeline on its own thread and returns immediately.
pub fn start(
    job: LaunchJob,
    home: EmulationHome,
    transport: ApiRomTransport,
    events: channel::UnboundedSender<LaunchEvent>,
) -> LaunchHandle {
    let cancelled = Arc::new(AtomicBool::new(false));
    let rom_slot: Arc<Mutex<Option<Arc<ProgressiveRom>>>> = Arc::new(Mutex::new(None));

    let handle = LaunchHandle {
        cancelled: Arc::clone(&cancelled),
        rom: Arc::clone(&rom_slot),
    };

    // Kept back from the worker so the "the thread would not even start" arm
    // below still has somewhere to report to.
    let on_spawn_failure = events.clone();

    std::thread::Builder::new()
        .name("streamit-rom-launch".to_string())
        .spawn(move || {
            if let Err(failure) = run(&job, &home, transport, &events, &cancelled, &rom_slot) {
                let _ = events.unbounded_send(LaunchEvent::Failed(failure));
            }
        })
        // A thread that cannot be spawned is a process out of resources, and
        // the page still has to say something. Reported as storage rather than
        // swallowed.
        .map(|_| ())
        .unwrap_or_else(|err| {
            let _ = on_spawn_failure.unbounded_send(LaunchEvent::Failed(LaunchFailure::Storage {
                detail: err.to_string(),
            }));
        });

    handle
}

fn run(
    job: &LaunchJob,
    home: &EmulationHome,
    transport: ApiRomTransport,
    events: &channel::UnboundedSender<LaunchEvent>,
    cancelled: &Arc<AtomicBool>,
    rom_slot: &Arc<Mutex<Option<Arc<ProgressiveRom>>>>,
) -> Result<(), LaunchFailure> {
    home.create_all().map_err(|err| LaunchFailure::Storage {
        detail: err.to_string(),
    })?;

    // ---- 1. per-game fixes, keyed on the id the server supplied ----------
    //
    // `resolve(None)` is the ordinary cartridge path: core defaults, no error.
    // An unidentified ROM takes it too and launches exactly as well.
    let database = FixesDatabase::bundled();
    let key = job
        .game_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .map(|id| GameKey::new(systems::fixes_system(&job.system), id));
    let resolved = Resolver::with_database(database).resolve(key.as_ref());

    // ---- 2. core -----------------------------------------------------------
    let (core, core_choice) = choose_core(
        &job.system,
        resolved.settings.preferred_core.as_deref(),
        &home.cores(),
    )?;

    // ---- 3. firmware -------------------------------------------------------
    let system_dir = home.system();
    let missing: Vec<String> = resolved
        .settings
        .bios
        .iter()
        .filter(|requirement| !system_dir.join(&requirement.filename).is_file())
        .map(|requirement| requirement.filename.clone())
        .collect();
    if !missing.is_empty() {
        return Err(LaunchFailure::MissingBios {
            system_dir,
            files: missing,
        });
    }

    let prepared = Preparation {
        core,
        core_choice,
        fixes: resolved.explain(),
        credits: resolved.credits(),
        known_issues: resolved.settings.known_issues.clone(),
        compatibility: resolved
            .settings
            .compatibility
            .map(|rating| rating.label().to_string()),
        cloud_states: job.cloud_states,
    };
    if events
        .unbounded_send(LaunchEvent::Prepared(Box::new(prepared)))
        .is_err()
    {
        // The page is gone. Nothing downstream has a reader.
        return Ok(());
    }

    if cancelled.load(Ordering::SeqCst) {
        return Err(LaunchFailure::Cancelled);
    }

    // ---- 4. the image ------------------------------------------------------
    let cache = RomCache::open(home.roms(), CacheConfig::default()).map_err(as_failure)?;
    let request = RomRequest::new(
        job.rom_id.clone(),
        job.content_hash.clone(),
        job.size_bytes,
        job.file_name.clone(),
    );

    let sink: Arc<dyn emu_romfetch::ProgressSink> = {
        let events = events.clone();
        Arc::new(move |progress: &FetchProgress| {
            // The sink is called from the fetch thread and must not block, so
            // this is an unbounded send and nothing else.
            let _ = events.unbounded_send(LaunchEvent::Progress(progress.clone()));
        })
    };

    let loaded = cache
        .load(&request, Arc::new(transport), Arc::clone(&sink))
        .map_err(as_failure)?;

    match loaded {
        Loaded::Complete(cached) => {
            let _ = events.unbounded_send(LaunchEvent::Playable {
                path: cached.path().to_path_buf(),
                complete: true,
            });
            let _ = events.unbounded_send(LaunchEvent::Complete);
            // `cached` pins the entry against eviction; holding it until this
            // thread returns is what keeps the path valid for the handoff.
            drop(cached);
            Ok(())
        }
        Loaded::Progressive(rom) => {
            *rom_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&rom));

            // Parks until the head of the image is present. A disc boots from
            // its front, so this is minutes of a multi-gigabyte transfer
            // rather than all of it.
            rom.wait_for_launch().map_err(as_failure)?;
            let _ = events.unbounded_send(LaunchEvent::Playable {
                path: rom.path().to_path_buf(),
                complete: rom.is_complete(),
            });

            // Keep waiting: a transfer that fails *after* the game started is
            // exactly the case the player has to be told about, and the only
            // thread in a position to notice is this one.
            rom.wait_until_complete().map_err(as_failure)?;
            let _ = events.unbounded_send(LaunchEvent::Complete);
            Ok(())
        }
    }
}

/// Picks a core, or explains why none can be picked.
///
/// The fixes database's recommendation wins when that core is actually
/// installed; it is advisory, and a name for a core the user does not have is
/// worse than useless as a hard requirement.
fn choose_core(
    system: &RomSystem,
    preferred: Option<&str>,
    cores_dir: &std::path::Path,
) -> Result<(String, CoreChoice), LaunchFailure> {
    // A missing or unreadable directory is the same situation as an empty one
    // — the user has not installed a core — and gets the same answer.
    let installed: Vec<String> = libretro_host::discover_cores(cores_dir)
        .unwrap_or_default()
        .into_iter()
        .map(|core| core.short_name)
        .collect();

    let candidates = systems::core_candidates(system);

    if let Some(preferred) = preferred {
        if installed.iter().any(|name| name == preferred) {
            return Ok((preferred.to_string(), CoreChoice::Recommended));
        }
    }

    let mut usable = candidates
        .iter()
        .filter(|candidate| installed.iter().any(|name| name == *candidate));

    match usable.next() {
        Some(first) => {
            let choice = if usable.next().is_none() {
                CoreChoice::OnlyOne
            } else {
                CoreChoice::BestInstalled
            };
            Ok((first.to_string(), choice))
        }
        None => Err(LaunchFailure::NoCore {
            system: systems::label(system),
            cores_dir: cores_dir.to_path_buf(),
            suggestions: candidates.to_vec(),
        }),
    }
}

/// Turns a fetch failure into one the page can put words around.
///
/// The transport's own error is preserved by `emu_romfetch` rather than
/// flattened to a string precisely so it can be recovered here: "the server is
/// off" and "the server said 403" need different advice, and only the inner
/// [`ApiError`] knows which happened.
fn as_failure(error: emu_romfetch::Error) -> LaunchFailure {
    match error {
        emu_romfetch::Error::Transport { source, .. } => {
            if let Some(api) = source.downcast_ref::<ApiError>() {
                return match api {
                    ApiError::Transport(detail) => LaunchFailure::ServerUnreachable {
                        detail: detail.clone(),
                    },
                    ApiError::Status { status, message } => LaunchFailure::ServerRefused {
                        status: *status,
                        message: message.clone(),
                    },
                };
            }
            if source.downcast_ref::<TransportClosed>().is_some() {
                return LaunchFailure::Cancelled;
            }
            LaunchFailure::ServerUnreachable {
                detail: source.to_string(),
            }
        }
        emu_romfetch::Error::HashMismatch { file, .. } => LaunchFailure::HashMismatch { file },
        // A length that disagrees with the catalogue is the same class of
        // problem as a hash that does, and the same advice applies.
        emu_romfetch::Error::SizeMismatch { file, .. } => LaunchFailure::HashMismatch { file },
        emu_romfetch::Error::ShortRange { file, .. } => LaunchFailure::HashMismatch { file },
        emu_romfetch::Error::CacheTooSmall { needed, capacity } => {
            LaunchFailure::NotEnoughRoom { needed, capacity }
        }
        emu_romfetch::Error::Cancelled { .. } => LaunchFailure::Cancelled,
        // A wait that timed out is not a disk problem and must not be given a
        // disk problem's advice: nothing failed, bytes simply stopped coming.
        emu_romfetch::Error::ReadTimeout { file, .. } => LaunchFailure::Stalled { file },
        // Both of these are the *listing* being wrong rather than anything
        // local, and the remedy is on the server. Grouping them under the
        // generic storage failure would send the user to check their free
        // space over a malformed database row.
        bad @ (emu_romfetch::Error::BadContentHash(_) | emu_romfetch::Error::BadFileName(_)) => {
            LaunchFailure::BadCatalogue {
                detail: bad.to_string(),
            }
        }
        other => LaunchFailure::Storage {
            detail: other.to_string(),
        },
    }
}

/// Sizes as a person reads them. Binary units, because that is what a cache
/// cap and a disc image are both quoted in.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_core_directory_names_the_directory_and_some_cores() {
        let dir = std::env::temp_dir().join("streamit-rom-library-no-cores");
        let failure = choose_core(&RomSystem::Snes, None, &dir).unwrap_err();
        match &failure {
            LaunchFailure::NoCore {
                system,
                cores_dir,
                suggestions,
            } => {
                assert_eq!(system, "SNES");
                assert_eq!(cores_dir, &dir);
                assert!(suggestions.contains(&"snes9x"));
            }
            other => panic!("expected NoCore, got {other:?}"),
        }
        // The advice has to carry the path, or it is not advice.
        assert!(failure.advice().contains(&dir.display().to_string()));
    }

    /// A system this build has no core list for must not claim there is a core
    /// for it, and must not pretend to suggest one.
    #[test]
    fn an_unknown_system_suggests_nothing() {
        let dir = std::env::temp_dir().join("streamit-rom-library-no-cores");
        let failure =
            choose_core(&RomSystem::Other("neo_geo".to_string()), None, &dir).unwrap_err();
        match failure {
            LaunchFailure::NoCore { suggestions, .. } => assert!(suggestions.is_empty()),
            other => panic!("expected NoCore, got {other:?}"),
        }
    }

    #[test]
    fn a_refused_download_is_told_apart_from_an_unreachable_server() {
        let unreachable = as_failure(emu_romfetch::Error::Transport {
            rom_id: "r".to_string(),
            source: Box::new(ApiError::Transport("connection refused".to_string())),
        });
        assert!(matches!(
            unreachable,
            LaunchFailure::ServerUnreachable { .. }
        ));

        let refused = as_failure(emu_romfetch::Error::Transport {
            rom_id: "r".to_string(),
            source: Box::new(ApiError::Status {
                status: 403,
                message: "forbidden".to_string(),
            }),
        });
        match refused {
            LaunchFailure::ServerRefused { status, .. } => assert_eq!(status, 403),
            other => panic!("expected ServerRefused, got {other:?}"),
        }
        // A 403 gets the "sign in again" advice, not the generic one.
        assert!(refused_advice().contains("session"));
    }

    fn refused_advice() -> String {
        LaunchFailure::ServerRefused {
            status: 403,
            message: "forbidden".to_string(),
        }
        .advice()
    }

    #[test]
    fn a_corrupt_download_names_the_file_and_says_it_was_discarded() {
        let failure = as_failure(emu_romfetch::Error::HashMismatch {
            file: "Chrono Trigger.sfc".to_string(),
            expected: "a".repeat(64),
            actual: "b".repeat(64),
        });
        let advice = failure.advice();
        assert!(advice.contains("Chrono Trigger.sfc"));
        assert!(advice.contains("thrown away"));
    }

    #[test]
    fn sizes_read_the_way_a_disc_image_is_quoted() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(4 << 20), "4.0 MB");
        assert_eq!(human_bytes(6 * (1 << 30)), "6.0 GB");
        assert_eq!(human_bytes(32 * (1 << 30)), "32 GB");
    }
}
