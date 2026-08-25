//! Where the running server records what it actually bound.
//!
//! # Why a file
//!
//! The listener port is not in the config file — an administrator sets it in
//! the settings page and it lives in the database — so anything that wants to
//! *reach* the server has to learn the port from the server itself.
//!
//! Passing it in-process is not enough. The tray and the server can end up in
//! different processes: installing the optional Windows Service and also
//! launching the app normally leaves two instances, and only one of them can
//! hold the port. The other fails to bind, so it never learns the real port
//! and its tray offers a link to whatever the config file happened to say —
//! which is how "Open Web UI" ended up opening `:8080` while the server was
//! serving on `:8585`.
//!
//! So whichever instance successfully binds writes this file, and any tray —
//! in that process or another — reads it. It is written next to the database
//! and the logs, under the data directory, because that is the one location
//! every instance already agrees on.
//!
//! The file is a cache of a live fact, never a source of truth: it is
//! rewritten on every successful bind, and a stale one only ever costs a
//! wrong link, never a wrong bind.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// What the running server is actually serving on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    /// The port actually bound, which may differ from `config.server.port`.
    pub port: u16,
    /// Whether it is being served over TLS — external mode falls back to
    /// plain local HTTP when no admin password is set, so this is what was
    /// really used rather than what was asked for.
    pub tls: bool,
    /// The configured bind host, kept so a reader can tell a bind-all
    /// (`0.0.0.0`) from a specific address.
    pub host: String,
    /// The process that wrote this, so a reader can tell whether the writer
    /// is still alive.
    pub pid: u32,
}

/// `<data_dir>/runtime.json` — beside the database and the logs.
pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("runtime.json")
}

/// Records what was bound. Failure is logged and ignored: not being able to
/// write a convenience file is never a reason to fail a server that has
/// already bound its listener successfully.
pub fn write(data_dir: &Path, info: &RuntimeInfo) {
    let target = path(data_dir);
    let encoded = match serde_json::to_vec_pretty(info) {
        Ok(encoded) => encoded,
        Err(error) => {
            tracing::warn!(%error, "could not encode the runtime info file");
            return;
        }
    };
    if let Err(error) = std::fs::write(&target, encoded) {
        tracing::warn!(path = %target.display(), %error, "could not write the runtime info file");
    }
}

/// Reads what a running server last recorded, if anything.
///
/// Returns `None` when the file is absent or unreadable — both ordinary on a
/// first run, and neither worth an error.
pub fn read(data_dir: &Path) -> Option<RuntimeInfo> {
    let raw = std::fs::read(path(data_dir)).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Reads the file and confirms something is actually listening on the port it
/// names.
///
/// A stale file — left by an instance that has since exited — would otherwise
/// send a tray to a dead port, which looks exactly like the bug this whole
/// module exists to fix. One loopback connect settles it, and the short
/// timeout keeps a menu click from hanging on it.
pub fn read_live(data_dir: &Path) -> Option<RuntimeInfo> {
    let info = read(data_dir)?;
    let address = format!("127.0.0.1:{}", info.port);
    let address = address.parse().ok()?;
    TcpStream::connect_timeout(&address, Duration::from_millis(250))
        .ok()
        .map(|_| info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_file_reads_back_identically() {
        let dir = std::env::temp_dir().join("streamit-runtime-info-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");

        let info = RuntimeInfo {
            port: 8585,
            tls: false,
            host: "0.0.0.0".to_string(),
            pid: std::process::id(),
        };
        write(&dir, &info);
        assert_eq!(read(&dir).as_ref(), Some(&info));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A missing file is the ordinary first-run state, not an error.
    #[test]
    fn a_missing_file_is_simply_absent() {
        let dir = std::env::temp_dir().join("streamit-runtime-info-missing");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read(&dir), None);
    }
}
