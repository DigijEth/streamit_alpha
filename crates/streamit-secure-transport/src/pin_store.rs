//! Client side: the persisted "servers I have seen before" file — this
//! design's `~/.ssh/known_hosts`.
//!
//! The file is JSON rather than a binary or line-oriented format for one
//! reason: when a user hits a fingerprint mismatch, the support answer is
//! "open this file and look" / "delete this one entry". That has to be doable
//! without a tool.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::error::TransportError;
use crate::fingerprint::Fingerprint;
use crate::persist::{read_optional, write_atomically};

/// Default file name for the pin store inside a client data directory.
pub const PIN_STORE_FILE_NAME: &str = "known_servers.json";

/// Bumped only if the on-disk shape changes incompatibly. An unknown (higher)
/// version is refused rather than reinterpreted — misreading a pin file is a
/// security failure, not a compatibility inconvenience.
const CURRENT_VERSION: u32 = 1;

/// A pin store shared between the app and the TLS verifier that writes to it.
///
/// `Mutex` rather than `RwLock` because the write path (recording a
/// first-use pin) has to be exclusive and the read path runs once per
/// handshake — there is no contention worth optimising, and a `Mutex` makes
/// "check the pin and record it" a single uninterruptible step, which
/// matters: two concurrent first connections must not both decide they are
/// the first.
pub type SharedPinStore = Arc<Mutex<PinStore>>;

/// One trusted server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedServer {
    /// The fingerprint this server must keep presenting.
    pub fingerprint: Fingerprint,

    /// When the pin was first established (or last deliberately re-pinned).
    /// Shown in a "trusted since" column; also the thing to look at when a
    /// user asks "when did I connect to this?".
    #[serde(with = "time::serde::rfc3339")]
    pub first_pinned_at: OffsetDateTime,

    /// Last successful verification against this pin.
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen_at: OffsetDateTime,

    /// Optional human label ("Living room server"), purely for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PinFile {
    version: u32,
    servers: BTreeMap<String, PinnedServer>,
}

/// The client's set of pinned servers, backed by a JSON file.
#[derive(Debug)]
pub struct PinStore {
    path: PathBuf,
    servers: BTreeMap<String, PinnedServer>,
}

impl PinStore {
    /// Loads the store at `path`, treating a missing file as an empty store
    /// (that is a first run, not an error). A *malformed* file is an error:
    /// see [`TransportError::MalformedPinStore`] for why it is never reset
    /// automatically.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, TransportError> {
        let path = path.into();

        let Some(bytes) = read_optional(&path)? else {
            return Ok(Self {
                path,
                servers: BTreeMap::new(),
            });
        };

        let parsed: PinFile =
            serde_json::from_slice(&bytes).map_err(|e| TransportError::MalformedPinStore {
                path: path.clone(),
                detail: e.to_string(),
            })?;

        if parsed.version > CURRENT_VERSION {
            return Err(TransportError::MalformedPinStore {
                path,
                detail: format!(
                    "written by a newer version of StreamIt (format {}, this build understands \
                     up to {CURRENT_VERSION})",
                    parsed.version
                ),
            });
        }

