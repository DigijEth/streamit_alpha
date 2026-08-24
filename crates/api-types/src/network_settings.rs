//! Remote-access / listener settings — the wire shape behind
//! `GET|PATCH /api/v1/admin/settings/network` and the setup wizard's
//! "Remote access" step.
//!
//! Why these live in the database at all when `config::ServerConfig`
//! already has a `port` and a `mode`: the config file/env layer is resolved
//! before the process starts listening and is not writable from the admin
//! UI (it may not even be a file — `STREAMIT_SERVER__PORT` is just as
//! valid). The user-facing promise for this step is "you only have to say
//! what port to use", which means the wizard has to be able to *persist* a
//! choice. So these are stored as `app_settings` overrides that win over
//! config at startup, the same database-beats-config precedence the
//! provider credentials already use (`plugin_api::providers`).
//!
//! What they deliberately do **not** do is take effect on the running
//! process. Re-binding a live listener to a different port mid-flight would
//! drop every in-progress stream and every admin request — including the
//! one that made the change. [`NetworkSettingsResponse::restart_required`]
//! reports the divergence instead, and the UI says so plainly rather than
//! implying an instant switch.

use serde::{Deserialize, Serialize};

/// The port a fresh install listens on when neither the database nor the
/// config layer says otherwise. Matches `config::ServerConfig::default`.
pub const DEFAULT_SERVER_PORT: u16 = 8080;

/// The stored (i.e. changeable) half of the network configuration, already
/// resolved against the config/env layer server-side so a caller never
/// reimplements the precedence rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSettings {
    /// Whether this server should bind for reachability beyond the LAN on
    /// its next start: TLS enforced on the listener plus a best-effort
    /// UPnP/NAT-PMP port-mapping request to the router. `false` (the
    /// default) is plain-HTTP LAN-only.
    ///
    /// Note this is a *request*, not a guarantee: `main.rs` downgrades it
    /// back to local when no admin account has a password (binding an
    /// unauthenticated server to the internet must never happen silently),
    /// and a router that refuses or ignores the port-map request leaves the
    /// server unreachable from outside until someone forwards the port by
    /// hand. [`NetworkSettingsResponse::remote_access_active`] reports what
    /// actually happened.
    pub remote_access_enabled: bool,

    /// TCP port for the HTTP(S) listener, and the port advertised over
    /// mDNS.
    pub port: u16,

    /// Optional DDNS/public hostname (e.g. `myhouse.duckdns.org`) for
    /// display and for a client to connect back to from outside the LAN.
    /// `""` means unset — the same "empty string is the absence" convention
    /// [`crate::StreamingSettings::default_audio_language`] uses, rather
    /// than a nested `Option<Option<String>>` that no JSON caller can patch
    /// unambiguously.
    pub public_hostname: String,
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            remote_access_enabled: false,
            port: DEFAULT_SERVER_PORT,
            public_hostname: String::new(),
        }
    }
}

/// Sparse update: `None` leaves that field at its current value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateNetworkSettingsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_access_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_hostname: Option<String>,
}

impl UpdateNetworkSettingsRequest {
    /// Merges this patch onto `current`. Lives here, next to the DTO, for
    /// the same reason
    /// [`crate::UpdateStreamingSettingsRequest::apply_to`] does: the server
    /// applies it and the client previews it from the same function, so the
    /// two can't disagree about what a sparse patch means.
    pub fn apply_to(&self, current: &NetworkSettings) -> NetworkSettings {
        NetworkSettings {
            remote_access_enabled: self
                .remote_access_enabled
                .unwrap_or(current.remote_access_enabled),
            port: self.port.unwrap_or(current.port),
            public_hostname: self
                .public_hostname
                .clone()
                .unwrap_or_else(|| current.public_hostname.clone()),
        }
    }
}

/// What `GET|PATCH /admin/settings/network` returns: the stored settings
/// plus the read-only facts about the process that is actually running, so
/// the UI can tell "what you asked for" apart from "what is in effect"
/// without a second endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSettingsResponse {
    pub settings: NetworkSettings,

    /// The port this process is bound to right now.
    pub active_port: u16,

    /// Whether this process actually bound in external (TLS + port-mapping)
    /// mode. Can be `false` while `settings.remote_access_enabled` is
    /// `true` — see that field's doc comment for the two ways that happens.
    pub remote_access_active: bool,

    /// SHA-256 fingerprint of the server's TLS certificate, uppercase hex,
    /// colon-separated (`"AB:CD:…"`) — the exact string a client shows when
    /// it pins this server on first connection, so an operator can compare
    /// the two out of band. `None` only if the certificate could not be
    /// read or generated.
    pub certificate_fingerprint: Option<String>,

    /// `true` when the stored settings differ from what this process is
    /// running, i.e. a restart is needed for them to take effect. Computed
    /// server-side so the UI can't get the comparison wrong.
    pub restart_required: bool,
}
