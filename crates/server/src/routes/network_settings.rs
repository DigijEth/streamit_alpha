//! `/api/v1/admin/settings/network` — the listener port, the remote-access
//! opt-in, and the TLS certificate fingerprint clients pin.
//!
//! This is the endpoint behind the setup wizard's "Remote access" step,
//! whose user-facing promise is that the operator only has to say what port
//! to use. Delivering that means three things have to be true, and each one
//! is why a piece of this module exists:
//!
//! 1. **The choice has to persist somewhere writable.**
//!    `config::ServerConfig::port`/`mode` are resolved from a file or
//!    environment variables before the process starts listening and cannot
//!    be written back from an HTTP handler (there may not even be a file —
//!    `STREAMIT_SERVER__PORT` is just as valid a source). So the choice is
//!    stored as `app_settings` rows and *overrides* config at bind time —
//!    database-beats-config, the same precedence the provider credentials
//!    already use. [`resolve_network_settings`] is the single place that
//!    merge happens; `main.rs` calls it at startup and these handlers call
//!    it per request, so startup and the UI can never disagree about what
//!    the stored settings mean.
//!
//! 2. **The user must not be told it took effect when it didn't.** Nothing
//!    here re-binds the running listener. Doing so would drop every
//!    in-progress stream and the very admin request that asked for the
//!    change. [`api_types::NetworkSettingsResponse::restart_required`] is
//!    computed from `AppState::bound_port`/`effective_server_mode` — what
//!    this process is genuinely doing — rather than from the config, so a
//!    pending change is always visible as pending.
//!
//! 3. **The fingerprint shown here must be the one clients actually pin.**
//!    It is read through `streamit_secure_transport::ServerIdentity`, the
//!    same type that produces `<data_dir>/tls/{cert,key}.pem` and the same
//!    `Fingerprint` formatting (`"AB:CD:…"`) the client's pin store
//!    records. Recomputing a SHA-256 by hand here would have been fewer
//!    lines and one silent formatting divergence away from an operator
//!    comparing two strings that can never match.
//!
//! Deliberately *not* here: any claim about NAT traversal. Enabling remote
//! access makes the server attempt a UPnP/NAT-PMP port map
//! (`net_setup::upnp`) and nothing more; a router with UPnP disabled leaves
//! the port closed until a human forwards it. `remote_access_active` on the
//! response reports what actually happened rather than what was asked for,
//! and the wizard's copy says so in as many words.

use axum::extract::State;
use axum::Json;

use api_types::{NetworkSettings, NetworkSettingsResponse, UpdateNetworkSettingsRequest};
use config::{AppConfig, ServerMode};
use storage::{NetworkOverrides, NetworkSettingsRepository, StreamitStorage};

use plugin_api::AppState;

use crate::auth::AdminUser;
use crate::error::ApiError;

/// Merges the stored `network.*` overrides onto the config layer. The one
/// place that precedence is expressed — `main.rs` reads through this at
/// startup to decide what to bind, and the handlers below read through it
/// to report what is stored, so "what the wizard saved" and "what the
/// server will do on next boot" are the same computation.
///
/// Takes `&StreamitStorage` rather than `&AppState` precisely so startup
/// can call it: at that point the config and the database exist but
/// `AppState` does not yet.
pub async fn resolve_network_settings(
    storage: &StreamitStorage,
    config: &AppConfig,
) -> Result<NetworkSettings, storage::StorageError> {
    let overrides = storage.get_network_overrides().await?;
    Ok(NetworkSettings {
        remote_access_enabled: overrides
            .remote_access_enabled
            .unwrap_or(config.server.mode == ServerMode::External),
        port: overrides.port.unwrap_or(config.server.port),
        public_hostname: overrides
            .public_hostname
            .or_else(|| config.server.public_hostname.clone())
            .unwrap_or_default(),
    })
}

/// `GET /api/v1/admin/settings/network`.
pub async fn get_network_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<NetworkSettingsResponse>, ApiError> {
    Ok(Json(build_response(&state).await?))
}

