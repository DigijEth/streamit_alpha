//! `/api/v1/admin/providers/settings` — DB-backed metadata/subtitle/YouTube/
//! Twitch provider credentials. `GET` reports, per known provider, which
//! credential fields exist and whether each is currently set and from where
//! (`app_settings` DB row vs. env/config fallback) — never the secret value
//! itself, so this response is always safe to hand back over the wire even
//! right after a credential was saved. `PATCH` writes one provider's
//! credential field(s).

use serde::{Deserialize, Serialize};

/// Where a credential field's current value actually came from, mirroring
/// the precedence chain: `app_settings` DB row first, then the
/// env/config-resolved value from server startup, else nothing configured
/// at all. There is deliberately no compiled-in default source yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    Database,
    Config,
    Unset,
}

/// One credential field's status for one provider, e.g. `("api_key", true,
/// Database)` for TMDB once an admin has saved a key through this API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCredentialField {
    /// e.g. `"api_key"`, `"client_id"`, `"client_secret"`.
    pub field: String,
    /// Whether a non-empty value is currently resolvable for this field
    /// (from either source) — the raw value is never included here.
    pub set: bool,
    pub source: CredentialSource,
}

/// One known provider's credential fields and their current status. A
/// provider with an empty `fields` list (e.g. `"tvdb"`, whose real HTTP
/// implementation hasn't landed yet) has nothing configurable yet but is
/// still listed so the frontend doesn't need a hardcoded provider list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCredentialStatus {
    /// e.g. `"tmdb"`, `"opensubtitles"`, `"youtube"`.
    pub provider_key: String,
    pub fields: Vec<ProviderCredentialField>,
    /// The global on/off switch `PATCH /admin/providers/{key}/enabled`
    /// flips (`metadata_sources.enabled`), when this provider has one.
    ///
    /// `None` — not "off" — for providers that have no such row: the
    /// subtitle provider and the YouTube/Twitch OAuth services are built
    /// unconditionally and can only be turned off by clearing their
    /// credentials, so an admin UI must render them without a toggle
    /// rather than showing a switch that would 404 on write. Derived
    /// server-side rather than inferred client-side from `GET
    /// /admin/providers`, whose list omits disabled providers entirely
    /// and so cannot distinguish "disabled" from "has no switch".
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// `GET /api/v1/admin/providers/settings` response body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSettingsResponse {
    pub providers: Vec<ProviderCredentialStatus>,
}

/// `PATCH /api/v1/admin/providers/{providerKey}/settings` request body.
/// Every present field is written to `app_settings` and takes effect
/// immediately via a hot-reload of the provider registries; an absent field
/// is left untouched. Which fields apply depends on the provider (e.g.
/// `api_key` for TMDB/OMDb/OpenSubtitles; `client_id`+`client_secret` for
/// YouTube/Twitch OAuth, plus `api_key` for YouTube's separate Data API
/// key) — an unknown field for a given provider is rejected.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateProviderSettingsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
}

/// `PATCH /api/v1/admin/providers/{providerKey}/enabled` request body — the
/// global on/off switch for a metadata provider (`metadata_sources.enabled`),
/// distinct from the per-field credential values `UpdateProviderSettingsRequest`
/// writes. Previously the only way to flip this flag was direct DB
/// manipulation; this is the real admin-gated endpoint for it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct UpdateProviderEnabledRequest {
    pub enabled: bool,
}

/// `PATCH /api/v1/admin/providers/{providerKey}/enabled` response body —
/// confirms the write (and the hot-reload that followed it) took effect.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEnabledResponse {
    pub provider_key: String,
    pub enabled: bool,
}
