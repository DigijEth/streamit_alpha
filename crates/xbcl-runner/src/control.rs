//! The debug console's log and the hook that lets another program (Claude, a script) read it and
//! change settings while the player runs.
//!
//! Both are plain files beside the program, so anything that can read and write files can use them:
//!
//! - `xbcl-debug.log`: every console line is appended here as it happens (and shown in the
//!   settings box's Console tab).
//! - `xbcl-command.txt`: write one command per line; the player reads and empties it about four
//!   times a second and answers in the log. Commands:
//!
//! ```text
//! set <key>=<value>     change a setting right now (same names as xbcl-video.ini)
//! save                  write the settings to xbcl-video.ini
//! get                   print every setting in the log
//! screenshot <file>     save the current picture as a PNG
//! restart               save and relaunch the player
//! log <text>            add a line to the log (to mark a moment)
//! ```
//!
//! This module has no Windows code, so the log and the command parser are tested everywhere.

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

/// One thing the hook can be asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Set(String, String),
    Save,
    Get,
    Screenshot(String),
    Restart,
    Log(String),
    /// Report where every game thread is executing (pauses each for a moment).
    Threads,
}

pub fn parse_command(line: &str) -> Result<Option<Command>, String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let (word, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(w, r)| (w, r.trim()));
    Ok(Some(match word {
        "set" => {
            let (k, v) = rest.split_once('=').ok_or("set needs key=value")?;
            Command::Set(k.trim().to_string(), v.trim().to_string())
        }
        "save" => Command::Save,
        "get" => Command::Get,
        "screenshot" if !rest.is_empty() => Command::Screenshot(rest.to_string()),
        "screenshot" => return Err("screenshot needs a file name".into()),
        "restart" => Command::Restart,
        "threads" => Command::Threads,
        "log" => Command::Log(rest.to_string()),
        other => return Err(format!("unknown command \"{other}\"")),
    }))
}

struct Log {
    lines: VecDeque<String>,
    /// Counts every line ever added, so a viewer can tell whether anything is new.
    total: u64,
    started: Instant,
    file: Option<PathBuf>,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);
const KEEP: usize = 2000;

fn with_log<R>(f: impl FnOnce(&mut Log) -> R) -> R {
    let mut g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let log = g.get_or_insert_with(|| Log {
        lines: VecDeque::new(),
        total: 0,
        started: Instant::now(),
        file: Some(crate::settings::home_dir().join("xbcl-debug.log")),
    });
    f(log)
}

/// Adds a line to the debug console (and the log file).
pub fn log(text: &str) {
    with_log(|l| {
        let line = format!("[{:8.3}] {text}", l.started.elapsed().as_secs_f64());
        if let Some(path) = &l.file {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{line}");
            }
        }
        if l.lines.len() == KEEP {
            l.lines.pop_front();
        }
        l.lines.push_back(line);
        l.total += 1;
    });
}

/// How many lines have ever been logged.
pub fn log_count() -> u64 {
    with_log(|l| l.total)
}

/// The most recent `n` lines, oldest first.
pub fn log_tail(n: usize) -> Vec<String> {
    with_log(|l| l.lines.iter().skip(l.lines.len().saturating_sub(n)).cloned().collect())
}

/// The whole kept log as one text (what Copy and Save use).
pub fn log_text() -> String {
    with_log(|l| l.lines.iter().cloned().collect::<Vec<_>>().join("\n"))
}

pub fn log_clear() {
    with_log(|l| l.lines.clear());
}

static SAMPLE_REQUEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks the runner to report where each game thread is (done on its next statistics tick).
pub fn request_sample() {
    SAMPLE_REQUEST.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn take_sample_request() -> bool {
    SAMPLE_REQUEST.swap(false, std::sync::atomic::Ordering::SeqCst)
}

/// Where the hook's command file is.
pub fn command_path() -> PathBuf {
    crate::settings::home_dir().join("xbcl-command.txt")
}

/// Takes the commands waiting in the hook file (emptying it); bad lines are reported in the log.
pub fn take_commands() -> Vec<Command> {
    let path = command_path();
    let Ok(text) = std::fs::read_to_string(&path) else { return Vec::new() };
    if text.trim().is_empty() {
        return Vec::new();
    }
    let _ = std::fs::write(&path, "");
    let mut out = Vec::new();
    for line in text.lines() {
        match parse_command(line) {
            Ok(Some(c)) => out.push(c),
            Ok(None) => {}
            Err(e) => log(&format!("command \"{}\": {e}", line.trim())),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse() {
        assert_eq!(parse_command("set filter=sharp").unwrap(), Some(Command::Set("filter".into(), "sharp".into())));
        assert_eq!(parse_command("  save ").unwrap(), Some(Command::Save));
        assert_eq!(parse_command("screenshot C:\\x\\a.png").unwrap(), Some(Command::Screenshot("C:\\x\\a.png".into())));
        assert_eq!(parse_command("log hello there").unwrap(), Some(Command::Log("hello there".into())));
        assert_eq!(parse_command("# a comment").unwrap(), None);
        assert!(parse_command("set nothing").is_err());
        assert!(parse_command("dance").is_err());
        assert!(parse_command("screenshot").is_err());
    }

    #[test]
    fn the_log_keeps_recent_lines_in_order() {
        log_clear();
        let before = log_count();
        log("one");
        log("two");
        assert_eq!(log_count(), before + 2);
        let tail = log_tail(2);
        assert!(tail[0].ends_with("one") && tail[1].ends_with("two"));
        assert!(log_text().contains("two"));
    }
}