/// `PATCH /api/v1/admin/settings/network` — sparse; `None` leaves that
/// field alone. Returns the same shape as the `GET`, so the caller sees
/// immediately whether the change it just made needs a restart.
pub async fn update_network_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
    Json(req): Json<UpdateNetworkSettingsRequest>,
) -> Result<Json<NetworkSettingsResponse>, ApiError> {
    if let Some(port) = req.port {
        validate_port(port)?;
    }
    if let Some(hostname) = &req.public_hostname {
        validate_public_hostname(hostname)?;
    }

    state
        .storage
        .set_network_overrides(&NetworkOverrides {
            remote_access_enabled: req.remote_access_enabled,
            port: req.port,
            // A blank submission is a real value here ("clear it"), not an
            // absent one — see `NetworkSettings::public_hostname`.
            public_hostname: req.public_hostname.map(|h| h.trim().to_string()),
        })
        .await?;

    Ok(Json(build_response(&state).await?))
}

/// Ports below 1024 are privileged on Unix and would make the server fail
/// to bind as a normal user — a failure that surfaces at *next startup*,
/// long after the wizard said "saved", with nothing on screen connecting
/// the two. Refused here instead, where the message can explain itself.
/// `0` is refused because it means "any ephemeral port" to the OS, which
/// no client could ever be told about.
fn validate_port(port: u16) -> Result<(), ApiError> {
    if port == 0 {
        return Err(ApiError::BadRequest(
            "port must be between 1024 and 65535".to_string(),
        ));
    }
    if port < 1024 {
        return Err(ApiError::BadRequest(format!(
            "port {port} is in the privileged range (below 1024); on Linux and macOS the server \
             would fail to bind it unless run as root. Choose a port from 1024 to 65535."
        )));
    }
    Ok(())
}

/// Rejects the mistake people actually make here: pasting a whole URL
/// (`https://myhouse.duckdns.org:8080/`) into a hostname field. Stored
/// as-is it would produce an unreachable address in every client's server
/// list with no hint as to why.
fn validate_public_hostname(hostname: &str) -> Result<(), ApiError> {
    let trimmed = hostname.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.contains("://") || trimmed.contains('/') {
        return Err(ApiError::BadRequest(
            "public hostname must be a bare host name like myhouse.duckdns.org — no scheme, port, \
             or path"
                .to_string(),
        ));
    }
    if trimmed.contains(':') {
        return Err(ApiError::BadRequest(
            "public hostname must not include a port — the port is configured separately"
                .to_string(),
        ));
    }
    if trimmed.contains(char::is_whitespace) {
        return Err(ApiError::BadRequest(
            "public hostname must not contain spaces".to_string(),
        ));
    }
    Ok(())
}

async fn build_response(state: &AppState) -> Result<NetworkSettingsResponse, ApiError> {
    let settings = resolve_network_settings(&state.storage, &state.config).await?;
    let remote_access_active = state.effective_server_mode == ServerMode::External;

    let restart_required =
        settings.port != state.bound_port || settings.remote_access_enabled != remote_access_active;

    Ok(NetworkSettingsResponse {
        settings,
        active_port: state.bound_port,
        remote_access_active,
        certificate_fingerprint: certificate_fingerprint(&state.config).await,
        restart_required,
    })
}