        Ok(Self {
            path,
            servers: parsed.servers,
        })
    }

    /// An in-memory store bound to `path` that has not been read from disk.
    /// Only useful in tests and for a deliberate "start from nothing" flow.
    pub fn empty(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            servers: BTreeMap::new(),
        }
    }

    /// Writes the store back out atomically.
    pub fn save(&self) -> Result<(), TransportError> {
        let file = PinFile {
            version: CURRENT_VERSION,
            // Cloning here rather than borrowing keeps `save(&self)` — the
            // verifier holds this behind a mutex and a `&mut self` save would
            // force an awkward lock upgrade at the exact moment it is holding
            // the lock for the pin decision.
            servers: self.servers.clone(),
        };
        let json = serde_json::to_vec_pretty(&file).expect("PinFile is always serializable");
        write_atomically(&self.path, &json, true)
    }

    /// Wraps this store for sharing with a [`crate::TofuVerifier`].
    pub fn shared(self) -> SharedPinStore {
        Arc::new(Mutex::new(self))
    }

    /// Where this store is persisted.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The pin recorded for `server_id`, if any.
    pub fn get(&self, server_id: &str) -> Option<&PinnedServer> {
        self.servers.get(&normalize_server_id(server_id))
    }

    /// Every pinned server, ordered by id — for a "trusted servers" settings
    /// screen.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &PinnedServer)> {
        self.servers.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Number of pinned servers.
    pub fn len(&self) -> usize {
        self.servers.len()
    }

    /// Whether anything is pinned.
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// Records a first-use pin. Returns `false` (changing nothing) if this
    /// server is already pinned — replacing an existing pin is
    /// [`Self::repin`]'s job and must be a separate, deliberate call.
    pub fn pin(&mut self, server_id: &str, fingerprint: Fingerprint) -> bool {
        let key = normalize_server_id(server_id);
        if self.servers.contains_key(&key) {
            return false;
        }
        let now = OffsetDateTime::now_utc();
        self.servers.insert(
            key,
            PinnedServer {
                fingerprint,
                first_pinned_at: now,
                last_seen_at: now,
                label: None,
            },
        );
        true
    }

    /// Replaces the pin for `server_id` after a mismatch the user explicitly
    /// accepted.
    ///
    /// Nothing in this crate calls this. It is reachable only from a UI path
    /// where a human read the two fingerprints and said yes — which is the
    /// entire security value of TOFU after the first connection.
    pub fn repin(&mut self, server_id: &str, fingerprint: Fingerprint) {
        let key = normalize_server_id(server_id);
        let now = OffsetDateTime::now_utc();
        let label = self.servers.get(&key).and_then(|s| s.label.clone());
        self.servers.insert(
            key,
            PinnedServer {
                fingerprint,
                first_pinned_at: now,
                last_seen_at: now,
                label,
            },
        );
    }

    /// Updates `last_seen_at`. Returns whether anything changed, so the
    /// verifier can avoid rewriting the file on every single handshake.
    pub fn touch(&mut self, server_id: &str) -> bool {
        let key = normalize_server_id(server_id);
        let Some(entry) = self.servers.get_mut(&key) else {
            return false;
        };
        let now = OffsetDateTime::now_utc();
        // One-hour granularity: `last_seen_at` is informational, and writing
        // the pin file on every request would be pointless disk churn on a
        // client that opens many connections while streaming.
        if now - entry.last_seen_at < time::Duration::hours(1) {
            return false;
        }
        entry.last_seen_at = now;
        true
    }

    /// Sets (or clears) the display label for a pinned server.
    pub fn set_label(&mut self, server_id: &str, label: Option<String>) -> bool {
        let key = normalize_server_id(server_id);
        match self.servers.get_mut(&key) {
            Some(entry) => {
                entry.label = label;
                true
            }
            None => false,
        }
    }

    /// Drops a pin entirely — "forget this server". The next connection to it
    /// is a first connection again, with all the first-connection risk that
    /// implies.
    pub fn forget(&mut self, server_id: &str) -> bool {
        self.servers
            .remove(&normalize_server_id(server_id))
            .is_some()
    }
}

