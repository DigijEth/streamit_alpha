//! XBCL's shared foundation, used by every console core.
//!
//! See `docs/XBCL_DESIGN.md`. This crate holds what the Xbox, Xbox 360 and
//! Xbox One / Series cores all need, so it is written once:
//!
//! - [`detect`]: which console a game is for, from its first bytes or the
//!   files in its folder, so the right core runs it.
//! - [`handles`]: the NT-style kernel handle table.
//! - [`pe`]: reading Windows PE executables: headers, imports, and laying the
//!   image out in memory with relocations applied. Never runs anything.
//! - [`xbe`]: reading original Xbox executables: header, sections and the
//!   kernel imports (by ordinal). Never runs anything.
//! - [`vfs`]: console drive letters mapped to host folders, with writes sent
//!   to an overlay so the game folder is never modified.
//! - [`Core`]: the interface every console core provides.

pub mod detect;
pub mod fatx;
pub mod handles;
pub mod package;
pub mod pe;
pub mod qcow2;
pub mod vfs;
pub mod xbe;
pub mod xiso;

use std::path::Path;

pub use detect::{detect_header, detect_path, Console, Detected, Evidence};

/// One audio buffer a core produced: interleaved 16-bit samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

/// One picture a core produced: tightly packed 32-bit RGBA, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The gamepad state a core is given each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PadState {
    /// Bit set of the buttons currently held.
    pub buttons: u32,
    pub left_stick: (i16, i16),
    pub right_stick: (i16, i16),
    pub left_trigger: u8,
    pub right_trigger: u8,
}

/// Why a core couldn't load or run a game.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("this core does not run {0}")]
    WrongConsole(&'static str),
    #[error("couldn't read the game: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Unsupported(String),
}

/// The interface every console core provides. The caller picks the core from
/// [`detect_path`], then drives it one frame at a time.
pub trait Core: Send {
    /// Which console this core runs.
    fn console(&self) -> Console;

    /// Loads the game at `game` (a file or folder). Nothing runs yet.
    fn load(&mut self, game: &Path) -> Result<(), CoreError>;

    /// Runs the game until it has the next frame, given the current input.
    /// `Ok(None)` when the game has ended.
    fn run_frame(&mut self, input: &PadState) -> Result<Option<(Frame, Vec<AudioBuffer>)>, CoreError>;
}

/// Checks a game is for the console a core runs, as a core's `load` should
/// before doing anything else.
pub fn expect_console(game: &Path, expected: Console) -> Result<(), CoreError> {
    match detect_path(game) {
        Some(found) if found.console == expected => Ok(()),
        Some(found) => Err(CoreError::WrongConsole(found.console.name())),
        None => Err(CoreError::Unsupported(format!("{} is not a recognised {} game", game.display(), expected.name()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl Core for Fake {
        fn console(&self) -> Console {
            Console::Xbox
        }
        fn load(&mut self, game: &Path) -> Result<(), CoreError> {
            expect_console(game, Console::Xbox)
        }
        fn run_frame(&mut self, _input: &PadState) -> Result<Option<(Frame, Vec<AudioBuffer>)>, CoreError> {
            Ok(None)
        }
    }

    #[test]
    fn a_core_refuses_a_game_for_another_console() {
        let dir = tempfile::tempdir().unwrap();
        let xex = dir.path().join("game.xex");
        std::fs::write(&xex, b"XEX2....").unwrap();
        let mut core = Fake;
        assert!(matches!(core.load(&xex), Err(CoreError::WrongConsole("Xbox 360"))));

        let xbe = dir.path().join("game.xbe");
        std::fs::write(&xbe, b"XBEH....").unwrap();
        assert!(core.load(&xbe).is_ok());

        let junk = dir.path().join("junk.bin");
        std::fs::write(&junk, b"nope").unwrap();
        assert!(matches!(core.load(&junk), Err(CoreError::Unsupported(_))));
        assert!(core.run_frame(&PadState::default()).unwrap().is_none());
    }
}