/// The SHA-256 fingerprint of the certificate this server presents, in the
/// exact `"AB:CD:…"` form a client's pin store records.
///
/// Delegates to `crate::pairing::server_fingerprint_string` rather than
/// resolving the certificate here: the admin Devices page's "connect a new
/// device" panel shows the same value, and two independent resolutions
/// could disagree — an operator-supplied `server.tls.cert_path` is served
/// in preference to the generated `<data_dir>/tls/cert.pem`, so a local
/// implementation that only knew about the latter would print a
/// fingerprint no client will ever present. Two screens disagreeing about a
/// fingerprint reads as evidence of tampering, which is the opposite of
/// what showing it is for.
///
/// That function generates the identity on demand if none exists yet (into
/// the same two files `net_setup::tls::ensure_self_signed_cert` reads on
/// the next external boot), so the value an operator writes down now is the
/// value their clients will pin later — rather than "unavailable" on
/// precisely the screen whose job is to show it.
async fn certificate_fingerprint(config: &AppConfig) -> Option<String> {
    crate::pairing::server_fingerprint_string(config).await
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use crate::auth::AuthUser;
    use crate::test_support::test_app_state;

    use super::*;

    fn fake_admin() -> AdminUser {
        AdminUser(AuthUser {
            user_id: Uuid::new_v4(),
            is_admin: true,
        })
    }

    /// With nothing stored, the reported settings are exactly the config
    /// layer's — the override rows must not shadow an operator's
    /// `STREAMIT_SERVER__PORT` with a default nobody chose.
    #[tokio::test]
    async fn unstored_settings_fall_back_to_config_not_to_a_hardcoded_default() {
        let (mut state, _db_dir) = test_app_state().await;
        state.config.server.port = 9999;
        state.config.server.mode = ServerMode::External;
        state.bound_port = 9999;

        let settings = resolve_network_settings(&state.storage, &state.config)
            .await
            .expect("resolve");
        assert_eq!(settings.port, 9999);
        assert!(settings.remote_access_enabled);
    }

    /// A stored override wins over config, and the response says a restart
    /// is needed because the running process is still on the old port.
    #[tokio::test]
    async fn a_stored_port_overrides_config_and_reports_restart_required() {
        let (state, _db_dir) = test_app_state().await;

        let Json(before) = get_network_settings(fake_admin(), State(state.clone()))
            .await
            .expect("get");
        assert!(
            !before.restart_required,
            "an untouched server is already running what it is configured to run"
        );

        let Json(after) = update_network_settings(
            fake_admin(),
            State(state.clone()),
            Json(UpdateNetworkSettingsRequest {
                port: Some(9443),
                ..Default::default()
            }),
        )
        .await
        .expect("patch");

        assert_eq!(after.settings.port, 9443);
        assert_eq!(
            after.active_port, before.active_port,
            "the running listener must not move"
        );
        assert!(after.restart_required);
    }

    /// A patch that names only one field must not reset the others.
    #[tokio::test]
    async fn a_sparse_patch_leaves_unnamed_fields_alone() {
        let (state, _db_dir) = test_app_state().await;

        let _ = update_network_settings(
            fake_admin(),
            State(state.clone()),
            Json(UpdateNetworkSettingsRequest {
                port: Some(9443),
                public_hostname: Some("myhouse.duckdns.org".to_string()),
                ..Default::default()
            }),
        )
        .await
        .expect("first patch");

        let Json(after) = update_network_settings(
            fake_admin(),
            State(state),
            Json(UpdateNetworkSettingsRequest {
                remote_access_enabled: Some(true),
                ..Default::default()
            }),
        )
        .await
        .expect("second patch");

        assert_eq!(after.settings.port, 9443);
        assert_eq!(after.settings.public_hostname, "myhouse.duckdns.org");
        assert!(after.settings.remote_access_enabled);
    }

    #[tokio::test]
    async fn a_privileged_port_is_refused_with_an_explanation_and_writes_nothing() {
        let (state, _db_dir) = test_app_state().await;

        let err = update_network_settings(
            fake_admin(),
            State(state.clone()),
            Json(UpdateNetworkSettingsRequest {
                port: Some(80),
                ..Default::default()
            }),
        )
        .await
        .expect_err("port 80 must be refused");
        assert!(matches!(err, ApiError::BadRequest(_)));

        let settings = resolve_network_settings(&state.storage, &state.config)
            .await
            .expect("resolve");
        assert_eq!(
            settings.port,
            AppConfig::default().server.port,
            "a refused patch must not have written anything"
        );
    }

    /// The mistake people actually make: pasting a URL into the hostname
    /// field. Caught at write time rather than becoming an unreachable
    /// address in every client's server list.
    #[tokio::test]
    async fn a_url_in_the_public_hostname_field_is_refused() {
        let (state, _db_dir) = test_app_state().await;

        for bad in ["https://myhouse.duckdns.org", "myhouse.duckdns.org:8080", "my house"] {
            let err = update_network_settings(
                fake_admin(),
                State(state.clone()),
                Json(UpdateNetworkSettingsRequest {
                    public_hostname: Some(bad.to_string()),
                    ..Default::default()
                }),
            )
            .await
            .expect_err("a non-bare hostname must be refused");
            assert!(matches!(err, ApiError::BadRequest(_)), "input was {bad:?}");
        }
    }

    /// Clearing the hostname must stick, not silently fall back to the
    /// config-file value on the next read.
    #[tokio::test]
    async fn clearing_the_public_hostname_sticks() {
        let (mut state, _db_dir) = test_app_state().await;
        state.config.server.public_hostname = Some("from-config.example".to_string());

        let Json(initial) = get_network_settings(fake_admin(), State(state.clone()))
            .await
            .expect("get");
        assert_eq!(initial.settings.public_hostname, "from-config.example");

        let Json(after) = update_network_settings(
            fake_admin(),
            State(state),
            Json(UpdateNetworkSettingsRequest {
                public_hostname: Some(String::new()),
                ..Default::default()
            }),
        )
        .await
        .expect("patch");
        assert_eq!(
            after.settings.public_hostname, "",
            "an explicit clear must win over the config fallback"
        );
    }
}
