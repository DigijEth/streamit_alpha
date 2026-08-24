use sea_orm::entity::prelude::*;

/// One row per installed plugin/app, backing the admin "Apps / Plugins"
/// page. Keyed for lookup by `plugin_key` (the plugin's own stable
/// identifier); `id` is the server-side UUID handle.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "plugins")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(unique)]
    pub plugin_key: String,
    pub display_name: String,
    /// Free-form category, e.g. `"metadata"`, `"subtitle"`, `"scrobbler"`,
    /// `"notification"`, `"integration"`. Deliberately not CHECK-constrained:
    /// a new plugin category must not need a migration, and the wire enum
    /// (`api_types::PluginKind`) already folds anything it doesn't recognise
    /// into `Other`.
    pub kind: String,
    pub enabled: bool,
    /// JSON document owned entirely by the plugin. Stored as TEXT — the
    /// server never queries into it, same reasoning as `app_settings.value`.
    pub settings: String,
    pub installed_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
