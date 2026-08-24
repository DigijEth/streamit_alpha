//! Plugin/app registry DTOs — the admin "Apps / Plugins" page
//! (`GET /admin/plugins`, `PATCH /admin/plugins/{key}`).

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

/// Coarse category a plugin declares, used only for grouping in the UI.
///
/// [`PluginKind::Other`] exists because the underlying `plugins.kind` column
/// is deliberately un-CHECK-constrained: a plugin shipping a category this
/// build has never heard of must still list and toggle, not fail to
/// deserialize. The server maps any unrecognised string to `Other` rather
/// than erroring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    /// Supplies title/artwork metadata.
    Metadata,
    /// Supplies subtitle tracks.
    Subtitle,
    /// Reports watch progress to an external service.
    Scrobbler,
    /// Sends notifications out of the server.
    Notification,
    /// Anything else that talks to a third-party service.
    Integration,
    #[default]
    Other,
}

impl PluginKind {
    /// The string stored in `plugins.kind`. Round-trips with
    /// [`PluginKind::from_storage_str`].
    #[must_use]
    pub fn as_storage_str(self) -> &'static str {
        match self {
            PluginKind::Metadata => "metadata",
            PluginKind::Subtitle => "subtitle",
            PluginKind::Scrobbler => "scrobbler",
            PluginKind::Notification => "notification",
            PluginKind::Integration => "integration",
            PluginKind::Other => "other",
        }
    }

    /// Total, never fails — an unknown category becomes
    /// [`PluginKind::Other`] so a plugin from a newer build still lists.
    #[must_use]
    pub fn from_storage_str(value: &str) -> Self {
        match value {
            "metadata" => PluginKind::Metadata,
            "subtitle" => PluginKind::Subtitle,
            "scrobbler" => PluginKind::Scrobbler,
            "notification" => PluginKind::Notification,
            "integration" => PluginKind::Integration,
            _ => PluginKind::Other,
        }
    }
}

/// The control type a plugin asks for when it declares a settings field.
///
/// Deliberately a tiny closed set rather than a JSON-Schema subset: the only
/// consumer is the admin Apps page's generated form, and anything this
/// vocabulary can't express still has the raw-JSON editor underneath it as a
/// complete fallback. Growing this enum should be driven by a real plugin
/// needing the control, not by schema completionism.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginSettingKind {
    #[default]
    Text,
    /// Rendered masked and never pre-filled from the stored document.
    Secret,
    Number,
    Boolean,
    /// One of [`PluginSettingField::choices`].
    Choice,
}

/// One option of a [`PluginSettingKind::Choice`] field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginSettingChoice {
    /// Stored verbatim in the settings document.
    pub value: String,
    pub label: String,
}

/// One key a plugin declares inside its settings document, so the admin UI
/// can render a real control for it instead of making an operator hand-write
/// JSON.
///
/// Declaring a field is optional and partial: a plugin may declare none, some
/// or all of its keys, and the admin page always keeps the raw-JSON editor
/// available for whatever isn't declared (or is declared wrongly). That
/// asymmetry is on purpose — the schema is a UI affordance, never a
/// validation contract. The server does not check a written document against
/// it, because the plugin, not the server, owns the document's meaning and is
/// the only component able to reject one properly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginSettingField {
    /// The key inside the settings document, e.g. `"poll_interval_seconds"`.
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: PluginSettingKind,
    /// Value used when the stored document has no entry for `key`. JSON
    /// `null` means "no default"; the field then renders empty.
    #[serde(default)]
    pub default: JsonValue,
    /// Only meaningful for [`PluginSettingKind::Choice`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<PluginSettingChoice>,
    /// Advisory only — surfaced as a hint in the form. See the struct-level
    /// note on why the server doesn't enforce it.
    #[serde(default)]
    pub required: bool,
}

/// One row of the plugin list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginSummary {
    pub id: Uuid,
    /// Stable identifier the plugin declares; the key admin routes address
    /// it by (`PATCH /admin/plugins/{key}`).
    pub plugin_key: String,
    pub display_name: String,
    pub kind: PluginKind,
    pub enabled: bool,
    /// The plugin's own settings document. Opaque to the server — shape is
    /// owned entirely by the plugin.
    pub settings: JsonValue,
    /// What the plugin does, as the plugin's own code declares it. Not
    /// stored in the `plugins` table: a description belongs to the version
    /// of the code currently running, so a stale row left by an older build
    /// must not be able to describe itself with text that build no longer
    /// backs. `None` for exactly that case — a row with no compiled-in code
    /// behind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether this build actually contains code for `plugin_key`.
    ///
    /// `false` means the row is a leftover: some earlier build registered the
    /// plugin, this one doesn't ship it, so nothing will run no matter what
    /// `enabled` says. This is the only case in which removal is offered —
    /// deleting a row whose plugin is still compiled in would be undone by
    /// the next startup's re-registration, so the API refuses it rather than
    /// pretending an uninstall happened.
    #[serde(default = "default_true")]
    pub compiled_in: bool,
    /// Settings keys the running plugin declares, for form generation. Empty
    /// when the plugin declares nothing (or isn't compiled in), in which case
    /// the admin UI falls back to editing the document as raw JSON.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings_schema: Vec<PluginSettingField>,
}

/// Old servers (before `compiled_in` existed) only ever reported rows they
/// had just re-registered, so absent means "compiled in".
fn default_true() -> bool {
    true
}

/// `GET /admin/plugins`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginListResponse {
    pub plugins: Vec<PluginSummary>,
}

/// `PATCH /admin/plugins/{key}` — sparse: `None` leaves that aspect alone,
/// so toggling a plugin can never clobber its settings and vice versa.
///
/// `settings`, when present, *replaces* the whole document rather than
/// deep-merging: the server has no schema for it and therefore no basis on
/// which to merge, so a caller must send the full document it wants stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdatePluginRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<JsonValue>,
}

/// `PATCH /admin/plugins/{key}` response — the plugin as it now stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginResponse {
    pub plugin: PluginSummary,
}