/// Canonical key for a server in the pin store.
///
/// Lowercased and trimmed, nothing more. The *caller* decides what a server
/// id is, and the choice matters: prefer a stable server-assigned identifier
/// (the UUID the server already advertises over mDNS) over an address, so
/// that a server keeping its key but moving from `192.168.1.20:8443` to
/// `10.0.0.5:8443` — DHCP, a different network, the user's own VPN — is still
/// recognised as the same server rather than prompting a fresh
/// trust-on-first-use. Falling back to `host:port` is acceptable but has
/// exactly that weakness.
pub fn normalize_server_id(server_id: &str) -> String {
    server_id.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(seed: &[u8]) -> Fingerprint {
        Fingerprint::of_der(seed)
    }

    #[test]
    fn a_missing_file_loads_as_an_empty_store() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = PinStore::load(dir.path().join(PIN_STORE_FILE_NAME)).expect("load");

        assert!(store.is_empty());
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn pins_round_trip_through_disk() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(PIN_STORE_FILE_NAME);

        let mut store = PinStore::load(&path).expect("load");
        assert!(store.pin("server-a", fp(b"a")));
        assert!(store.pin("server-b", fp(b"b")));
        store.set_label("server-a", Some("Living room".to_string()));
        store.save().expect("save");

        let reloaded = PinStore::load(&path).expect("reload");
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded.get("server-a").expect("a").fingerprint, fp(b"a"));
        assert_eq!(
            reloaded.get("server-a").expect("a").label.as_deref(),
            Some("Living room")
        );
        assert_eq!(reloaded.get("server-b").expect("b").fingerprint, fp(b"b"));
        assert!(reloaded.get("server-c").is_none());
    }

    #[test]
    fn pin_never_silently_overwrites_but_repin_does() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut store = PinStore::empty(dir.path().join(PIN_STORE_FILE_NAME));

        assert!(store.pin("s", fp(b"original")));
        assert!(
            !store.pin("s", fp(b"attacker")),
            "a second pin() must not replace an existing pin"
        );
        assert_eq!(store.get("s").expect("s").fingerprint, fp(b"original"));

        store.repin("s", fp(b"new after deliberate approval"));
        assert_eq!(
            store.get("s").expect("s").fingerprint,
            fp(b"new after deliberate approval")
        );
    }

    #[test]
    fn repin_keeps_the_user_assigned_label() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut store = PinStore::empty(dir.path().join(PIN_STORE_FILE_NAME));
        store.pin("s", fp(b"one"));
        store.set_label("s", Some("Attic".to_string()));

        store.repin("s", fp(b"two"));

        assert_eq!(store.get("s").expect("s").label.as_deref(), Some("Attic"));
    }

    #[test]
    fn server_ids_are_case_insensitive_and_trimmed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut store = PinStore::empty(dir.path().join(PIN_STORE_FILE_NAME));

        store.pin("  Media.Local:8443 ", fp(b"x"));

        assert_eq!(store.get("media.local:8443").expect("hit").fingerprint, fp(b"x"));
        assert!(!store.pin("MEDIA.LOCAL:8443", fp(b"y")));
    }

    #[test]
    fn forget_removes_the_pin() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut store = PinStore::empty(dir.path().join(PIN_STORE_FILE_NAME));
        store.pin("s", fp(b"x"));

        assert!(store.forget("s"));
        assert!(store.get("s").is_none());
        assert!(!store.forget("s"), "forgetting twice reports nothing removed");
    }

    #[test]
    fn a_corrupt_file_is_an_error_rather_than_a_silent_reset() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(PIN_STORE_FILE_NAME);
        std::fs::write(&path, b"{ not json").expect("write junk");

        assert!(matches!(
            PinStore::load(&path),
            Err(TransportError::MalformedPinStore { .. })
        ));
    }

    #[test]
    fn a_file_from_a_newer_format_version_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(PIN_STORE_FILE_NAME);
        std::fs::write(&path, br#"{"version":99,"servers":{}}"#).expect("write");

        assert!(matches!(
            PinStore::load(&path),
            Err(TransportError::MalformedPinStore { .. })
        ));
    }

    #[test]
    fn the_saved_file_is_readable_json_a_human_can_edit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(PIN_STORE_FILE_NAME);
        let mut store = PinStore::empty(&path);
        let fingerprint = fp(b"readable");
        store.pin("media.local:8443", fingerprint);
        store.save().expect("save");

        let text = std::fs::read_to_string(&path).expect("read back");

        assert!(text.contains("media.local:8443"));
        assert!(
            text.contains(&fingerprint.to_string()),
            "the fingerprint must appear in the same form the UI shows"
        );
    }
}
