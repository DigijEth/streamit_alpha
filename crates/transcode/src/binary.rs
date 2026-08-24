//! Locating the `ffmpeg`/`ffprobe` binaries.
//!
//! Per the locked decision in `PHASE1_DESIGN.md` ("FFmpeg/ffprobe: shelled
//! out to as external subprocesses, never linked in-process"), this crate
//! never links libav*. It only needs to know *where* the two CLI binaries
//! live: `FFMPEG_PATH`/`FFPROBE_PATH` env vars if set, otherwise it falls
//! back to `"ffmpeg"`/`"ffprobe"` resolved via `PATH` by the OS when the
//! child process is spawned.

use std::env;

const FFMPEG_ENV_VAR: &str = "FFMPEG_PATH";
const FFPROBE_ENV_VAR: &str = "FFPROBE_PATH";

/// Resolve the `ffmpeg` binary path: `FFMPEG_PATH` env var if set and
/// non-empty, else the literal `"ffmpeg"` (resolved via `PATH` at spawn time).
pub fn ffmpeg_path() -> String {
    resolve(FFMPEG_ENV_VAR, "ffmpeg")
}

/// Resolve the `ffprobe` binary path: `FFPROBE_PATH` env var if set and
/// non-empty, else the literal `"ffprobe"` (resolved via `PATH` at spawn time).
pub fn ffprobe_path() -> String {
    resolve(FFPROBE_ENV_VAR, "ffprobe")
}

fn resolve(env_var: &str, default: &str) -> String {
    match env::var(env_var) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => default.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // env::set_var/remove_var affect the whole process, so these two tests
    // share one test function to avoid racing each other under the default
    // multi-threaded test runner.
    #[test]
    fn falls_back_to_path_when_env_unset_and_honors_env_when_set() {
        unsafe {
            env::remove_var(FFMPEG_ENV_VAR);
            env::remove_var(FFPROBE_ENV_VAR);
        }
        assert_eq!(ffmpeg_path(), "ffmpeg");
        assert_eq!(ffprobe_path(), "ffprobe");

        unsafe {
            env::set_var(FFMPEG_ENV_VAR, "/opt/custom/ffmpeg");
            env::set_var(FFPROBE_ENV_VAR, "/opt/custom/ffprobe");
        }
        assert_eq!(ffmpeg_path(), "/opt/custom/ffmpeg");
        assert_eq!(ffprobe_path(), "/opt/custom/ffprobe");

        unsafe {
            env::remove_var(FFMPEG_ENV_VAR);
            env::remove_var(FFPROBE_ENV_VAR);
        }
    }
}

/// Build a [`tokio::process::Command`] for one of our helper binaries with
/// its console window suppressed on Windows.
///
/// **Always use this instead of `Command::new` for ffmpeg/ffprobe/fpcalc.**
/// On Windows a child process gets its own console window by default, and
/// `streamit_server.exe` is built with `#![windows_subsystem = "windows"]`
/// (no console of its own) — so every spawn *creates* a new one that
/// flashes up on screen. That is invisible during a one-off transcode but
/// unmissable during a library scan, which spawns `ffprobe` once per file
/// and the analysis helpers once per item: the user sees a storm of shell
/// windows popping open and closing.
///
/// `CREATE_NO_WINDOW` (0x0800_0000) is the documented fix: the child still
/// runs normally and its piped stdout/stderr still work, it just never
/// allocates a console. No-op on every other platform, which has no such
/// behaviour to suppress.
pub fn command(program: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(windows)]
    {
        // 0x0800_0000 = CREATE_NO_WINDOW. Spelled literally rather than
        // pulling in the `windows`/`winapi` crate for a single constant.
        // `tokio::process::Command` has its own inherent `creation_flags`
        // on Windows, so no `std::os::windows::process::CommandExt`
        // import is needed (and adding one just warns as unused).
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}
